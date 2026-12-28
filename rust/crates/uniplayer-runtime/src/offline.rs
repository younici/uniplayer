//! Background offline playlist download manager supporting progressive MP3 and HLS fMP4/MP3.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use tokio::io::AsyncWriteExt;
use tokio::sync::{Semaphore, broadcast};
use tokio::task::{JoinHandle, JoinSet};
use uniplayer_audio::hls::{HlsByteRange, HlsPlaylist, best_variant, parse_playlist};
use uniplayer_core::{CoreError, MusicProvider};
use uniplayer_library::{LocalPlaylistsStore, OfflineStore, is_local_playlist_id};
use uniplayer_net::HttpClientFactory;
use uniplayer_sc::WebSessionProvider;
use uniplayer_store::JsonFile;
use uniplayer_types::{
    OfflineOverview, OfflinePlaylistState, Playability, Playlist, RendererState, StreamInfo,
    StreamProtocol, Track, is_local_track,
};
use url::Url;

use crate::events::{RuntimeEvent, channels};
use crate::runtime::LayeredProvider;

const MAX_OFFLINE_PLAYLIST_TRACKS: usize = 2_000;
const DOWNLOAD_CONCURRENCY: usize = 3;
const MAX_COVER_BYTES: usize = 2 * 1024 * 1024;
const MAX_TRACK_BYTES: u64 = 128 * 1024 * 1024;
const MAX_PLAYLIST_BYTES: usize = 2 * 1024 * 1024;

static PART_SEQ: AtomicU64 = AtomicU64::new(1);

fn lock_unpoison<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Runtime service handles required by [`OfflineDownloadManager`] to resolve and download tracks.
#[derive(Clone)]
pub struct OfflineDownloadContext {
    /// Layered music provider used for playlist metadata, track hydration, and alternatives.
    pub provider: Arc<LayeredProvider>,
    /// Optional SoundCloud web provider used for seek-friendly download transcoding selection.
    pub web_provider: Option<Arc<WebSessionProvider>>,
    /// Local playlists store for downloading user-created `local-...` playlists.
    pub local_playlists: Arc<LocalPlaylistsStore>,
    /// Persisted preferences (used for `substitute` and `no_substitute`).
    pub settings: Arc<JsonFile<RendererState>>,
    /// Proxy-aware HTTP client factory.
    pub http: Arc<HttpClientFactory>,
}

#[derive(Default)]
struct ActiveDownloadState {
    cancel_flags: HashMap<String, Arc<AtomicBool>>,
    active_track_counts: HashMap<u64, usize>,
    active_by_playlist: HashMap<String, Option<u64>>,
    tasks: HashMap<String, JoinHandle<()>>,
}

/// Coordinates concurrent offline playlist downloads with cancellation, substitute fallback, and
/// progress event emission.
pub struct OfflineDownloadManager {
    store: Arc<OfflineStore>,
    events_tx: broadcast::Sender<RuntimeEvent>,
    state: Arc<Mutex<ActiveDownloadState>>,
}

impl OfflineDownloadManager {
    /// Creates a new [`OfflineDownloadManager`] backed by `store` and broadcasting on `events_tx`.
    #[must_use]
    pub fn new(store: Arc<OfflineStore>, events_tx: broadcast::Sender<RuntimeEvent>) -> Self {
        Self {
            store,
            events_tx,
            state: Arc::new(Mutex::new(ActiveDownloadState::default())),
        }
    }

    /// Returns the current [`OfflineOverview`] merged with active download state.
    #[must_use]
    pub fn overview(&self) -> OfflineOverview {
        let (active_by_playlist, active_tracks) = {
            let guard = lock_unpoison(&self.state);
            let active_tracks: Vec<u64> = guard.active_track_counts.keys().copied().collect();
            (guard.active_by_playlist.clone(), active_tracks)
        };
        self.store.overview(&active_by_playlist, &active_tracks)
    }

