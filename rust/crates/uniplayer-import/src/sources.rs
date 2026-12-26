//! Public metadata readers for Yandex Music, Spotify embed, and YouTube Music, plus matching
//! against a [`MusicProvider`] via `uniplayer-match`.
//!
//! Ports `src/main/import/sources.ts` and `findImported` in `src/main/soundcloud/web-session-provider.ts`.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use regex::Regex;
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::{Value, json};
use thiserror::Error;
use uniplayer_core::{CoreError, MusicProvider, SearchPage};
use uniplayer_match::{
    Candidate, by_artist, extra_words, normalize, rank_candidates, search_queries, shortlist,
};
use uniplayer_net::HttpClientFactory;
use uniplayer_types::{
    ImportItem, ImportList, ImportMatch, ImportService, Playability, SearchKind, Track,
};

use crate::parse::{Source, parse_import_input, spotify_title, with_version, youtube_title};

/// Maximum number of tracks read from a single pasted playlist or text list.
pub const MAX_ITEMS: usize = 3000;

/// Strict duration tolerance (seconds) when matching imported tracks with a known length.
pub const IMPORT_TOLERANCE_S: f64 = 4.0;

/// Loose duration tolerance (seconds) when gathering fallback alternatives.
pub const IMPORT_LOOSE_S: f64 = 20.0;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const YANDEX_API: &str = "https://api.music.yandex.net";
const YTM_BASE: &str = "https://music.youtube.com";
const DEFAULT_YTM_VERSION: &str = "1.20251020.01.00";
const SPOTIFY_FIRST_PAGE: usize = 100;

/// Errors returned by [`ImportServiceClient`] operations.
#[derive(Debug, Error)]
pub enum ImportError {
    /// Network or HTTP client failure.
    #[error("{0}")]
    Offline(String),
    /// Nothing importable was found, or the playlist/track is closed or deleted.
    #[error("{0}")]
    NotFound(String),
    /// Remote service rejected or throttled the request (including region blocks).
    #[error("{0}")]
    Unavailable(String),
    /// A VK link was passed without an authenticated VK reader callback.
    #[error("VK is read in its own window")]
    VkRequiresWindow,
    /// Invalid deferred track reference or unexpected input.
    #[error("{0}")]
    Invalid(String),
}

impl From<ImportError> for CoreError {
    fn from(err: ImportError) -> Self {
        match err {
            ImportError::Offline(msg) => Self::Offline(msg),
            ImportError::NotFound(msg) => Self::NotFound(msg),
            ImportError::Unavailable(msg) => Self::Unavailable(msg),
            ImportError::VkRequiresWindow | ImportError::Invalid(_) => Self::Other(err.to_string()),
        }
    }
}

/// Tracks read from an authenticated VK Music window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VkListResult {
    /// Playlist or album title, when available.
    pub title: Option<String>,
    /// Extracted tracks.
    pub items: Vec<ImportItem>,
}

// ---- Yandex Music wire types ---------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(bound(deserialize = "T: serde::Deserialize<'de>"))]
struct YandexEnvelope<T> {
    #[serde(default)]
    result: Option<T>,
    #[serde(default)]
    error: Option<YandexApiError>,
}

#[derive(Debug, Deserialize)]
struct YandexApiError {
    #[serde(default)]
    name: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct YTrack {
    #[serde(default)]
    id: Option<Value>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    artists: Vec<YArtist>,
    #[serde(default)]
    duration_ms: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct YArtist {
    #[serde(default)]
    name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct YPlaylistEntry {
    #[serde(default)]
    id: Option<Value>,
    #[serde(default)]
    track: Option<YTrack>,
}

#[derive(Debug, Deserialize)]
struct YPlaylist {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    tracks: Vec<YPlaylistEntry>,
}

#[derive(Debug, Deserialize)]
struct YAlbum {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    volumes: Vec<Vec<YTrack>>,
}

// ---- Spotify embed wire types --------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct SEntity {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    duration: Option<u64>,
    #[serde(default)]
    artists: Vec<YArtist>,
    #[serde(default, rename = "trackList")]
    track_list: Vec<STrackItem>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct STrackItem {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    subtitle: Option<String>,
    #[serde(default)]
    duration: Option<u64>,
    #[serde(default)]
    entity_type: Option<String>,
}

// ---- Regexes -------------------------------------------------------------------------------------

static NEXT_DATA_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r#"(?s)<script id="__NEXT_DATA__"[^>]*>(.*?)</script>"#).ok());
static SPOTIFY_LANDED_RE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r"open\.spotify\.com/(?:intl-[a-z-]+/)?(playlist|album|track)/([A-Za-z0-9]{22})")
        .ok()
});
static YTM_VERSION_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r#""INNERTUBE_CLIENT_VERSION":"([\d.]+)""#).ok());
static YT_DURATION_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^\d{1,3}(:\d{2}){1,2}$").ok());
static DELETED_VIDEO_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?i)^\[(deleted|private) video\]$").ok());
static VALID_REF_ID_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_-]{1,40}$").ok());

