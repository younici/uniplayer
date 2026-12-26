//! Multi-source lyrics lookup service (Better Lyrics, Unison, LRCLIB, community, and own words).
//!
//! Ports `src/main/lyrics.ts` and the lyrics endpoints of `src/main/social.ts`.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use regex::Regex;
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::Semaphore;
use uniplayer_core::CoreError;
use uniplayer_match::{normalize, primary_artist};
use uniplayer_net::HttpClientFactory;
use uniplayer_store::JsonFile;
use uniplayer_types::{
    Lyrics, LyricsDecided, LyricsDecidedStatus, LyricsForReview, LyricsHit, LyricsSource,
    LyricsSuggestionState, SyncedLine,
};
use url::Url;

use crate::ttml::parse_ttml;

const LRCLIB_API: &str = "https://lrclib.net/api";
const BETTER_LYRICS_API: &str = "https://api.betterlyrics.org/getLyrics";
const UNISON_API: &str = "https://unison.boidu.dev";
const MAX_LRCLIB_CONCURRENT: usize = 3;
const LRCLIB_TIMEOUT: Duration = Duration::from_secs(15);
const SECONDARY_TIMEOUT: Duration = Duration::from_secs(10);
const COMMUNITY_TIMEOUT: Duration = Duration::from_secs(4);
const MAX_OWN_LEN: usize = 30_000;

/// Errors returned by [`LyricsService`] operations.
#[derive(Debug, Error)]
pub enum LyricsError {
    /// LRCLIB temporarily refused requests (503 / 429).
    #[error("LRCLIB is busy, try again in a moment")]
    Busy,
    /// Network or HTTP client failure.
    #[error("{0}")]
    Network(String),
    /// Remote service returned an unexpected status code.
    #[error("{service} answered {status}")]
    HttpStatus {
        /// Remote service name.
        service: &'static str,
        /// HTTP status code.
        status: u16,
    },
    /// Invalid input or missing prerequisite (e.g., no own lyrics to suggest).
    #[error("{0}")]
    Invalid(String),
    /// Community server is not configured in this build.
    #[error("no server in this build")]
    NoServer,
    /// Missing social profile or moderator key.
    #[error("{0}")]
    Unauthorized(String),
    /// Requested resource was not found on the server.
    #[error("not found")]
    NotFound,
}

impl From<LyricsError> for CoreError {
    fn from(err: LyricsError) -> Self {
        match err {
            LyricsError::Busy => Self::RateLimited(err.to_string()),
            LyricsError::Network(msg) => Self::Offline(msg),
            LyricsError::HttpStatus { status: 429, .. } => Self::RateLimited(err.to_string()),
            LyricsError::HttpStatus { status: 404, .. } => Self::NotFound(err.to_string()),
            LyricsError::HttpStatus { .. } => Self::Unavailable(err.to_string()),
            LyricsError::Invalid(msg) => Self::Other(msg),
            LyricsError::NoServer => Self::Unavailable(err.to_string()),
            LyricsError::Unauthorized(msg) => Self::Unauthorized(msg),
            LyricsError::NotFound => Self::NotFound(err.to_string()),
        }
    }
}

/// Query describing the track whose lyrics are requested.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LyricsQuery {
    /// Numeric SoundCloud track ID.
    pub track_id: u64,
    /// Credited artist string.
    pub artist: String,
    /// Track title.
    pub title: String,
    /// Track duration in milliseconds (`0` when unknown).
    pub duration_ms: u64,
}

/// User-entered lyrics record persisted in `lyrics-own.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnEntry {
    /// Raw text (plain or LRC) as entered by the user.
    pub text: String,
    /// Timestamp (ms since epoch) when the entry was saved.
    pub at: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PicksDoc {
    #[serde(default)]
    by_track: HashMap<String, u64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OwnDoc {
    #[serde(default)]
    by_track: HashMap<String, OwnEntry>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LrclibRaw {
    id: u64,
    track_name: String,
    artist_name: String,
    #[serde(default)]
    album_name: Option<String>,
    duration: f64,
    #[serde(default)]
    instrumental: bool,
    #[serde(default)]
    plain_lyrics: Option<String>,
    #[serde(default)]
    synced_lyrics: Option<String>,
}

#[derive(Debug, Deserialize)]
struct BetterLyricsBody {
    #[serde(default)]
    ttml: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UnisonHit {
    id: u64,
    song: String,
    artist: String,
    duration: f64,
    #[serde(default)]
    match_score: Option<f64>,
}

#[derive(Debug, Deserialize)]
struct UnisonSearchBody {
    #[serde(default)]
    data: Vec<UnisonHit>,
}

#[derive(Debug, Deserialize)]
struct UnisonLyricsData {
    #[serde(default)]
    lyrics: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct UnisonLyricsBody {
    #[serde(default)]
    data: Option<UnisonLyricsData>,
}

#[derive(Debug, Deserialize)]
struct CommunityApprovedBody {
    lrc: String,
    by: String,
}

#[derive(Debug, Deserialize)]
struct StatusBody {
    #[serde(default)]
    status: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SuggestBody<'a> {
    track: u64,
    title: &'a str,
    artist: &'a str,
    duration_ms: u64,
    lrc: &'a str,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawReviewItem {
    id: u64,
    track: u64,
    title: String,
    artist: String,
    duration_ms: u64,
    lrc: String,
    created: u64,
    by: String,
    by_code: String,
    #[serde(default)]
    replaces: bool,
}

#[derive(Debug, Deserialize)]
struct ReviewListBody {
    #[serde(default)]
    lyrics: Vec<RawReviewItem>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawDecidedItem {
    id: u64,
    track: u64,
    title: String,
    artist: String,
    duration_ms: u64,
    lrc: String,
    created: u64,
    by: String,
    by_code: String,
    status: LyricsDecidedStatus,
    decided: u64,
    #[serde(default)]
    moderator: String,
    #[serde(default)]
    moderator_code: String,
    #[serde(default)]
    key: String,
}

#[derive(Debug, Deserialize)]
struct HistoryListBody {
    #[serde(default)]
    lyrics: Vec<RawDecidedItem>,
}

/// Configuration for constructing a [`LyricsService`].
#[derive(Clone)]
pub struct LyricsServiceConfig {
    /// Directory where `lyrics-picks.json` and `lyrics-own.json` are stored.
    pub data_dir: PathBuf,
    /// Optional base URL of the UniPlayer community API server.
    pub server_base_url: Option<String>,
    /// User-Agent sent to external lyrics services and the community server.
    pub user_agent: String,
    /// Shared HTTP client factory (handles proxy routing for LRCLIB).
    pub http: Arc<HttpClientFactory>,
    /// Optional social device secret (`Authorization: Bearer ...`).
    pub social_secret: Option<String>,
    /// Optional instance tag (`x-instance`).
    pub instance_tag: Option<String>,
    /// Optional moderator key (`Authorization: Admin ...`).
    pub moderator_token: Option<String>,
}

fn lock_unpoison<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    match m.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

fn read_unpoison<T>(rw: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    match rw.read() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

fn write_unpoison<T>(rw: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    match rw.write() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

static LRC_TAG_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"\[(\d{1,2}):(\d{2})(?:[.:](\d{1,3}))?\]").ok());
static ANY_BRACKET_RE: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"\[[^\]]*\]").ok());
static CLEAN_NOISE_RE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r"(?i)[(\[{][^)\]}]*\b(official|video|audio|lyrics?|visuali[sz]er|prod|free|download|out now|premiere|explicit|clean|hq|hd)\b[^)\]}]*[)\]}]").ok()
});
static CLEAN_WITH_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?i)[(\[{]\s*(w/|/w|with\s)[^)\]}]*[)\]}]").ok());
static CLEAN_FEAT_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?i)\s(feat|ft|featuring)\.?\s.*$").ok());
static CLEAN_W_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?i)\s(w/|/w)\s?.*$").ok());
static UNBRACKET_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"[(\[{][^)\]}]*[)\]}]").ok());
static DASH_SPLIT_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^(.+?)\s+[-–—]\s+(.+)$").ok());
static WS_RUN_RE: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"\s+").ok());

