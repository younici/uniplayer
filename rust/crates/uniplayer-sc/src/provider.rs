//! SoundCloud `api-v2` [`MusicProvider`] implementation and session [`AuthManager`].
//!
//! Port of `src/main/soundcloud/web-session-provider.ts` and session token management.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use uniplayer_core::{CoreError, MAX_SOURCE_IDS, MusicProvider, SearchPage};
use uniplayer_match::{
    Candidate, DEFAULT_MAX_SHIFT_MS, consensus_matches, rank_by_sound, rank_candidates,
    search_queries, shortlist, wave_fit,
};
use uniplayer_store::SecretVault;
use uniplayer_types::{
    AuthMode, AuthStatus, Page, Playability, Playlist, PlaylistRelation, QueueSource, Resolved,
    SearchKind, StreamInfo, StreamQuality, Track, TrackDetails, User, UserIdOrMe,
};
use url::Url;

use crate::alternatives::AlternativesCache;
use crate::auth_url::is_valid_token;
use crate::http::{RequestOptions, ScHttp};
use crate::mappers::{
    RawCollection, RawPlaylist, RawTrack, RawTranscoding, RawUser, collection, map_playlist,
    map_track, map_track_details, map_user,
};
use crate::stream::{pick_download_transcoding, pick_transcoding, resolve_stream_url};

const PAGE_SIZE: usize = 50;
const TRACK_META_LIMIT: usize = 4_000;
const KNOWN_LIMIT: usize = 20_000;
const LIST_TTL: Duration = Duration::from_secs(60);
const ITEM_TTL: Duration = Duration::from_secs(5 * 60);
const DEFAULT_SUBSTITUTE_TOLERANCE_SEC: f64 = 3.0;
const REAUTH_RETRY_DELAY: Duration = Duration::from_millis(1200);

/// Secret vault key holding the SoundCloud `oauth_token`.
pub const SESSION_TOKEN_KEY: &str = "sessionToken";

fn read_unpoison<T>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    match lock.read() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

