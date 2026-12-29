//! Background offline playlist download manager supporting progressive MP3 and HLS fMP4/MP3.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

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
const COVER_REPAIR_CONCURRENCY: usize = 4;
const COVER_REPAIR_MAX_ATTEMPTS: usize = 3;
const COVER_REPAIR_INITIAL_BACKOFF: Duration = Duration::from_millis(250);
const COVER_REPAIR_MAX_BACKOFF: Duration = Duration::from_secs(2);
const MAX_COVER_BYTES: usize = 2 * 1024 * 1024;
const MAX_TRACK_BYTES: u64 = 128 * 1024 * 1024;
const MAX_PLAYLIST_BYTES: usize = 2 * 1024 * 1024;

static PART_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy)]
struct CoverRepairConfig {
    concurrency: usize,
    max_attempts: usize,
    initial_backoff: Duration,
    max_backoff: Duration,
}

impl Default for CoverRepairConfig {
    fn default() -> Self {
        Self {
            concurrency: COVER_REPAIR_CONCURRENCY,
            max_attempts: COVER_REPAIR_MAX_ATTEMPTS,
            initial_backoff: COVER_REPAIR_INITIAL_BACKOFF,
            max_backoff: COVER_REPAIR_MAX_BACKOFF,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CoverFetchError {
    Transient,
    Permanent,
}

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

struct PlaylistRun {
    run_id: u64,
    cancel_flag: Arc<AtomicBool>,
    active_track_id: Option<u64>,
    task: Option<JoinHandle<()>>,
}

#[derive(Default)]
struct ActiveDownloadState {
    runs: HashMap<String, PlaylistRun>,
    // Track IDs map to the set of active run IDs so cancelling or finishing one run never clears
    // an active track owned by a newer run or another playlist sharing that track.
    active_tracks: HashMap<u64, HashSet<u64>>,
}

impl ActiveDownloadState {
    fn is_owner(&self, playlist_id: &str, run_id: u64) -> bool {
        self.runs
            .get(playlist_id)
            .is_some_and(|run| run.run_id == run_id && !run.cancel_flag.load(Ordering::SeqCst))
    }

    fn active_by_playlist(&self) -> HashMap<String, Option<u64>> {
        self.runs
            .iter()
            .map(|(id, run)| (id.clone(), run.active_track_id))
            .collect()
    }

    fn active_track_ids(&self) -> Vec<u64> {
        self.active_tracks.keys().copied().collect()
    }

    fn add_active_track(&mut self, track_id: u64, run_id: u64) {
        self.active_tracks
            .entry(track_id)
            .or_default()
            .insert(run_id);
    }

    fn remove_active_track(&mut self, track_id: u64, run_id: u64) {
        if let Some(owners) = self.active_tracks.get_mut(&track_id) {
            owners.remove(&run_id);
            if owners.is_empty() {
                self.active_tracks.remove(&track_id);
            }
        }
    }

    fn remove_run_from_active_tracks(&mut self, run_id: u64) {
        self.active_tracks.retain(|_, owners| {
            owners.remove(&run_id);
            !owners.is_empty()
        });
    }
}

/// Coordinates concurrent offline playlist downloads with cancellation, substitute fallback, and
/// progress event emission.
pub struct OfflineDownloadManager {
    store: Arc<OfflineStore>,
    events_tx: broadcast::Sender<RuntimeEvent>,
    state: Arc<Mutex<ActiveDownloadState>>,
    next_run_id: AtomicU64,
}

impl OfflineDownloadManager {
    /// Creates a new [`OfflineDownloadManager`] backed by `store` and broadcasting on `events_tx`.
    #[must_use]
    pub fn new(store: Arc<OfflineStore>, events_tx: broadcast::Sender<RuntimeEvent>) -> Self {
        Self {
            store,
            events_tx,
            state: Arc::new(Mutex::new(ActiveDownloadState::default())),
            next_run_id: AtomicU64::new(1),
        }
    }

    /// Returns the current [`OfflineOverview`] merged with active download state.
    #[must_use]
    pub fn overview(&self) -> OfflineOverview {
        let (active_by_playlist, active_tracks) = {
            let guard = lock_unpoison(&self.state);
            (guard.active_by_playlist(), guard.active_track_ids())
        };
        self.store.overview(&active_by_playlist, &active_tracks)
    }

    /// Maps original artwork URLs to local files. A repair pass backfills missing covers with
    /// bounded concurrency and exponential backoff without touching audio or blocking first paint.
    pub async fn covers(
        &self,
        http: &HttpClientFactory,
        repair: bool,
    ) -> HashMap<String, Option<PathBuf>> {
        let Ok(client) = http.client() else {
            return self
                .covers_with(repair, CoverRepairConfig::default(), |_url| async {
                    Err(CoverFetchError::Permanent)
                })
                .await;
        };
        self.covers_with(repair, CoverRepairConfig::default(), move |url| {
            let client = client.clone();
            async move { cover_bytes(&client, &url).await }
        })
        .await
    }

    async fn covers_with<F, Fut>(
        &self,
        repair: bool,
        config: CoverRepairConfig,
        fetch: F,
    ) -> HashMap<String, Option<PathBuf>>
    where
        F: Fn(String) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Vec<u8>, CoverFetchError>> + Send,
    {
        let mut files = HashMap::new();
        let mut missing = Vec::new();
        for track in self.store.all_downloaded_tracks() {
            let Some(url) = track.artwork_url.as_deref() else {
                continue;
            };
            if !allowed_cover(url) {
                continue;
            }
            let url = url.to_owned();
            let path = self.store.cover_path(track.id);
            if path.is_some() || !files.contains_key(&url) {
                files.insert(url.clone(), path.clone());
            }
            if repair && path.is_none() {
                missing.push((track, url));
            }
        }

        if repair && !missing.is_empty() {
            let semaphore = Arc::new(Semaphore::new(config.concurrency.max(1)));
            let fetch = Arc::new(fetch);
            let mut join_set = JoinSet::new();
            for (track, url) in missing {
                let semaphore = Arc::clone(&semaphore);
                let store = Arc::clone(&self.store);
                let fetch = Arc::clone(&fetch);
                join_set.spawn(async move {
                    let Ok(_permit) = semaphore.acquire_owned().await else {
                        return (url, None);
                    };
                    let _ = cache_cover_with(&store, &track, config, None, fetch.as_ref()).await;
                    let path = store.cover_path(track.id);
                    (url, path)
                });
            }
            while let Some(res) = join_set.join_next().await {
                if let Ok((url, path)) = res {
                    if path.is_some() || !files.contains_key(&url) {
                        files.insert(url, path);
                    }
                }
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
        let (run_id, cancel_flag) = {
            let mut guard = lock_unpoison(&self.state);
            if guard.runs.contains_key(&playlist_id) {
                drop(guard);
                return Ok(self.overview());
            }
            let run_id = self.next_run_id.fetch_add(1, Ordering::Relaxed);
            let flag = Arc::new(AtomicBool::new(false));
            guard.runs.insert(
                playlist_id.clone(),
                PlaylistRun {
                    run_id,
                    cancel_flag: Arc::clone(&flag),
                    active_track_id: None,
                    task: None,
                },
            );
            (run_id, flag)
        };

        let snapshot = load_playlist_snapshot(ctx, &playlist_id).await;
        let (playlist, tracks) = match snapshot {
            Ok(pair) => pair,
            Err(err) => {
                let mut guard = lock_unpoison(&self.state);
                if guard
                    .runs
                    .get(&playlist_id)
                    .is_some_and(|run| run.run_id == run_id)
                {
                    guard.runs.remove(&playlist_id);
                }
                return Err(err);
            }
        };

        let pending_tracks = {
            let mut guard = lock_unpoison(&self.state);
            if !guard.is_owner(&playlist_id, run_id) {
                if guard
                    .runs
                    .get(&playlist_id)
                    .is_some_and(|run| run.run_id == run_id)
                {
                    guard.runs.remove(&playlist_id);
                }
                drop(guard);
                return Ok(self.overview());
            }

            let _ = self.store.upsert_playlist_start(playlist, tracks.clone());

            let mut seen_ids = HashSet::new();
            let pending: Vec<Track> = tracks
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

            if pending.is_empty() {
                guard.runs.remove(&playlist_id);
                drop(guard);
                self.emit_overview();
                return Ok(self.overview());
            }
            pending
        };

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
                run_id,
                tracks,
                pending_tracks,
                cancel_flag,
            )
            .await;
        });

        {
            let mut guard = lock_unpoison(&self.state);
            if let Some(run) = guard
                .runs
                .get_mut(&playlist_id)
                .filter(|run| run.run_id == run_id && !run.cancel_flag.load(Ordering::SeqCst))
            {
                run.task = Some(handle);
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
            if let Some(run) = guard.runs.remove(playlist_id) {
                run.cancel_flag.store(true, Ordering::SeqCst);
                guard.remove_run_from_active_tracks(run.run_id);
            }
            let _ = self.store.remove_playlist(playlist_id);
        }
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
            for (_, run) in guard.runs.drain() {
                run.cancel_flag.store(true, Ordering::SeqCst);
            }
            guard.active_tracks.clear();
            let _ = self.store.clear_all();
        }
        self.emit_overview();
        self.overview()
    }

    /// Signals cancellation to active downloads and aborts spawned background tasks.
    pub async fn shutdown(&self) {
        let handles: Vec<JoinHandle<()>> = {
            let mut guard = lock_unpoison(&self.state);
            guard.active_tracks.clear();
            guard
                .runs
                .drain()
                .filter_map(|(_, run)| {
                    run.cancel_flag.store(true, Ordering::SeqCst);
                    run.task
                })
                .collect()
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
        (guard.active_by_playlist(), guard.active_track_ids())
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
    run_id: u64,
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
            {
                let guard = lock_unpoison(&state);
                if !guard.is_owner(&playlist_id, run_id) {
                    return;
                }
            }

            // Another concurrent playlist may have finished caching this track while waiting.
            if !store.has_valid_track(track.id) {
                {
                    let mut guard = lock_unpoison(&state);
                    if !guard.is_owner(&playlist_id, run_id) {
                        return;
                    }
                    guard.add_active_track(track.id, run_id);
                    if let Some(run) = guard.runs.get_mut(&playlist_id) {
                        run.active_track_id = Some(track.id);
                    }
                }
                emit_overview_with(&store, &state, &events_tx);

                let dl_res = download_track_to_store(&ctx, &store, &track, &cancel_flag).await;

                let (still_owner, orphan_filename) = {
                    let mut guard = lock_unpoison(&state);
                    guard.remove_active_track(track.id, run_id);
                    if let Some(run) = guard
                        .runs
                        .get_mut(&playlist_id)
                        .filter(|r| r.run_id == run_id && r.active_track_id == Some(track.id))
                    {
                        run.active_track_id = None;
                    }
                    if !guard.is_owner(&playlist_id, run_id) {
                        let other_active = guard.active_tracks.contains_key(&track.id);
                        let orphan = match dl_res {
                            Ok((filename, _, _))
                                if !other_active && !store.has_valid_track(track.id) =>
                            {
                                Some(filename)
                            }
                            _ => None,
                        };
                        (false, orphan)
                    } else {
                        match dl_res {
                            Ok((filename, mime, bytes)) => {
                                if store.is_playlist_present(&playlist_id) {
                                    store.record_track_downloaded(track.id, filename, mime, bytes);
                                    (true, None)
                                } else {
                                    let other_active = guard.active_tracks.contains_key(&track.id);
                                    let orphan = (!other_active && !store.has_valid_track(track.id))
                                        .then_some(filename);
                                    (false, orphan)
                                }
                            }
                            Err(err) => {
                                tracing::debug!(track_id = track.id, %err, "offline track download failed");
                                lock_unpoison(&failed_ids).insert(track.id);
                                (true, None)
                            }
                        }
                    }
                };
                if let Some(filename) = orphan_filename {
                    let _ = tokio::fs::remove_file(store.tracks_dir().join(filename)).await;
                }
                if !still_owner {
                    return;
                }
            }

            let should_fetch_cover = {
                let guard = lock_unpoison(&state);
                guard.is_owner(&playlist_id, run_id) && store.has_valid_track(track.id)
            };
            if should_fetch_cover {
                // Artwork is optional. A CDN error must never turn playable audio into a failed download.
                cache_cover(&ctx.http, &store, &track, Some(&cancel_flag)).await;
            }

            let updated = {
                let guard = lock_unpoison(&state);
                if guard.is_owner(&playlist_id, run_id) && store.is_playlist_present(&playlist_id) {
                    let failed_snapshot = lock_unpoison(&failed_ids).clone();
                    let (completed, failed) = compute_counts(&tracks, &store, &failed_snapshot);
                    store.update_playlist_progress(
                        &playlist_id,
                        OfflinePlaylistState::Downloading,
                        completed,
                        failed,
                    );
                    true
                } else {
                    false
                }
            };
            if updated {
                emit_overview_with(&store, &state, &events_tx);
            }
        });
    }

    while join_set.join_next().await.is_some() {}

    let finalized = {
        let mut guard = lock_unpoison(&state);
        guard.remove_run_from_active_tracks(run_id);
        let is_owner = guard.is_owner(&playlist_id, run_id);
        if guard
            .runs
            .get(&playlist_id)
            .is_some_and(|r| r.run_id == run_id)
        {
            guard.runs.remove(&playlist_id);
        }
        if is_owner && store.is_playlist_present(&playlist_id) {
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
            true
        } else {
            false
        }
    };
    if finalized {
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

fn classify_cover_status(status: reqwest::StatusCode) -> CoverFetchError {
    if status == reqwest::StatusCode::TOO_MANY_REQUESTS
        || status == reqwest::StatusCode::REQUEST_TIMEOUT
        || status.is_server_error()
    {
        CoverFetchError::Transient
    } else {
        CoverFetchError::Permanent
    }
}

async fn cover_bytes(client: &reqwest::Client, url: &str) -> Result<Vec<u8>, CoverFetchError> {
    let response = client
        .get(url)
        .timeout(Duration::from_secs(7))
        .send()
        .await
        .map_err(|_| CoverFetchError::Transient)?;
    let status = response.status();
    if !status.is_success() {
        return Err(classify_cover_status(status));
    }
    if !allowed_cover(response.url().as_str()) {
        return Err(CoverFetchError::Permanent);
    }
    read_bounded_bytes(response, MAX_COVER_BYTES)
        .await
        .map_err(|err| match err {
            CoreError::Offline(_) => CoverFetchError::Transient,
            _ => CoverFetchError::Permanent,
        })
}

async fn fetch_url_with_backoff<F, Fut>(
    url: &str,
    config: CoverRepairConfig,
    cancel_flag: Option<&AtomicBool>,
    fetch: &F,
) -> Result<Vec<u8>, CoverFetchError>
where
    F: Fn(String) -> Fut,
    Fut: Future<Output = Result<Vec<u8>, CoverFetchError>>,
{
    let mut backoff = config.initial_backoff;
    let attempts = config.max_attempts.max(1);
    for attempt in 0..attempts {
        if cancel_flag.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
            return Err(CoverFetchError::Permanent);
        }
        match fetch(url.to_owned()).await {
            Ok(bytes) => return Ok(bytes),
            Err(CoverFetchError::Permanent) => return Err(CoverFetchError::Permanent),
            Err(CoverFetchError::Transient) => {
                if attempt + 1 < attempts {
                    if !backoff.is_zero() {
                        tokio::time::sleep(backoff).await;
                    }
                    backoff = backoff.saturating_mul(2).min(config.max_backoff);
                }
            }
        }
    }
    Err(CoverFetchError::Transient)
}

async fn cache_cover_with<F, Fut>(
    store: &OfflineStore,
    track: &Track,
    config: CoverRepairConfig,
    cancel_flag: Option<&AtomicBool>,
    fetch: &F,
) -> bool
where
    F: Fn(String) -> Fut,
    Fut: Future<Output = Result<Vec<u8>, CoverFetchError>>,
{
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
    let large = url.replace("-large.", "-t500x500.");
    if let Ok(bytes) = fetch_url_with_backoff(&large, config, cancel_flag, fetch).await {
        if store.save_cover(track.id, &bytes) {
            return true;
        }
    }
    if cancel_flag.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
        return false;
    }
    if large != url {
        if let Ok(bytes) = fetch_url_with_backoff(url, config, cancel_flag, fetch).await {
            return store.save_cover(track.id, &bytes);
        }
    }
    false
}

async fn cache_cover(
    http: &HttpClientFactory,
    store: &OfflineStore,
    track: &Track,
    cancel_flag: Option<&AtomicBool>,
) -> bool {
    let Ok(client) = http.client() else {
        return false;
    };
    let config = CoverRepairConfig {
        concurrency: 1,
        max_attempts: 2,
        initial_backoff: Duration::from_millis(150),
        max_backoff: Duration::from_millis(300),
    };
    cache_cover_with(store, track, config, cancel_flag, &|url| {
        let client = client.clone();
        async move { cover_bytes(&client, &url).await }
    })
    .await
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

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::atomic::AtomicUsize;

    use async_trait::async_trait;
    use tempfile::tempdir;
    use tokio::io::AsyncReadExt;
    use tokio::net::TcpListener;
    use tokio::sync::oneshot;
    use uniplayer_core::SearchPage;
    use uniplayer_library::{LocalLikesStore, LocalTracksStore, WithLocalLikes, WithLocalTracks};
    use uniplayer_net::BuiltinProxyConfig;
    use uniplayer_types::{
        Page, PlaylistRelation, ProxyMode, ProxySettings, QueueSource, Resolved, SearchKind,
        TrackDetails, User, UserIdOrMe, UserRef,
    };

    use super::*;
    use crate::runtime::DynProvider;

    fn sample_user() -> UserRef {
        UserRef {
            id: 1,
            username: "Artist".to_string(),
            permalink_url: "https://soundcloud.com/artist".to_string(),
        }
    }

    fn sample_track(id: u64, title: &str, artwork_url: Option<&str>) -> Track {
        Track {
            id,
            title: title.to_string(),
            artist: "Artist".to_string(),
            user: sample_user(),
            duration_ms: 180_000,
            artwork_url: artwork_url.map(str::to_string),
            waveform_url: None,
            permalink_url: format!("https://soundcloud.com/artist/track-{id}"),
            playability: Playability::Ok,
            genre: None,
            tags: None,
            plays: None,
            likes: None,
        }
    }

    fn sample_playlist(id: &str, title: &str, track_count: u64) -> Playlist {
        Playlist {
            id: id.to_string(),
            title: title.to_string(),
            user: sample_user(),
            artwork_url: None,
            track_count,
            duration_ms: track_count * 180_000,
            permalink_url: format!("https://soundcloud.com/artist/sets/{id}"),
            is_album: false,
            relation: Some(PlaylistRelation::Liked),
            release_date: None,
            genre: None,
        }
    }

    struct DelayedStep<T> {
        entered: Option<oneshot::Sender<()>>,
        release: Option<oneshot::Receiver<()>>,
        result: Result<T, CoreError>,
    }

    impl<T> DelayedStep<T> {
        fn immediate(result: Result<T, CoreError>) -> Self {
            Self {
                entered: None,
                release: None,
                result,
            }
        }

        fn gated(
            result: Result<T, CoreError>,
        ) -> (Self, oneshot::Receiver<()>, oneshot::Sender<()>) {
            let (entered_tx, entered_rx) = oneshot::channel();
            let (release_tx, release_rx) = oneshot::channel();
            let step = Self {
                entered: Some(entered_tx),
                release: Some(release_rx),
                result,
            };
            (step, entered_rx, release_tx)
        }
    }

    #[derive(Default)]
    struct MockOfflineProvider {
        playlists: Mutex<HashMap<String, Playlist>>,
        playlist_tracks_steps: Mutex<HashMap<String, VecDeque<DelayedStep<Vec<Track>>>>>,
        stream_steps: Mutex<HashMap<u64, VecDeque<DelayedStep<StreamInfo>>>>,
    }

    impl MockOfflineProvider {
        fn set_playlist(&self, playlist: Playlist) {
            self.playlists
                .lock()
                .unwrap()
                .insert(playlist.id.clone(), playlist);
        }

        fn push_playlist_tracks_step(&self, playlist_id: &str, step: DelayedStep<Vec<Track>>) {
            self.playlist_tracks_steps
                .lock()
                .unwrap()
                .entry(playlist_id.to_string())
                .or_default()
                .push_back(step);
        }

        fn push_stream_step(&self, track_id: u64, step: DelayedStep<StreamInfo>) {
            self.stream_steps
                .lock()
                .unwrap()
                .entry(track_id)
                .or_default()
                .push_back(step);
        }
    }

    #[async_trait]
    impl MusicProvider for MockOfflineProvider {
        async fn get_me(&self) -> Result<Option<User>, CoreError> {
            Err(CoreError::Offline("offline".into()))
        }
        async fn get_likes(&self, _cursor: Option<&str>) -> Result<Page<Track>, CoreError> {
            Err(CoreError::Offline("offline".into()))
        }
        async fn get_playlists(&self, _cursor: Option<&str>) -> Result<Page<Playlist>, CoreError> {
            Err(CoreError::Offline("offline".into()))
        }
        async fn get_playlist(&self, id: &str) -> Result<Playlist, CoreError> {
            self.playlists
                .lock()
                .unwrap()
                .get(id)
                .cloned()
                .ok_or_else(|| CoreError::Offline("offline".into()))
        }
        async fn get_playlist_tracks(
            &self,
            id: &str,
            _cursor: Option<&str>,
        ) -> Result<Page<Track>, CoreError> {
            let step = self
                .playlist_tracks_steps
                .lock()
                .unwrap()
                .get_mut(id)
                .and_then(VecDeque::pop_front);
            let Some(step) = step else {
                return Err(CoreError::Offline("offline".into()));
            };
            if let Some(entered) = step.entered {
                let _ = entered.send(());
            }
            if let Some(release) = step.release {
                let _ = release.await;
            }
            step.result.map(|items| Page { items, next: None })
        }
        async fn get_user(&self, _id: u64) -> Result<User, CoreError> {
            Err(CoreError::Offline("offline".into()))
        }
        async fn get_user_likes(
            &self,
            _user_id: u64,
            _cursor: Option<&str>,
        ) -> Result<Page<Track>, CoreError> {
            Err(CoreError::Offline("offline".into()))
        }
        async fn get_user_tracks(
            &self,
            _user_id: u64,
            _cursor: Option<&str>,
        ) -> Result<Page<Track>, CoreError> {
            Err(CoreError::Offline("offline".into()))
        }
        async fn get_feed(&self, _cursor: Option<&str>) -> Result<Page<Track>, CoreError> {
            Err(CoreError::Offline("offline".into()))
        }
        async fn get_user_playlists(
            &self,
            _user_id: u64,
            _cursor: Option<&str>,
        ) -> Result<Page<Playlist>, CoreError> {
            Err(CoreError::Offline("offline".into()))
        }
        async fn get_followings(
            &self,
            _user_id: UserIdOrMe,
            _cursor: Option<&str>,
        ) -> Result<Page<User>, CoreError> {
            Err(CoreError::Offline("offline".into()))
        }
        async fn resolve(&self, _url: &str) -> Result<Resolved, CoreError> {
            Err(CoreError::Offline("offline".into()))
        }
        async fn get_tracks(&self, _ids: &[u64]) -> Result<Vec<Track>, CoreError> {
            Err(CoreError::Offline("offline".into()))
        }
        async fn get_source_ids(&self, _source: &QueueSource) -> Result<Vec<u64>, CoreError> {
            Err(CoreError::Offline("offline".into()))
        }
        async fn get_track_details(&self, _track_id: u64) -> Result<TrackDetails, CoreError> {
            Err(CoreError::Offline("offline".into()))
        }
        async fn get_alternatives(
            &self,
            _track_id: u64,
            _deep: bool,
        ) -> Result<Vec<Track>, CoreError> {
            Ok(Vec::new())
        }
        async fn get_related(&self, _track_id: u64) -> Result<Vec<Track>, CoreError> {
            Err(CoreError::Offline("offline".into()))
        }
        async fn search(
            &self,
            _query: &str,
            _kind: SearchKind,
            _cursor: Option<&str>,
        ) -> Result<SearchPage, CoreError> {
            Err(CoreError::Offline("offline".into()))
        }
        async fn search_suggestions(&self, _query: &str) -> Result<Vec<String>, CoreError> {
            Err(CoreError::Offline("offline".into()))
        }
        async fn get_stream_url(&self, track_id: u64) -> Result<StreamInfo, CoreError> {
            let step = self
                .stream_steps
                .lock()
                .unwrap()
                .get_mut(&track_id)
                .and_then(VecDeque::pop_front);
            let Some(step) = step else {
                return Err(CoreError::Offline("offline".into()));
            };
            if let Some(entered) = step.entered {
                let _ = entered.send(());
            }
            if let Some(release) = step.release {
                let _ = release.await;
            }
            step.result
        }
        async fn get_waveform(&self, _url: &str) -> Result<Vec<f32>, CoreError> {
            Err(CoreError::Offline("offline".into()))
        }
        async fn get_liked_ids(&self, _refresh: bool) -> Result<Vec<u64>, CoreError> {
            Err(CoreError::Offline("offline".into()))
        }
        async fn like(&self, _track_id: u64) -> Result<(), CoreError> {
            Err(CoreError::Offline("offline".into()))
        }
        async fn unlike(&self, _track_id: u64) -> Result<(), CoreError> {
            Err(CoreError::Offline("offline".into()))
        }
    }

    async fn offline_test_http() -> Arc<HttpClientFactory> {
        // Bind and immediately drop a local listener so any *.sndcdn.com cover request fails
        // deterministically in <1 ms without DNS or real network access, while 127.0.0.1 audio
        // servers stay directly reachable.
        let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed_port = closed.local_addr().unwrap().port();
        drop(closed);
        let http = HttpClientFactory::new(Some(BuiltinProxyConfig {
            url: format!("http://127.0.0.1:{closed_port}"),
            username: String::new(),
            password: String::new(),
        }));
        http.apply_settings(
            ProxySettings {
                mode: ProxyMode::Builtin,
                ..Default::default()
            },
            None,
        )
        .unwrap();
        Arc::new(http)
    }

    async fn spawn_audio_server(payload: &'static [u8]) -> (String, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    let _ = socket.read(&mut buf).await;
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: audio/mpeg\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        payload.len()
                    );
                    let _ = socket.write_all(header.as_bytes()).await;
                    let _ = socket.write_all(payload).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        (format!("http://{addr}/audio.mp3"), handle)
    }

