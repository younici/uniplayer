//! Unified headless [`UniPlayerRuntime`] owning all core services, stores, and event broadcast.

use std::fs;
use std::path::Path;
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};

use async_trait::async_trait;
use serde::Serialize;
use serde_json::Value;
use tokio::sync::{RwLock as AsyncRwLock, broadcast};
use tokio::task::JoinHandle;
use uniplayer_core::{AudioBackend, CoreError, MusicProvider, PlatformHost, SearchPage};
use uniplayer_import::ImportServiceClient;
use uniplayer_library::{
    LocalFollowsStore, LocalHistoryStore, LocalLikesStore, LocalPlaylistsStore, LocalThemesStore,
    LocalTracksStore, OfflineStore, WithLocalLikes, WithLocalTracks,
};
use uniplayer_lyrics::{LyricsService, LyricsServiceConfig, LyricsSyncManager};
use uniplayer_net::HttpClientFactory;
use uniplayer_queue::QueueState;
use uniplayer_sc::{AlternativesCache, AuthManager, WebSessionProvider};
use uniplayer_social::{ConnectManager, RoomManager, SECRET_SOCIAL, SocialClient, SocialConfig};
use uniplayer_store::{JsonFile, SecretVault};
use uniplayer_sync::{AccountClient, SyncEngine, SyncEngineConfig, SyncEvent};
use uniplayer_types::{
    Page, Playlist, QueueSource, RendererState, Resolved, SearchKind, StreamInfo, Track,
    TrackDetails, User, UserIdOrMe,
};

use crate::events::{RuntimeEvent, channels};
use crate::offline::{OfflineDownloadContext, OfflineDownloadManager};
use crate::sync_adapter::RuntimeSyncStore;
use crate::updater::UpdaterHost;

/// Default capacity of the runtime's unified [`RuntimeEvent`] broadcast channel.
pub const RUNTIME_EVENT_CAPACITY: usize = 256;

/// Secret vault key holding a custom proxy password.
pub(crate) const SECRET_PROXY_PASSWORD: &str = "proxyPassword";

/// Type alias for the layered provider stack: local likes wrapping local tracks wrapping base provider.
pub type LayeredProvider = WithLocalLikes<WithLocalTracks<DynProvider>>;

/// Thin adapter allowing `Arc<dyn MusicProvider>` to sit inside [`WithLocalTracks`] and
/// [`WithLocalLikes`].
#[derive(Clone)]
pub struct DynProvider(pub Arc<dyn MusicProvider>);

#[async_trait]
impl MusicProvider for DynProvider {
    async fn get_me(&self) -> Result<Option<User>, CoreError> {
        self.0.get_me().await
    }

    async fn get_likes(&self, cursor: Option<&str>) -> Result<Page<Track>, CoreError> {
        self.0.get_likes(cursor).await
    }

    async fn get_playlists(&self, cursor: Option<&str>) -> Result<Page<Playlist>, CoreError> {
        self.0.get_playlists(cursor).await
    }

    async fn get_playlist(&self, id: &str) -> Result<Playlist, CoreError> {
        self.0.get_playlist(id).await
    }

    async fn get_playlist_tracks(
        &self,
        id: &str,
        cursor: Option<&str>,
    ) -> Result<Page<Track>, CoreError> {
        self.0.get_playlist_tracks(id, cursor).await
    }

    async fn get_user(&self, id: u64) -> Result<User, CoreError> {
        self.0.get_user(id).await
    }

    async fn get_user_likes(
        &self,
        user_id: u64,
        cursor: Option<&str>,
    ) -> Result<Page<Track>, CoreError> {
        self.0.get_user_likes(user_id, cursor).await
    }

    async fn get_user_tracks(
        &self,
        user_id: u64,
        cursor: Option<&str>,
    ) -> Result<Page<Track>, CoreError> {
        self.0.get_user_tracks(user_id, cursor).await
    }

    async fn get_feed(&self, cursor: Option<&str>) -> Result<Page<Track>, CoreError> {
        self.0.get_feed(cursor).await
    }

    async fn get_user_playlists(
        &self,
        user_id: u64,
        cursor: Option<&str>,
    ) -> Result<Page<Playlist>, CoreError> {
        self.0.get_user_playlists(user_id, cursor).await
    }

    async fn get_followings(
        &self,
        user_id: UserIdOrMe,
        cursor: Option<&str>,
    ) -> Result<Page<User>, CoreError> {
        self.0.get_followings(user_id, cursor).await
    }