fn write_unpoison<T>(lock: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    match lock.write() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Simple insertion-ordered bounded map so hot caches stay capped without unbounded memory growth.
struct BoundedMap<K, V> {
    limit: usize,
    map: HashMap<K, V>,
    order: VecDeque<K>,
}

impl<K: Eq + std::hash::Hash + Clone, V> BoundedMap<K, V> {
    fn new(limit: usize) -> Self {
        Self {
            limit,
            map: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    fn get(&self, key: &K) -> Option<&V> {
        self.map.get(key)
    }

    fn insert(&mut self, key: K, value: V) {
        if self.map.contains_key(&key) {
            self.order.retain(|k| k != &key);
        } else if self.map.len() >= self.limit {
            if let Some(oldest) = self.order.pop_front() {
                self.map.remove(&oldest);
            }
        }
        self.order.push_back(key.clone());
        self.map.insert(key, value);
    }

    fn remove(&mut self, key: &K) {
        if self.map.remove(key).is_some() {
            self.order.retain(|k| k != key);
        }
    }
}

struct StreamMeta {
    transcodings: Vec<RawTranscoding>,
    auth: String,
}

struct PlaylistCacheEntry {
    at: Instant,
    ids: Vec<u64>,
    full: HashMap<u64, Track>,
}

#[derive(Debug, Deserialize)]
struct LibraryItem {
    #[serde(rename = "type")]
    kind: Option<String>,
    playlist: Option<RawPlaylist>,
    system_playlist: Option<RawPlaylist>,
}

#[derive(Debug, Deserialize)]
struct LikeItem {
    track: Option<RawTrack>,
    playlist: Option<RawPlaylist>,
}

#[derive(Debug, Deserialize)]
struct StreamFeedItem {
    #[serde(rename = "type")]
    kind: Option<String>,
    track: Option<RawTrack>,
}

#[derive(Debug, Deserialize)]
struct CollectIdItem {
    track: Option<RawTrack>,
    #[serde(flatten)]
    raw: RawTrack,
}

#[derive(Debug, Deserialize)]
struct SuggestionItem {
    output: Option<String>,
    query: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum CursorPhase {
    Own,
    Liked,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TwoPhaseCursor {
    phase: CursorPhase,
    href: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ResolvePayload {
    kind: Option<String>,
    #[serde(flatten)]
    raw: serde_json::Value,
}

type HeardEntry = (Candidate, Vec<f64>, f64);
type ComparedMap = HashMap<u64, Option<HeardEntry>>;

/// Encodes characters that are unsafe inside a single URL path segment (RFC 3986 unreserved kept).
fn encode_path_segment(input: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            let _ = write!(&mut out, "%{byte:02X}");
        }
    }
    out
}

fn is_soundcloud_host(host: &str) -> bool {
    let lower = host.to_ascii_lowercase();
    lower == "soundcloud.com" || lower.ends_with(".soundcloud.com")
}

fn is_sndcdn_host(host: &str) -> bool {
    let lower = host.to_ascii_lowercase();
    lower.ends_with(".sndcdn.com")
}

#[derive(Debug, Deserialize)]
struct WaveformJson {
    height: Option<f64>,
    samples: Option<Vec<f64>>,
}

/// SoundCloud `api-v2` implementation of [`MusicProvider`].
///
/// Works both signed in (via the token supplied to [`ScHttp`]) and anonymously for public
/// profiles, tracks, playlists, and search.
pub struct WebSessionProvider {
    http: Arc<ScHttp>,
    signed_in: Arc<dyn Fn() -> bool + Send + Sync>,
    alternatives: Option<AlternativesCache>,
    stream_quality: RwLock<StreamQuality>,
    substitute_tolerance: RwLock<f64>,
    stream_meta: Mutex<BoundedMap<u64, StreamMeta>>,
    playlists: Mutex<HashMap<String, PlaylistCacheEntry>>,
    known: Mutex<BoundedMap<u64, Track>>,
    me_id: Mutex<Option<u64>>,
    liked: Mutex<Option<HashSet<u64>>>,
}

impl WebSessionProvider {
    /// Creates a new `WebSessionProvider`.
    #[must_use]
    pub fn new(
        http: Arc<ScHttp>,
        signed_in: Arc<dyn Fn() -> bool + Send + Sync>,
        alternatives: Option<AlternativesCache>,
    ) -> Self {
        Self {
            http,
            signed_in,
            alternatives,
            stream_quality: RwLock::new(StreamQuality::High),
            substitute_tolerance: RwLock::new(DEFAULT_SUBSTITUTE_TOLERANCE_SEC),
            stream_meta: Mutex::new(BoundedMap::new(TRACK_META_LIMIT)),
            playlists: Mutex::new(HashMap::new()),
            known: Mutex::new(BoundedMap::new(KNOWN_LIMIT)),
            me_id: Mutex::new(None),
            liked: Mutex::new(None),
        }
    }

    /// Updates the preferred stream quality used by [`Self::get_stream_url`].
    pub fn set_stream_quality(&self, quality: StreamQuality) {
        *write_unpoison(&self.stream_quality) = quality;
    }

    /// Updates the duration tolerance (in seconds) used when matching track substitutes.
    pub fn set_substitute_tolerance(&self, tolerance_sec: f64) {
        if tolerance_sec.is_finite() && tolerance_sec >= 0.0 {
            *write_unpoison(&self.substitute_tolerance) = tolerance_sec;
        }
    }

    /// Clears session-scoped caches (`me_id`, liked IDs, playlists, and HTTP response cache).
    pub async fn reset(&self) {
        *self.me_id.lock().await = None;
        *self.liked.lock().await = None;
        self.playlists.lock().await.clear();
        self.http.clear_cache().await;
    }

    async fn ingest_track(&self, raw: &RawTrack) -> Result<Option<Track>, CoreError> {
        let Some(track) = map_track(Some(raw))? else {
            return Ok(None);
        };
        self.known.lock().await.insert(track.id, track.clone());
        if let (Some(media), Some(auth)) = (raw.media.as_ref(), raw.track_authorization.as_ref()) {
            if let Some(transcodings) = media.transcodings.as_ref() {
                self.stream_meta.lock().await.insert(
                    track.id,
                    StreamMeta {
                        transcodings: transcodings.clone(),
                        auth: auth.clone(),
                    },
                );
            }
        }
        Ok(Some(track))
    }

    async fn ingest_tracks(&self, raws: &[RawTrack]) -> Result<Vec<Track>, CoreError> {
        let mut out = Vec::with_capacity(raws.len());
        for raw in raws {
            if let Some(track) = self.ingest_track(raw).await? {
                out.push(track);
            }
        }
        Ok(out)
    }

    async fn tracks_by_id(&self, ids: &[u64]) -> Result<Vec<Track>, CoreError> {
        let mut found: HashMap<u64, Track> = HashMap::with_capacity(ids.len());
        let mut missing = Vec::new();
        {
            let known = self.known.lock().await;
            for &id in ids {
                if let Some(track) = known.get(&id) {
                    found.insert(id, track.clone());
                } else {
                    missing.push(id);
                }
            }
        }
        for chunk in missing.chunks(PAGE_SIZE) {
            let joined = chunk
                .iter()
                .map(u64::to_string)
                .collect::<Vec<_>>()
                .join(",");
            let res: Vec<RawTrack> = self
                .http
                .json(
                    "/tracks",
                    &[("ids", joined)],
                    RequestOptions::get_cached(ITEM_TTL),
                )
                .await?;
            for track in self.ingest_tracks(&res).await? {
                found.insert(track.id, track);
            }
        }
        Ok(ids.iter().filter_map(|id| found.get(id).cloned()).collect())
    }

    async fn my_id(&self) -> Result<u64, CoreError> {
        if let Some(id) = *self.me_id.lock().await {
            return Ok(id);
        }
        let me = self
            .get_me()
            .await?
            .ok_or_else(|| CoreError::Unauthorized("not signed in".to_string()))?;
        Ok(me.id)
    }

    async fn collect_ids(
        &self,
        path: &str,
        from_like_wrapper: bool,
    ) -> Result<Vec<u64>, CoreError> {
        let mut ids = Vec::new();
        let mut href = Some(path.to_string());
        let mut first = true;
        while let Some(current_href) = href {
            if ids.len() >= MAX_SOURCE_IDS {
                break;
            }
            let params: Vec<(&str, String)> = if first {
                vec![
                    ("limit", "200".to_string()),
                    ("linked_partitioning", "1".to_string()),
                ]
            } else {
                Vec::new()
            };
            first = false;
            let res: RawCollection<CollectIdItem> = self
                .http
                .json(&current_href, &params, RequestOptions::get_cached(LIST_TTL))
                .await?;
            let next = res.next_href.clone();
            for item in collection(res, "ids")? {
                let raw = if from_like_wrapper {
                    item.track.as_ref()
                } else {
                    Some(&item.raw)
                };
                if let Some(r) = raw {
                    if let Some(track) = self.ingest_track(r).await? {
                        ids.push(track.id);
                    }
                }
            }
            href = next;
        }
        Ok(ids)
    }

    fn track_station_path(track_id: u64) -> String {
        let urn = format!("soundcloud:system-playlists:track-stations:{track_id}");
        format!("/system-playlists/{}", encode_path_segment(&urn))
    }

    fn handle_track_station_response(
        res: Result<RawPlaylist, CoreError>,
    ) -> Result<Option<RawPlaylist>, CoreError> {
        match res {
            Ok(raw) => Ok(Some(raw)),
            Err(CoreError::NotFound(_)) => Ok(None),
            Err(err) => Err(err),
        }
    }

    async fn hydrate_playlist_tracks(
        &self,
        raw_tracks: &[RawTrack],
        limit: usize,
    ) -> Result<Vec<Track>, CoreError> {
        let mut ids = Vec::with_capacity(limit.min(raw_tracks.len()));
        for raw in raw_tracks {
            let Some(id) = raw.id else {
                continue;
            };
            if ids.contains(&id) {
                continue;
            }
            ids.push(id);
            let _ = self.ingest_track(raw).await?;
            if ids.len() >= limit {
                break;
            }
        }
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        self.tracks_by_id(&ids).await
    }

    async fn load_playlist(&self, id: &str) -> Result<Playlist, CoreError> {
        let system = id.starts_with("soundcloud:system-playlists:");
        if !system && (id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit())) {
            return Err(CoreError::NotFound(format!("bad playlist id {id}")));
        }
        let path = if system {
            format!("/system-playlists/{}", encode_path_segment(id))
        } else {
            format!("/playlists/{id}")
        };
        let params: Vec<(&str, String)> = if system {
            Vec::new()
        } else {
            vec![("representation", "full".to_string())]
        };
        let raw: RawPlaylist = self
            .http
            .json(&path, &params, RequestOptions::get_cached(LIST_TTL))
            .await?;
        let playlist = map_playlist(Some(&raw), None)?;
        let raw_tracks = raw.tracks.unwrap_or_default();
        let ids: Vec<u64> = raw_tracks.iter().filter_map(|t| t.id).collect();
        let full: HashMap<u64, Track> = self
            .ingest_tracks(&raw_tracks)
            .await?
            .into_iter()
            .map(|t| (t.id, t))
            .collect();
        self.playlists.lock().await.insert(
            id.to_string(),
            PlaylistCacheEntry {
                at: Instant::now(),
                ids,
                full,
            },
        );
        Ok(playlist)
    }

    async fn fresh_stream_meta(
        &self,
        track_id: u64,
    ) -> Result<(Vec<RawTranscoding>, String), CoreError> {
        self.stream_meta.lock().await.remove(&track_id);
        let res: Vec<RawTrack> = self
            .http
            .json(
                "/tracks",
                &[("ids", track_id.to_string())],
                RequestOptions::default(),
            )
            .await?;
        let Some(first) = res.first() else {
            return Err(CoreError::Unavailable("track has no streams".to_string()));
        };
        let _ = self.ingest_track(first).await?;
        let meta = self.stream_meta.lock().await;
        meta.get(&track_id)
            .map(|m| (m.transcodings.clone(), m.auth.clone()))
            .ok_or_else(|| CoreError::Unavailable("track has no streams".to_string()))
    }

    /// Resolves a seek-friendly stream URL for offline playlist downloading, preferring
    /// progressive MP3 over HLS.
    pub async fn get_download_stream_url(&self, track_id: u64) -> Result<StreamInfo, CoreError> {
        self.resolve_track_stream(track_id, pick_download_transcoding)
            .await
    }

    async fn resolve_track_stream(
        &self,
        track_id: u64,
        picker: fn(&[RawTranscoding], StreamQuality) -> Option<&RawTranscoding>,
    ) -> Result<StreamInfo, CoreError> {
        let cached = self
            .stream_meta
            .lock()
            .await
            .get(&track_id)
            .map(|m| (m.transcodings.clone(), m.auth.clone()));
        let mut meta = match cached {
            Some(m) => m,
            None => self.fresh_stream_meta(track_id).await?,
        };
        let quality = *read_unpoison(&self.stream_quality);

        for attempt in 0..2 {
            let transcoding = picker(&meta.0, quality).ok_or_else(|| {
                CoreError::Unavailable("no stream this player can decode (DRM)".to_string())
            })?;
            match resolve_stream_url(&self.http, transcoding, &meta.1).await {
                Ok(info) => return Ok(info),
                Err(err)
                    if attempt == 0
                        && matches!(
                            err,
                            CoreError::Unauthorized(_)
                                | CoreError::Unavailable(_)
                                | CoreError::NotFound(_)
                        ) =>
                {
                    meta = self.fresh_stream_meta(track_id).await?;
                }
                Err(err) => return Err(err),
            }
        }

        Err(CoreError::Unavailable("no stream URL resolved".to_string()))
    }

    async fn fetch_waveform_f64(&self, url: &str) -> Result<Vec<f64>, CoreError> {
        let parsed =
            Url::parse(url).map_err(|_| CoreError::NotFound("not a waveform URL".to_string()))?;
        let host = parsed.host_str().unwrap_or("");
        if parsed.scheme() != "https" || !is_sndcdn_host(host) {
            return Err(CoreError::NotFound("not a waveform URL".to_string()));
        }

        let mut candidates = Vec::new();
        if parsed.path().ends_with(".png") {
            let mut json_url = parsed.clone();
            let path = json_url.path().to_string();
            if let Some(stem) = path.strip_suffix(".png") {
                json_url.set_path(&format!("{stem}.json"));
                json_url.set_query(None);
                candidates.push(json_url.to_string());
            }
        } else {
            candidates.push(url.to_string());
        }

        let client = self.http.net().client().map_err(CoreError::from)?;
        for candidate in candidates {
            if !candidate.ends_with(".json") {
                continue;
            }
            let Ok(res) = client.get(&candidate).send().await else {
                continue;
            };
            if !res.status().is_success() {
                continue;
            }
            let Ok(data) = res.json::<WaveformJson>().await else {
                continue;
            };
            let Some(samples) = data.samples else {
                continue;
            };
            if samples.is_empty() {
                continue;
            }
            let max_sample = samples.iter().copied().fold(0.0_f64, f64::max);
            let scale = data
                .height
                .filter(|&h| h > 0.0)
                .or((max_sample > 0.0).then_some(max_sample))
                .unwrap_or(1.0);
            let normalized: Vec<f64> = samples
                .into_iter()
                .map(|s| (s / scale).clamp(0.0, 1.0))
                .collect();
            return Ok(normalized);
        }

        Err(CoreError::Unavailable("no waveform".to_string()))
    }
}

#[async_trait]
impl MusicProvider for WebSessionProvider {
    async fn get_me(&self) -> Result<Option<User>, CoreError> {
        if !(self.signed_in)() {
            return Ok(None);
        }
        let raw: RawUser = self
            .http
            .json("/me", &[], RequestOptions::get_auth_cached(LIST_TTL))
            .await?;
        let me = map_user(Some(&raw))?;
        *self.me_id.lock().await = Some(me.id);
        Ok(Some(me))
    }

    async fn get_likes(&self, cursor: Option<&str>) -> Result<Page<Track>, CoreError> {
        let id = self.my_id().await?;
        self.get_user_likes(id, cursor).await
    }

    async fn get_playlists(&self, cursor: Option<&str>) -> Result<Page<Playlist>, CoreError> {
        let id = self.my_id().await?;
        if cursor.is_some_and(|c| c.starts_with('{')) {
            return self.get_user_playlists(id, cursor).await;
        }
        let path = cursor.unwrap_or("/me/library/all");
        let params: Vec<(&str, String)> = if cursor.is_some() {
            Vec::new()
        } else {
            vec![
                ("limit", PAGE_SIZE.to_string()),
                ("linked_partitioning", "1".to_string()),
            ]
        };
        match self
            .http
            .json::<RawCollection<LibraryItem>>(
                path,
                &params,
                RequestOptions::get_auth_cached(LIST_TTL),
            )
            .await
        {
            Ok(res) => {
                let next = res.next_href.clone();
                let mut items = Vec::new();
                for entry in collection(res, "library")? {
                    let raw = entry.playlist.as_ref().or(entry.system_playlist.as_ref());
                    let Some(raw_pl) = raw else {
                        continue;
                    };
                    let relation = if entry.kind.as_deref().is_some_and(|k| k.contains("like")) {
                        PlaylistRelation::Liked
                    } else {
                        PlaylistRelation::Own
                    };
                    items.push(map_playlist(Some(raw_pl), Some(relation))?);
                }
                Ok(Page { items, next })
            }
            Err(err)
                if cursor.is_none()
                    && matches!(err, CoreError::ApiChanged(_) | CoreError::NotFound(_)) =>
            {
                self.get_user_playlists(id, None).await
            }
            Err(err) => Err(err),
        }
    }

    async fn get_playlist(&self, id: &str) -> Result<Playlist, CoreError> {
        self.load_playlist(id).await
    }

    async fn get_playlist_tracks(
        &self,
        id: &str,
        cursor: Option<&str>,
    ) -> Result<Page<Track>, CoreError> {
        let offset = match cursor {
            Some(c) => c
                .parse::<usize>()
                .map_err(|_| CoreError::Other("bad cursor".to_string()))?,
            None => 0,
        };
        let needs_reload = {
            let guard = self.playlists.lock().await;
            match guard.get(id) {
                Some(entry) => offset == 0 && entry.at.elapsed() > LIST_TTL,
                None => true,
            }
        };
        if needs_reload {
            let _ = self.load_playlist(id).await?;
        }

        let (slice_ids, total_len, missing): (Vec<u64>, usize, Vec<u64>) = {
            let guard = self.playlists.lock().await;
            let entry = guard
                .get(id)
                .ok_or_else(|| CoreError::NotFound(format!("playlist not found: {id}")))?;
            let end = offset.saturating_add(PAGE_SIZE).min(entry.ids.len());
            let slice = if offset < entry.ids.len() {
                entry.ids[offset..end].to_vec()
            } else {
                Vec::new()
            };
            let miss: Vec<u64> = slice
                .iter()
                .copied()
                .filter(|tid| !entry.full.contains_key(tid))
                .collect();
            (slice, entry.ids.len(), miss)
        };

        let fetched = self.tracks_by_id(&missing).await?;
        let items = {
            let mut guard = self.playlists.lock().await;
            let entry = guard
                .get_mut(id)
                .ok_or_else(|| CoreError::NotFound(format!("playlist not found: {id}")))?;
            for track in fetched {
                entry.full.insert(track.id, track);
            }
            slice_ids
                .iter()
                .filter_map(|tid| entry.full.get(tid).cloned())
                .collect()
        };
        let next = (offset.saturating_add(PAGE_SIZE) < total_len)
            .then(|| offset.saturating_add(PAGE_SIZE).to_string());
        Ok(Page { items, next })
    }

    async fn get_user(&self, id: u64) -> Result<User, CoreError> {
        let raw: RawUser = self
            .http
            .json(
                &format!("/users/{id}"),
                &[],
                RequestOptions::get_cached(ITEM_TTL),
            )
            .await?;
        map_user(Some(&raw))
    }

    async fn get_user_likes(
        &self,
        user_id: u64,
        cursor: Option<&str>,
    ) -> Result<Page<Track>, CoreError> {
        let default_path = format!("/users/{user_id}/track_likes");
        let path = cursor.unwrap_or(&default_path);
        let params: Vec<(&str, String)> = if cursor.is_some() {
            Vec::new()
        } else {
            vec![
                ("limit", PAGE_SIZE.to_string()),
                ("linked_partitioning", "1".to_string()),
            ]
        };
        let res: RawCollection<LikeItem> = self
            .http
            .json(path, &params, RequestOptions::get_cached(LIST_TTL))
            .await?;
        let next = res.next_href.clone();
        let raws: Vec<RawTrack> = collection(res, "track likes")?
            .into_iter()
            .filter_map(|i| i.track)
            .collect();
        let items = self.ingest_tracks(&raws).await?;
        Ok(Page { items, next })
    }

    async fn get_user_tracks(
        &self,
        user_id: u64,
        cursor: Option<&str>,
    ) -> Result<Page<Track>, CoreError> {
        let default_path = format!("/users/{user_id}/tracks");
        let path = cursor.unwrap_or(&default_path);
        let params: Vec<(&str, String)> = if cursor.is_some() {
            Vec::new()
        } else {
            vec![
                ("limit", PAGE_SIZE.to_string()),
                ("linked_partitioning", "1".to_string()),
            ]
        };
        let res: RawCollection<RawTrack> = self
            .http
            .json(path, &params, RequestOptions::get_cached(LIST_TTL))
            .await?;
        let next = res.next_href.clone();
        let raws = collection(res, "user tracks")?;
        let items = self.ingest_tracks(&raws).await?;
        Ok(Page { items, next })
    }

    async fn get_feed(&self, cursor: Option<&str>) -> Result<Page<Track>, CoreError> {
        let path = cursor.unwrap_or("/stream");
        let params: Vec<(&str, String)> = if cursor.is_some() {
            Vec::new()
        } else {
            vec![
                ("limit", PAGE_SIZE.to_string()),
                ("linked_partitioning", "1".to_string()),
            ]
        };
        let res: RawCollection<StreamFeedItem> = self
            .http
            .json(path, &params, RequestOptions::get_auth_cached(LIST_TTL))
            .await?;
        let next = res.next_href.clone();
        let mut seen = HashSet::new();
        let mut raws = Vec::new();
        for item in collection(res, "stream")? {
            if !matches!(item.kind.as_deref(), Some("track" | "track-repost")) {
                continue;
            }
            if let Some(track) = item.track {
                if let Some(id) = track.id {
                    if seen.insert(id) {
                        raws.push(track);
                    }
                }
            }
        }
        let items = self.ingest_tracks(&raws).await?;
        Ok(Page { items, next })
    }

    async fn get_user_playlists(
        &self,
        user_id: u64,
        cursor: Option<&str>,
    ) -> Result<Page<Playlist>, CoreError> {
        let mut state = match cursor {
            Some(c) => serde_json::from_str::<TwoPhaseCursor>(c)
                .map_err(|_| CoreError::Other("bad cursor".to_string()))?,
            None => TwoPhaseCursor {
                phase: CursorPhase::Own,
                href: None,
            },
        };

        for _ in 0..6 {
            match state.phase {
                CursorPhase::Own => {
                    let default_path = format!("/users/{user_id}/playlists");
                    let path = state.href.as_deref().unwrap_or(&default_path);
                    let params: Vec<(&str, String)> = if state.href.is_some() {
                        Vec::new()
                    } else {
                        vec![
                            ("limit", PAGE_SIZE.to_string()),
                            ("linked_partitioning", "1".to_string()),
                        ]
                    };
                    let res: RawCollection<RawPlaylist> = self
                        .http
                        .json(path, &params, RequestOptions::get_cached(LIST_TTL))
                        .await?;
                    let next_href = res.next_href.clone();
                    let mut items = Vec::new();
                    for pl in collection(res, "user playlists")? {
                        items.push(map_playlist(Some(&pl), Some(PlaylistRelation::Own))?);
                    }
                    state = match next_href {
                        Some(href) => TwoPhaseCursor {
                            phase: CursorPhase::Own,
                            href: Some(href),
                        },
                        None => TwoPhaseCursor {
                            phase: CursorPhase::Liked,
                            href: None,
                        },
                    };
                    if !items.is_empty() {
                        let next = serde_json::to_string(&state).ok();
                        return Ok(Page { items, next });
                    }
                }
                CursorPhase::Liked => {
                    let default_path = format!("/users/{user_id}/likes");
                    let path = state.href.as_deref().unwrap_or(&default_path);
                    let params: Vec<(&str, String)> = if state.href.is_some() {
                        Vec::new()
                    } else {
                        vec![
                            ("limit", PAGE_SIZE.to_string()),
                            ("linked_partitioning", "1".to_string()),
                        ]
                    };
                    let res: RawCollection<LikeItem> = self
                        .http
                        .json(path, &params, RequestOptions::get_cached(LIST_TTL))
                        .await?;
                    let next_href = res.next_href.clone();
                    let mut items = Vec::new();
                    for item in collection(res, "user likes")? {
                        if let Some(pl) = item.playlist.as_ref() {
                            items.push(map_playlist(Some(pl), Some(PlaylistRelation::Liked))?);
                        }
                    }
                    let next_state = next_href.map(|href| TwoPhaseCursor {
                        phase: CursorPhase::Liked,
                        href: Some(href),
                    });
                    if !items.is_empty() || next_state.is_none() {
                        let next = next_state.and_then(|s| serde_json::to_string(&s).ok());
                        return Ok(Page { items, next });
                    }
                    if let Some(ns) = next_state {
                        state = ns;
                    }
                }
            }
        }

        Ok(Page {
            items: Vec::new(),
            next: serde_json::to_string(&state).ok(),
        })
    }

    async fn get_followings(
        &self,
        user_id: UserIdOrMe,
        cursor: Option<&str>,
    ) -> Result<Page<User>, CoreError> {
        let id = match user_id {
            UserIdOrMe::Me => self.my_id().await?,
            UserIdOrMe::Id(id) => id,
        };
        let default_path = format!("/users/{id}/followings");
        let path = cursor.unwrap_or(&default_path);
        let params: Vec<(&str, String)> = if cursor.is_some() {
            Vec::new()
        } else {
            vec![
                ("limit", PAGE_SIZE.to_string()),
                ("linked_partitioning", "1".to_string()),
            ]
        };
        let res: RawCollection<RawUser> = self
            .http
            .json(path, &params, RequestOptions::get_cached(LIST_TTL))
            .await?;
        let next = res.next_href.clone();
        let mut items = Vec::new();
        for user in collection(res, "followings")? {
            items.push(map_user(Some(&user))?);
        }
        Ok(Page { items, next })
    }

    async fn resolve(&self, url: &str) -> Result<Resolved, CoreError> {
        let mut parsed =
            Url::parse(url.trim()).map_err(|_| CoreError::NotFound("not a link".to_string()))?;
        let host = parsed.host_str().unwrap_or("");
        if !is_soundcloud_host(host) {
            return Err(CoreError::NotFound("not a SoundCloud link".to_string()));
        }
        parsed.set_query(None);
        parsed.set_fragment(None);
        let clean = parsed.to_string().trim_end_matches('/').to_string();
        let payload: ResolvePayload = self
            .http
            .json(
                "/resolve",
                &[("url", clean)],
                RequestOptions::get_cached(ITEM_TTL),
            )
            .await?;
        match payload.kind.as_deref() {
            Some("user") => {
                let raw: RawUser = serde_json::from_value(payload.raw)
                    .map_err(|e| CoreError::ApiChanged(format!("invalid resolved user: {e}")))?;
                Ok(Resolved::User {
                    user: map_user(Some(&raw))?,
                })
            }
            Some("track") => {
                let raw: RawTrack = serde_json::from_value(payload.raw)
                    .map_err(|e| CoreError::ApiChanged(format!("invalid resolved track: {e}")))?;
                if let Some(track) = self.ingest_track(&raw).await? {
                    return Ok(Resolved::Track { track });
                }
                Err(CoreError::NotFound("unsupported track link".to_string()))
            }
            Some("playlist" | "system-playlist") => {
                let raw: RawPlaylist = serde_json::from_value(payload.raw).map_err(|e| {
                    CoreError::ApiChanged(format!("invalid resolved playlist: {e}"))
                })?;
                Ok(Resolved::Playlist {
                    playlist: map_playlist(Some(&raw), None)?,
                })
            }
            other => Err(CoreError::NotFound(format!(
                "unsupported link ({})",
                other.unwrap_or("unknown")
            ))),
        }
    }

    async fn get_tracks(&self, ids: &[u64]) -> Result<Vec<Track>, CoreError> {
        let filtered: Vec<u64> = ids.iter().copied().filter(|&id| id > 0).take(200).collect();
        self.tracks_by_id(&filtered).await
    }

    async fn get_source_ids(&self, source: &QueueSource) -> Result<Vec<u64>, CoreError> {
        match source {
            QueueSource::Playlist { playlist_id, .. } => {
                let _ = self.load_playlist(playlist_id).await?;
                let guard = self.playlists.lock().await;
                Ok(guard
                    .get(playlist_id)
                    .map(|e| e.ids.iter().copied().take(MAX_SOURCE_IDS).collect())
                    .unwrap_or_default())
            }
            QueueSource::Likes { user_id, .. } => {
                let id = match user_id {
                    UserIdOrMe::Me => self.my_id().await?,
                    UserIdOrMe::Id(id) => *id,
                };
                self.collect_ids(&format!("/users/{id}/track_likes"), true)
                    .await
            }
            QueueSource::UserTracks { user_id, .. } => {
                self.collect_ids(&format!("/users/{user_id}/tracks"), false)
                    .await
            }
            QueueSource::Search { query, .. } => {
                match self.search(query, SearchKind::Tracks, None).await? {
                    SearchPage::Tracks(page) => Ok(page.items.into_iter().map(|t| t.id).collect()),
                    _ => Ok(Vec::new()),
                }
            }
            QueueSource::Feed { .. } | QueueSource::Station { .. } | QueueSource::Static => {
                Ok(Vec::new())
            }
        }
    }

    async fn get_track_details(&self, track_id: u64) -> Result<TrackDetails, CoreError> {
        let raw: RawTrack = self
            .http
            .json(
                &format!("/tracks/{track_id}"),
                &[],
                RequestOptions::get_cached(ITEM_TTL),
            )
            .await?;
        let track = self
            .ingest_track(&raw)
            .await?
            .ok_or_else(|| CoreError::NotFound("track not found".to_string()))?;
        Ok(map_track_details(Some(&raw), track))
    }

    async fn get_alternatives(&self, track_id: u64, deep: bool) -> Result<Vec<Track>, CoreError> {
        let tolerance = *read_unpoison(&self.substitute_tolerance);
        if !deep {
            if let Some(cache) = &self.alternatives {
                if let Some(remembered) = cache.get(track_id, tolerance) {
                    let tracks = self.tracks_by_id(&remembered).await?;
                    return Ok(tracks
                        .into_iter()
                        .filter(|t| t.playability == Playability::Ok)
                        .collect());
                }
            }
        }

        let raw: RawTrack = self
            .http
            .json(
                &format!("/tracks/{track_id}"),
                &[],
                RequestOptions::get_cached(ITEM_TTL),
            )
            .await?;
        let (Some(title), Some(raw_user)) = (raw.title.as_deref(), raw.user.as_ref()) else {
            return Ok(Vec::new());
        };
        let artist = raw
            .publisher_metadata
            .as_ref()
            .and_then(|pm| pm.artist.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(raw_user.username.as_deref())
            .unwrap_or("");
        let duration_ms = raw.full_duration.or(raw.duration).unwrap_or(0);

        let original_wave = match raw.waveform_url.as_deref() {
            Some(url) => self.fetch_waveform_f64(url).await.ok(),
            None => None,
        };

        let mut seen: HashMap<u64, Candidate> = HashMap::new();
        let mut wave_urls: HashMap<u64, String> = HashMap::new();
        let mut compared: ComparedMap = HashMap::new();

        let queries = search_queries(title, artist);
        let max_pages = if deep { 5 } else { 2 };
        let shortlist_limit = if deep { 24 } else { 16 };
        let mut ranked: Vec<Candidate> = Vec::new();

        'search: for q in queries {
            let mut href = Some("/search/tracks".to_string());
            for page_idx in 0..max_pages {
                let Some(current_href) = href.take() else {
                    break;
                };
                let params: Vec<(&str, String)> = if page_idx == 0 {
                    vec![
                        ("q", q.clone()),
                        ("limit", PAGE_SIZE.to_string()),
                        ("linked_partitioning", "1".to_string()),
                    ]
                } else {
                    Vec::new()
                };
                let res: RawCollection<RawTrack> = self
                    .http
                    .json(&current_href, &params, RequestOptions::get_cached(LIST_TTL))
                    .await?;
                href = res.next_href.clone();
                for item in collection(res, "alternatives")? {
                    let Some(track) = self.ingest_track(&item).await? else {
                        continue;
                    };
                    if track.id == track_id || track.playability != Playability::Ok {
                        continue;
                    }
                    if seen.contains_key(&track.id) {
                        continue;
                    }
                    let credited = item
                        .publisher_metadata
                        .as_ref()
                        .and_then(|pm| pm.artist.clone())
                        .unwrap_or_default();
                    seen.insert(
                        track.id,
                        Candidate {
                            id: track.id,
                            title: track.title.clone(),
                            artist: credited,
                            uploader: track.user.username.clone(),
                            duration_ms: track.duration_ms,
                            snipped: false,
                        },
                    );
                    if let Some(wf) = track.waveform_url {
                        wave_urls.insert(track.id, wf);
                    }
                }
                if deep {
                    continue;
                }
                let all_cands: Vec<Candidate> = seen.values().cloned().collect();
                ranked = self
                    .rank_alternative_candidates(
                        title,
                        artist,
                        duration_ms,
                        original_wave.as_deref(),
                        &all_cands,
                        &wave_urls,
                        &mut compared,
                        tolerance,
                        shortlist_limit,
                    )
                    .await;
                if ranked.len() >= 3 {
                    break 'search;
                }
            }
        }

        if deep || ranked.len() < 3 {
            let all_cands: Vec<Candidate> = seen.values().cloned().collect();
            ranked = self
                .rank_alternative_candidates(
                    title,
                    artist,
                    duration_ms,
                    original_wave.as_deref(),
                    &all_cands,
                    &wave_urls,
                    &mut compared,
                    tolerance,
                    shortlist_limit,
                )
                .await;
        }

        let max_results = if deep { 10 } else { 5 };
        let ids: Vec<u64> = ranked.into_iter().take(max_results).map(|c| c.id).collect();
        if let Some(cache) = &self.alternatives {
            cache.remember(track_id, tolerance, ids.clone());
        }
        self.tracks_by_id(&ids).await
    }

    async fn get_related(&self, track_id: u64) -> Result<Vec<Track>, CoreError> {
        let res: RawCollection<RawTrack> = self
            .http
            .json(
                &format!("/tracks/{track_id}/related"),
                &[("limit", "40".to_string())],
                RequestOptions::get_cached(LIST_TTL),
            )
            .await?;
        let raws = collection(res, "related")?;
        self.ingest_tracks(&raws).await
    }

    async fn get_track_station(&self, track_id: u64) -> Result<Vec<Track>, CoreError> {
        if track_id == 0 {
            return Ok(Vec::new());
        }
        let path = Self::track_station_path(track_id);
        let res = self
            .http
            .json::<RawPlaylist>(&path, &[], RequestOptions::get_cached(LIST_TTL))
            .await;
        let Some(raw) = Self::handle_track_station_response(res)? else {
            return Ok(Vec::new());
        };
        let raw_tracks = raw.tracks.unwrap_or_default();
        self.hydrate_playlist_tracks(&raw_tracks, 40).await
    }

    async fn search(
        &self,
        query: &str,
        kind: SearchKind,
        cursor: Option<&str>,
    ) -> Result<SearchPage, CoreError> {
        let default_path = match kind {
            SearchKind::Tracks => "/search/tracks",
            SearchKind::Playlists => "/search/playlists",
            SearchKind::Users => "/search/users",
        };
        let path = cursor.unwrap_or(default_path);
        let params: Vec<(&str, String)> = if cursor.is_some() {
            Vec::new()
        } else {
            vec![
                ("q", query.to_string()),
                ("limit", "30".to_string()),
                ("linked_partitioning", "1".to_string()),
            ]
        };
        match kind {
            SearchKind::Tracks => {
                let res: RawCollection<RawTrack> = self
                    .http
                    .json(path, &params, RequestOptions::get_cached(LIST_TTL))
                    .await?;
                let next = res.next_href.clone();
                let raws = collection(res, "search")?;
                let items = self.ingest_tracks(&raws).await?;
                Ok(SearchPage::Tracks(Page { items, next }))
            }
            SearchKind::Playlists => {
                let res: RawCollection<RawPlaylist> = self
                    .http
                    .json(path, &params, RequestOptions::get_cached(LIST_TTL))
                    .await?;
                let next = res.next_href.clone();
                let mut items = Vec::new();
                for pl in collection(res, "search")? {
                    items.push(map_playlist(Some(&pl), None)?);
                }
                Ok(SearchPage::Playlists(Page { items, next }))
            }
            SearchKind::Users => {
                let res: RawCollection<RawUser> = self
                    .http
                    .json(path, &params, RequestOptions::get_cached(LIST_TTL))
                    .await?;
                let next = res.next_href.clone();
                let mut items = Vec::new();
                for user in collection(res, "search")? {
                    items.push(map_user(Some(&user))?);
                }
                Ok(SearchPage::Users(Page { items, next }))
            }
        }
    }

    async fn search_suggestions(&self, query: &str) -> Result<Vec<String>, CoreError> {
        let res: RawCollection<SuggestionItem> = self
            .http
            .json(
                "/search/queries",
                &[("q", query.to_string()), ("limit", "8".to_string())],
                RequestOptions::get_cached(LIST_TTL),
            )
            .await?;
        Ok(collection(res, "suggestions")?
            .into_iter()
            .filter_map(|s| s.output.or(s.query))
            .filter(|s| !s.is_empty())
            .collect())
    }

    async fn get_stream_url(&self, track_id: u64) -> Result<StreamInfo, CoreError> {
        self.resolve_track_stream(track_id, pick_transcoding).await
    }

    async fn get_waveform(&self, url: &str) -> Result<Vec<f32>, CoreError> {
        let peaks = self.fetch_waveform_f64(url).await?;
        Ok(peaks.into_iter().map(|s| s as f32).collect())
    }

    async fn get_liked_ids(&self, refresh: bool) -> Result<Vec<u64>, CoreError> {
        if refresh {
            *self.liked.lock().await = None;
            self.http.clear_cache().await;
        }
        let existing = self.liked.lock().await.clone();
        if let Some(set) = existing {
            return Ok(set.into_iter().collect());
        }
        let ids = self
            .get_source_ids(&QueueSource::Likes {
                user_id: UserIdOrMe::Me,
                cursor: None,
            })
            .await?;
        let set: HashSet<u64> = ids.iter().copied().collect();
        *self.liked.lock().await = Some(set);
        Ok(ids)
    }

    async fn like(&self, track_id: u64) -> Result<(), CoreError> {
        let me_id = self.my_id().await?;
        let _ = self
            .http
            .json_value(
                &format!("/users/{me_id}/track_likes/{track_id}"),
                &[],
                RequestOptions::put_auth(),
            )
            .await?;
        if let Some(set) = self.liked.lock().await.as_mut() {
            set.insert(track_id);
        }
        self.http.clear_cache().await;
        Ok(())
    }

    async fn unlike(&self, track_id: u64) -> Result<(), CoreError> {
        let me_id = self.my_id().await?;
        let _ = self
            .http
            .json_value(
                &format!("/users/{me_id}/track_likes/{track_id}"),
                &[],
                RequestOptions::delete_auth(),
            )
            .await?;
        if let Some(set) = self.liked.lock().await.as_mut() {
            set.remove(&track_id);
        }
        self.http.clear_cache().await;
        Ok(())
    }
}

impl WebSessionProvider {
    #[allow(clippy::too_many_arguments)]
    async fn rank_alternative_candidates(
        &self,
        title: &str,
        artist: &str,
        duration_ms: u64,
        original_wave: Option<&[f64]>,
        candidates: &[Candidate],
        wave_urls: &HashMap<u64, String>,
        compared: &mut ComparedMap,
        tolerance: f64,
        shortlist_limit: usize,
    ) -> Vec<Candidate> {
        let Some(orig_wave) = original_wave else {
            return rank_candidates(title, artist, duration_ms, candidates, tolerance);
        };
        let short = shortlist(
            title,
            artist,
            duration_ms,
            candidates,
            tolerance,
            shortlist_limit,
        );
        for cand in short {
            if compared.contains_key(&cand.id) {
                continue;
            }
            let wave = match wave_urls.get(&cand.id) {
                Some(url) => self.fetch_waveform_f64(url).await.ok(),
                None => None,
            };
            let entry = wave.map(|w| {
                let fit = wave_fit(
                    orig_wave,
                    duration_ms,
                    &w,
                    cand.duration_ms,
                    DEFAULT_MAX_SHIFT_MS,
                );
                (cand.clone(), w, fit.corr)
            });
            compared.insert(cand.id, entry);
        }

        let heard: Vec<(Candidate, Vec<f64>)> = compared
            .values()
            .filter_map(|v| v.as_ref().map(|(c, w, _)| (c.clone(), w.clone())))
            .collect();
        let by_sound = rank_by_sound(title, artist, duration_ms, orig_wave, &heard, tolerance);
        if !by_sound.is_empty() {
            return by_sound;
        }
        // Filter candidates with corr >= 0.6 against the original waveform before consensus matching.
        let filtered: Vec<(Candidate, Vec<f64>)> = compared
            .values()
            .filter_map(|v| {
                let (c, w, corr) = v.as_ref()?;
                (*corr >= 0.6).then(|| (c.clone(), w.clone()))
            })
            .collect();
        consensus_matches(title, artist, duration_ms, &filtered, tolerance)
    }
}

/// Manages the persisted SoundCloud session token via [`SecretVault`] and exposes auth status.
pub struct AuthManager {
    vault: Arc<dyn SecretVault>,
    token: Arc<RwLock<Option<String>>>,
    provider: RwLock<Option<Arc<WebSessionProvider>>>,
    restored: AtomicBool,
    restore_lock: Mutex<()>,
    retry_delay: Duration,
}

impl AuthManager {
    /// Creates a new `AuthManager` backed by `vault`.
    #[must_use]
    pub fn new(vault: Arc<dyn SecretVault>) -> Self {
        Self::with_retry_delay(vault, REAUTH_RETRY_DELAY)
    }

    fn with_retry_delay(vault: Arc<dyn SecretVault>, retry_delay: Duration) -> Self {
        Self {
            vault,
            token: Arc::new(RwLock::new(None)),
            provider: RwLock::new(None),
            restored: AtomicBool::new(false),
            restore_lock: Mutex::new(()),
            retry_delay,
        }
    }

    #[cfg(test)]
    fn new_with_retry_delay(vault: Arc<dyn SecretVault>, retry_delay: Duration) -> Self {
        Self::with_retry_delay(vault, retry_delay)
    }

    /// Attaches the [`WebSessionProvider`] whose caches should be reset on sign-in / sign-out.
    pub fn attach_provider(&self, provider: Arc<WebSessionProvider>) {
        *write_unpoison(&self.provider) = Some(provider);
    }

    /// Returns a synchronous token reader suitable for passing into [`ScHttp::new`].
    #[must_use]
    pub fn token_getter(&self) -> Arc<dyn Fn() -> Option<String> + Send + Sync> {
        let token = Arc::clone(&self.token);
        Arc::new(move || read_unpoison(&token).clone())
    }

    /// Returns a synchronous predicate reporting whether a token is currently loaded.
    #[must_use]
    pub fn signed_in_flag(&self) -> Arc<dyn Fn() -> bool + Send + Sync> {
        let token = Arc::clone(&self.token);
        Arc::new(move || read_unpoison(&token).is_some())
    }

    /// Returns the currently loaded session token, if any.
    #[must_use]
    pub fn current_token(&self) -> Option<String> {
        read_unpoison(&self.token).clone()
    }

    /// Lazily restores any saved session token from [`SecretVault`] once, so callers such as
    /// `status()` never observe a pre-restore `Public` state during startup.
    async fn ensure_restored(&self) -> Result<(), CoreError> {
        if self.restored.load(Ordering::Acquire) {
            return Ok(());
        }
        let _guard = self.restore_lock.lock().await;
        if self.restored.load(Ordering::Acquire) {
            return Ok(());
        }
        if self.current_token().is_none() {
            let saved = self.vault.get(SESSION_TOKEN_KEY).await?;
            if let Some(valid) = saved.filter(|t| is_valid_token(t)) {
                let mut guard = write_unpoison(&self.token);
                if guard.is_none() && !self.restored.load(Ordering::Acquire) {
                    *guard = Some(valid);
                }
            }
        }
        self.restored.store(true, Ordering::Release);
        Ok(())
    }

    /// Loads any saved session token from [`SecretVault`] into memory.
    pub async fn restore(&self) -> Result<bool, CoreError> {
        let _guard = self.restore_lock.lock().await;
        if self.current_token().is_some() {
            self.restored.store(true, Ordering::Release);
            return Ok(true);
        }
        let saved = self.vault.get(SESSION_TOKEN_KEY).await?;
        let valid = saved.filter(|t| is_valid_token(t));
        let found = if let Some(token) = valid {
            let mut guard = write_unpoison(&self.token);
            if guard.is_none() && !self.restored.load(Ordering::Acquire) {
                *guard = Some(token);
            }
            guard.is_some()
        } else {
            self.current_token().is_some()
        };
        self.restored.store(true, Ordering::Release);
        Ok(found)
    }

    async fn resolve_session_status<F, Fut>(
        &self,
        checked_token: &str,
        provider: &WebSessionProvider,
        mut fetch_me: F,
    ) -> AuthStatus
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = Result<Option<User>, CoreError>>,
    {
        match fetch_me().await {
            Ok(Some(user)) => AuthStatus {
                mode: AuthMode::Session,
                user: Some(user),
                ended: None,
            },
            Ok(None) => {
                if self.current_token().is_none() {
                    AuthStatus {
                        mode: AuthMode::Public,
                        user: None,
                        ended: None,
                    }
                } else {
                    AuthStatus {
                        mode: AuthMode::Session,
                        user: None,
                        ended: None,
                    }
                }
            }
            Err(CoreError::Unauthorized(_)) => {
                // Require two consecutive Unauthorized responses after clearing caches so a
                // transient 401 or stale cache never wipes a valid session token.
                provider.reset().await;
                if !self.retry_delay.is_zero() {
                    tokio::time::sleep(self.retry_delay).await;
                }
                match fetch_me().await {
                    Ok(Some(user)) => AuthStatus {
                        mode: AuthMode::Session,
                        user: Some(user),
                        ended: None,
                    },
                    Ok(None) => AuthStatus {
                        mode: AuthMode::Session,
                        user: None,
                        ended: None,
                    },
                    Err(CoreError::Unauthorized(_))
                        if self.current_token().as_deref() == Some(checked_token) =>
                    {
                        *write_unpoison(&self.token) = None;
                        let _ = self.vault.delete(SESSION_TOKEN_KEY).await;
                        provider.reset().await;
                        AuthStatus {
                            mode: AuthMode::Public,
                            user: None,
                            ended: Some(true),
                        }
                    }
                    Err(CoreError::Unauthorized(_)) => AuthStatus {
                        mode: AuthMode::Session,
                        user: None,
                        ended: None,
                    },
                    Err(err) => {
                        tracing::warn!(
                            error = %err,
                            "preserving SoundCloud session after transient error on re-check"
                        );
                        AuthStatus {
                            mode: AuthMode::Session,
                            user: None,
                            ended: None,
                        }
                    }
                }
            }
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "preserving SoundCloud session after transient /me error"
                );
                AuthStatus {
                    mode: AuthMode::Session,
                    user: None,
                    ended: None,
                }
            }
        }
    }

    /// Returns the current [`AuthStatus`] by validating any stored token against `/me`.
    pub async fn status(&self) -> Result<AuthStatus, CoreError> {
        self.ensure_restored().await?;
        let Some(checked_token) = self.current_token() else {
            return Ok(AuthStatus {
                mode: AuthMode::Public,
                user: None,
                ended: None,
            });
        };
        let provider = read_unpoison(&self.provider).clone();
        let Some(provider) = provider else {
            return Ok(AuthStatus {
                mode: AuthMode::Session,
                user: None,
                ended: None,
            });
        };
        Ok(self
            .resolve_session_status(&checked_token, &provider, || provider.get_me())
            .await)
    }

    /// Validates, persists, and activates a SoundCloud `oauth_token`.
    ///
    /// Rolls back to the previous token if SoundCloud rejects the new token.
    pub async fn set_token(&self, token: &str) -> Result<AuthStatus, CoreError> {
        let trimmed = token.trim();
        if !is_valid_token(trimmed) {
            return Err(CoreError::Unauthorized("invalid session token".to_string()));
        }
        let previous = self.current_token();
        *write_unpoison(&self.token) = Some(trimmed.to_string());

        let provider = read_unpoison(&self.provider).clone();
        if let Some(p) = &provider {
            p.reset().await;
            match p.get_me().await {
                Ok(Some(user)) => {
                    self.vault.set(SESSION_TOKEN_KEY, trimmed).await?;
                    self.restored.store(true, Ordering::Release);
                    return Ok(AuthStatus {
                        mode: AuthMode::Session,
                        user: Some(user),
                        ended: None,
                    });
                }
                Ok(None) => {
                    *write_unpoison(&self.token) = previous;
                    p.reset().await;
                    return Err(CoreError::Unauthorized(
                        "session verification failed".to_string(),
                    ));
                }
                Err(err) => {
                    *write_unpoison(&self.token) = previous;
                    p.reset().await;
                    return Err(err);
                }
            }
        }

        self.vault.set(SESSION_TOKEN_KEY, trimmed).await?;
        self.restored.store(true, Ordering::Release);
        Ok(AuthStatus {
            mode: AuthMode::Session,
            user: None,
            ended: None,
        })
    }

    /// Clears the persisted session token and resets provider caches.
    pub async fn logout(&self) -> Result<(), CoreError> {
        *write_unpoison(&self.token) = None;
        self.vault.delete(SESSION_TOKEN_KEY).await?;
        self.restored.store(true, Ordering::Release);
        let provider = read_unpoison(&self.provider).clone();
        if let Some(p) = provider {
            p.reset().await;
        }
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use uniplayer_store::MemoryVault;

    use super::*;

    #[tokio::test]
    async fn auth_manager_persists_restores_and_logs_out() {
        let vault = Arc::new(MemoryVault::new());
        let auth = AuthManager::new(vault.clone());
        let tok = "2-123456-7890abcdef";

        let status = auth.set_token(tok).await.unwrap();
        assert_eq!(status.mode, AuthMode::Session);
        assert_eq!(auth.current_token().as_deref(), Some(tok));

        let reloaded = AuthManager::new(vault);
        assert!(reloaded.restore().await.unwrap());
        assert_eq!(reloaded.current_token().as_deref(), Some(tok));

        reloaded.logout().await.unwrap();
        assert_eq!(reloaded.current_token(), None);
    }

    #[tokio::test]
    async fn auth_manager_rejects_short_tokens() {
        let vault = Arc::new(MemoryVault::new());
        let auth = AuthManager::new(vault);
        assert!(matches!(
            auth.set_token("short").await,
            Err(CoreError::Unauthorized(_))
        ));
    }

    fn make_test_provider(auth: &AuthManager) -> Arc<WebSessionProvider> {
        use crate::client_id::ClientId;
        use crate::http::ScHttp;
        use uniplayer_net::HttpClientFactory;

        let net = Arc::new(HttpClientFactory::new(None));
        let client_id = Arc::new(ClientId::new(Arc::clone(&net)));
        let http = Arc::new(ScHttp::new(net, client_id, auth.token_getter(), None));
        Arc::new(WebSessionProvider::new(http, auth.signed_in_flag(), None))
    }

    fn sample_user() -> User {
        User {
            id: 42,
            username: "Tester".to_string(),
            permalink_url: "https://soundcloud.com/tester".to_string(),
            permalink: "tester".to_string(),
            avatar_url: None,
            city: None,
            followers: None,
            track_count: None,
            likes_count: None,
            playlist_count: None,
            followings_count: None,
        }
    }

    struct FlakyReadVault {
        fail_reads: AtomicBool,
        inner: MemoryVault,
    }

    #[async_trait]
    impl SecretVault for FlakyReadVault {
        async fn get(&self, key: &str) -> Result<Option<String>, uniplayer_store::StoreError> {
            if self.fail_reads.load(Ordering::Acquire) {
                return Err(uniplayer_store::StoreError::Vault(
                    "transient vault error".to_string(),
                ));
            }
            self.inner.get(key).await
        }

        async fn set(&self, key: &str, value: &str) -> Result<(), uniplayer_store::StoreError> {
            self.inner.set(key, value).await
        }

        async fn delete(&self, key: &str) -> Result<(), uniplayer_store::StoreError> {
            self.inner.delete(key).await
        }

        async fn keys(&self) -> Result<Vec<String>, uniplayer_store::StoreError> {
            self.inner.keys().await
        }
    }

    #[tokio::test]
    async fn auth_manager_status_auto_restores_before_explicit_restore() {
        let vault = Arc::new(MemoryVault::new());
        let tok = "2-123456-7890abcdef";
        vault.set(SESSION_TOKEN_KEY, tok).await.unwrap();

        // Without provider attached, status() still auto-restores from vault and keeps Session.
        let auth = AuthManager::new_with_retry_delay(vault.clone(), Duration::ZERO);
        let status = auth.status().await.unwrap();
        assert_eq!(status.mode, AuthMode::Session);
        assert!(status.user.is_none());
        assert_eq!(auth.current_token().as_deref(), Some(tok));

        // Explicit restore() afterwards succeeds without clobbering the hydrated token.
        assert!(auth.restore().await.unwrap());
        assert_eq!(auth.current_token().as_deref(), Some(tok));

        // With provider attached, a transient /me failure preserves both token and Session mode.
        let auth_with_provider = AuthManager::new_with_retry_delay(vault.clone(), Duration::ZERO);
        let provider = make_test_provider(&auth_with_provider);
        auth_with_provider.attach_provider(Arc::clone(&provider));
        assert!(auth_with_provider.ensure_restored().await.is_ok());
        assert_eq!(auth_with_provider.current_token().as_deref(), Some(tok));
        let transient_status = auth_with_provider
            .resolve_session_status(tok, &provider, || async {
                Err(CoreError::Unavailable(
                    "SoundCloud answered 403".to_string(),
                ))
            })
            .await;
        assert_eq!(transient_status.mode, AuthMode::Session);
        assert!(transient_status.user.is_none());
        assert_eq!(auth_with_provider.current_token().as_deref(), Some(tok));
    }

    #[tokio::test]
    async fn auth_manager_transient_vault_error_does_not_mark_restored() {
        let tok = "2-123456-7890abcdef";
        let vault = Arc::new(FlakyReadVault {
            fail_reads: AtomicBool::new(true),
            inner: MemoryVault::new(),
        });
        vault.set(SESSION_TOKEN_KEY, tok).await.unwrap();

        let auth = AuthManager::new_with_retry_delay(vault.clone(), Duration::ZERO);
        assert!(auth.status().await.is_err());
        assert_eq!(auth.current_token(), None);

        // Once vault recovers, the next status() call retries restoration and succeeds.
        vault.fail_reads.store(false, Ordering::Release);
        let status = auth.status().await.unwrap();
        assert_eq!(status.mode, AuthMode::Session);
        assert_eq!(auth.current_token().as_deref(), Some(tok));
    }

    #[tokio::test]
    async fn auth_manager_restore_does_not_clobber_active_signin() {
        let vault = Arc::new(MemoryVault::new());
        let old_tok = "2-111111-aaaaaaaaaa";
        let new_tok = "2-222222-bbbbbbbbbb";
        vault.set(SESSION_TOKEN_KEY, old_tok).await.unwrap();

        let auth = AuthManager::new_with_retry_delay(vault, Duration::ZERO);
        auth.set_token(new_tok).await.unwrap();
        assert!(auth.restore().await.unwrap());
        assert_eq!(auth.current_token().as_deref(), Some(new_tok));
    }

    #[tokio::test]
    async fn auth_manager_requires_two_consecutive_unauthorized_before_wiping_token() {
        let vault = Arc::new(MemoryVault::new());
        let tok = "2-123456-7890abcdef";
        vault.set(SESSION_TOKEN_KEY, tok).await.unwrap();

        let auth = AuthManager::new_with_retry_delay(vault.clone(), Duration::ZERO);
        let provider = make_test_provider(&auth);
        auth.attach_provider(Arc::clone(&provider));
        assert!(auth.restore().await.unwrap());

        // 1) Unauthorized followed by Ok(Some(user)) keeps token and returns Session(user).
        let mut calls = 0usize;
        let recovered = auth
            .resolve_session_status(tok, &provider, || {
                calls += 1;
                async move {
                    if calls == 1 {
                        Err(CoreError::Unauthorized(
                            "SoundCloud answered 401".to_string(),
                        ))
                    } else {
                        Ok(Some(sample_user()))
                    }
                }
            })
            .await;
        assert_eq!(recovered.mode, AuthMode::Session);
        assert_eq!(recovered.user.map(|u| u.id), Some(42));
        assert_eq!(auth.current_token().as_deref(), Some(tok));
        assert_eq!(
            vault.get(SESSION_TOKEN_KEY).await.unwrap().as_deref(),
            Some(tok)
        );

        // 2) Unauthorized followed by Offline keeps token intact.
        let mut calls = 0usize;
        let offline_recheck = auth
            .resolve_session_status(tok, &provider, || {
                calls += 1;
                async move {
                    if calls == 1 {
                        Err(CoreError::Unauthorized(
                            "SoundCloud answered 401".to_string(),
                        ))
                    } else {
                        Err(CoreError::Offline("network down".to_string()))
                    }
                }
            })
            .await;
        assert_eq!(offline_recheck.mode, AuthMode::Session);
        assert!(offline_recheck.user.is_none());
        assert!(offline_recheck.ended.is_none());
        assert_eq!(auth.current_token().as_deref(), Some(tok));

        // 3) Two consecutive Unauthorized responses for the same token wipe memory and vault.
        let wiped = auth
            .resolve_session_status(tok, &provider, || async {
                Err(CoreError::Unauthorized(
                    "SoundCloud answered 401".to_string(),
                ))
            })
            .await;
        assert_eq!(wiped.mode, AuthMode::Public);
        assert!(wiped.user.is_none());
        assert_eq!(wiped.ended, Some(true));
        assert_eq!(auth.current_token(), None);
        assert_eq!(vault.get(SESSION_TOKEN_KEY).await.unwrap(), None);
    }

    #[test]
    fn encodes_system_playlist_urn() {
        assert_eq!(
            encode_path_segment("soundcloud:system-playlists:track-stations:123"),
            "soundcloud%3Asystem-playlists%3Atrack-stations%3A123"
        );
        assert_eq!(
            WebSessionProvider::track_station_path(987_654_321),
            "/system-playlists/soundcloud%3Asystem-playlists%3Atrack-stations%3A987654321"
        );
    }

    #[test]
    fn track_station_response_treats_not_found_as_empty_and_keeps_other_errors() {
        let ok = WebSessionProvider::handle_track_station_response(Err(CoreError::NotFound(
            "not found".to_string(),
        )))
        .unwrap();
        assert!(ok.is_none());

        let err = WebSessionProvider::handle_track_station_response(Err(CoreError::Offline(
            "offline".to_string(),
        )));
        assert!(matches!(err, Err(CoreError::Offline(_))));
    }

    #[tokio::test]
    async fn hydrate_playlist_tracks_parses_full_and_stub_entries_and_caps_at_limit() {
        use crate::client_id::ClientId;
        use crate::http::ScHttp;
        use uniplayer_net::HttpClientFactory;

        let net = Arc::new(HttpClientFactory::new(None));
        let client_id = Arc::new(ClientId::new(Arc::clone(&net)));
        let http = Arc::new(ScHttp::new(net, client_id, Arc::new(|| None), None));
        let provider = WebSessionProvider::new(http, Arc::new(|| false), None);

        // Zero track ID is an immediate empty list.
        assert!(provider.get_track_station(0).await.unwrap().is_empty());

        // Pre-populate stub track 202 in `known` as a previous fetch would, and parse mixed
        // full + stub system-playlist JSON without hitting the network.
        let stub_target_json = serde_json::json!({
            "id": 202,
            "title": "Hydrated Stub",
            "duration": 180000,
            "policy": "ALLOW",
            "user": { "id": 20, "username": "Artist 202", "permalink": "a202" },
            "media": {
                "transcodings": [{
                    "url": "https://api-v2.soundcloud.com/media/1",
                    "preset": "mp3_0_1",
                    "snipped": false,
                    "format": { "protocol": "progressive", "mime_type": "audio/mpeg" }
                }]
            }
        });
        let stub_raw: RawTrack = serde_json::from_value(stub_target_json).unwrap();
        assert!(provider.ingest_track(&stub_raw).await.unwrap().is_some());

        let playlist_json = serde_json::json!({
            "kind": "system-playlist",
            "urn": "soundcloud:system-playlists:track-stations:101",
            "tracks": [
                {
                    "id": 201,
                    "title": "Full Entry",
                    "duration": 200000,
                    "policy": "ALLOW",
                    "user": { "id": 10, "username": "Artist 201", "permalink": "a201" },
                    "media": {
                        "transcodings": [{
                            "url": "https://api-v2.soundcloud.com/media/2",
                            "preset": "mp3_0_1",
                            "snipped": false,
                            "format": { "protocol": "progressive", "mime_type": "audio/mpeg" }
                        }]
                    }
                },
                { "id": 202 },
                { "id": 201 }
            ]
        });
        let parsed: RawPlaylist = serde_json::from_value(playlist_json).unwrap();
        let raw_tracks = parsed.tracks.unwrap_or_default();
        let hydrated = provider
            .hydrate_playlist_tracks(&raw_tracks, 40)
            .await
            .unwrap();
        assert_eq!(
            hydrated.iter().map(|t| t.id).collect::<Vec<_>>(),
            vec![201, 202]
        );

        let capped = provider
            .hydrate_playlist_tracks(&raw_tracks, 1)
            .await
            .unwrap();
        assert_eq!(capped.iter().map(|t| t.id).collect::<Vec<_>>(), vec![201]);

        let empty: RawPlaylist = serde_json::from_value(serde_json::json!({})).unwrap();
        let none = provider
            .hydrate_playlist_tracks(&empty.tracks.unwrap_or_default(), 40)
            .await
            .unwrap();
        assert!(none.is_empty());
    }
}