    /// Maps original artwork URLs to local files. A repair pass backfills older downloads
    /// without touching audio or blocking the first paint while the network is unavailable.
    pub async fn covers(
        &self,
        http: &HttpClientFactory,
        repair: bool,
    ) -> HashMap<String, Option<PathBuf>> {
        let mut files = HashMap::new();
        let mut failures = 0;
        for track in self.store.all_downloaded_tracks() {
            let Some(url) = track.artwork_url.as_deref() else {
                continue;
            };
            if !allowed_cover(url) {
                continue;
            }
            let mut path = self.store.cover_path(track.id);
            if repair && path.is_none() && failures < 3 {
                if cache_cover(http, &self.store, &track).await {
                    path = self.store.cover_path(track.id);
                    failures = 0;
                } else {
                    failures += 1;
                }
            }
            if path.is_some() || !files.contains_key(url) {
                files.insert(url.to_owned(), path);
            }
        }
        files
    }

    fn emit_overview(&self) {
        let overview = self.overview();
        let _ = self.events_tx.send(RuntimeEvent::from_serializable(
            channels::OFFLINE_CHANGED,
            &overview,
        ));
    }

    /// Starts downloading `playlist_id` in the background, returning the updated overview.
    ///
    /// Idempotent when `playlist_id` is already actively downloading.
    pub async fn start_playlist(
        &self,
        ctx: &OfflineDownloadContext,
        playlist_id: String,
    ) -> Result<OfflineOverview, CoreError> {
        let cancel_flag = {
            let mut guard = lock_unpoison(&self.state);
            if guard.cancel_flags.contains_key(&playlist_id) {
                drop(guard);
                return Ok(self.overview());
            }
            let flag = Arc::new(AtomicBool::new(false));
            guard
                .cancel_flags
                .insert(playlist_id.clone(), Arc::clone(&flag));
            guard.active_by_playlist.insert(playlist_id.clone(), None);
            flag
        };

        let snapshot = load_playlist_snapshot(ctx, &playlist_id).await;
        let (playlist, tracks) = match snapshot {
            Ok(pair) => pair,
            Err(err) => {
                let mut guard = lock_unpoison(&self.state);
                guard.cancel_flags.remove(&playlist_id);
                guard.active_by_playlist.remove(&playlist_id);
                return Err(err);
            }
        };

        if cancel_flag.load(Ordering::SeqCst) {
            let mut guard = lock_unpoison(&self.state);
            guard.cancel_flags.remove(&playlist_id);
            guard.active_by_playlist.remove(&playlist_id);
            drop(guard);
            return Ok(self.overview());
        }

        let _ = self.store.upsert_playlist_start(playlist, tracks.clone());

        let mut seen_ids = HashSet::new();
        let pending_tracks: Vec<Track> = tracks
            .iter()
            .filter(|t| {
                !is_local_track(t.id)
                    && (!self.store.has_valid_track(t.id)
                        || (t.artwork_url.as_deref().is_some_and(allowed_cover)
                            && self.store.cover_path(t.id).is_none()))
            })
            .filter(|t| seen_ids.insert(t.id))
            .cloned()
            .collect();

        if pending_tracks.is_empty() {
            {
                let mut guard = lock_unpoison(&self.state);
                guard.cancel_flags.remove(&playlist_id);
                guard.active_by_playlist.remove(&playlist_id);
            }
            self.emit_overview();
            return Ok(self.overview());
        }

        self.emit_overview();

        let store = Arc::clone(&self.store);
        let events_tx = self.events_tx.clone();
        let state = Arc::clone(&self.state);
        let ctx = ctx.clone();
        let task_playlist_id = playlist_id.clone();

        let handle = tokio::spawn(async move {
            run_playlist_download(
                store,
                events_tx,
                state,
                ctx,
                task_playlist_id,
                tracks,
                pending_tracks,
                cancel_flag,
            )
            .await;
        });

        {
            let mut guard = lock_unpoison(&self.state);
            if guard.cancel_flags.contains_key(&playlist_id) {
                guard.tasks.insert(playlist_id, handle);
            } else {
                handle.abort();
            }
        }

        Ok(self.overview())
    }

    /// Cancels an active download (if any) and removes `playlist_id` from offline storage.
    #[must_use]
    pub fn cancel_playlist(&self, playlist_id: &str) -> OfflineOverview {
        {
            let mut guard = lock_unpoison(&self.state);
            if let Some(flag) = guard.cancel_flags.remove(playlist_id) {
                flag.store(true, Ordering::SeqCst);
            }
            guard.active_by_playlist.remove(playlist_id);
            guard.tasks.remove(playlist_id);
        }
        let _ = self.store.remove_playlist(playlist_id);
        self.emit_overview();
        self.overview()
    }