fn collapse_ws(s: &str) -> String {
    if let Some(re) = WS_RUN_RE.as_ref() {
        re.replace_all(s, " ").trim().to_owned()
    } else {
        s.split_whitespace().collect::<Vec<_>>().join(" ")
    }
}

/// Parses LRC timestamped lyrics (`[01:02.34] words`), sorting by start time.
///
/// Lines carrying multiple timestamp tags expand into one [`SyncedLine`] per timestamp.
#[must_use]
pub fn parse_lrc(lrc: &str) -> Vec<SyncedLine> {
    let Some(tag_re) = LRC_TAG_RE.as_ref() else {
        return Vec::new();
    };
    let mut lines = Vec::new();
    for row in lrc.split('\n').map(|r| r.trim_end_matches('\r')) {
        let times: Vec<(f64,)> = tag_re
            .captures_iter(row)
            .filter_map(|caps| {
                let min: f64 = caps.get(1)?.as_str().parse().ok()?;
                let sec: f64 = caps.get(2)?.as_str().parse().ok()?;
                let frac = match caps.get(3).map(|m| m.as_str()) {
                    Some(digits) if !digits.is_empty() => {
                        let val: f64 = digits.parse().ok()?;
                        val / 10_f64.powi(digits.len() as i32)
                    }
                    _ => 0.0,
                };
                Some((min * 60.0 + sec + frac,))
            })
            .collect();
        if times.is_empty() {
            continue;
        }
        let text = if let Some(b_re) = ANY_BRACKET_RE.as_ref() {
            b_re.replace_all(row, "").trim().to_owned()
        } else {
            row.trim().to_owned()
        };
        for (t,) in times {
            lines.push(SyncedLine {
                t,
                text: text.clone(),
                words: None,
            });
        }
    }
    lines.sort_by(|a, b| a.t.total_cmp(&b.t));
    lines
}

/// Strips SoundCloud upload noise (bracketed tags like `(Official Video)` and `feat.` credits).
#[must_use]
pub fn clean_title(title: &str) -> String {
    let mut out = title.to_owned();
    if let Some(re) = CLEAN_NOISE_RE.as_ref() {
        out = re.replace_all(&out, " ").into_owned();
    }
    if let Some(re) = CLEAN_WITH_RE.as_ref() {
        out = re.replace_all(&out, " ").into_owned();
    }
    if let Some(re) = CLEAN_FEAT_RE.as_ref() {
        out = re.replace_all(&out, "").into_owned();
    }
    if let Some(re) = CLEAN_W_RE.as_ref() {
        out = re.replace_all(&out, "").into_owned();
    }
    collapse_ws(&out)
}

fn unbracketed(s: &str) -> String {
    let stripped = if let Some(re) = UNBRACKET_RE.as_ref() {
        re.replace_all(s, " ").into_owned()
    } else {
        s.to_owned()
    };
    collapse_ws(&stripped)
}

fn bare(s: &str) -> String {
    normalize(&unbracketed(s))
}

#[derive(Debug, Clone)]
struct Variant {
    artist: String,
    title: String,
}

fn build_variants(q: &LyricsQuery) -> Vec<Variant> {
    let title = clean_title(&q.title);
    let mut out = Vec::new();
    let dash = DASH_SPLIT_RE.as_ref().and_then(|re| re.captures(&title));
    if let Some(caps) = &dash {
        if let (Some(left), Some(right)) = (caps.get(1), caps.get(2)) {
            out.push(Variant {
                artist: left.as_str().trim().to_owned(),
                title: clean_title(right.as_str()),
            });
        }
    }
    out.push(Variant {
        artist: q.artist.clone(),
        title: title.clone(),
    });
    out.push(Variant {
        artist: primary_artist(&q.artist),
        title: title.clone(),
    });
    if let Some(caps) = &dash {
        if let (Some(left), Some(right)) = (caps.get(1), caps.get(2)) {
            let right_clean = clean_title(right.as_str());
            out.push(Variant {
                artist: q.artist.clone(),
                title: right_clean,
            });
            let norm_primary = normalize(&primary_artist(&q.artist));
            if !norm_primary.is_empty() && normalize(right.as_str()).contains(&norm_primary) {
                out.push(Variant {
                    artist: right.as_str().trim().to_owned(),
                    title: clean_title(left.as_str()),
                });
            }
        }
    }
    let mut seen = HashSet::new();
    out.into_iter()
        .filter(|v| {
            !v.artist.is_empty()
                && !v.title.is_empty()
                && seen.insert(format!("{}|{}", v.artist, v.title))
        })
        .collect()
}