    async fn resolve(&self, url: &str) -> Result<Resolved, CoreError> {
        self.0.resolve(url).await
    }

    async fn get_tracks(&self, ids: &[u64]) -> Result<Vec<Track>, CoreError> {
        self.0.get_tracks(ids).await
    }

    async fn get_source_ids(&self, source: &QueueSource) -> Result<Vec<u64>, CoreError> {
        self.0.get_source_ids(source).await
    }

    async fn get_track_details(&self, track_id: u64) -> Result<TrackDetails, CoreError> {
        self.0.get_track_details(track_id).await
    }

    async fn get_alternatives(&self, track_id: u64, deep: bool) -> Result<Vec<Track>, CoreError> {
        self.0.get_alternatives(track_id, deep).await
    }

    async fn get_related(&self, track_id: u64) -> Result<Vec<Track>, CoreError> {
        self.0.get_related(track_id).await
    }

    async fn get_track_station(&self, track_id: u64) -> Result<Vec<Track>, CoreError> {
        self.0.get_track_station(track_id).await
    }

    async fn search(
        &self,
        query: &str,
        kind: SearchKind,
        cursor: Option<&str>,
    ) -> Result<SearchPage, CoreError> {
        self.0.search(query, kind, cursor).await
    }

    async fn search_suggestions(&self, query: &str) -> Result<Vec<String>, CoreError> {
        self.0.search_suggestions(query).await
    }

    async fn get_stream_url(&self, track_id: u64) -> Result<StreamInfo, CoreError> {
        self.0.get_stream_url(track_id).await
    }

    async fn get_waveform(&self, url: &str) -> Result<Vec<f32>, CoreError> {
        self.0.get_waveform(url).await
    }

    async fn get_liked_ids(&self, refresh: bool) -> Result<Vec<u64>, CoreError> {
        self.0.get_liked_ids(refresh).await
    }

    async fn like(&self, track_id: u64) -> Result<(), CoreError> {
        self.0.like(track_id).await
    }

    async fn unlike(&self, track_id: u64) -> Result<(), CoreError> {
        self.0.unlike(track_id).await
    }
}

/// Static configuration passed when constructing a [`UniPlayerRuntime`].
#[derive(Debug, Clone)]
pub struct RuntimeConfig {
    /// Application version reported by `app:info` and HTTP `User-Agent` headers.
    pub app_version: String,
    /// Optional base URL of the UniPlayer API server (never hardcoded to a live server).
    pub server_base: Option<String>,
    /// Human-readable device name sent for subscriptions and multi-device Connect.
    pub device_name: String,
    /// Whether this build is a portable Windows distribution.
    pub portable: bool,
    /// Whether this build is a packaged release.
    pub packaged: bool,
    /// Whether this run started with memory-saver mode active.
    pub memory_saver: bool,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            server_base: None,
            device_name: "UniPlayer".to_string(),
            portable: false,
            packaged: false,
            memory_saver: false,
        }
    }
}

/// Optional parameters bundling the host boundaries injected into [`UniPlayerRuntime::new`].
pub struct RuntimeDeps {
    /// Platform capability and OS integration boundary.
    pub host: Arc<dyn PlatformHost>,
    /// Cross-platform audio backend (`DesktopAudioBackend`, Media3 bridge, or `NoopAudioBackend`).
    pub audio: Arc<dyn AudioBackend>,
    /// Secure credential vault.
    pub vault: Arc<dyn SecretVault>,
    /// Auto-updater boundary.
    pub updater: Arc<dyn UpdaterHost>,
    /// Shared HTTP client factory (proxy-aware, `rustls-tls`).
    pub http: Arc<HttpClientFactory>,
    /// SoundCloud session token manager.
    pub auth: Arc<AuthManager>,
    /// Base music provider (`WebSessionProvider` or `DemoProvider`).
    pub base_provider: Arc<dyn MusicProvider>,
    /// Optional `WebSessionProvider` handle so stream quality and tolerance prefs stay synced.
    pub web_provider: Option<Arc<WebSessionProvider>>,
    /// Optional alternatives cache flushed on [`UniPlayerRuntime::flush_all`].
    pub alternatives: Option<Arc<AlternativesCache>>,
    /// Runtime metadata configuration.
    pub config: RuntimeConfig,
}