    fn build_harness(
        dir: &Path,
        provider_impl: Arc<dyn MusicProvider>,
        http: Arc<HttpClientFactory>,
    ) -> (
        Arc<OfflineStore>,
        Arc<OfflineDownloadManager>,
        OfflineDownloadContext,
        broadcast::Receiver<RuntimeEvent>,
    ) {
        let store = Arc::new(OfflineStore::open(dir.join("offline")));
        let (events_tx, events_rx) = broadcast::channel(64);
        let manager = Arc::new(OfflineDownloadManager::new(Arc::clone(&store), events_tx));
        let local_tracks = Arc::new(LocalTracksStore::new(dir.to_path_buf()));
        let local_likes = Arc::new(LocalLikesStore::new(dir.join("local-likes.json")));
        let local_playlists = Arc::new(LocalPlaylistsStore::new(dir.join("local-playlists.json")));
        let with_tracks = WithLocalTracks::new(DynProvider(provider_impl), (*local_tracks).clone());
        let layered = Arc::new(WithLocalLikes::new(
            with_tracks,
            (*local_likes).clone(),
            || false,
        ));
        let settings = Arc::new(JsonFile::new(
            dir.join("settings.json"),
            RendererState::default(),
        ));
        let ctx = OfflineDownloadContext {
            provider: layered,
            web_provider: None,
            local_playlists,
            settings,
            http,
        };
        (store, manager, ctx, events_rx)
    }