fn to_lyrics(r: &LrclibRaw) -> Lyrics {
    let synced = r.synced_lyrics.as_deref().map(parse_lrc);
    let plain = r
        .plain_lyrics
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    Lyrics {
        id: r.id,
        artist: r.artist_name.clone(),
        title: r.track_name.clone(),
        synced,
        plain,
        instrumental: r.instrumental,
        source: Some(LyricsSource::Lrclib),
        by: None,
        aligned: None,
        fitted: None,
    }
}

fn to_hit(r: &LrclibRaw) -> LyricsHit {
    LyricsHit {
        id: r.id,
        artist: r.artist_name.clone(),
        title: r.track_name.clone(),
        album: r.album_name.clone().unwrap_or_default(),
        duration_ms: (r.duration * 1000.0).round().max(0.0) as u64,
        synced: r.synced_lyrics.is_some(),
    }
}

fn words_only(r: &LrclibRaw) -> Lyrics {
    let mut l = to_lyrics(r);
    if l.plain.is_none() {
        l.plain = l.synced.as_ref().map(|lines| {
            lines
                .iter()
                .map(|x| x.text.as_str())
                .collect::<Vec<_>>()
                .join("\n")
        });
    }
    l.synced = None;
    l
}

fn own_lyrics(artist: &str, title: &str, text: &str) -> Lyrics {
    let timed: Vec<SyncedLine> = parse_lrc(text)
        .into_iter()
        .filter(|l| !l.text.is_empty())
        .collect();
    let plain: String = text
        .split('\n')
        .map(|row| {
            let trimmed = row.trim_end_matches('\r');
            if let Some(re) = ANY_BRACKET_RE.as_ref() {
                re.replace_all(trimmed, "").trim().to_owned()
            } else {
                trimmed.trim().to_owned()
            }
        })
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    Lyrics {
        id: 0,
        artist: artist.to_owned(),
        title: title.to_owned(),
        synced: if timed.len() >= 2 { Some(timed) } else { None },
        plain: (!plain.is_empty()).then_some(plain),
        instrumental: false,
        source: Some(LyricsSource::Own),
        by: None,
        aligned: None,
        fitted: None,
    }
}

fn community_lyrics(artist: &str, title: &str, lrc: &str, by: &str) -> Lyrics {
    let mut l = own_lyrics(artist, title, lrc);
    l.source = Some(LyricsSource::Community);
    l.by = Some(by.to_owned());
    l
}

fn from_ttml(
    ttml: &str,
    artist: &str,
    title: &str,
    source: LyricsSource,
    id: u64,
) -> Option<Lyrics> {
    let lines = parse_ttml(ttml);
    if lines.is_empty() {
        return None;
    }
    let plain = lines
        .iter()
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let synced = lines
        .into_iter()
        .map(|l| SyncedLine {
            t: l.t,
            text: l.text,
            words: l.words.filter(|w| !w.is_empty()),
        })
        .collect();
    Some(Lyrics {
        id,
        artist: artist.to_owned(),
        title: title.to_owned(),
        synced: Some(synced),
        plain: Some(plain),
        instrumental: false,
        source: Some(source),
        by: None,
        aligned: None,
        fitted: None,
    })
}

fn closest(list: &[LrclibRaw], duration_ms: u64, want: &Variant) -> Option<LrclibRaw> {
    let title = bare(&want.title);
    let artist = normalize(&primary_artist(&want.artist));
    if title.is_empty() {
        return None;
    }
    let mut ok: Vec<&LrclibRaw> = list
        .iter()
        .filter(|r| {
            let t = bare(&r.track_name);
            if t.is_empty() || !(t == title || t.contains(&title) || title.contains(&t)) {
                return false;
            }
            let a = normalize(&r.artist_name);
            let same_artist = !artist.is_empty() && (a.contains(&artist) || artist.contains(&a));
            let off = if duration_ms > 0 {
                (r.duration * 1000.0 - duration_ms as f64).abs()
            } else {
                0.0
            };
            let max_off = if same_artist { 4000.0 } else { 2000.0 };
            off <= max_off && (same_artist || duration_ms > 0)
        })
        .collect();
    let rank = |r: &LrclibRaw| -> f64 {
        let tier = if r.synced_lyrics.is_some() {
            0.0
        } else if r.plain_lyrics.is_some() {
            1.0
        } else {
            2.0
        };
        tier * 1e6 + (r.duration * 1000.0 - duration_ms as f64).abs()
    };
    ok.sort_by(|a, b| rank(a).total_cmp(&rank(b)));
    ok.first().copied().cloned()
}

fn other_version(list: &[LrclibRaw], want: &Variant) -> Option<LrclibRaw> {
    let title = bare(&want.title);
    let artist = normalize(&primary_artist(&want.artist));
    if title.is_empty() || artist.is_empty() {
        return None;
    }
    let mut ok: Vec<&LrclibRaw> = list
        .iter()
        .filter(|r| {
            if r.instrumental {
                return false;
            }
            let has_words = r
                .plain_lyrics
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
                || r.synced_lyrics.is_some();
            if !has_words {
                return false;
            }
            let t = bare(&r.track_name);
            let a = normalize(&r.artist_name);
            !t.is_empty()
                && (t == title || t.contains(&title) || title.contains(&t))
                && !a.is_empty()
                && (a.contains(&artist) || artist.contains(&a))
        })
        .collect();
    ok.sort_by_key(|r| std::cmp::Reverse(r.plain_lyrics.as_deref().map_or(0, str::len)));
    ok.first().copied().cloned()
}

fn parse_suggestion_state(s: &str) -> LyricsSuggestionState {
    match s {
        "pending" => LyricsSuggestionState::Pending,
        "approved" => LyricsSuggestionState::Approved,
        "rejected" => LyricsSuggestionState::Rejected,
        "replaced" => LyricsSuggestionState::Replaced,
        _ => LyricsSuggestionState::None,
    }
}