/// Unified headless UniPlayer v4 runtime shared across desktop and mobile shells.
pub struct UniPlayerRuntime {
    /// Platform host boundary.
    pub host: Arc<dyn PlatformHost>,
    /// Audio backend boundary.
    pub audio: Arc<dyn AudioBackend>,
    /// Secret credential vault.
    pub vault: Arc<dyn SecretVault>,
    /// Auto-updater boundary.
    pub updater: Arc<dyn UpdaterHost>,
    /// Shared HTTP client factory.
    pub http: Arc<HttpClientFactory>,
    /// SoundCloud session auth manager.
    pub auth: Arc<AuthManager>,
    /// Persisted renderer state (`settings.json`).
    pub settings: Arc<JsonFile<RendererState>>,
    /// In-memory playback queue state machine.
    pub queue: Arc<AsyncRwLock<QueueState>>,
    /// Layered music provider (`WithLocalLikes<WithLocalTracks<DynProvider>>`).
    pub provider: Arc<LayeredProvider>,
    /// Optional handle to the underlying `WebSessionProvider`.
    pub web_provider: Option<Arc<WebSessionProvider>>,
    /// Optional persistent cache of playable substitute tracks.
    pub alternatives: Option<Arc<AlternativesCache>>,
    /// Local audio files store (`local-tracks.json`).
    pub local_tracks: Arc<LocalTracksStore>,
    /// Local likes and saved playlists store (`local-likes.json`).
    pub local_likes: Arc<LocalLikesStore>,
    /// Local user-owned playlists store (`local-playlists.json`).
    pub local_playlists: Arc<LocalPlaylistsStore>,
    /// Local listening history store (`history.json`).
    pub local_history: Arc<LocalHistoryStore>,
    /// Local saved themes store (`local-themes.json`).
    pub local_themes: Arc<LocalThemesStore>,
    /// Cached followed artists store (`follows.json`).
    pub local_follows: Arc<LocalFollowsStore>,
    /// Persistent offline playlist & track cache (`offline/`).
    pub offline: Arc<OfflineStore>,
    /// Background offline playlist download manager.
    pub offline_downloads: Arc<OfflineDownloadManager>,
    /// Multi-source lyrics service.
    pub lyrics: Arc<LyricsService>,
    /// Optional desktop Whisper lyrics auto-sync manager.
    pub lyrics_sync: Arc<LyricsSyncManager>,
    /// External playlist/track importer client.
    pub import: Arc<ImportServiceClient>,
    /// Social messenger, workshop, moderation, and subscriptions client.
    pub social: Arc<SocialClient>,
    /// Listening rooms manager with SSE streaming.
    pub rooms: Arc<RoomManager>,
    /// Multi-device Connect playback sync manager.
    pub connect: Arc<ConnectManager>,
    /// End-to-end encrypted CRDT sync engine.
    pub sync: Arc<SyncEngine>,
    /// UniPlayer account client.
    pub accounts: Arc<AccountClient>,
    /// Broadcast sender for all [`RuntimeEvent`] notifications.
    pub events_tx: broadcast::Sender<RuntimeEvent>,
    /// Static runtime configuration.
    pub config: RuntimeConfig,
    /// Cached social secret read synchronously by [`RuntimeSyncStore`].
    pub(crate) cached_social_secret: Arc<RwLock<Option<String>>>,
    /// Background event-forwarding tasks spawned by [`Self::start_event_bridges`].
    bridge_tasks: tokio::sync::Mutex<Vec<JoinHandle<()>>>,
}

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

/// Inspects raw `settings.json` on disk before defaults are merged to detect whether the user
/// explicitly set `prefs.look.lite` to `false`.
fn settings_explicitly_disabled_lite(path: &Path) -> bool {
    let Ok(bytes) = fs::read(path) else {
        return false;
    };
    let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
        return false;
    };
    value
        .get("prefs")
        .and_then(|prefs| prefs.get("look"))
        .and_then(|look| look.get("lite"))
        .and_then(Value::as_bool)
        == Some(false)
}