    async fn wait_for_valid_track(store: &OfflineStore, track_id: u64) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while !store.has_valid_track(track_id) {
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for track {track_id} to be recorded"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn wait_for_playlist_state(
        manager: &OfflineDownloadManager,
        playlist_id: &str,
        expected: OfflinePlaylistState,
    ) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(pl) = manager
                .overview()
                .playlists
                .into_iter()
                .find(|p| p.playlist_id == playlist_id)
            {
                if pl.status == expected {
                    return;
                }
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for playlist {playlist_id} to reach {expected:?}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[tokio::test]
    async fn cancel_and_immediate_redownload_ignores_delayed_first_run_success() {
        let dir = tempdir().unwrap();
        let http = offline_test_http().await;
        let (audio_url, server_handle) = spawn_audio_server(b"mp3-audio-payload").await;
        let provider = Arc::new(MockOfflineProvider::default());
        provider.set_playlist(sample_playlist("pl-1", "Race Playlist", 1));

        let stale_track = sample_track(101, "Stale Run 1 Track", None);
        let fresh_track = sample_track(202, "Fresh Run 2 Track", None);

        let (step1_snapshot, run1_entered, run1_release) =
            DelayedStep::gated(Ok(vec![stale_track]));
        provider.push_playlist_tracks_step("pl-1", step1_snapshot);
        provider.push_playlist_tracks_step("pl-1", DelayedStep::immediate(Ok(vec![fresh_track])));

        let (step2_stream, run2_stream_entered, run2_stream_release) =
            DelayedStep::gated(Ok(StreamInfo {
                url: audio_url,
                protocol: StreamProtocol::Progressive,
                mime: "audio/mpeg".into(),
                snipped: false,
            }));
        provider.push_stream_step(202, step2_stream);

        let (store, manager, ctx, _rx) = build_harness(dir.path(), provider, http);

        let m1 = Arc::clone(&manager);
        let c1 = ctx.clone();
        let run1_handle = tokio::spawn(async move { m1.start_playlist(&c1, "pl-1".into()).await });

        run1_entered.await.unwrap();
        let after_cancel = manager.cancel_playlist("pl-1");
        assert!(after_cancel.playlists.is_empty());

        let after_restart = manager.start_playlist(&ctx, "pl-1".into()).await.unwrap();
        assert_eq!(after_restart.playlists.len(), 1);
        assert_eq!(
            after_restart.playlists[0].status,
            OfflinePlaylistState::Downloading
        );

        run2_stream_entered.await.unwrap();
        // Release run 1's snapshot only after run 2 has already started downloading track 202.
        let _ = run1_release.send(());
        let _ = run1_handle.await.unwrap();

        let mid_ov = manager.overview();
        assert_eq!(mid_ov.playlists.len(), 1);
        assert_eq!(
            mid_ov.playlists[0].status,
            OfflinePlaylistState::Downloading
        );
        assert_eq!(mid_ov.playlists[0].active_track_id, Some(202));
        assert_eq!(mid_ov.active_track_ids, vec![202]);
        assert_eq!(
            store.get_playlist_track_ids("pl-1").as_deref(),
            Some(&[202][..])
        );

        let _ = run2_stream_release.send(());
        wait_for_playlist_state(&manager, "pl-1", OfflinePlaylistState::Downloaded).await;

        assert!(store.has_valid_track(202));
        assert!(!store.has_valid_track(101));

        manager.shutdown().await;
        server_handle.abort();
    }

    #[tokio::test]
    async fn cancel_and_immediate_redownload_ignores_delayed_first_run_error_and_allows_cancelling_new_run()
     {
        let dir = tempdir().unwrap();
        let http = offline_test_http().await;
        let (audio_url, server_handle) = spawn_audio_server(b"mp3-audio-payload").await;
        let provider = Arc::new(MockOfflineProvider::default());
        provider.set_playlist(sample_playlist("pl-err", "Error Race Playlist", 1));

        let fresh_track = sample_track(303, "Fresh Track", None);
        let (step1_snapshot, run1_entered, run1_release) =
            DelayedStep::gated(Err(CoreError::Offline("timed out fetching list".into())));
        provider.push_playlist_tracks_step("pl-err", step1_snapshot);
        provider.push_playlist_tracks_step("pl-err", DelayedStep::immediate(Ok(vec![fresh_track])));

        let (step2_stream, run2_stream_entered, run2_stream_release) =
            DelayedStep::gated(Ok(StreamInfo {
                url: audio_url,
                protocol: StreamProtocol::Progressive,
                mime: "audio/mpeg".into(),
                snipped: false,
            }));
        provider.push_stream_step(303, step2_stream);

        let (store, manager, ctx, _rx) = build_harness(dir.path(), provider, http);

        let m1 = Arc::clone(&manager);
        let c1 = ctx.clone();
        let run1_handle =
            tokio::spawn(async move { m1.start_playlist(&c1, "pl-err".into()).await });

        run1_entered.await.unwrap();
        let _ = manager.cancel_playlist("pl-err");
        let _ = manager.start_playlist(&ctx, "pl-err".into()).await.unwrap();
        run2_stream_entered.await.unwrap();

        // First run fails while fetching the playlist track list AFTER run 2 has started.
        let _ = run1_release.send(());
        let run1_res = run1_handle.await.unwrap();
        assert!(run1_res.is_err());

        // Run 2's active state and cancel flag must still be intact.
        let mid_ov = manager.overview();
        assert_eq!(mid_ov.playlists.len(), 1);
        assert_eq!(mid_ov.playlists[0].active_track_id, Some(303));
        assert_eq!(mid_ov.active_track_ids, vec![303]);

        // Cancelling the new run must still work cleanly.
        let cancelled_ov = manager.cancel_playlist("pl-err");
        assert!(cancelled_ov.playlists.is_empty());
        assert!(cancelled_ov.active_track_ids.is_empty());

        let _ = run2_stream_release.send(());
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!store.is_playlist_present("pl-err"));
        assert!(!store.has_valid_track(303));

        manager.shutdown().await;
        server_handle.abort();
    }