fn value_id_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn from_yandex_track(t: &YTrack) -> Option<ImportItem> {
    let title = t.title.as_deref()?.trim();
    if title.is_empty() {
        return None;
    }
    let artist = t
        .artists
        .iter()
        .filter_map(|a| a.name.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(", ");
    Some(ImportItem {
        title: with_version(title, t.version.as_deref()),
        artist,
        artist_alt: None,
        duration_ms: t.duration_ms.filter(|&d| d > 0),
        ref_id: None,
    })
}

fn collect_key<'a>(value: &'a Value, key: &str, out: &mut Vec<&'a Value>) {
    match value {
        Value::Object(map) => {
            if let Some(found) = map.get(key) {
                out.push(found);
            }
            for child in map.values() {
                collect_key(child, key, out);
            }
        }
        Value::Array(items) => {
            for child in items {
                collect_key(child, key, out);
            }
        }
        _ => {}
    }
}

fn yt_text(val: Option<&Value>) -> String {
    let Some(v) = val else {
        return String::new();
    };
    if let Some(runs) = v.get("runs").and_then(Value::as_array) {
        return runs
            .iter()
            .filter_map(|r| r.get("text").and_then(Value::as_str))
            .collect::<String>()
            .trim()
            .to_owned();
    }
    v.get("simpleText")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_owned()
}

fn yt_length(s: &str) -> Option<u64> {
    if !YT_DURATION_RE.as_ref().is_some_and(|re| re.is_match(s)) {
        return None;
    }
    let mut sum = 0_u64;
    for part in s.split(':') {
        let n = part.parse::<u64>().ok()?;
        sum = sum.saturating_mul(60).saturating_add(n);
    }
    Some(sum.saturating_mul(1000))
}