fn is_digits_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= 16 && s.bytes().all(|b| b.is_ascii_digit())
}

struct AuthState {
    social_secret: Option<String>,
    instance_tag: Option<String>,
    moderator_token: Option<String>,
}

/// Lyrics lookup, caching, persistence, and community submission/moderation client.
pub struct LyricsService {
    http: Arc<HttpClientFactory>,
    server_base_url: Option<String>,
    user_agent: String,
    auth: RwLock<AuthState>,
    found: Mutex<HashMap<u64, Option<Lyrics>>>,
    picks: JsonFile<PicksDoc>,
    own: JsonFile<OwnDoc>,
    lrclib_sem: Arc<Semaphore>,
    better_quiet_until: Mutex<Option<Instant>>,
}

impl LyricsService {
    /// Creates a new [`LyricsService`] backed by `lyrics-picks.json` and `lyrics-own.json`.
    pub fn new(config: LyricsServiceConfig) -> Self {
        let picks = JsonFile::new(
            config.data_dir.join("lyrics-picks.json"),
            PicksDoc::default(),
        );
        let own = JsonFile::new(config.data_dir.join("lyrics-own.json"), OwnDoc::default());
        let server_base_url = config
            .server_base_url
            .map(|u| u.trim_end_matches('/').to_owned())
            .filter(|u| !u.is_empty());
        Self {
            http: config.http,
            server_base_url,
            user_agent: config.user_agent,
            auth: RwLock::new(AuthState {
                social_secret: config.social_secret,
                instance_tag: config.instance_tag,
                moderator_token: config.moderator_token,
            }),
            found: Mutex::new(HashMap::new()),
            picks,
            own,
            lrclib_sem: Arc::new(Semaphore::new(MAX_LRCLIB_CONCURRENT)),
            better_quiet_until: Mutex::new(None),
        }
    }

    /// Updates the social device secret and optional instance tag used for community endpoints.
    pub fn set_social_credentials(&self, secret: Option<String>, instance_tag: Option<String>) {
        let mut auth = write_unpoison(&self.auth);
        auth.social_secret = secret;
        auth.instance_tag = instance_tag;
    }

    /// Updates the moderator key used by [`Self::review`], [`Self::history`], and [`Self::decide`].
    pub fn set_moderator_token(&self, token: Option<String>) {
        write_unpoison(&self.auth).moderator_token = token;
    }

    /// Drops the cached lookup result for `track_id` so the next call re-queries remote sources.
    pub fn forget(&self, track_id: u64) {
        lock_unpoison(&self.found).remove(&track_id);
    }

    /// Returns the raw user-entered lyrics for `track_id`, if any.
    #[must_use]
    pub fn own_text(&self, track_id: u64) -> Option<String> {
        self.own
            .get()
            .by_track
            .get(&track_id.to_string())
            .map(|entry| entry.text.clone())
    }

    /// Returns a snapshot of all user-entered lyrics for backup or sync.
    #[must_use]
    pub fn own_lyrics_data(&self) -> HashMap<String, OwnEntry> {
        self.own.get().by_track
    }

    /// Replaces local own lyrics with a merged snapshot from sync, invalidating changed tracks.
    pub fn apply_own_lyrics(&self, by_track: HashMap<String, OwnEntry>) {
        let prev = self.own.get().by_track;
        let mut cache = lock_unpoison(&self.found);
        for key in prev.keys().chain(by_track.keys()) {
            let old_text = prev.get(key).map(|e| e.text.as_str());
            let new_text = by_track.get(key).map(|e| e.text.as_str());
            if old_text != new_text {
                if let Ok(id) = key.parse::<u64>() {
                    cache.remove(&id);
                }
            }
        }
        drop(cache);
        self.own.update(|doc| doc.by_track = by_track);
    }

    /// Merges own lyrics from a backup for tracks that currently have none locally.
    ///
    /// Returns the number of entries added.
    pub fn merge_own_lyrics(&self, from: &HashMap<String, OwnEntry>) -> usize {
        let mut added = 0usize;
        let mut invalidated = Vec::new();
        self.own.update(|doc| {
            for (id_str, entry) in from {
                if doc.by_track.contains_key(id_str)
                    || !is_digits_id(id_str)
                    || entry.text.trim().is_empty()
                    || entry.text.len() > MAX_OWN_LEN
                {
                    continue;
                }
                let at = if entry.at > 0 { entry.at } else { now_ms() };
                doc.by_track.insert(
                    id_str.clone(),
                    OwnEntry {
                        text: entry.text.clone(),
                        at,
                    },
                );
                if let Ok(id) = id_str.parse::<u64>() {
                    invalidated.push(id);
                }
                added += 1;
            }
        });
        if !invalidated.is_empty() {
            let mut cache = lock_unpoison(&self.found);
            for id in invalidated {
                cache.remove(&id);
            }
        }
        added
    }

    /// Saves or clears (`text = None`) the user's own lyrics for a track.
    ///
    /// Returns the parsed [`Lyrics`] when set, or `None` when cleared.
    pub fn set_own(
        &self,
        track_id: u64,
        artist: &str,
        title: &str,
        text: Option<&str>,
    ) -> Option<Lyrics> {
        let trimmed = text.map(str::trim).filter(|s| !s.is_empty());
        let key = track_id.to_string();
        self.own.update(|doc| {
            if let Some(t) = trimmed {
                doc.by_track.insert(
                    key.clone(),
                    OwnEntry {
                        text: t.to_owned(),
                        at: now_ms(),
                    },
                );
            } else {
                doc.by_track.remove(&key);
            }
        });
        self.forget(track_id);
        trimmed.map(|t| own_lyrics(artist, title, t))
    }

    /// Flushes `lyrics-picks.json` and `lyrics-own.json` synchronously to disk.
    pub fn flush(&self) {
        self.picks.flush();
        self.own.flush();
    }