    #[tokio::test]
    async fn late_track_completion_from_cancelled_run_never_clears_new_run_active_track() {
        let dir = tempdir().unwrap();
        let http = offline_test_http().await;
        let (audio_url, server_handle) = spawn_audio_server(b"mp3-bytes").await;
        let provider = Arc::new(MockOfflineProvider::default());
        provider.set_playlist(sample_playlist("pl-late", "Late Track Playlist", 2));

        let t1 = sample_track(401, "Shared Id", None);
        let t2 = sample_track(402, "Second", None);
        provider.push_playlist_tracks_step("pl-late", DelayedStep::immediate(Ok(vec![t1.clone()])));
        provider.push_playlist_tracks_step("pl-late", DelayedStep::immediate(Ok(vec![t1, t2])));

        let (run1_stream, run1_stream_entered, run1_stream_release) =
            DelayedStep::gated(Ok(StreamInfo {
                url: audio_url.clone(),
                protocol: StreamProtocol::Progressive,
                mime: "audio/mpeg".into(),
                snipped: false,
            }));
        let (run2_stream_1, run2_stream_entered, run2_stream_release) =
            DelayedStep::gated(Ok(StreamInfo {
                url: audio_url.clone(),
                protocol: StreamProtocol::Progressive,
                mime: "audio/mpeg".into(),
                snipped: false,
            }));
        provider.push_stream_step(401, run1_stream);
        provider.push_stream_step(401, run2_stream_1);
        provider.push_stream_step(
            402,
            DelayedStep::immediate(Ok(StreamInfo {
                url: audio_url,
                protocol: StreamProtocol::Progressive,
                mime: "audio/mpeg".into(),
                snipped: false,
            })),
        );

        let (store, manager, ctx, _rx) = build_harness(dir.path(), provider, http);

        let _ = manager
            .start_playlist(&ctx, "pl-late".into())
            .await
            .unwrap();
        run1_stream_entered.await.unwrap();
        assert!(manager.overview().active_track_ids.contains(&401));

        let _ = manager.cancel_playlist("pl-late");
        let _ = manager
            .start_playlist(&ctx, "pl-late".into())
            .await
            .unwrap();
        run2_stream_entered.await.unwrap();
        assert!(manager.overview().active_track_ids.contains(&401));

        // Let run 1 finish its stream resolution and exit its background task.
        let _ = run1_stream_release.send(());
        tokio::time::sleep(Duration::from_millis(40)).await;

        // Run 2 must still own active_track_ids containing 401 and playlist status Downloading.
        let mid = manager.overview();
        assert!(mid.active_track_ids.contains(&401));
        assert_eq!(mid.playlists.len(), 1);
        assert_eq!(mid.playlists[0].status, OfflinePlaylistState::Downloading);

        let _ = run2_stream_release.send(());
        wait_for_playlist_state(&manager, "pl-late", OfflinePlaylistState::Downloaded).await;
        assert!(store.has_valid_track(401));
        assert!(store.has_valid_track(402));

        manager.shutdown().await;
        server_handle.abort();
    }