impl UniPlayerRuntime {
    /// Initializes every core store, service, and layered provider inside `deps.host.paths()`.
    ///
    /// When `deps.host.capabilities().auto_lite_ui` is `true` (Android WebView and Linux
    /// WebKitGTK) and `settings.json` has not explicitly set `prefs.look.lite = false`,
    /// `look.lite` is automatically enabled to protect FPS and battery life.
    #[must_use]
    pub fn new(deps: RuntimeDeps) -> Arc<Self> {
        let paths = deps.host.paths();
        let data_dir = paths.data_dir.clone();
        let _ = fs::create_dir_all(&data_dir);
        let _ = fs::create_dir_all(&paths.cache_dir);
        let _ = fs::create_dir_all(&paths.logs_dir);

        let settings_path = data_dir.join("settings.json");
        let explicit_lite_false = settings_explicitly_disabled_lite(&settings_path);
        let settings_store = JsonFile::new(settings_path, RendererState::default());

        // Automatically enable lite UI on targets flagged by PlatformCapabilities unless the user
        // has explicitly opted out in their stored preferences.
        if deps.host.capabilities().auto_lite_ui && !explicit_lite_false {
            settings_store.update(|state| {
                state.prefs.look.lite = true;
            });
        }

        let initial_state = settings_store.get();
        let initial_queue = initial_state
            .player
            .clone()
            .map(QueueState::from_snapshot)
            .unwrap_or_default();

        if let Some(ref web) = deps.web_provider {
            web.set_stream_quality(initial_state.prefs.stream_quality);
            web.set_substitute_tolerance(initial_state.prefs.substitute_tolerance);
        }

        let settings = Arc::new(settings_store);
        let queue = Arc::new(AsyncRwLock::new(initial_queue));

        let local_tracks = Arc::new(LocalTracksStore::new(data_dir.clone()));
        let local_likes = Arc::new(LocalLikesStore::new(data_dir.join("local-likes.json")));
        let local_playlists = Arc::new(LocalPlaylistsStore::new(
            data_dir.join("local-playlists.json"),
        ));
        let local_history = Arc::new(LocalHistoryStore::new(data_dir.join("history.json")));
        let local_themes = Arc::new(LocalThemesStore::new(data_dir.join("local-themes.json")));
        let local_follows = Arc::new(LocalFollowsStore::new(data_dir.join("follows.json")));
        let offline = Arc::new(OfflineStore::open(data_dir.join("offline")));

        let with_tracks =
            WithLocalTracks::new(DynProvider(deps.base_provider), (*local_tracks).clone());
        let local_likes_flag = Arc::clone(&settings);
        let provider = Arc::new(WithLocalLikes::new(
            with_tracks,
            (*local_likes).clone(),
            move || local_likes_flag.get().prefs.local_likes,
        ));

        let user_agent = format!("uniplayer/{}", deps.config.app_version);
        let lyrics = Arc::new(LyricsService::new(LyricsServiceConfig {
            data_dir: data_dir.clone(),
            server_base_url: deps.config.server_base.clone(),
            user_agent,
            http: Arc::clone(&deps.http),
            social_secret: None,
            instance_tag: None,
            moderator_token: None,
        }));
        let lyrics_sync = Arc::new(LyricsSyncManager::new(
            data_dir.clone(),
            Arc::clone(&deps.http),
        ));
        lyrics_sync.set_accurate(initial_state.prefs.accurate_sync);

        let import = Arc::new(ImportServiceClient::new(Arc::clone(&deps.http)));

        let social = Arc::new(SocialClient::new(
            SocialConfig::new(
                deps.config.server_base.clone(),
                deps.config.app_version.clone(),
                deps.config.device_name.clone(),
            ),
            Arc::clone(&deps.http),
            Arc::clone(&deps.vault),
            data_dir.join("social.json"),
        ));
        let rooms = Arc::new(RoomManager::new(
            Arc::clone(&social),
            data_dir.join("room.json"),
        ));
        let connect = Arc::new(ConnectManager::new(Arc::clone(&social)));

        let (events_tx, _) = broadcast::channel(RUNTIME_EVENT_CAPACITY);
        let offline_downloads = Arc::new(OfflineDownloadManager::new(
            Arc::clone(&offline),
            events_tx.clone(),
        ));
        let cached_social_secret = Arc::new(RwLock::new(None));
        let sync_store = Arc::new(RuntimeSyncStore {
            likes: (*local_likes).clone(),
            playlists: (*local_playlists).clone(),
            history: (*local_history).clone(),
            follows: (*local_follows).clone(),
            lyrics: Arc::clone(&lyrics),
            social: Arc::clone(&social),
            cached_social_secret: Arc::clone(&cached_social_secret),
            auth: Arc::clone(&deps.auth),
            settings: (*settings).clone(),
            events_tx: events_tx.clone(),
        });
        let sync = Arc::new(SyncEngine::new(
            SyncEngineConfig {
                state_path: data_dir.join("sync-state.json"),
                server_base: deps.config.server_base.clone(),
                app_version: deps.config.app_version.clone(),
            },
            Arc::clone(&deps.http),
            Arc::clone(&deps.vault),
            sync_store,
        ));
        let accounts = Arc::new(AccountClient::new(Arc::clone(&sync)));

        let runtime = Arc::new(Self {
            host: deps.host,
            audio: deps.audio,
            vault: deps.vault,
            updater: deps.updater,
            http: deps.http,
            auth: deps.auth,
            settings,
            queue,
            provider,
            web_provider: deps.web_provider,
            alternatives: deps.alternatives,
            local_tracks,
            local_likes,
            local_playlists,
            local_history,
            local_themes,
            local_follows,
            offline,
            offline_downloads,
            lyrics,
            lyrics_sync,
            import,
            social,
            rooms,
            connect,
            sync,
            accounts,
            events_tx,
            config: deps.config,
            cached_social_secret,
            bridge_tasks: tokio::sync::Mutex::new(Vec::new()),
        });

        runtime.wire_change_callbacks();
        runtime
    }