fn yt_artists(val: Option<&Value>) -> String {
    if let Some(runs) = val.and_then(|v| v.get("runs")).and_then(Value::as_array) {
        let linked: Vec<&str> = runs
            .iter()
            .filter(|r| r.get("navigationEndpoint").is_some())
            .filter_map(|r| r.get("text").and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if !linked.is_empty() {
            return linked.join(", ");
        }
    }
    yt_text(val)
        .split(" • ")
        .next()
        .unwrap_or_default()
        .trim()
        .to_owned()
}

#[derive(Debug, Clone)]
struct YtTrack {
    video_id: String,
    name: String,
    by: String,
    uploaded: bool,
    duration_ms: Option<u64>,
}

fn youtube_row(row: &Value, album_artist: &str) -> Option<YtTrack> {
    let flex_col = |idx: usize| -> Option<&Value> {
        row.get("flexColumns")
            .and_then(Value::as_array)
            .and_then(|arr| arr.get(idx))
            .and_then(|c| c.get("musicResponsiveListItemFlexColumnRenderer"))
            .and_then(|r| r.get("text"))
    };
    let name = yt_text(flex_col(0));
    if name.is_empty()
        || DELETED_VIDEO_RE
            .as_ref()
            .is_some_and(|re| re.is_match(&name))
    {
        return None;
    }
    let mut ids = Vec::new();
    collect_key(row, "videoId", &mut ids);
    let video_id = ids
        .first()
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_owned();
    let by_raw = yt_artists(flex_col(1));
    let by = if by_raw.is_empty() {
        album_artist.to_owned()
    } else {
        by_raw
    };
    let mut types = Vec::new();
    collect_key(row, "musicVideoType", &mut types);
    let uploaded = types
        .first()
        .and_then(|v| v.as_str())
        .is_some_and(|t| t == "MUSIC_VIDEO_TYPE_UGC");
    let dur_val = row
        .get("fixedColumns")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(|c| c.get("musicResponsiveListItemFixedColumnRenderer"))
        .and_then(|r| r.get("text"));
    Some(YtTrack {
        video_id,
        name,
        by,
        uploaded,
        duration_ms: yt_length(&yt_text(dur_val)),
    })
}

fn youtube_item(ru: &YtTrack, en: Option<&YtTrack>) -> ImportItem {
    let chosen_name = en.map_or(ru.name.as_str(), |e| e.name.as_str());
    let cleaned = youtube_title(chosen_name, &ru.by, ru.uploaded);
    let alt = en
        .map(|e| youtube_title(&e.name, &e.by, e.uploaded).artist)
        .filter(|a| !a.is_empty() && a != &cleaned.artist);
    ImportItem {
        title: cleaned.title,
        artist: cleaned.artist,
        artist_alt: alt,
        duration_ms: ru.duration_ms,
        ref_id: None,
    }
}

fn next_page_token(page: &Value) -> Option<String> {
    let mut cmds = Vec::new();
    collect_key(page, "continuationCommand", &mut cmds);
    if let Some(tok) = cmds
        .first()
        .and_then(|v| v.get("token"))
        .and_then(Value::as_str)
    {
        return Some(tok.to_owned());
    }
    let mut data = Vec::new();
    collect_key(page, "nextContinuationData", &mut data);
    data.first()
        .and_then(|v| v.get("continuation"))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn is_list_source(s: &Source) -> bool {
    matches!(
        s,
        Source::YandexPlaylist { .. }
            | Source::YandexShared { .. }
            | Source::YandexAlbum { .. }
            | Source::SpotifyPlaylist { .. }
            | Source::SpotifyAlbum { .. }
            | Source::YoutubePlaylist { .. }
            | Source::YoutubeAlbum { .. }
            | Source::VkList { .. }
    )
}

fn percent_encode_segment(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        let safe = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~');
        if safe {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn own_or_exact(want_title: &str, want_artist: &str, c: &Candidate, track: &Track) -> bool {
    let real = Candidate {
        uploader: track.user.username.clone(),
        ..c.clone()
    };
    if by_artist(&real, want_artist) {
        return true;
    }
    let credited_words: HashSet<String> = normalize(&c.artist)
        .split(' ')
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect();
    extra_words(want_title, want_artist, &c.title)
        .into_iter()
        .filter(|w| !credited_words.contains(w))
        .filter(|w| !(w.len() <= 2 && !w.is_empty() && w.bytes().all(|b| b.is_ascii_digit())))
        .count()
        == 0
}

fn spotify_from_match(kind: &str, id: &str) -> Source {
    match kind {
        "playlist" => Source::SpotifyPlaylist { id: id.to_owned() },
        "album" => Source::SpotifyAlbum { id: id.to_owned() },
        _ => Source::SpotifyTrack { id: id.to_owned() },
    }
}

/// Client for reading public metadata from external music services and matching tracks on SoundCloud.
pub struct ImportServiceClient {
    http: Arc<HttpClientFactory>,
    ytm_version: tokio::sync::Mutex<(String, bool)>,
}

impl ImportServiceClient {
    /// Creates a new [`ImportServiceClient`] backed by the shared [`HttpClientFactory`].
    pub fn new(http: Arc<HttpClientFactory>) -> Self {
        Self {
            http,
            ytm_version: tokio::sync::Mutex::new((DEFAULT_YTM_VERSION.to_owned(), false)),
        }
    }

    /// Reads pasted links or track lines without a VK window callback.
    pub async fn read_import(&self, text: &str) -> Result<ImportList, ImportError> {
        self.read_import_with_vk(text, |_, _| async { Err(ImportError::VkRequiresWindow) })
            .await
    }

    /// Reads pasted links or track lines, delegating VK playlist URLs to `vk_reader`.
    pub async fn read_import_with_vk<F, Fut>(
        &self,
        text: &str,
        vk_reader: F,
    ) -> Result<ImportList, ImportError>
    where
        F: FnOnce(String, String) -> Fut,
        Fut: Future<Output = Result<VkListResult, ImportError>>,
    {
        let mut sources = parse_import_input(text, MAX_ITEMS);
        if sources
            .iter()
            .any(|s| matches!(s, Source::SpotifyShort { .. }))
        {
            let mut expanded = Vec::with_capacity(sources.len());
            for s in sources {
                match s {
                    Source::SpotifyShort { url } => {
                        if let Some(landed) = self.follow_spotify_short(&url).await {
                            expanded.push(landed);
                        }
                    }
                    other => expanded.push(other),
                }
            }
            sources = expanded;
        }
        if sources.is_empty() {
            return Err(ImportError::NotFound(
                "No recognized playlist links or track lines found".to_owned(),
            ));
        }

        if let Some(list) = sources.iter().find(|s| is_list_source(s)).cloned() {
            let (service, title, mut items, partial) = match list {
                Source::VkList { url, key } => {
                    let vk = vk_reader(url, key).await?;
                    (ImportService::Vk, vk.title, vk.items, false)
                }
                Source::YandexPlaylist { owner, id } => {
                    let path = format!("/users/{}/playlists/{id}", percent_encode_segment(&owner));
                    let (title, items) = self.yandex_playlist(&path).await?;
                    (ImportService::Yandex, title, items, false)
                }
                Source::YandexShared { uuid } => {
                    let path = format!("/playlist/{uuid}");
                    let (title, items) = self.yandex_playlist(&path).await?;
                    (ImportService::Yandex, title, items, false)
                }
                Source::YandexAlbum { id } => {
                    let (title, items) = self.yandex_album(&id).await?;
                    (ImportService::Yandex, title, items, false)
                }
                Source::YoutubePlaylist { id } => {
                    let (title, items) = self.youtube_playlist(&id).await?;
                    (ImportService::Youtube, title, items, false)
                }
                Source::YoutubeAlbum { id } => {
                    let (title, items) = self.youtube_list(&id, true).await?;
                    (ImportService::Youtube, title, items, false)
                }
                Source::SpotifyPlaylist { id } => {
                    let (title, items, partial) = self.spotify_list("playlist", &id).await?;
                    (ImportService::Spotify, title, items, partial)
                }
                Source::SpotifyAlbum { id } => {
                    let (title, items, partial) = self.spotify_list("album", &id).await?;
                    (ImportService::Spotify, title, items, partial)
                }
                _ => {
                    return Err(ImportError::Invalid("unexpected list source".to_owned()));
                }
            };
            if items.is_empty() {
                return Err(ImportError::NotFound("This list is empty".to_owned()));
            }
            items.truncate(MAX_ITEMS);
            tracing::info!(
                service = ?service,
                count = items.len(),
                partial,
                "import: read external list"
            );
            return Ok(ImportList {
                service,
                title,
                items,
                partial,
            });
        }

        let items: Vec<ImportItem> = sources
            .into_iter()
            .filter_map(|s| match s {
                Source::Line {
                    artist,
                    title,
                    duration_ms,
                } => Some(ImportItem {
                    title,
                    artist,
                    artist_alt: None,
                    duration_ms,
                    ref_id: None,
                }),
                Source::SpotifyTrack { id } => Some(ImportItem {
                    title: String::new(),
                    artist: String::new(),
                    artist_alt: None,
                    duration_ms: None,
                    ref_id: Some(format!("spotify:{id}")),
                }),
                Source::YandexTrack { id } => Some(ImportItem {
                    title: String::new(),
                    artist: String::new(),
                    artist_alt: None,
                    duration_ms: None,
                    ref_id: Some(format!("yandex:{id}")),
                }),
                Source::YoutubeTrack { id } => Some(ImportItem {
                    title: String::new(),
                    artist: String::new(),
                    artist_alt: None,
                    duration_ms: None,
                    ref_id: Some(format!("youtube:{id}")),
                }),
                _ => None,
            })
            .collect();

        let has_prefix = |prefix: &str| {
            items
                .iter()
                .filter_map(|i| i.ref_id.as_deref())
                .any(|r| r.starts_with(prefix))
        };
        let has_any_ref = items.iter().any(|i| i.ref_id.is_some());
        let service = if has_prefix("spotify:") {
            ImportService::Spotify
        } else if has_prefix("youtube:") {
            ImportService::Youtube
        } else if has_any_ref {
            ImportService::Yandex
        } else {
            ImportService::Text
        };
        Ok(ImportList {
            service,
            title: None,
            items,
            partial: false,
        })
    }

    /// Resolves a deferred track reference (`"spotify:<id>"`, `"yandex:<id>"`, `"youtube:<id>"`).
    ///
    /// Items without a `ref_id` are returned unchanged.
    pub async fn resolve_item(&self, item: &ImportItem) -> Result<ImportItem, ImportError> {
        let Some(ref_str) = item.ref_id.as_deref() else {
            return Ok(item.clone());
        };
        let Some((service, id)) = ref_str.split_once(':') else {
            return Err(ImportError::Invalid("bad track link".to_owned()));
        };
        if !VALID_REF_ID_RE.as_ref().is_some_and(|re| re.is_match(id)) {
            return Err(ImportError::Invalid("bad track link".to_owned()));
        }
        match service {
            "spotify" => self.spotify_track(id).await,
            "yandex" => self.yandex_track(id).await,
            "youtube" => self.youtube_track(id).await,
            _ => Err(ImportError::Invalid("bad track link".to_owned())),
        }
    }

    /// Resolves any deferred reference on `item` and searches `provider` for matching SoundCloud tracks.
    pub async fn match_item<P: MusicProvider>(
        &self,
        provider: &P,
        item: &ImportItem,
    ) -> Result<ImportMatch, ImportError> {
        let resolved = self.resolve_item(item).await?;
        let known_length = resolved.duration_ms.is_some();
        let duration_ms = resolved.duration_ms.unwrap_or(0);

        let (found, options) = find_imported(
            provider,
            &resolved.title,
            &resolved.artist,
            duration_ms,
            known_length,
        )
        .await?;
        if found.is_some() {
            return Ok(ImportMatch {
                item: resolved,
                found,
                options,
            });
        }

        // Try alternate transliterated artist (e.g. "Кулио" -> "Coolio").
        if let Some(alt_artist) = resolved.artist_alt.clone() {
            let (alt_found, alt_opts) = find_imported(
                provider,
                &resolved.title,
                &alt_artist,
                duration_ms,
                known_length,
            )
            .await?;
            if alt_found.is_some() {
                let mut updated = resolved;
                updated.artist = alt_artist;
                return Ok(ImportMatch {
                    item: updated,
                    found: alt_found,
                    options: alt_opts,
                });
            }
        }

        // Plain-text lines may list the title before the artist ("Dreams — Fleetwood Mac").
        if resolved.duration_ms.is_none()
            && !resolved.artist.is_empty()
            && resolved.ref_id.is_none()
        {
            let (sw_found, sw_opts) = find_imported(
                provider,
                &resolved.artist,
                &resolved.title,
                duration_ms,
                false,
            )
            .await?;
            if sw_found.is_some() {
                let mut swapped = resolved;
                std::mem::swap(&mut swapped.title, &mut swapped.artist);
                return Ok(ImportMatch {
                    item: swapped,
                    found: sw_found,
                    options: sw_opts,
                });
            }
        }

        Ok(ImportMatch {
            item: resolved,
            found: None,
            options,
        })
    }

    // ---- Yandex Music ----------------------------------------------------------------------------

    async fn yandex_request<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        form: Option<&[(&str, String)]>,
    ) -> Result<T, ImportError> {
        let client = self
            .http
            .client()
            .map_err(|e| ImportError::Offline(e.to_string()))?;
        let url = format!("{YANDEX_API}{path}");
        let mut req = if let Some(params) = form {
            client.post(&url).form(params)
        } else {
            client.get(&url)
        };
        req = req
            .timeout(REQUEST_TIMEOUT)
            .header("X-Yandex-Music-Client", "YandexMusicAndroid/24023621")
            .header(reqwest::header::ACCEPT, "application/json");
        let res = req.send().await.map_err(|e| {
            tracing::warn!(path, error = %e, "import: yandex request failed");
            ImportError::Offline("Could not reach Yandex Music".to_owned())
        })?;
        let status = res.status();
        let data: Option<YandexEnvelope<T>> = res.json().await.ok();
        let err_name = data
            .as_ref()
            .and_then(|d| d.error.as_ref())
            .and_then(|e| e.name.as_deref())
            .unwrap_or_default();
        if status == StatusCode::NOT_FOUND
            || status == StatusCode::FORBIDDEN
            || err_name.contains("not-found")
            || err_name.contains("no-rights")
        {
            return Err(ImportError::NotFound(
                "Yandex Music link is closed or not found".to_owned(),
            ));
        }
        if status == StatusCode::UNAVAILABLE_FOR_LEGAL_REASONS {
            return Err(ImportError::Unavailable(
                "Yandex Music is unavailable in this region".to_owned(),
            ));
        }
        if !status.is_success() {
            return Err(ImportError::Unavailable(format!(
                "Yandex Music answered {}",
                status.as_u16()
            )));
        }
        data.and_then(|d| d.result).ok_or_else(|| {
            ImportError::Unavailable(format!("Yandex Music answered {}", status.as_u16()))
        })
    }

    async fn yandex_tracks(&self, ids: &[String]) -> Result<Vec<YTrack>, ImportError> {
        let mut out = Vec::new();
        for chunk in ids.chunks(200) {
            let joined = chunk.join(",");
            let batch: Vec<YTrack> = self
                .yandex_request("/tracks", Some(&[("track-ids", joined)]))
                .await?;
            out.extend(batch);
        }
        Ok(out)
    }

    async fn yandex_playlist(
        &self,
        path: &str,
    ) -> Result<(Option<String>, Vec<ImportItem>), ImportError> {
        let p: YPlaylist = self.yandex_request(path, None).await?;
        let entries: Vec<YPlaylistEntry> = p.tracks.into_iter().take(MAX_ITEMS).collect();
        let missing: Vec<String> = entries
            .iter()
            .filter(|e| e.track.as_ref().and_then(|t| t.title.as_deref()).is_none())
            .filter_map(|e| e.id.as_ref().and_then(value_id_string))
            .collect();
        let fetched_map: HashMap<String, YTrack> = if missing.is_empty() {
            HashMap::new()
        } else {
            self.yandex_tracks(&missing)
                .await?
                .into_iter()
                .filter_map(|t| {
                    let id = t.id.as_ref().and_then(value_id_string)?;
                    Some((id, t))
                })
                .collect()
        };
        let items = entries
            .iter()
            .filter_map(|e| {
                if let Some(t) = e.track.as_ref() {
                    if t.title.is_some() {
                        return from_yandex_track(t);
                    }
                }
                let id = e.id.as_ref().and_then(value_id_string)?;
                fetched_map.get(&id).and_then(from_yandex_track)
            })
            .collect();
        let title = p
            .title
            .map(|t| t.trim().to_owned())
            .filter(|s| !s.is_empty());
        Ok((title, items))
    }

    async fn yandex_album(
        &self,
        id: &str,
    ) -> Result<(Option<String>, Vec<ImportItem>), ImportError> {
        let a: YAlbum = self
            .yandex_request(&format!("/albums/{id}/with-tracks"), None)
            .await?;
        let items = a
            .volumes
            .iter()
            .flat_map(|v| v.iter())
            .filter_map(from_yandex_track)
            .collect();
        let title = a
            .title
            .map(|t| t.trim().to_owned())
            .filter(|s| !s.is_empty());
        Ok((title, items))
    }

    async fn yandex_track(&self, id: &str) -> Result<ImportItem, ImportError> {
        let list: Vec<YTrack> = self.yandex_request(&format!("/tracks/{id}"), None).await?;
        list.first()
            .and_then(from_yandex_track)
            .ok_or_else(|| ImportError::NotFound("Yandex Music track not found".to_owned()))
    }

    // ---- Spotify embed ---------------------------------------------------------------------------

    async fn spotify_embed(&self, kind: &str, id: &str) -> Result<SEntity, ImportError> {
        let client = self
            .http
            .client()
            .map_err(|e| ImportError::Offline(e.to_string()))?;
        let url = format!("https://open.spotify.com/embed/{kind}/{id}");
        let res = client
            .get(url)
            .timeout(REQUEST_TIMEOUT)
            .header(reqwest::header::USER_AGENT, self.http.user_agent())
            .header(reqwest::header::ACCEPT_LANGUAGE, "en")
            .send()
            .await
            .map_err(|e| {
                tracing::warn!(kind, error = %e, "import: spotify request failed");
                ImportError::Offline("Could not reach Spotify".to_owned())
            })?;
        let status = res.status();
        if status == StatusCode::NOT_FOUND || status == StatusCode::BAD_REQUEST {
            return Err(ImportError::NotFound(
                "Spotify link is closed or not found".to_owned(),
            ));
        }
        if !status.is_success() {
            return Err(ImportError::Unavailable(format!(
                "Spotify answered {}",
                status.as_u16()
            )));
        }
        let html = res
            .text()
            .await
            .map_err(|e| ImportError::Offline(e.to_string()))?;
        let json_str = NEXT_DATA_RE
            .as_ref()
            .and_then(|re| re.captures(&html))
            .and_then(|c| c.get(1))
            .map(|m| m.as_str())
            .ok_or_else(|| {
                ImportError::NotFound("Spotify embed page contained no track data".to_owned())
            })?;
        let value: Value = serde_json::from_str(json_str).map_err(|_| {
            ImportError::NotFound("Spotify embed data could not be parsed".to_owned())
        })?;
        let entity_val = value
            .get("props")
            .and_then(|v| v.get("pageProps"))
            .and_then(|v| v.get("state"))
            .and_then(|v| v.get("data"))
            .and_then(|v| v.get("entity"))
            .cloned()
            .ok_or_else(|| {
                ImportError::NotFound("Spotify embed page contained no entity".to_owned())
            })?;
        serde_json::from_value(entity_val)
            .map_err(|_| ImportError::NotFound("Spotify entity had unexpected shape".to_owned()))
    }

    async fn spotify_list(
        &self,
        kind: &str,
        id: &str,
    ) -> Result<(Option<String>, Vec<ImportItem>, bool), ImportError> {
        let e = self.spotify_embed(kind, id).await?;
        let total_rows = e.track_list.len();
        let items = e
            .track_list
            .into_iter()
            .filter(|t| t.entity_type.as_deref().unwrap_or("track") == "track")
            .filter_map(|t| {
                let raw_title = t.title?;
                Some(ImportItem {
                    title: spotify_title(&raw_title),
                    artist: t.subtitle.unwrap_or_default(),
                    artist_alt: None,
                    duration_ms: t.duration.filter(|&d| d > 0),
                    ref_id: None,
                })
            })
            .collect();
        let title = e
            .name
            .or(e.title)
            .map(|t| t.trim().to_owned())
            .filter(|s| !s.is_empty());
        let partial = kind == "playlist" && total_rows >= SPOTIFY_FIRST_PAGE;
        Ok((title, items, partial))
    }

    async fn spotify_track(&self, id: &str) -> Result<ImportItem, ImportError> {
        let e = self.spotify_embed("track", id).await?;
        let title = e
            .name
            .or(e.title)
            .ok_or_else(|| ImportError::NotFound("Spotify track not found".to_owned()))?;
        let artist = e
            .artists
            .iter()
            .filter_map(|a| a.name.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(", ");
        Ok(ImportItem {
            title: spotify_title(&title),
            artist,
            artist_alt: None,
            duration_ms: e.duration.filter(|&d| d > 0),
            ref_id: None,
        })
    }

    async fn follow_spotify_short(&self, url: &str) -> Option<Source> {
        let client = self.http.client().ok()?;
        let res = client
            .get(url)
            .timeout(REQUEST_TIMEOUT)
            .header(reqwest::header::USER_AGENT, self.http.user_agent())
            .send()
            .await
            .ok()?;
        let landed_url = res.url().as_str().to_owned();
        let re = SPOTIFY_LANDED_RE.as_ref()?;
        if let Some(caps) = re.captures(&landed_url) {
            if let (Some(kind), Some(id)) = (caps.get(1), caps.get(2)) {
                return Some(spotify_from_match(kind.as_str(), id.as_str()));
            }
        }
        let body = res.text().await.ok()?;
        let caps = re.captures(&body)?;
        Some(spotify_from_match(
            caps.get(1)?.as_str(),
            caps.get(2)?.as_str(),
        ))
    }

    // ---- YouTube Music ---------------------------------------------------------------------------

    async fn refresh_ytm_version(&self) -> bool {
        let current = {
            let mut guard = self.ytm_version.lock().await;
            if guard.1 {
                return false;
            }
            guard.1 = true;
            guard.0.clone()
        };
        let Ok(client) = self.http.client() else {
            return false;
        };
        let Ok(res) = client
            .get(YTM_BASE)
            .timeout(REQUEST_TIMEOUT)
            .header(reqwest::header::USER_AGENT, self.http.user_agent())
            .header(reqwest::header::ACCEPT_LANGUAGE, "en")
            .send()
            .await
        else {
            return false;
        };
        let Ok(html) = res.text().await else {
            return false;
        };
        let Some(ver) = YTM_VERSION_RE
            .as_ref()
            .and_then(|re| re.captures(&html))
            .and_then(|c| c.get(1))
            .map(|m| m.as_str().to_owned())
        else {
            return false;
        };
        if ver == current {
            return false;
        }
        tracing::info!(from = %current, to = %ver, "import: updated YouTube Music client version");
        self.ytm_version.lock().await.0 = ver;
        true
    }

    async fn ytm_post(
        &self,
        endpoint: &str,
        body: &Value,
        hl: &str,
        retry_version: bool,
    ) -> Result<Value, ImportError> {
        let version = self.ytm_version.lock().await.0.clone();
        let mut payload = json!({
            "context": {
                "client": {
                    "clientName": "WEB_REMIX",
                    "clientVersion": version,
                    "hl": hl,
                    "gl": "US"
                }
            }
        });
        if let (Some(dst), Some(src)) = (payload.as_object_mut(), body.as_object()) {
            for (k, v) in src {
                dst.insert(k.clone(), v.clone());
            }
        }
        let client = self
            .http
            .client()
            .map_err(|e| ImportError::Offline(e.to_string()))?;
        let url = format!("{YTM_BASE}/youtubei/v1/{endpoint}?prettyPrint=false");
        let res = client
            .post(url)
            .timeout(REQUEST_TIMEOUT)
            .header(reqwest::header::ORIGIN, YTM_BASE)
            .header(reqwest::header::REFERER, format!("{YTM_BASE}/"))
            .header(reqwest::header::USER_AGENT, self.http.user_agent())
            .json(&payload)
            .send()
            .await
            .map_err(|e| {
                tracing::warn!(endpoint, error = %e, "import: youtube request failed");
                ImportError::Offline("Could not reach YouTube Music".to_owned())
            })?;
        let status = res.status();
        if (status == StatusCode::BAD_REQUEST || status == StatusCode::PRECONDITION_FAILED)
            && retry_version
            && self.refresh_ytm_version().await
        {
            return Box::pin(self.ytm_post(endpoint, body, hl, false)).await;
        }
        if status == StatusCode::NOT_FOUND || status == StatusCode::FORBIDDEN {
            return Err(ImportError::NotFound(
                "YouTube Music link is closed or not found".to_owned(),
            ));
        }
        if !status.is_success() {
            return Err(ImportError::Unavailable(format!(
                "YouTube Music answered {}",
                status.as_u16()
            )));
        }
        Ok(res.json().await.unwrap_or_else(|_| json!({})))
    }

    async fn youtube_rows(
        &self,
        browse_id: &str,
        hl: &str,
    ) -> Result<(Option<Value>, Vec<Value>), ImportError> {
        let first = self
            .ytm_post("browse", &json!({ "browseId": browse_id }), hl, true)
            .await?;
        let mut headers = Vec::new();
        collect_key(&first, "musicResponsiveHeaderRenderer", &mut headers);
        if headers.is_empty() {
            collect_key(&first, "musicDetailHeaderRenderer", &mut headers);
        }
        let header = headers.first().copied().cloned();

        let mut raw_rows = Vec::new();
        collect_key(&first, "musicResponsiveListItemRenderer", &mut raw_rows);
        let mut rows: Vec<Value> = raw_rows.into_iter().cloned().collect();
        if header.is_none() && rows.is_empty() {
            return Err(ImportError::NotFound(
                "YouTube Music list is closed or not found".to_owned(),
            ));
        }

        let mut token = next_page_token(&first);
        let mut pages = 1usize;
        while let Some(tok) = token {
            if rows.len() >= MAX_ITEMS || pages >= 20 {
                break;
            }
            let page = self
                .ytm_post("browse", &json!({ "continuation": tok }), hl, true)
                .await?;
            let mut more_refs = Vec::new();
            collect_key(&page, "musicResponsiveListItemRenderer", &mut more_refs);
            if more_refs.is_empty() {
                break;
            }
            rows.extend(more_refs.into_iter().cloned());
            token = next_page_token(&page);
            pages += 1;
        }
        Ok((header, rows))
    }

    async fn youtube_list(
        &self,
        browse_id: &str,
        album_rows: bool,
    ) -> Result<(Option<String>, Vec<ImportItem>), ImportError> {
        let (ru_res, en_res) = tokio::join!(
            self.youtube_rows(browse_id, "ru"),
            self.youtube_rows(browse_id, "en")
        );
        let (ru_header, ru_rows) = ru_res?;
        let en_data = en_res.ok();

        let album_artist = |hdr: Option<&Value>| {
            if album_rows {
                yt_text(hdr.and_then(|h| h.get("straplineTextOne")))
            } else {
                String::new()
            }
        };
        let en_map: HashMap<String, YtTrack> = if let Some((ref en_hdr, ref en_rows)) = en_data {
            let en_album = album_artist(en_hdr.as_ref());
            en_rows
                .iter()
                .filter_map(|r| youtube_row(r, &en_album))
                .filter(|t| !t.video_id.is_empty())
                .map(|t| (t.video_id.clone(), t))
                .collect()
        } else {
            HashMap::new()
        };

        let ru_album = album_artist(ru_header.as_ref());
        let items = ru_rows
            .iter()
            .filter_map(|r| youtube_row(r, &ru_album))
            .map(|t| youtube_item(&t, en_map.get(&t.video_id)))
            .collect();
        let title_str = yt_text(ru_header.as_ref().and_then(|h| h.get("title")));
        let title = (!title_str.is_empty()).then_some(title_str);
        Ok((title, items))
    }

    async fn youtube_playlist(
        &self,
        id: &str,
    ) -> Result<(Option<String>, Vec<ImportItem>), ImportError> {
        if id == "LM" || id == "LL" {
            return Err(ImportError::NotFound(
                "YouTube liked music is private".to_owned(),
            ));
        }
        self.youtube_list(&format!("VL{id}"), id.starts_with("OLAK5uy_"))
            .await
    }

    async fn youtube_video(&self, id: &str, hl: &str) -> Result<Option<YtTrack>, ImportError> {
        let next = self
            .ytm_post(
                "next",
                &json!({ "videoId": id, "isAudioOnly": true }),
                hl,
                true,
            )
            .await?;
        let mut panels = Vec::new();
        collect_key(&next, "playlistPanelVideoRenderer", &mut panels);
        let picked = panels
            .iter()
            .find(|p| p.get("videoId").and_then(Value::as_str) == Some(id))
            .or_else(|| panels.first())
            .copied();
        let Some(panel) = picked else {
            return Ok(None);
        };
        let name = yt_text(panel.get("title"));
        if name.is_empty() {
            return Ok(None);
        }
        let mut types = Vec::new();
        collect_key(panel, "musicVideoType", &mut types);
        let uploaded = types
            .first()
            .and_then(|v| v.as_str())
            .is_some_and(|t| t == "MUSIC_VIDEO_TYPE_UGC");
        Ok(Some(YtTrack {
            video_id: id.to_owned(),
            name,
            by: yt_artists(panel.get("longBylineText")),
            uploaded,
            duration_ms: yt_length(&yt_text(panel.get("lengthText"))),
        }))
    }

    async fn youtube_track(&self, id: &str) -> Result<ImportItem, ImportError> {
        let (ru_res, en_res) =
            tokio::join!(self.youtube_video(id, "ru"), self.youtube_video(id, "en"));
        let ru =
            ru_res?.ok_or_else(|| ImportError::NotFound("YouTube track not found".to_owned()))?;
        let en = en_res.ok().flatten();
        Ok(youtube_item(&ru, en.as_ref()))
    }
}

async fn find_imported<P: MusicProvider>(
    provider: &P,
    title: &str,
    artist: &str,
    duration_ms: u64,
    known_length: bool,
) -> Result<(Option<Track>, Vec<Track>), ImportError> {
    let strict = if known_length {
        IMPORT_TOLERANCE_S
    } else {
        24.0 * 3600.0
    };
    let loose = if known_length { IMPORT_LOOSE_S } else { strict };
    let mut seen: HashMap<u64, Candidate> = HashMap::new();
    let mut by_id: HashMap<u64, Track> = HashMap::new();
    let mut ranked: Vec<Candidate> = Vec::new();

    for q in search_queries(title, artist).into_iter().take(3) {
        let page = provider
            .search(&q, SearchKind::Tracks, None)
            .await
            .map_err(|e| match e {
                CoreError::Offline(msg) => ImportError::Offline(msg),
                CoreError::NotFound(msg) => ImportError::NotFound(msg),
                other => ImportError::Unavailable(other.to_string()),
            })?;
        let SearchPage::Tracks(track_page) = page else {
            continue;
        };
        for t in track_page.items {
            if seen.contains_key(&t.id) {
                continue;
            }
            let mut cand = Candidate::from(&t);
            // Labels upload under their own name: treat credited artist as uploader too.
            if !cand.artist.trim().is_empty() {
                cand.uploader = format!("{} {}", t.user.username, cand.artist.trim());
            }
            seen.insert(t.id, cand);
            by_id.insert(t.id, t);
        }
        let all: Vec<Candidate> = seen.values().cloned().collect();
        ranked = rank_candidates(title, artist, duration_ms, &all, strict)
            .into_iter()
            .filter(|c| {
                by_id
                    .get(&c.id)
                    .is_some_and(|t| own_or_exact(title, artist, c, t))
            })
            .collect();
        if !ranked.is_empty() {
            break;
        }
    }

    let playable_rank = |c: &Candidate| -> u8 {
        by_id
            .get(&c.id)
            .map_or(0, |t| u8::from(t.playability == Playability::Ok))
    };

    if !ranked.is_empty() {
        ranked.sort_by_key(|a| std::cmp::Reverse(playable_rank(a)));
        let mut iter = ranked.into_iter();
        let best = iter.next().and_then(|c| by_id.get(&c.id).cloned());
        let options = iter
            .take(3)
            .filter_map(|c| by_id.get(&c.id).cloned())
            .collect();
        return Ok((best, options));
    }

    let all: Vec<Candidate> = seen.values().cloned().collect();
    let mut fallback = shortlist(title, artist, duration_ms, &all, loose, 6);
    fallback.sort_by_key(|a| std::cmp::Reverse(playable_rank(a)));
    let options = fallback
        .into_iter()
        .take(3)
        .filter_map(|c| by_id.get(&c.id).cloned())
        .collect();
    Ok((None, options))
}