    #[tokio::test]
    async fn shared_track_survives_removing_one_playlist_while_second_downloads() {
        let dir = tempdir().unwrap();
        let http = offline_test_http().await;
        let (audio_url, server_handle) = spawn_audio_server(b"shared-audio-bytes").await;
        let provider = Arc::new(MockOfflineProvider::default());
        provider.set_playlist(sample_playlist("pl-a", "Playlist A", 2));
        provider.set_playlist(sample_playlist("pl-b", "Playlist B", 2));

        let shared = sample_track(
            100,
            "Shared",
            Some("https://i1.sndcdn.com/shared-large.jpg"),
        );
        let only_a = sample_track(101, "Only A", None);
        let only_b = sample_track(102, "Only B", None);

        provider.push_playlist_tracks_step(
            "pl-a",
            DelayedStep::immediate(Ok(vec![shared.clone(), only_a])),
        );
        provider
            .push_playlist_tracks_step("pl-b", DelayedStep::immediate(Ok(vec![shared, only_b])));

        // Both playlists start downloading shared track 100 concurrently; cancelling pl-a must
        // keep 100 active for pl-b.
        let (stream_a_100, a100_entered, a100_release) = DelayedStep::gated(Ok(StreamInfo {
            url: audio_url.clone(),
            protocol: StreamProtocol::Progressive,
            mime: "audio/mpeg".into(),
            snipped: false,
        }));
        let (stream_b_100, b100_entered, b100_release) = DelayedStep::gated(Ok(StreamInfo {
            url: audio_url.clone(),
            protocol: StreamProtocol::Progressive,
            mime: "audio/mpeg".into(),
            snipped: false,
        }));
        let (stream_b_102, b102_entered, b102_release) = DelayedStep::gated(Ok(StreamInfo {
            url: audio_url,
            protocol: StreamProtocol::Progressive,
            mime: "audio/mpeg".into(),
            snipped: false,
        }));
        provider.push_stream_step(100, stream_a_100);
        provider.push_stream_step(100, stream_b_100);
        provider.push_stream_step(102, stream_b_102);

        let (store, manager, ctx, _rx) = build_harness(dir.path(), provider, http);

        let _ = manager.start_playlist(&ctx, "pl-a".into()).await.unwrap();
        a100_entered.await.unwrap();
        let _ = manager.start_playlist(&ctx, "pl-b".into()).await.unwrap();
        b100_entered.await.unwrap();

        let _ = manager.cancel_playlist("pl-a");
        let _ = a100_release.send(());
        tokio::time::sleep(Duration::from_millis(20)).await;
        // Track 100 remains actively owned by pl-b even after pl-a's task cleans up.
        assert!(manager.overview().active_track_ids.contains(&100));

        let _ = b100_release.send(());
        wait_for_valid_track(&store, 100).await;
        b102_entered.await.unwrap();
        assert!(store.save_cover(100, b"\xff\xd8\xff\xe0shared-cover"));

        // Add pl-c sharing track 100 alongside downloading pl-b, then remove pl-c mid-download.
        let _ = store.upsert_playlist_start(
            sample_playlist("pl-c", "Playlist C", 2),
            vec![
                sample_track(
                    100,
                    "Shared",
                    Some("https://i1.sndcdn.com/shared-large.jpg"),
                ),
                sample_track(101, "Only C", None),
            ],
        );
        std::fs::write(store.tracks_dir().join("101.mp3"), b"only-c").unwrap();
        store.record_track_downloaded(101, "101.mp3".into(), "audio/mpeg".into(), 6);
        store.update_playlist_progress("pl-c", OfflinePlaylistState::Downloaded, 2, 0);

        let after_remove = manager.remove_playlist("pl-c");
        assert_eq!(after_remove.playlists.len(), 1);
        assert_eq!(after_remove.playlists[0].playlist_id, "pl-b");
        assert!(!store.has_valid_track(101));
        assert!(store.has_valid_track(100));
        assert!(store.cover_path(100).is_some());

        let _ = b102_release.send(());
        wait_for_playlist_state(&manager, "pl-b", OfflinePlaylistState::Downloaded).await;

        assert!(store.has_valid_track(100));
        assert!(store.has_valid_track(102));
        assert!(store.cover_path(100).is_some());
        assert!(store.track_stream_info(100).is_some());

        manager.shutdown().await;
        server_handle.abort();
    }