    /// Removes `playlist_id` from offline storage, cancelling any active download first.
    #[must_use]
    pub fn remove_playlist(&self, playlist_id: &str) -> OfflineOverview {
        self.cancel_playlist(playlist_id)
    }

    /// Cancels all active downloads and deletes all offline playlists and cached track files.
    #[must_use]
    pub fn clear_all(&self) -> OfflineOverview {
        {
            let mut guard = lock_unpoison(&self.state);
            for (_, flag) in guard.cancel_flags.drain() {
                flag.store(true, Ordering::SeqCst);
            }
            guard.active_by_playlist.clear();
            guard.active_track_counts.clear();
            guard.tasks.clear();
        }
        let _ = self.store.clear_all();
        self.emit_overview();
        self.overview()
    }

    /// Signals cancellation to active downloads and aborts spawned background tasks.
    pub async fn shutdown(&self) {
        let handles: Vec<JoinHandle<()>> = {
            let mut guard = lock_unpoison(&self.state);
            for (_, flag) in guard.cancel_flags.drain() {
                flag.store(true, Ordering::SeqCst);
            }
            guard.active_by_playlist.clear();
            guard.active_track_counts.clear();
            guard.tasks.drain().map(|(_, h)| h).collect()
        };
        for handle in handles {
            handle.abort();
        }
    }
}

fn emit_overview_with(
    store: &OfflineStore,
    state: &Mutex<ActiveDownloadState>,
    events_tx: &broadcast::Sender<RuntimeEvent>,
) {
    let (active_by_playlist, active_tracks) = {
        let guard = lock_unpoison(state);
        let active_tracks: Vec<u64> = guard.active_track_counts.keys().copied().collect();
        (guard.active_by_playlist.clone(), active_tracks)
    };
    let overview = store.overview(&active_by_playlist, &active_tracks);
    let _ = events_tx.send(RuntimeEvent::from_serializable(
        channels::OFFLINE_CHANGED,
        &overview,
    ));
}