    /// Looks up lyrics for `query` across own words, cache, community, Better Lyrics, Unison,
    /// and LRCLIB in priority order.
    pub async fn get(&self, query: &LyricsQuery) -> Result<Option<Lyrics>, LyricsError> {
        if let Some(entry) = self.own.get().by_track.get(&query.track_id.to_string()) {
            return Ok(Some(own_lyrics(&query.artist, &query.title, &entry.text)));
        }
        if let Some(cached) = lock_unpoison(&self.found).get(&query.track_id).cloned() {
            return Ok(cached);
        }

        let seconds = (query.duration_ms as f64 / 1000.0).round().max(0.0) as u64;
        let all = build_variants(query);
        let first = all.first().cloned().unwrap_or_else(|| Variant {
            artist: query.artist.clone(),
            title: clean_title(&query.title),
        });
        let picked = self
            .picks
            .get()
            .by_track
            .get(&query.track_id.to_string())
            .copied();

        let (community_res, better_res, unison_res, picked_res, lrclib_res) = tokio::join!(
            self.approved_community(query.track_id),
            async {
                if picked.is_some() {
                    return None;
                }
                for v in all.iter().take(2) {
                    if let Some(l) = self.better_lyrics(v, seconds).await {
                        return Some(l);
                    }
                }
                None
            },
            async {
                if picked.is_some() {
                    return None;
                }
                self.unison(&first, query.duration_ms).await
            },
            async {
                if let Some(pid) = picked {
                    self.lrclib_get_json::<LrclibRaw>(&format!("/get/{pid}"), &[])
                        .await
                        .ok()
                        .flatten()
                } else {
                    None
                }
            },
            self.lookup_lrclib(&all, &first, seconds, query.duration_ms)
        );

        let cache_and_return = |res: Option<Lyrics>| {
            lock_unpoison(&self.found).insert(query.track_id, res.clone());
            Ok(res)
        };

        if let Some(raw) = picked_res {
            return cache_and_return(Some(to_lyrics(&raw)));
        }
        if let Ok(Some((lrc, by))) = community_res {
            return cache_and_return(Some(community_lyrics(
                &query.artist,
                &query.title,
                &lrc,
                &by,
            )));
        }
        if let Some(l) = better_res {
            return cache_and_return(Some(l));
        }
        if let Some(l) = unison_res {
            return cache_and_return(Some(l));
        }

        let (hit, pool, busy, failed) = lrclib_res;
        if let Some(raw) = hit {
            return cache_and_return(Some(to_lyrics(&raw)));
        }
        for v in &all {
            if let Some(other) = other_version(&pool, v) {
                return cache_and_return(Some(words_only(&other)));
            }
        }
        if let Some(err) = failed {
            tracing::warn!(error = %err, "lyrics lookup failed");
            return Err(err);
        }
        if busy {
            return Err(LyricsError::Busy);
        }
        cache_and_return(None)
    }

    async fn lookup_lrclib(
        &self,
        variants: &[Variant],
        first: &Variant,
        seconds: u64,
        duration_ms: u64,
    ) -> (Option<LrclibRaw>, Vec<LrclibRaw>, bool, Option<LyricsError>) {
        let mut pool = Vec::new();
        let mut plain_hit: Option<LrclibRaw> = None;
        let mut busy = false;
        let mut failed: Option<LyricsError> = None;

        let mut record_err = |err: LyricsError| match err {
            LyricsError::Busy => busy = true,
            other => failed = Some(other),
        };

        for v in variants {
            if seconds > 0 {
                let sec_str = seconds.to_string();
                let params = [
                    ("artist_name", v.artist.as_str()),
                    ("track_name", v.title.as_str()),
                    ("duration", sec_str.as_str()),
                ];
                match self.lrclib_get_json::<LrclibRaw>("/get", &params).await {
                    Ok(Some(raw)) => {
                        if raw.synced_lyrics.is_some() {
                            return (Some(raw), pool, busy, failed);
                        }
                        if plain_hit.is_none() {
                            plain_hit = Some(raw);
                        }
                    }
                    Ok(None) => {}
                    Err(e) => record_err(e),
                }
            }
            let search_params = [
                ("track_name", v.title.as_str()),
                ("artist_name", v.artist.as_str()),
            ];
            match self
                .lrclib_get_json::<Vec<LrclibRaw>>("/search", &search_params)
                .await
            {
                Ok(Some(list)) => {
                    let best = closest(&list, duration_ms, v);
                    pool.extend(list);
                    if let Some(raw) = best {
                        if raw.synced_lyrics.is_some() {
                            return (Some(raw), pool, busy, failed);
                        }
                        if plain_hit.is_none() {
                            plain_hit = Some(raw);
                        }
                    }
                }
                Ok(None) => {}
                Err(e) => record_err(e),
            }
        }

        let bare_title = unbracketed(&first.title);
        let q = format!("{} {bare_title}", first.artist);
        for params in [
            vec![("q", q.as_str())],
            vec![("track_name", bare_title.as_str())],
        ] {
            match self
                .lrclib_get_json::<Vec<LrclibRaw>>("/search", &params)
                .await
            {
                Ok(Some(list)) => {
                    let best = closest(&list, duration_ms, first);
                    pool.extend(list);
                    if let Some(raw) = best {
                        if raw.synced_lyrics.is_some() {
                            return (Some(raw), pool, busy, failed);
                        }
                        if plain_hit.is_none() {
                            plain_hit = Some(raw);
                        }
                    }
                }
                Ok(None) => {}
                Err(e) => record_err(e),
            }
        }

        (plain_hit, pool, busy, failed)
    }