    #[tokio::test]
    async fn cover_repair_skips_cached_bounds_concurrency_retries_and_survives_three_failures() {
        let dir = tempdir().unwrap();
        let store = Arc::new(OfflineStore::open(dir.path().join("offline")));
        let (events_tx, _) = broadcast::channel(16);
        let manager = OfflineDownloadManager::new(Arc::clone(&store), events_tx);

        let tracks: Vec<Track> = (1..=8)
            .map(|id| {
                let url = format!("https://i1.sndcdn.com/artworks-{id}-large.jpg");
                sample_track(id, &format!("Track {id}"), Some(&url))
            })
            .collect();
        let _ = store.upsert_playlist_start(sample_playlist("cov", "Covers", 8), tracks);
        for id in 1..=8 {
            let filename = format!("{id}.mp3");
            std::fs::write(store.tracks_dir().join(&filename), b"audio").unwrap();
            store.record_track_downloaded(id, filename, "audio/mpeg".into(), 5);
        }
        // Track 1 already has a cached cover and must never trigger a network fetch.
        assert!(store.save_cover(1, b"\xff\xd8\xff\xe0cached-1"));
        store.update_playlist_progress("cov", OfflinePlaylistState::Downloaded, 8, 0);

        let in_flight = Arc::new(AtomicUsize::new(0));
        let max_in_flight = Arc::new(AtomicUsize::new(0));
        let attempts = Arc::new(Mutex::new(HashMap::<String, usize>::new()));

        let in_flight_c = Arc::clone(&in_flight);
        let max_in_flight_c = Arc::clone(&max_in_flight);
        let attempts_c = Arc::clone(&attempts);

        let config = CoverRepairConfig {
            concurrency: 3,
            max_attempts: 3,
            initial_backoff: Duration::from_millis(5),
            max_backoff: Duration::from_millis(20),
        };

        let result = manager
            .covers_with(true, config, move |url| {
                let in_flight = Arc::clone(&in_flight_c);
                let max_in_flight = Arc::clone(&max_in_flight_c);
                let attempts = Arc::clone(&attempts_c);
                async move {
                    let current = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                    max_in_flight.fetch_max(current, Ordering::SeqCst);
                    let attempt = {
                        let mut guard = attempts.lock().unwrap();
                        let count = guard.entry(url.clone()).or_insert(0);
                        *count += 1;
                        *count
                    };
                    tokio::time::sleep(Duration::from_millis(8)).await;
                    in_flight.fetch_sub(1, Ordering::SeqCst);

                    if url.contains("artworks-2-")
                        || url.contains("artworks-3-")
                        || url.contains("artworks-4-")
                    {
                        return Err(CoverFetchError::Permanent);
                    }
                    if url.contains("artworks-5-") && attempt < 3 {
                        return Err(CoverFetchError::Transient);
                    }
                    Ok(b"\xff\xd8\xff\xe0repaired-jpeg".to_vec())
                }
            })
            .await;

        let attempts_guard = attempts.lock().unwrap();
        assert!(!attempts_guard.contains_key("https://i1.sndcdn.com/artworks-1-large.jpg"));
        assert!(!attempts_guard.contains_key("https://i1.sndcdn.com/artworks-1-t500x500.jpg"));
        // Track 5 retried transient errors up to attempt 3.
        assert_eq!(
            attempts_guard.get("https://i1.sndcdn.com/artworks-5-t500x500.jpg"),
            Some(&3)
        );
        drop(attempts_guard);

        assert!(max_in_flight.load(Ordering::SeqCst) <= 3);
        assert!(max_in_flight.load(Ordering::SeqCst) >= 2);

        assert!(result["https://i1.sndcdn.com/artworks-1-large.jpg"].is_some());
        assert!(result["https://i1.sndcdn.com/artworks-2-large.jpg"].is_none());
        assert!(result["https://i1.sndcdn.com/artworks-3-large.jpg"].is_none());
        assert!(result["https://i1.sndcdn.com/artworks-4-large.jpg"].is_none());
        // Tracks 5..=8 all succeeded in the same pass after 3 failures.
        for id in 5..=8 {
            let key = format!("https://i1.sndcdn.com/artworks-{id}-large.jpg");
            assert!(
                result.get(&key).and_then(Option::as_ref).is_some(),
                "expected cover {id} to be repaired in the same pass"
            );
            assert!(store.cover_path(id).is_some());
        }
    }