#[allow(clippy::too_many_arguments)]
async fn run_playlist_download(
    store: Arc<OfflineStore>,
    events_tx: broadcast::Sender<RuntimeEvent>,
    state: Arc<Mutex<ActiveDownloadState>>,
    ctx: OfflineDownloadContext,
    playlist_id: String,
    tracks: Vec<Track>,
    pending_tracks: Vec<Track>,
    cancel_flag: Arc<AtomicBool>,
) {
    let semaphore = Arc::new(Semaphore::new(DOWNLOAD_CONCURRENCY));
    let failed_ids = Arc::new(Mutex::new(HashSet::<u64>::new()));
    let mut join_set = JoinSet::new();

    let tracks = Arc::new(tracks);
    for track in pending_tracks {
        let semaphore = Arc::clone(&semaphore);
        let store = Arc::clone(&store);
        let events_tx = events_tx.clone();
        let state = Arc::clone(&state);
        let ctx = ctx.clone();
        let playlist_id = playlist_id.clone();
        let tracks = Arc::clone(&tracks);
        let cancel_flag = Arc::clone(&cancel_flag);
        let failed_ids = Arc::clone(&failed_ids);

        join_set.spawn(async move {
            let Ok(_permit) = semaphore.acquire_owned().await else {
                return;
            };
            if cancel_flag.load(Ordering::SeqCst) {
                return;
            }

            // Another concurrent playlist may have finished caching this track while waiting.
            if !store.has_valid_track(track.id) {
                {
                    let mut guard = lock_unpoison(&state);
                    *guard.active_track_counts.entry(track.id).or_insert(0) += 1;
                    if guard.active_by_playlist.contains_key(&playlist_id) {
                        guard
                            .active_by_playlist
                            .insert(playlist_id.clone(), Some(track.id));
                    }
                }
                emit_overview_with(&store, &state, &events_tx);

                let dl_res = download_track_to_store(&ctx, &store, &track, &cancel_flag).await;

                {
                    let mut guard = lock_unpoison(&state);
                    if let Some(count) = guard.active_track_counts.get_mut(&track.id) {
                        if *count <= 1 {
                            guard.active_track_counts.remove(&track.id);
                        } else {
                            *count -= 1;
                        }
                    }
                    if guard.active_by_playlist.get(&playlist_id) == Some(&Some(track.id)) {
                        guard.active_by_playlist.insert(playlist_id.clone(), None);
                    }
                }

                if cancel_flag.load(Ordering::SeqCst) {
                    if let Ok((filename, _, _)) = dl_res {
                        if !store.has_valid_track(track.id) {
                            let _ = tokio::fs::remove_file(store.tracks_dir().join(filename)).await;
                        }
                    }
                    return;
                }

                match dl_res {
                    Ok((filename, mime, bytes)) => {
                        if store.is_playlist_present(&playlist_id) {
                            store.record_track_downloaded(track.id, filename, mime, bytes);
                        } else if !store.has_valid_track(track.id) {
                            let _ = tokio::fs::remove_file(store.tracks_dir().join(filename)).await;
                            return;
                        }
                    }
                    Err(err) => {
                        tracing::debug!(track_id = track.id, %err, "offline track download failed");
                        lock_unpoison(&failed_ids).insert(track.id);
                    }
                }
            }

            if !cancel_flag.load(Ordering::SeqCst) && store.has_valid_track(track.id) {
                // Artwork is optional. A CDN error must never turn playable audio into a failed download.
                cache_cover(&ctx.http, &store, &track).await;
            }
            if !cancel_flag.load(Ordering::SeqCst) && store.is_playlist_present(&playlist_id) {
                let failed_snapshot = lock_unpoison(&failed_ids).clone();
                let (completed, failed) = compute_counts(&tracks, &store, &failed_snapshot);
                store.update_playlist_progress(
                    &playlist_id,
                    OfflinePlaylistState::Downloading,
                    completed,
                    failed,
                );
                emit_overview_with(&store, &state, &events_tx);
            }
        });
    }

    while join_set.join_next().await.is_some() {}

    {
        let mut guard = lock_unpoison(&state);
        guard.cancel_flags.remove(&playlist_id);
        guard.active_by_playlist.remove(&playlist_id);
        guard.tasks.remove(&playlist_id);
    }

    if !cancel_flag.load(Ordering::SeqCst) && store.is_playlist_present(&playlist_id) {
        let failed_snapshot = lock_unpoison(&failed_ids).clone();
        let (completed, failed) = compute_counts(&tracks, &store, &failed_snapshot);
        let status = if failed == 0 {
            OfflinePlaylistState::Downloaded
        } else if completed > 0 {
            OfflinePlaylistState::Partial
        } else {
            OfflinePlaylistState::Failed
        };
        store.update_playlist_progress(&playlist_id, status, completed, failed);
        emit_overview_with(&store, &state, &events_tx);
    }
}

fn allowed_cover(raw: &str) -> bool {
    Url::parse(raw).is_ok_and(|url| {
        url.scheme() == "https"
            && url.username().is_empty()
            && url.password().is_none()
            && url.port().is_none()
            && url
                .host_str()
                .is_some_and(|host| host.ends_with(".sndcdn.com"))
    })
}

async fn cover_bytes(client: &reqwest::Client, url: &str) -> Option<Vec<u8>> {
    let response = client
        .get(url)
        .timeout(std::time::Duration::from_secs(7))
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?;
    if !allowed_cover(response.url().as_str()) {
        return None;
    }
    read_bounded_bytes(response, MAX_COVER_BYTES).await.ok()
}

async fn cache_cover(http: &HttpClientFactory, store: &OfflineStore, track: &Track) -> bool {
    let Some(url) = track
        .artwork_url
        .as_deref()
        .filter(|url| allowed_cover(url))
    else {
        return false;
    };
    if store.cover_path(track.id).is_some() {
        return true;
    }
    let Ok(client) = http.client() else {
        return false;
    };
    let large = url.replace("-large.", "-t500x500.");
    if let Some(bytes) = cover_bytes(&client, &large).await {
        if store.save_cover(track.id, &bytes) {
            return true;
        }
    }
    if large != url {
        if let Some(bytes) = cover_bytes(&client, url).await {
            return store.save_cover(track.id, &bytes);
        }
    }
    false
}

fn compute_counts(
    tracks: &[Track],
    store: &OfflineStore,
    failed_ids: &HashSet<u64>,
) -> (usize, usize) {
    let mut completed = 0usize;
    let mut failed = 0usize;
    for t in tracks {
        if is_local_track(t.id) || store.has_valid_track(t.id) {
            completed += 1;
        } else if failed_ids.contains(&t.id) {
            failed += 1;
        }
    }
    (completed, failed)
}