    fn wire_change_callbacks(&self) {
        let sync_likes = Arc::clone(&self.sync);
        self.local_likes.on_change(move || {
            sync_likes.notify_changed(uniplayer_sync::DirtyKind::Likes);
        });
        let sync_playlists = Arc::clone(&self.sync);
        self.local_playlists.on_change(move || {
            sync_playlists.notify_changed(uniplayer_sync::DirtyKind::Playlists);
        });
        let sync_follows = Arc::clone(&self.sync);
        self.local_follows.on_change(move || {
            sync_follows.notify_changed(uniplayer_sync::DirtyKind::Follows);
        });
        let sync_history = Arc::clone(&self.sync);
        let settings_history = Arc::clone(&self.settings);
        self.local_history.on_change(move || {
            if settings_history.get().prefs.sync_history {
                sync_history.notify_changed(uniplayer_sync::DirtyKind::History);
            }
        });
    }

    /// Subscribes to the unified [`RuntimeEvent`] stream for all 17 `EventMap` channels plus
    /// `"audio:event"`.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<RuntimeEvent> {
        self.events_tx.subscribe()
    }

    /// Emits a raw JSON event to all subscribers.
    pub fn emit(&self, channel: &str, payload: Value) {
        let _ = self.events_tx.send(RuntimeEvent::new(channel, payload));
    }

    /// Emits a typed serializable event to all subscribers.
    pub fn emit_typed<T: Serialize>(&self, channel: &str, payload: &T) {
        let _ = self
            .events_tx
            .send(RuntimeEvent::from_serializable(channel, payload));
    }

    /// Spawns background tasks forwarding audio, social, room, Connect, and sync events into
    /// [`Self::subscribe`]. Safe to call once inside a Tokio runtime.
    pub async fn start_event_bridges(&self) {
        let mut tasks = self.bridge_tasks.lock().await;
        if !tasks.is_empty() {
            return;
        }

        // Audio events.
        let mut audio_rx = self.audio.subscribe();
        let tx = self.events_tx.clone();
        tasks.push(tokio::spawn(async move {
            loop {
                match audio_rx.recv().await {
                    Ok(ev) => {
                        let _ =
                            tx.send(RuntimeEvent::from_serializable(channels::AUDIO_EVENT, &ev));
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }));

        // Social poll updates.
        let mut social_rx = self.social.subscribe_updates();
        let tx = self.events_tx.clone();
        tasks.push(tokio::spawn(async move {
            loop {
                match social_rx.recv().await {
                    Ok(update) => {
                        let _ = tx.send(RuntimeEvent::from_serializable(
                            channels::SOCIAL_UPDATE,
                            &update,
                        ));
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }));

        // Room state updates.
        let mut room_rx = self.rooms.subscribe();
        let tx = self.events_tx.clone();
        tasks.push(tokio::spawn(async move {
            while room_rx.changed().await.is_ok() {
                let snapshot = room_rx.borrow().clone();
                let _ = tx.send(RuntimeEvent::from_serializable(
                    channels::ROOM_STATE,
                    &snapshot,
                ));
            }
        }));

        // Connect state updates.
        let mut connect_state_rx = self.connect.subscribe_state();
        let tx = self.events_tx.clone();
        tasks.push(tokio::spawn(async move {
            while connect_state_rx.changed().await.is_ok() {
                let snapshot = connect_state_rx.borrow().clone();
                let _ = tx.send(RuntimeEvent::from_serializable(
                    channels::CONNECT_STATE,
                    &snapshot,
                ));
            }
        }));

        // Connect remote commands.
        let mut connect_cmd_rx = self.connect.subscribe_commands();
        let tx = self.events_tx.clone();
        tasks.push(tokio::spawn(async move {
            loop {
                match connect_cmd_rx.recv().await {
                    Ok(cmd) => {
                        let _ = tx.send(RuntimeEvent::from_serializable(
                            channels::CONNECT_COMMAND,
                            &cmd,
                        ));
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }));

        // Sync engine events.
        let mut sync_rx = self.sync.subscribe_events();
        let tx = self.events_tx.clone();
        tasks.push(tokio::spawn(async move {
            loop {
                match sync_rx.recv().await {
                    Ok(SyncEvent::Status(status)) => {
                        let _ = tx.send(RuntimeEvent::from_serializable(
                            channels::SYNC_STATUS,
                            &status,
                        ));
                    }
                    Ok(SyncEvent::Changed) => {
                        let _ = tx.send(RuntimeEvent::new(channels::SYNC_CHANGED, Value::Null));
                    }
                    Ok(SyncEvent::HistoryChanged(history)) => {
                        let _ = tx.send(RuntimeEvent::from_serializable(
                            channels::HISTORY_CHANGED,
                            &history,
                        ));
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }));
    }

    /// Refreshes the cached social secret and updates `LyricsService` credentials from the vault.
    pub async fn refresh_social_credentials(&self) {
        let secret = self.vault.get(SECRET_SOCIAL).await.ok().flatten();
        *write_unpoison(&self.cached_social_secret) = secret.clone();
        let mod_token = self
            .vault
            .get(uniplayer_social::SECRET_MODERATOR_TOKEN)
            .await
            .ok()
            .flatten();
        let instance = self.social.instance_tag();
        self.lyrics.set_social_credentials(secret, Some(instance));
        self.lyrics.set_moderator_token(mod_token);
    }

    /// Returns the cached social secret without awaiting vault I/O.
    #[allow(dead_code)]
    pub(crate) fn cached_social_secret(&self) -> Option<String> {
        read_unpoison(&self.cached_social_secret).clone()
    }

    /// Attaches or detaches a desktop Whisper alignment runner and emits a status update.
    #[cfg(feature = "desktop-whisper")]
    pub fn set_whisper_runner(&self, runner: Option<Arc<dyn uniplayer_lyrics::WhisperRunner>>) {
        self.lyrics_sync.set_runner(runner);
        if self.host.capabilities().supports_whisper_desktop {
            self.emit_typed(channels::LYRICS_SYNC_STATUS, &self.lyrics_sync.status());
        }
    }

    /// Synchronously flushes every `JsonFile` store and schedules SSE shutdown for rooms and
    /// Connect when called inside an active Tokio runtime.
    ///
    /// Prefer [`Self::shutdown`] when inside an `async` context to await clean SSE stream teardown
    /// before returning.
    pub fn flush_all(&self) {
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let rooms = Arc::clone(&self.rooms);
            let connect = Arc::clone(&self.connect);
            handle.spawn(async move {
                rooms.shutdown().await;
                connect.shutdown().await;
            });
        }
        self.flush_stores_sync();
    }

    /// Gracefully shuts down SSE streams (`RoomManager`, `ConnectManager`), aborts event bridge
    /// tasks, cancels active offline downloads, and synchronously flushes all `JsonFile` stores.
    pub async fn shutdown(&self) {
        self.offline_downloads.shutdown().await;
        self.rooms.shutdown().await;
        self.connect.shutdown().await;
        let mut tasks = self.bridge_tasks.lock().await;
        for handle in tasks.drain(..) {
            handle.abort();
        }
        self.flush_stores_sync();
    }

    pub(crate) fn offline_context(&self) -> OfflineDownloadContext {
        OfflineDownloadContext {
            provider: Arc::clone(&self.provider),
            web_provider: self.web_provider.clone(),
            local_playlists: Arc::clone(&self.local_playlists),
            settings: Arc::clone(&self.settings),
            http: Arc::clone(&self.http),
        }
    }

    fn flush_stores_sync(&self) {
        self.settings.flush();
        self.local_tracks.flush();
        self.local_likes.flush();
        self.local_playlists.flush();
        self.local_history.flush();
        self.local_themes.flush();
        self.local_follows.flush();
        self.offline.flush();
        self.lyrics.flush();
        self.lyrics_sync.flush();
        if let Some(ref alts) = self.alternatives {
            alts.flush();
        }
    }
}