    #[tokio::test]
    async fn cover_fetch_failure_never_fails_audio_download() {
        let dir = tempdir().unwrap();
        let http = offline_test_http().await;
        let (audio_url, server_handle) = spawn_audio_server(b"playable-audio").await;
        let provider = Arc::new(MockOfflineProvider::default());
        provider.set_playlist(sample_playlist("pl-cov-err", "Broken Art", 1));
        let track = sample_track(
            50,
            "Audio First",
            Some("https://i1.sndcdn.com/unreachable-large.jpg"),
        );
        provider.push_playlist_tracks_step("pl-cov-err", DelayedStep::immediate(Ok(vec![track])));
        provider.push_stream_step(
            50,
            DelayedStep::immediate(Ok(StreamInfo {
                url: audio_url,
                protocol: StreamProtocol::Progressive,
                mime: "audio/mpeg".into(),
                snipped: false,
            })),
        );

        let (store, manager, ctx, _rx) = build_harness(dir.path(), provider, http);
        let _ = manager
            .start_playlist(&ctx, "pl-cov-err".into())
            .await
            .unwrap();
        wait_for_playlist_state(&manager, "pl-cov-err", OfflinePlaylistState::Downloaded).await;

        let ov = manager.overview();
        assert_eq!(ov.playlists[0].completed, 1);
        assert_eq!(ov.playlists[0].failed, 0);
        assert!(store.has_valid_track(50));
        assert!(store.cover_path(50).is_none());

        manager.shutdown().await;
        server_handle.abort();
    }