async fn load_playlist_snapshot(
    ctx: &OfflineDownloadContext,
    playlist_id: &str,
) -> Result<(Playlist, Vec<Track>), CoreError> {
    if is_local_playlist_id(playlist_id) {
        let playlist = ctx
            .local_playlists
            .get(playlist_id)
            .map_err(CoreError::from)?;
        let mut ids = ctx
            .local_playlists
            .track_ids(playlist_id)
            .map_err(CoreError::from)?;
        ids.truncate(MAX_OFFLINE_PLAYLIST_TRACKS);
        let mut tracks = Vec::with_capacity(ids.len());
        for chunk in ids.chunks(50) {
            tracks.extend(ctx.provider.get_tracks(chunk).await?);
        }
        return Ok((playlist, tracks));
    }

    let playlist = ctx.provider.get_playlist(playlist_id).await?;
    let mut tracks = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let page = ctx
            .provider
            .get_playlist_tracks(playlist_id, cursor.as_deref())
            .await?;
        tracks.extend(page.items);
        if tracks.len() >= MAX_OFFLINE_PLAYLIST_TRACKS {
            tracks.truncate(MAX_OFFLINE_PLAYLIST_TRACKS);
            break;
        }
        match page.next {
            Some(next) if !next.is_empty() => cursor = Some(next),
            _ => break,
        }
    }
    Ok((playlist, tracks))
}

async fn resolve_stream_for_track(
    ctx: &OfflineDownloadContext,
    track_id: u64,
) -> Result<StreamInfo, CoreError> {
    if let Some(ref web) = ctx.web_provider {
        web.get_download_stream_url(track_id).await
    } else {
        ctx.provider.get_stream_url(track_id).await
    }
}

async fn resolve_download_stream(
    ctx: &OfflineDownloadContext,
    track: &Track,
) -> Result<StreamInfo, CoreError> {
    let blocked_or_drm = matches!(track.playability, Playability::Drm | Playability::Blocked);
    let primary = if blocked_or_drm {
        Err(CoreError::Unavailable(
            "track is blocked or DRM-protected".to_string(),
        ))
    } else {
        resolve_stream_for_track(ctx, track.id).await
    };

    if let Ok(ref info) = primary {
        if !info.snipped {
            return Ok(info.clone());
        }
    }

    let prefs = ctx.settings.get().prefs;
    if prefs.substitute && !prefs.no_substitute.contains(&track.id) {
        if let Ok(alternatives) = ctx.provider.get_alternatives(track.id, false).await {
            for alt in alternatives {
                if matches!(alt.playability, Playability::Drm | Playability::Blocked) {
                    continue;
                }
                if let Ok(alt_info) = resolve_stream_for_track(ctx, alt.id).await {
                    if !alt_info.snipped {
                        return Ok(alt_info);
                    }
                }
            }
        }
    }

    primary
}

async fn download_track_to_store(
    ctx: &OfflineDownloadContext,
    store: &OfflineStore,
    track: &Track,
    cancel_flag: &AtomicBool,
) -> Result<(String, String, u64), CoreError> {
    let info = resolve_download_stream(ctx, track).await?;
    if cancel_flag.load(Ordering::SeqCst) {
        return Err(CoreError::Other("cancelled".to_string()));
    }

    validate_http_url(&info.url)?;

    match info.protocol {
        StreamProtocol::Progressive => {
            download_progressive(&ctx.http, store.tracks_dir(), track.id, &info, cancel_flag).await
        }
        StreamProtocol::Hls => {
            download_hls(&ctx.http, store.tracks_dir(), track.id, &info, cancel_flag).await
        }
    }
}