    async fn lrclib_get_json<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        params: &[(&str, &str)],
    ) -> Result<Option<T>, LyricsError> {
        let Ok(mut url) = Url::parse(&format!("{LRCLIB_API}{path}")) else {
            return Err(LyricsError::Invalid("invalid LRCLIB URL".to_owned()));
        };
        {
            let mut pairs = url.query_pairs_mut();
            for (k, v) in params {
                pairs.append_pair(k, v);
            }
        }
        let has_artist_param = params.iter().any(|(k, _)| *k == "artist_name");
        let client = self
            .http
            .client()
            .map_err(|e| LyricsError::Network(e.to_string()))?;

        for attempt in 0..3_u64 {
            let last = attempt == 2;
            let permit = self
                .lrclib_sem
                .clone()
                .acquire_owned()
                .await
                .map_err(|_| LyricsError::Network("LRCLIB semaphore closed".to_owned()))?;
            let resp = client
                .get(url.clone())
                .timeout(LRCLIB_TIMEOUT)
                .header(reqwest::header::USER_AGENT, &self.user_agent)
                .header(reqwest::header::ACCEPT, "application/json")
                .send()
                .await;
            drop(permit);

            let res = match resp {
                Ok(r) => r,
                Err(err) => {
                    if last {
                        return Err(LyricsError::Network(err.to_string()));
                    }
                    tokio::time::sleep(Duration::from_millis(1500 * (attempt + 1))).await;
                    continue;
                }
            };

            let status = res.status();
            if status == StatusCode::NOT_FOUND {
                return Ok(None);
            }
            if status == StatusCode::SERVICE_UNAVAILABLE && (path == "/get" || has_artist_param) {
                return Ok(None);
            }
            if status == StatusCode::SERVICE_UNAVAILABLE || status == StatusCode::TOO_MANY_REQUESTS
            {
                if last {
                    return Err(LyricsError::Busy);
                }
                tokio::time::sleep(Duration::from_millis(700 * (attempt + 1))).await;
                continue;
            }
            if !status.is_success() {
                return Err(LyricsError::HttpStatus {
                    service: "LRCLIB",
                    status: status.as_u16(),
                });
            }
            let parsed = res
                .json::<T>()
                .await
                .map_err(|e| LyricsError::Network(e.to_string()))?;
            return Ok(Some(parsed));
        }
        Err(LyricsError::Busy)
    }

    async fn better_lyrics(&self, v: &Variant, seconds: u64) -> Option<Lyrics> {
        if seconds == 0 {
            return None;
        }
        if let Some(until) = *lock_unpoison(&self.better_quiet_until) {
            if Instant::now() < until {
                return None;
            }
        }
        let mut url = Url::parse(BETTER_LYRICS_API).ok()?;
        let sec_str = seconds.to_string();
        url.query_pairs_mut()
            .append_pair("s", &v.title)
            .append_pair("a", &v.artist)
            .append_pair("d", &sec_str);
        let client = self.http.client().ok()?;
        let res = client
            .get(url)
            .timeout(SECONDARY_TIMEOUT)
            .header(reqwest::header::USER_AGENT, &self.user_agent)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await
            .ok()?;
        if res.status() == StatusCode::TOO_MANY_REQUESTS {
            let wait_s = res
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|val| val.to_str().ok())
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(30)
                .max(1);
            *lock_unpoison(&self.better_quiet_until) =
                Some(Instant::now() + Duration::from_secs(wait_s));
            return None;
        }
        if !res.status().is_success() {
            return None;
        }
        let body: BetterLyricsBody = res.json().await.ok()?;
        let ttml = body.ttml.as_ref()?.as_str()?;
        from_ttml(ttml, &v.artist, &v.title, LyricsSource::Betterlyrics, 0)
    }

    async fn unison(&self, v: &Variant, duration_ms: u64) -> Option<Lyrics> {
        let mut search_url = Url::parse(&format!("{UNISON_API}/lyrics/search")).ok()?;
        let q = format!("{} {}", v.artist, unbracketed(&v.title));
        search_url.query_pairs_mut().append_pair("q", &q);
        let client = self.http.client().ok()?;
        let res = client
            .get(search_url)
            .timeout(SECONDARY_TIMEOUT)
            .header(reqwest::header::USER_AGENT, &self.user_agent)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await
            .ok()?;
        if !res.status().is_success() {
            return None;
        }
        let body: UnisonSearchBody = res.json().await.ok()?;
        let title = bare(&v.title);
        let artist = normalize(&primary_artist(&v.artist));
        let mut ok: Vec<&UnisonHit> = body
            .data
            .iter()
            .filter(|h| {
                let t = bare(&h.song);
                if t.is_empty() || !(t == title || t.contains(&title) || title.contains(&t)) {
                    return false;
                }
                let a = normalize(&h.artist);
                let same_artist =
                    !artist.is_empty() && (a.contains(&artist) || artist.contains(&a));
                let off = if duration_ms > 0 {
                    (h.duration * 1000.0 - duration_ms as f64).abs()
                } else {
                    0.0
                };
                same_artist && off <= 3000.0
            })
            .collect();
        ok.sort_by(|a, b| {
            b.match_score
                .unwrap_or(0.0)
                .total_cmp(&a.match_score.unwrap_or(0.0))
        });
        let best = ok.first()?;
        let detail_url = format!("{UNISON_API}/lyrics/{}", best.id);
        let detail = client
            .get(detail_url)
            .timeout(SECONDARY_TIMEOUT)
            .header(reqwest::header::USER_AGENT, &self.user_agent)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await
            .ok()?;
        if !detail.status().is_success() {
            return None;
        }
        let detail_body: UnisonLyricsBody = detail.json().await.ok()?;
        let ttml = detail_body.data?.lyrics?.as_str()?.to_owned();
        from_ttml(
            &ttml,
            &best.artist,
            &best.song,
            LyricsSource::Unison,
            best.id,
        )
    }

    /// Searches LRCLIB manually for free-form text (up to 30 results).
    pub async fn search(&self, text: &str) -> Result<Vec<LyricsHit>, LyricsError> {
        let query: String = text.chars().take(200).collect();
        let list = self
            .lrclib_get_json::<Vec<LrclibRaw>>("/search", &[("q", &query)])
            .await?
            .unwrap_or_default();
        Ok(list
            .iter()
            .filter(|r| r.plain_lyrics.is_some() || r.synced_lyrics.is_some() || r.instrumental)
            .take(30)
            .map(to_hit)
            .collect())
    }

    /// Remembers a user-selected LRCLIB record for `track_id`, replacing any own lyrics.
    pub async fn pick(&self, track_id: u64, lyrics_id: u64) -> Result<Option<Lyrics>, LyricsError> {
        let raw = self
            .lrclib_get_json::<LrclibRaw>(&format!("/get/{lyrics_id}"), &[])
            .await?;
        let result = raw.as_ref().map(to_lyrics);
        lock_unpoison(&self.found).insert(track_id, result.clone());
        let key = track_id.to_string();
        self.picks.update(|doc| {
            doc.by_track.insert(key.clone(), lyrics_id);
        });
        self.own.update(|doc| {
            doc.by_track.remove(&key);
        });
        Ok(result)
    }

    // ---- community lyrics endpoints --------------------------------------------------------------

    /// Fetches moderator-approved community lyrics for `track_id`, or `Ok(None)` when absent.
    pub async fn approved_community(
        &self,
        track_id: u64,
    ) -> Result<Option<(String, String)>, LyricsError> {
        let Some(base) = self.server_base_url.as_deref() else {
            return Ok(None);
        };
        let client = self
            .http
            .client()
            .map_err(|e| LyricsError::Network(e.to_string()))?;
        let url = format!("{base}/v1/lyrics/{track_id}");
        let res = client
            .get(url)
            .timeout(COMMUNITY_TIMEOUT)
            .header(reqwest::header::USER_AGENT, &self.user_agent)
            .send()
            .await
            .map_err(|e| LyricsError::Network(e.to_string()))?;
        if res.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !res.status().is_success() {
            return Err(LyricsError::HttpStatus {
                service: "UniPlayer server",
                status: res.status().as_u16(),
            });
        }
        let body: CommunityApprovedBody = res
            .json()
            .await
            .map_err(|e| LyricsError::Network(e.to_string()))?;
        Ok(Some((body.lrc, body.by)))
    }

    /// Submits the user's saved own lyrics for a track to the moderator review queue.
    pub async fn suggest(
        &self,
        track_id: u64,
        title: &str,
        artist: &str,
        duration_ms: u64,
    ) -> Result<LyricsSuggestionState, LyricsError> {
        let base = self
            .server_base_url
            .as_deref()
            .ok_or(LyricsError::NoServer)?;
        let lrc = self
            .own_text(track_id)
            .ok_or_else(|| LyricsError::Invalid("no own lyrics saved for track".to_owned()))?;
        let (secret, instance) = {
            let auth = read_unpoison(&self.auth);
            (
                auth.social_secret.clone().ok_or_else(|| {
                    LyricsError::Unauthorized("join the messenger first".to_owned())
                })?,
                auth.instance_tag.clone(),
            )
        };
        let client = self
            .http
            .client()
            .map_err(|e| LyricsError::Network(e.to_string()))?;
        let title_cut: String = title.chars().take(300).collect();
        let artist_cut: String = artist.chars().take(200).collect();
        let mut req = client
            .post(format!("{base}/v1/lyrics"))
            .timeout(LRCLIB_TIMEOUT)
            .header(reqwest::header::USER_AGENT, &self.user_agent)
            .header("x-sc-features", "rooms")
            .header(reqwest::header::AUTHORIZATION, format!("Bearer {secret}"))
            .json(&SuggestBody {
                track: track_id,
                title: &title_cut,
                artist: &artist_cut,
                duration_ms,
                lrc: &lrc,
            });
        if let Some(tag) = instance {
            req = req.header("x-instance", tag);
        }
        let res = req
            .send()
            .await
            .map_err(|e| LyricsError::Network(e.to_string()))?;
        if !res.status().is_success() {
            return Err(LyricsError::HttpStatus {
                service: "UniPlayer server",
                status: res.status().as_u16(),
            });
        }
        let body: StatusBody = res
            .json()
            .await
            .map_err(|e| LyricsError::Network(e.to_string()))?;
        Ok(parse_suggestion_state(&body.status))
    }

    /// Queries the moderation status of the current user's submission for `track_id`.
    pub async fn suggestion(&self, track_id: u64) -> Result<LyricsSuggestionState, LyricsError> {
        let Some(base) = self.server_base_url.as_deref() else {
            return Ok(LyricsSuggestionState::None);
        };
        let (secret, instance) = {
            let auth = read_unpoison(&self.auth);
            (auth.social_secret.clone(), auth.instance_tag.clone())
        };
        let Some(secret) = secret else {
            return Ok(LyricsSuggestionState::None);
        };
        let client = self
            .http
            .client()
            .map_err(|e| LyricsError::Network(e.to_string()))?;
        let mut req = client
            .get(format!("{base}/v1/lyrics/mine?track={track_id}"))
            .timeout(LRCLIB_TIMEOUT)
            .header(reqwest::header::USER_AGENT, &self.user_agent)
            .header("x-sc-features", "rooms")
            .header(reqwest::header::AUTHORIZATION, format!("Bearer {secret}"));
        if let Some(tag) = instance {
            req = req.header("x-instance", tag);
        }
        let res = req
            .send()
            .await
            .map_err(|e| LyricsError::Network(e.to_string()))?;
        if !res.status().is_success() {
            return Err(LyricsError::HttpStatus {
                service: "UniPlayer server",
                status: res.status().as_u16(),
            });
        }
        let body: StatusBody = res
            .json()
            .await
            .map_err(|e| LyricsError::Network(e.to_string()))?;
        Ok(parse_suggestion_state(&body.status))
    }

    /// Lists community lyrics submissions awaiting moderator review.
    pub async fn review(&self) -> Result<Vec<LyricsForReview>, LyricsError> {
        let base = self
            .server_base_url
            .as_deref()
            .ok_or(LyricsError::NoServer)?;
        let mod_key = read_unpoison(&self.auth)
            .moderator_token
            .clone()
            .ok_or_else(|| {
                LyricsError::Unauthorized("no moderator key on this computer".to_owned())
            })?;
        let client = self
            .http
            .client()
            .map_err(|e| LyricsError::Network(e.to_string()))?;
        let res = client
            .get(format!("{base}/v1/admin/lyrics"))
            .timeout(LRCLIB_TIMEOUT)
            .header(reqwest::header::USER_AGENT, &self.user_agent)
            .header(reqwest::header::AUTHORIZATION, format!("Admin {mod_key}"))
            .send()
            .await
            .map_err(|e| LyricsError::Network(e.to_string()))?;
        if !res.status().is_success() {
            return Err(LyricsError::HttpStatus {
                service: "UniPlayer server",
                status: res.status().as_u16(),
            });
        }
        let body: ReviewListBody = res
            .json()
            .await
            .map_err(|e| LyricsError::Network(e.to_string()))?;
        Ok(body
            .lyrics
            .into_iter()
            .map(|r| {
                let lyrics = community_lyrics(&r.artist, &r.title, &r.lrc, &r.by);
                LyricsForReview {
                    id: r.id,
                    track: r.track,
                    title: r.title,
                    artist: r.artist,
                    duration_ms: r.duration_ms,
                    created: r.created,
                    by: r.by,
                    by_code: r.by_code,
                    replaces: r.replaces,
                    lyrics,
                }
            })
            .collect())
    }

    /// Lists recently moderated community lyrics decisions.
    pub async fn history(&self) -> Result<Vec<LyricsDecided>, LyricsError> {
        let base = self
            .server_base_url
            .as_deref()
            .ok_or(LyricsError::NoServer)?;
        let mod_key = read_unpoison(&self.auth)
            .moderator_token
            .clone()
            .ok_or_else(|| {
                LyricsError::Unauthorized("no moderator key on this computer".to_owned())
            })?;
        let client = self
            .http
            .client()
            .map_err(|e| LyricsError::Network(e.to_string()))?;
        let res = client
            .get(format!("{base}/v1/admin/lyrics/history"))
            .timeout(LRCLIB_TIMEOUT)
            .header(reqwest::header::USER_AGENT, &self.user_agent)
            .header(reqwest::header::AUTHORIZATION, format!("Admin {mod_key}"))
            .send()
            .await
            .map_err(|e| LyricsError::Network(e.to_string()))?;
        if !res.status().is_success() {
            return Err(LyricsError::HttpStatus {
                service: "UniPlayer server",
                status: res.status().as_u16(),
            });
        }
        let body: HistoryListBody = res
            .json()
            .await
            .map_err(|e| LyricsError::Network(e.to_string()))?;
        Ok(body
            .lyrics
            .into_iter()
            .map(|r| {
                let lyrics = community_lyrics(&r.artist, &r.title, &r.lrc, &r.by);
                LyricsDecided {
                    id: r.id,
                    track: r.track,
                    title: r.title,
                    artist: r.artist,
                    duration_ms: r.duration_ms,
                    created: r.created,
                    by: r.by,
                    by_code: r.by_code,
                    lyrics,
                    status: r.status,
                    decided: r.decided,
                    moderator: r.moderator,
                    moderator_code: r.moderator_code,
                    key: r.key,
                }
            })
            .collect())
    }

    /// Approves or rejects a pending community lyrics submission and invalidates `track_id`.
    pub async fn decide(
        &self,
        submission_id: u64,
        approve: bool,
        track_id: u64,
    ) -> Result<(), LyricsError> {
        let base = self
            .server_base_url
            .as_deref()
            .ok_or(LyricsError::NoServer)?;
        let (mod_key, device) = {
            let auth = read_unpoison(&self.auth);
            (
                auth.moderator_token.clone().ok_or_else(|| {
                    LyricsError::Unauthorized("no moderator key on this computer".to_owned())
                })?,
                auth.social_secret.clone(),
            )
        };
        let action = if approve { "approve" } else { "reject" };
        let client = self
            .http
            .client()
            .map_err(|e| LyricsError::Network(e.to_string()))?;
        let mut req = client
            .post(format!("{base}/v1/admin/lyrics/{submission_id}/{action}"))
            .timeout(LRCLIB_TIMEOUT)
            .header(reqwest::header::USER_AGENT, &self.user_agent)
            .header(reqwest::header::AUTHORIZATION, format!("Admin {mod_key}"));
        if let Some(dev) = device {
            req = req.header("x-sc-device", dev);
        }
        let res = req
            .send()
            .await
            .map_err(|e| LyricsError::Network(e.to_string()))?;
        if !res.status().is_success() {
            return Err(LyricsError::HttpStatus {
                service: "UniPlayer server",
                status: res.status().as_u16(),
            });
        }
        self.forget(track_id);
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn parse_lrc_handles_multiple_tags_and_sorts() {
        let lrc = "[00:10.50][00:30.00] chorus\n[00:05.250] intro\nnot timed";
        let lines = parse_lrc(lrc);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].t, 5.25);
        assert_eq!(lines[0].text, "intro");
        assert_eq!(lines[1].t, 10.5);
        assert_eq!(lines[1].text, "chorus");
        assert_eq!(lines[2].t, 30.0);
        assert_eq!(lines[2].text, "chorus");
    }

    #[test]
    fn clean_title_strips_noise_and_features() {
        assert_eq!(
            clean_title("Song Name (Official Video) [prod. X] feat. Guest"),
            "Song Name"
        );
        assert_eq!(clean_title("Track (w/ lil tracy)"), "Track");
    }

    #[test]
    fn own_lyrics_persist_and_merge() {
        let dir = tempdir().unwrap();
        let svc = LyricsService::new(LyricsServiceConfig {
            data_dir: dir.path().to_path_buf(),
            server_base_url: None,
            user_agent: "UniPlayer/test".to_owned(),
            http: Arc::new(HttpClientFactory::new(None)),
            social_secret: None,
            instance_tag: None,
            moderator_token: None,
        });

        let saved = svc
            .set_own(
                101,
                "Artist",
                "Song",
                Some("[00:01.00] one\n[00:03.00] two"),
            )
            .unwrap();
        assert_eq!(saved.source, Some(LyricsSource::Own));
        assert_eq!(saved.synced.as_ref().map(Vec::len), Some(2));
        assert!(svc.own_text(101).is_some());

        let mut backup = HashMap::new();
        backup.insert(
            "101".to_owned(),
            OwnEntry {
                text: "should not overwrite".to_owned(),
                at: 1,
            },
        );
        backup.insert(
            "202".to_owned(),
            OwnEntry {
                text: "imported words".to_owned(),
                at: 2,
            },
        );
        assert_eq!(svc.merge_own_lyrics(&backup), 1);
        assert_eq!(svc.own_text(202).as_deref(), Some("imported words"));
        svc.flush();
    }
}