    #[tokio::test]
    async fn cold_start_offline_playback_and_lookup_work_without_network() {
        let dir = tempdir().unwrap();
        let http = offline_test_http().await;
        let (audio_url, server_handle) = spawn_audio_server(b"offline-cold-start-audio").await;
        let provider = Arc::new(MockOfflineProvider::default());
        provider.set_playlist(sample_playlist("pl-cold", "Flight Mix", 1));
        let track = sample_track(
            60,
            "Offline Ready",
            Some("https://i1.sndcdn.com/cold-large.jpg"),
        );
        provider.push_playlist_tracks_step("pl-cold", DelayedStep::immediate(Ok(vec![track])));
        provider.push_stream_step(
            60,
            DelayedStep::immediate(Ok(StreamInfo {
                url: audio_url,
                protocol: StreamProtocol::Progressive,
                mime: "audio/mpeg".into(),
                snipped: false,
            })),
        );

        {
            let (store, manager, ctx, _rx) = build_harness(dir.path(), provider, Arc::clone(&http));
            let _ = manager
                .start_playlist(&ctx, "pl-cold".into())
                .await
                .unwrap();
            wait_for_playlist_state(&manager, "pl-cold", OfflinePlaylistState::Downloaded).await;
            assert!(store.save_cover(60, b"\x89PNG\r\n\x1a\ncold-cover"));
            store.flush();
            manager.shutdown().await;
        }
        server_handle.abort();

        // Simulate cold start in airplane mode: brand-new OfflineStore + OfflineDownloadManager
        // with an always-offline provider and no network server.
        let offline_provider = Arc::new(MockOfflineProvider::default());
        let (cold_store, cold_manager, _cold_ctx, _rx) =
            build_harness(dir.path(), offline_provider, Arc::clone(&http));

        let ov = cold_manager.overview();
        assert_eq!(ov.playlists.len(), 1);
        assert_eq!(ov.playlists[0].status, OfflinePlaylistState::Downloaded);
        assert_eq!(ov.track_ids, vec![60]);
        assert!(cold_store.has_valid_track(60));
        assert_eq!(
            cold_store.get_playlist("pl-cold").map(|p| p.title),
            Some("Flight Mix".to_string())
        );
        assert_eq!(cold_store.get_playlist_track_ids("pl-cold"), Some(vec![60]));

        let stream = cold_store.track_stream_info(60).unwrap();
        assert!(stream.url.starts_with("file://"));
        let disk_path = Url::parse(&stream.url).unwrap().to_file_path().unwrap();
        assert_eq!(
            std::fs::read(disk_path).unwrap(),
            b"offline-cold-start-audio"
        );

        let covers = cold_manager.covers(&http, false).await;
        assert_eq!(
            covers.get("https://i1.sndcdn.com/cold-large.jpg"),
            Some(&cold_store.cover_path(60))
        );
    }
}