fn validate_http_url(raw: &str) -> Result<Url, CoreError> {
    let parsed = Url::parse(raw)
        .map_err(|err| CoreError::Unavailable(format!("invalid stream URL: {err}")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(CoreError::Unavailable(
            "only HTTP(S) download URLs are supported".to_string(),
        ));
    }
    Ok(parsed)
}

fn part_path_for(tracks_dir: &Path, track_id: u64, ext: &str) -> (String, PathBuf, PathBuf) {
    let final_filename = format!("{track_id}.{ext}");
    let final_path = tracks_dir.join(&final_filename);
    let seq = PART_SEQ.fetch_add(1, Ordering::Relaxed);
    let part_filename = format!("{final_filename}.part-{}-{seq}", std::process::id());
    let part_path = tracks_dir.join(part_filename);
    (final_filename, part_path, final_path)
}

fn infer_progressive_ext(mime: &str, url: &str) -> &'static str {
    let lower = mime.to_ascii_lowercase();
    if lower.contains("mp4") || lower.contains("m4a") {
        "m4a"
    } else if lower.contains("aac") {
        "aac"
    } else if lower.contains("ogg") || lower.contains("opus") {
        "ogg"
    } else if lower.contains("flac") {
        "flac"
    } else if lower.contains("wav") {
        "wav"
    } else if lower.contains("mpeg") || lower.contains("mp3") {
        "mp3"
    } else {
        let path_lower = Url::parse(url)
            .map(|u| u.path().to_ascii_lowercase())
            .unwrap_or_default();
        if path_lower.ends_with(".m4a") {
            "m4a"
        } else if path_lower.ends_with(".aac") {
            "aac"
        } else if path_lower.ends_with(".ogg") || path_lower.ends_with(".opus") {
            "ogg"
        } else if path_lower.ends_with(".flac") {
            "flac"
        } else if path_lower.ends_with(".wav") {
            "wav"
        } else {
            "mp3"
        }
    }
}

async fn cleanup_part_file(file: &mut Option<tokio::fs::File>, part_path: &Path) {
    drop(file.take());
    let _ = tokio::fs::remove_file(part_path).await;
}

async fn download_progressive(
    http: &HttpClientFactory,
    tracks_dir: &Path,
    track_id: u64,
    info: &StreamInfo,
    cancel_flag: &AtomicBool,
) -> Result<(String, String, u64), CoreError> {
    let client = http.streaming_client().map_err(CoreError::from)?;
    let mut res = client
        .get(&info.url)
        .send()
        .await
        .map_err(|err| CoreError::Offline(format!("progressive download failed: {err}")))?
        .error_for_status()
        .map_err(|err| CoreError::Unavailable(format!("progressive HTTP error: {err}")))?;

    if let Some(len) = res.content_length() {
        if len > MAX_TRACK_BYTES {
            return Err(CoreError::Unavailable(
                "progressive stream exceeds 128 MiB limit".to_string(),
            ));
        }
    }

    let ext = infer_progressive_ext(&info.mime, &info.url);
    let mime = if info.mime.trim().is_empty() {
        "audio/mpeg".to_string()
    } else {
        info.mime.clone()
    };

    let (final_filename, part_path, final_path) = part_path_for(tracks_dir, track_id, ext);
    let created = tokio::fs::File::create(&part_path)
        .await
        .map_err(|err| CoreError::Other(err.to_string()))?;
    let mut file_opt = Some(created);
    let mut total_bytes: u64 = 0;

    while let Some(chunk) = res
        .chunk()
        .await
        .map_err(|err| CoreError::Offline(format!("stream read failed: {err}")))?
    {
        if cancel_flag.load(Ordering::SeqCst) {
            cleanup_part_file(&mut file_opt, &part_path).await;
            return Err(CoreError::Other("cancelled".to_string()));
        }
        let next_total = total_bytes
            .checked_add(chunk.len() as u64)
            .filter(|&n| n <= MAX_TRACK_BYTES);
        let Some(next) = next_total else {
            cleanup_part_file(&mut file_opt, &part_path).await;
            return Err(CoreError::Unavailable(
                "progressive stream exceeds 128 MiB limit".to_string(),
            ));
        };
        total_bytes = next;
        if let Some(ref mut file) = file_opt {
            if let Err(err) = file.write_all(&chunk).await {
                cleanup_part_file(&mut file_opt, &part_path).await;
                return Err(CoreError::Other(err.to_string()));
            }
        }
    }

    finalize_part_file(file_opt, &part_path, &final_path, total_bytes, cancel_flag).await?;

    Ok((final_filename, mime, total_bytes))
}

async fn fetch_hls_playlist(client: &reqwest::Client, url: &str) -> Result<HlsPlaylist, CoreError> {
    let _ = validate_http_url(url)?;
    let res = client
        .get(url)
        .send()
        .await
        .map_err(|err| CoreError::Offline(format!("HLS playlist fetch failed: {err}")))?
        .error_for_status()
        .map_err(|err| CoreError::Unavailable(format!("HLS playlist HTTP error: {err}")))?;
    let bytes = read_bounded_bytes(res, MAX_PLAYLIST_BYTES).await?;
    let text = String::from_utf8(bytes)
        .map_err(|err| CoreError::ApiChanged(format!("HLS playlist is not UTF-8: {err}")))?;
    parse_playlist(&text, url).map_err(|err| CoreError::ApiChanged(err.to_string()))
}

async fn read_bounded_bytes(
    mut res: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, CoreError> {
    if let Some(len) = res.content_length() {
        if len > max_bytes as u64 {
            return Err(CoreError::Unavailable(format!(
                "response exceeds maximum allowed size of {max_bytes} bytes"
            )));
        }
    }
    let mut out = Vec::new();
    while let Some(chunk) = res
        .chunk()
        .await
        .map_err(|err| CoreError::Offline(format!("stream read failed: {err}")))?
    {
        if out.len().saturating_add(chunk.len()) > max_bytes {
            return Err(CoreError::Unavailable(format!(
                "response exceeds maximum allowed size of {max_bytes} bytes"
            )));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

async fn stream_hls_resource(
    client: &reqwest::Client,
    uri: &str,
    byte_range: Option<&HlsByteRange>,
    next_offset: &mut u64,
    file_opt: &mut Option<tokio::fs::File>,
    total_bytes: &mut u64,
    cancel_flag: &AtomicBool,
) -> Result<(), CoreError> {
    let _ = validate_http_url(uri)?;
    let mut req = client.get(uri);
    let resolved_range = if let Some(br) = byte_range {
        let offset = br.offset.unwrap_or(*next_offset);
        *next_offset = offset.saturating_add(br.length);
        if br.length > 0 {
            let end = offset.saturating_add(br.length - 1);
            req = req.header(reqwest::header::RANGE, format!("bytes={offset}-{end}"));
        }
        Some((offset, br.length))
    } else {
        None
    };

    let mut res = req
        .send()
        .await
        .map_err(|err| CoreError::Offline(format!("HLS segment fetch failed: {err}")))?
        .error_for_status()
        .map_err(|err| CoreError::Unavailable(format!("HLS segment HTTP error: {err}")))?;

    let status = res.status();
    if let Some((offset, length)) = resolved_range {
        if status == reqwest::StatusCode::OK && length > 0 {
            let remaining =
                usize::try_from(MAX_TRACK_BYTES.saturating_sub(*total_bytes)).unwrap_or(usize::MAX);
            let full = read_bounded_bytes(res, remaining).await?;
            if cancel_flag.load(Ordering::SeqCst) {
                return Err(CoreError::Other("cancelled".to_string()));
            }
            let start = usize::try_from(offset).unwrap_or(usize::MAX);
            let len = usize::try_from(length).unwrap_or(0);
            let end = start.saturating_add(len).min(full.len());
            if start < end {
                let slice = &full[start..end];
                *total_bytes = total_bytes
                    .checked_add(slice.len() as u64)
                    .filter(|&n| n <= MAX_TRACK_BYTES)
                    .ok_or_else(|| {
                        CoreError::Unavailable("HLS stream exceeds 128 MiB limit".to_string())
                    })?;
                if let Some(file) = file_opt.as_mut() {
                    file.write_all(slice)
                        .await
                        .map_err(|err| CoreError::Other(err.to_string()))?;
                }
            }
            return Ok(());
        }
    }

    while let Some(chunk) = res
        .chunk()
        .await
        .map_err(|err| CoreError::Offline(format!("HLS segment read failed: {err}")))?
    {
        if cancel_flag.load(Ordering::SeqCst) {
            return Err(CoreError::Other("cancelled".to_string()));
        }
        *total_bytes = total_bytes
            .checked_add(chunk.len() as u64)
            .filter(|&n| n <= MAX_TRACK_BYTES)
            .ok_or_else(|| {
                CoreError::Unavailable("HLS stream exceeds 128 MiB limit".to_string())
            })?;
        if let Some(file) = file_opt.as_mut() {
            file.write_all(&chunk)
                .await
                .map_err(|err| CoreError::Other(err.to_string()))?;
        }
    }

    Ok(())
}

async fn download_hls(
    http: &HttpClientFactory,
    tracks_dir: &Path,
    track_id: u64,
    info: &StreamInfo,
    cancel_flag: &AtomicBool,
) -> Result<(String, String, u64), CoreError> {
    let meta_client = http.client().map_err(CoreError::from)?;
    let stream_client = http.streaming_client().map_err(CoreError::from)?;

    let playlist = fetch_hls_playlist(&meta_client, &info.url).await?;
    if cancel_flag.load(Ordering::SeqCst) {
        return Err(CoreError::Other("cancelled".to_string()));
    }

    let media = match playlist {
        HlsPlaylist::Media(media) => media,
        HlsPlaylist::Master(variants) => {
            let best = best_variant(&variants).ok_or_else(|| {
                CoreError::Unavailable("HLS master playlist has no variants".to_string())
            })?;
            match fetch_hls_playlist(&meta_client, &best.uri).await? {
                HlsPlaylist::Media(media) => media,
                HlsPlaylist::Master(_) => {
                    return Err(CoreError::ApiChanged(
                        "nested HLS master playlist is not supported".to_string(),
                    ));
                }
            }
        }
    };

    if cancel_flag.load(Ordering::SeqCst) {
        return Err(CoreError::Other("cancelled".to_string()));
    }

    let lower_mime = info.mime.to_ascii_lowercase();
    let (ext, mime) =
        if media.init_segment.is_some() || lower_mime.contains("mp4") || lower_mime.contains("aac")
        {
            ("m4a", "audio/mp4")
        } else {
            ("mp3", "audio/mpeg")
        };

    let (final_filename, part_path, final_path) = part_path_for(tracks_dir, track_id, ext);
    let created = tokio::fs::File::create(&part_path)
        .await
        .map_err(|err| CoreError::Other(err.to_string()))?;
    let mut file_opt = Some(created);
    let mut total_bytes: u64 = 0;

    if let Some(ref init) = media.init_segment {
        let mut init_offset = 0_u64;
        if let Err(err) = stream_hls_resource(
            &stream_client,
            &init.uri,
            init.byte_range.as_ref(),
            &mut init_offset,
            &mut file_opt,
            &mut total_bytes,
            cancel_flag,
        )
        .await
        {
            cleanup_part_file(&mut file_opt, &part_path).await;
            return Err(err);
        }
    }

    let mut seg_offset = 0_u64;
    for seg in &media.segments {
        if cancel_flag.load(Ordering::SeqCst) {
            cleanup_part_file(&mut file_opt, &part_path).await;
            return Err(CoreError::Other("cancelled".to_string()));
        }
        if let Err(err) = stream_hls_resource(
            &stream_client,
            &seg.uri,
            seg.byte_range.as_ref(),
            &mut seg_offset,
            &mut file_opt,
            &mut total_bytes,
            cancel_flag,
        )
        .await
        {
            cleanup_part_file(&mut file_opt, &part_path).await;
            return Err(err);
        }
    }

    finalize_part_file(file_opt, &part_path, &final_path, total_bytes, cancel_flag).await?;

    Ok((final_filename, mime.to_string(), total_bytes))
}

async fn finalize_part_file(
    mut file_opt: Option<tokio::fs::File>,
    part_path: &Path,
    final_path: &Path,
    total_bytes: u64,
    cancel_flag: &AtomicBool,
) -> Result<(), CoreError> {
    if total_bytes == 0 {
        cleanup_part_file(&mut file_opt, part_path).await;
        return Err(CoreError::Unavailable(
            "downloaded audio stream was empty".to_string(),
        ));
    }
    if cancel_flag.load(Ordering::SeqCst) {
        cleanup_part_file(&mut file_opt, part_path).await;
        return Err(CoreError::Other("cancelled".to_string()));
    }
    if let Some(mut file) = file_opt.take() {
        if let Err(err) = file.flush().await {
            let _ = tokio::fs::remove_file(part_path).await;
            return Err(CoreError::Other(err.to_string()));
        }
        if let Err(err) = file.sync_all().await {
            let _ = tokio::fs::remove_file(part_path).await;
            return Err(CoreError::Other(err.to_string()));
        }
    }
    if cancel_flag.load(Ordering::SeqCst) {
        let _ = tokio::fs::remove_file(part_path).await;
        return Err(CoreError::Other("cancelled".to_string()));
    }
    if let Err(err) = tokio::fs::rename(part_path, final_path).await {
        let _ = tokio::fs::remove_file(part_path).await;
        return Err(CoreError::Other(err.to_string()));
    }
    Ok(())
}
