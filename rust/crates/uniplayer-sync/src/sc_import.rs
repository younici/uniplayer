//! Automatic SoundCloud-to-UniPlayer library import mirroring `import-core.ts` and `sc-import.ts`.
//!
//! Additive only: items are imported only when never previously imported for this SoundCloud
//! account and absent from the synced vault (including tombstones), so removals stay removed.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use uniplayer_core::{CoreError, MusicProvider};
use uniplayer_store::{AtomicWriteOptions, write_file_atomic};
use uniplayer_types::{
    Page, Playlist, PlaylistRelation, ScImportState, ScImportStatus, ScImportTotals, Track, User,
    UserIdOrMe,
};

use crate::engine::{SyncEngine, VaultEntryState};

const EVERY_SECS: u64 = 6 * 60 * 60;
const INITIAL_DELAY_SECS: u64 = 20;
const DEFAULT_GAP_MS: u64 = 350;
const DEFAULT_BACKOFF_MS: &[u64] = &[30_000, 60_000, 120_000];
const MAX_PLAYLIST_TRACKS: usize = 5_000;

/// Resumable stage of an import run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImportStage {
    /// Importing liked tracks.
    Likes,
    /// Importing own and liked playlists.
    Playlists,
    /// Importing followed artists.
    Follows,
}

impl ImportStage {
    const fn order_index(self) -> u8 {
        match self {
            Self::Likes => 0,
            Self::Playlists => 1,
            Self::Follows => 2,
        }
    }
}

/// Previously imported item IDs for one SoundCloud account.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ImportSeen {
    /// Seen liked track IDs.
    pub likes: Vec<u64>,
    /// Seen owned playlist IDs.
    pub own: Vec<String>,
    /// Seen saved/liked playlist IDs.
    pub saved: Vec<String>,
    /// Seen followed user IDs.
    pub follows: Vec<u64>,
}

/// Per-SoundCloud-account progress memory persisted in `sc-import.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ImportMemory {
    /// Sets of item IDs already imported from this SoundCloud account.
    pub seen: ImportSeen,
    /// `true` after the first full run completed to the end.
    pub complete: bool,
    /// Resumable stage if the previous run stopped early.
    pub stage: Option<ImportStage>,
    /// Pagination cursor for `stage`.
    pub cursor: Option<String>,
    /// Timestamp (ms since epoch) when the last full run finished.
    pub last: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct SavedImportState {
    users: BTreeMap<String, ImportMemory>,
}

/// Live counts produced during an import run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportProgress {
    /// SoundCloud username being imported.
    pub username: String,
    /// New liked tracks added in this run.
    pub likes: u64,
    /// New own playlists copied in this run.
    pub playlists: u64,
    /// New liked/saved playlists added in this run.
    pub saved: u64,
    /// New followed artists added in this run.
    pub follows: u64,
    /// Account totals reported by SoundCloud.
    pub totals: ScImportTotals,
}

/// Reason an import run stopped before completing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportStopped {
    /// Canonical reason code (`"verify"`, `"signed_out"`, `"offline"`, `"rate_limited"`, `"unknown"`).
    pub reason: &'static str,
    /// Detail message for logging.
    pub message: String,
}

impl ImportStopped {
    fn from_core(err: CoreError) -> Self {
        match err {
            CoreError::Verify(msg) => Self {
                reason: "verify",
                message: msg,
            },
            CoreError::Unauthorized(msg) => Self {
                reason: "signed_out",
                message: msg,
            },
            CoreError::Offline(msg) => Self {
                reason: "offline",
                message: msg,
            },
            CoreError::RateLimited(msg) => Self {
                reason: "rate_limited",
                message: msg,
            },
            other => Self {
                reason: "unknown",
                message: other.to_string(),
            },
        }
    }
}

/// Read-only SoundCloud source required by [`import_core`].
#[async_trait]
pub trait ScImportSource: Send + Sync {
    /// Returns the currently signed-in SoundCloud user.
    async fn me(&self) -> Result<Option<User>, CoreError>;
    /// Fetches a page of liked tracks.
    async fn likes(&self, cursor: Option<&str>) -> Result<Page<Track>, CoreError>;
    /// Fetches a page of owned and liked playlists.
    async fn playlists(&self, cursor: Option<&str>) -> Result<Page<Playlist>, CoreError>;
    /// Fetches a page of tracks inside a playlist.
    async fn playlist_tracks(
        &self,
        id: &str,
        cursor: Option<&str>,
    ) -> Result<Page<Track>, CoreError>;
    /// Fetches a page of followed artists.
    async fn followings(&self, cursor: Option<&str>) -> Result<Page<User>, CoreError>;
}

/// Adapter exposing any [`MusicProvider`] as a [`ScImportSource`].
pub struct ProviderImportSource<P: ?Sized> {
    provider: Arc<P>,
}

impl<P: ?Sized> ProviderImportSource<P> {
    /// Wraps a [`MusicProvider`] handle for SoundCloud library importing.
    #[must_use]
    pub fn new(provider: Arc<P>) -> Self {
        Self { provider }
    }
}

#[async_trait]
impl<P: MusicProvider + ?Sized + 'static> ScImportSource for ProviderImportSource<P> {
    async fn me(&self) -> Result<Option<User>, CoreError> {
        self.provider.get_me().await
    }

    async fn likes(&self, cursor: Option<&str>) -> Result<Page<Track>, CoreError> {
        self.provider.get_likes(cursor).await
    }

    async fn playlists(&self, cursor: Option<&str>) -> Result<Page<Playlist>, CoreError> {
        self.provider.get_playlists(cursor).await
    }

    async fn playlist_tracks(
        &self,
        id: &str,
        cursor: Option<&str>,
    ) -> Result<Page<Track>, CoreError> {
        self.provider.get_playlist_tracks(id, cursor).await
    }

    async fn followings(&self, cursor: Option<&str>) -> Result<Page<User>, CoreError> {
        self.provider.get_followings(UserIdOrMe::Me, cursor).await
    }
}

/// Destination sink for imported SoundCloud likes, playlists, and follows.
pub trait ScImportSink: Send + Sync {
    /// Returns `true` when UniPlayer already has, hid, or previously removed this track like.
    fn has_like(&self, id: u64) -> bool;
    /// Adds liked track IDs newest first starting at `now_ms`.
    fn add_likes(&self, ids: &[u64], now_ms: u64);
    /// Returns `true` when UniPlayer already saved, hid, or previously removed this playlist.
    fn has_saved(&self, id: &str) -> bool;
    /// Saves a liked SoundCloud playlist or album.
    fn add_saved(&self, playlist: &Playlist);
    /// Returns `true` when UniPlayer already copied (or previously deleted) this owned playlist.
    fn has_own(&self, sc_id: &str) -> bool;
    /// Copies an owned SoundCloud playlist with its tracks and creation timestamp.
    fn add_own(&self, playlist: &Playlist, tracks: &[Track], created_ms: u64);
    /// Returns `true` when UniPlayer already follows or previously unfollowed this user.
    fn has_follow(&self, id: u64) -> bool;
    /// Adds followed artists.
    fn add_follows(&self, users: &[User]);
}

struct VaultAwareSink<'a> {
    inner: &'a dyn ScImportSink,
    engine: &'a SyncEngine,
}

impl ScImportSink for VaultAwareSink<'_> {
    fn has_like(&self, id: u64) -> bool {
        let key = id.to_string();
        self.inner.has_like(id)
            || self.engine.vault_entry("likes", "tracks", &key).is_some()
            || self.engine.vault_entry("likes", "hidden", &key) == Some(VaultEntryState::Live)
    }

    fn add_likes(&self, ids: &[u64], now_ms: u64) {
        self.inner.add_likes(ids, now_ms);
    }

    fn has_saved(&self, id: &str) -> bool {
        self.inner.has_saved(id)
            || self.engine.vault_entry("likes", "lists", id).is_some()
            || self.engine.vault_entry("likes", "hiddenLists", id) == Some(VaultEntryState::Live)
    }

    fn add_saved(&self, playlist: &Playlist) {
        self.inner.add_saved(playlist);
    }

    fn has_own(&self, sc_id: &str) -> bool {
        self.inner.has_own(sc_id) || self.engine.vault_has_playlist_from(sc_id)
    }

    fn add_own(&self, playlist: &Playlist, tracks: &[Track], created_ms: u64) {
        self.inner.add_own(playlist, tracks, created_ms);
    }

    fn has_follow(&self, id: u64) -> bool {
        let key = id.to_string();
        self.inner.has_follow(id) || self.engine.vault_entry("follows", "users", &key).is_some()
    }

    fn add_follows(&self, users: &[User]) {
        self.inner.add_follows(users);
    }
}

/// Pacing and retry options for [`import_core`].
#[derive(Debug, Clone)]
pub struct ImportOptions {
    /// Delay between consecutive SoundCloud requests in milliseconds.
    pub gap_ms: u64,
    /// Backoff delays (ms) applied after HTTP 429 before stopping.
    pub backoff_ms: Vec<u64>,
}

impl Default for ImportOptions {
    fn default() -> Self {
        Self {
            gap_ms: DEFAULT_GAP_MS,
            backoff_ms: DEFAULT_BACKOFF_MS.to_vec(),
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

async fn paced_call<T, F, Fut>(opts: &ImportOptions, mut f: F) -> Result<T, ImportStopped>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, CoreError>>,
{
    let mut attempt = 0usize;
    loop {
        if opts.gap_ms > 0 {
            tokio::time::sleep(Duration::from_millis(opts.gap_ms)).await;
        }
        match f().await {
            Ok(val) => return Ok(val),
            Err(CoreError::RateLimited(_)) => {
                if let Some(&delay_ms) = opts.backoff_ms.get(attempt) {
                    attempt += 1;
                    if delay_ms > 0 {
                        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                    }
                    continue;
                }
                return Err(ImportStopped {
                    reason: "rate_limited",
                    message: "rate_limited".to_string(),
                });
            }
            Err(other) => return Err(ImportStopped::from_core(other)),
        }
    }
}

/// Runs one additive SoundCloud library import pass with pacing, backoff, and resumable cursors.
pub async fn import_core<L, S, P>(
    source: &dyn ScImportSource,
    sink: &dyn ScImportSink,
    opts: &ImportOptions,
    load: L,
    mut save: S,
    mut on_progress: P,
) -> Result<ImportProgress, ImportStopped>
where
    L: FnOnce(u64) -> ImportMemory,
    S: FnMut(u64, &ImportMemory),
    P: FnMut(&ImportProgress),
{
    let me = paced_call(opts, || source.me())
        .await?
        .ok_or_else(|| ImportStopped {
            reason: "signed_out",
            message: "signed_out".to_string(),
        })?;
    let mut mem = load(me.id);
    let mut seen_likes: HashSet<u64> = mem.seen.likes.iter().copied().collect();
    let mut seen_own: HashSet<String> = mem.seen.own.iter().cloned().collect();
    let mut seen_saved: HashSet<String> = mem.seen.saved.iter().cloned().collect();
    let mut seen_follows: HashSet<u64> = mem.seen.follows.iter().copied().collect();

    let mut progress = ImportProgress {
        username: me.username,
        likes: 0,
        playlists: 0,
        saved: 0,
        follows: 0,
        totals: ScImportTotals {
            likes: me.likes_count,
            follows: me.followings_count,
        },
    };

    let mut keep = |stage: Option<ImportStage>,
                    cursor: Option<String>,
                    mem: &mut ImportMemory,
                    seen_likes: &HashSet<u64>,
                    seen_own: &HashSet<String>,
                    seen_saved: &HashSet<String>,
                    seen_follows: &HashSet<u64>,
                    progress: &ImportProgress| {
        mem.stage = stage;
        mem.cursor = cursor;
        mem.seen.likes = seen_likes.iter().copied().collect();
        mem.seen.own = seen_own.iter().cloned().collect();
        mem.seen.saved = seen_saved.iter().cloned().collect();
        mem.seen.follows = seen_follows.iter().copied().collect();
        save(me.id, mem);
        on_progress(progress);
    };

    let from = mem.stage.map_or(0, ImportStage::order_index);
    let start = now_ms();

    // Likes (newest first; subsequent runs stop on the first page with nothing new)
    if from == 0 {
        let mut cursor = if mem.stage == Some(ImportStage::Likes) {
            mem.cursor.clone()
        } else {
            None
        };
        loop {
            let cur_ref = cursor.as_deref();
            let page = paced_call(opts, || source.likes(cur_ref)).await?;
            let fresh: Vec<u64> = page
                .items
                .iter()
                .filter(|t| !seen_likes.contains(&t.id))
                .map(|t| t.id)
                .collect();
            let add: Vec<u64> = fresh
                .iter()
                .copied()
                .filter(|id| !sink.has_like(*id))
                .collect();
            if !add.is_empty() {
                sink.add_likes(&add, start.saturating_sub(progress.likes));
            }
            progress.likes = progress.likes.saturating_add(add.len() as u64);
            for t in &page.items {
                seen_likes.insert(t.id);
            }
            cursor = page.next;
            let done = cursor.is_none() || (mem.complete && fresh.is_empty());
            keep(
                Some(if done {
                    ImportStage::Playlists
                } else {
                    ImportStage::Likes
                }),
                if done { None } else { cursor.clone() },
                &mut mem,
                &seen_likes,
                &seen_own,
                &seen_saved,
                &seen_follows,
                &progress,
            );
            if done {
                break;
            }
        }
    }

    // Playlists (own copied with full track lists, liked saved)
    if from <= 1 {
        let mut cursor = if mem.stage == Some(ImportStage::Playlists) {
            mem.cursor.clone()
        } else {
            None
        };
        loop {
            let cur_ref = cursor.as_deref();
            let page = paced_call(opts, || source.playlists(cur_ref)).await?;
            for pl in &page.items {
                if pl.relation == Some(PlaylistRelation::Own) && !seen_own.contains(&pl.id) {
                    if !sink.has_own(&pl.id) {
                        let mut tracks = Vec::new();
                        let mut tc: Option<String> = None;
                        loop {
                            let tc_ref = tc.as_deref();
                            let tpage =
                                paced_call(opts, || source.playlist_tracks(&pl.id, tc_ref)).await?;
                            tracks.extend(tpage.items);
                            tc = tpage.next;
                            if tc.is_none() || tracks.len() >= MAX_PLAYLIST_TRACKS {
                                break;
                            }
                        }
                        let created = start.saturating_sub(progress.playlists.saturating_mul(1000));
                        sink.add_own(pl, &tracks, created);
                        progress.playlists = progress.playlists.saturating_add(1);
                    }
                    seen_own.insert(pl.id.clone());
                } else if pl.relation == Some(PlaylistRelation::Liked)
                    && !seen_saved.contains(&pl.id)
                {
                    if !sink.has_saved(&pl.id) {
                        sink.add_saved(pl);
                        progress.saved = progress.saved.saturating_add(1);
                    }
                    seen_saved.insert(pl.id.clone());
                }
            }
            cursor = page.next;
            let next_stage = if cursor.is_some() {
                ImportStage::Playlists
            } else {
                ImportStage::Follows
            };
            keep(
                Some(next_stage),
                cursor.clone(),
                &mut mem,
                &seen_likes,
                &seen_own,
                &seen_saved,
                &seen_follows,
                &progress,
            );
            if cursor.is_none() {
                break;
            }
        }
    }

    // Followed artists
    {
        let mut cursor = if mem.stage == Some(ImportStage::Follows) {
            mem.cursor.clone()
        } else {
            None
        };
        loop {
            let cur_ref = cursor.as_deref();
            let page = paced_call(opts, || source.followings(cur_ref)).await?;
            let add: Vec<User> = page
                .items
                .iter()
                .filter(|u| !seen_follows.contains(&u.id) && !sink.has_follow(u.id))
                .cloned()
                .collect();
            if !add.is_empty() {
                sink.add_follows(&add);
            }
            progress.follows = progress.follows.saturating_add(add.len() as u64);
            for u in &page.items {
                seen_follows.insert(u.id);
            }
            cursor = page.next;
            keep(
                cursor.as_ref().map(|_| ImportStage::Follows),
                cursor.clone(),
                &mut mem,
                &seen_likes,
                &seen_own,
                &seen_saved,
                &seen_follows,
                &progress,
            );
            if cursor.is_none() {
                break;
            }
        }
    }

    mem.complete = true;
    mem.last = now_ms();
    keep(
        None,
        None,
        &mut mem,
        &seen_likes,
        &seen_own,
        &seen_saved,
        &seen_follows,
        &progress,
    );
    Ok(progress)
}

fn load_saved(path: &Path) -> SavedImportState {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn write_saved(path: &Path, saved: &SavedImportState) {
    if let Ok(bytes) = serde_json::to_vec(saved) {
        let _ = write_file_atomic(
            path,
            &bytes,
            &AtomicWriteOptions {
                mode: None,
                backup: true,
            },
        );
    }
}

/// Manages periodic and on-demand SoundCloud library imports into a [`SyncEngine`].
pub struct ScImportManager {
    engine: Arc<SyncEngine>,
    source: Arc<dyn ScImportSource>,
    sink: Arc<dyn ScImportSink>,
    sc_signed_in: Arc<dyn Fn() -> bool + Send + Sync>,
    state_path: PathBuf,
    options: ImportOptions,
    run_lock: Mutex<()>,
}

impl ScImportManager {
    /// Creates a new [`ScImportManager`] persisting progress to `state_path`.
    pub fn new(
        engine: Arc<SyncEngine>,
        source: Arc<dyn ScImportSource>,
        sink: Arc<dyn ScImportSink>,
        sc_signed_in: Arc<dyn Fn() -> bool + Send + Sync>,
        state_path: PathBuf,
    ) -> Self {
        Self {
            engine,
            source,
            sink,
            sc_signed_in,
            state_path,
            options: ImportOptions::default(),
            run_lock: Mutex::new(()),
        }
    }

    /// Overrides pacing and retry options (useful for tests).
    #[must_use]
    pub fn with_options(mut self, options: ImportOptions) -> Self {
        self.options = options;
        self
    }

    /// Runs an import if signed into both UniPlayer and SoundCloud (and not already running).
    pub async fn maybe_import(&self) {
        let Ok(_guard) = self.run_lock.try_lock() else {
            return;
        };
        if !(self.sc_signed_in)() || !self.engine.account_ready().await {
            return;
        }
        // Pull the vault first so tombstones prevent re-importing previously removed items.
        self.engine.sync_now().await;
        if !self.engine.account_ready().await {
            return;
        }

        let saved = std::sync::Mutex::new(load_saved(&self.state_path));
        let vault_sink = VaultAwareSink {
            inner: self.sink.as_ref(),
            engine: self.engine.as_ref(),
        };
        let mut shown = false;
        let result = import_core(
            self.source.as_ref(),
            &vault_sink,
            &self.options,
            |uid| {
                saved
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .users
                    .get(&uid.to_string())
                    .cloned()
                    .unwrap_or_default()
            },
            |uid, mem| {
                let mut guard = saved.lock().unwrap_or_else(|e| e.into_inner());
                guard.users.insert(uid.to_string(), mem.clone());
                write_saved(&self.state_path, &guard);
            },
            |pr| {
                if !shown && pr.likes == 0 && pr.playlists == 0 && pr.saved == 0 && pr.follows == 0
                {
                    return;
                }
                shown = true;
                let engine = Arc::clone(&self.engine);
                let status = ScImportStatus {
                    state: ScImportState::Running,
                    username: pr.username.clone(),
                    likes: pr.likes,
                    playlists: pr.playlists,
                    saved: pr.saved,
                    follows: pr.follows,
                    totals: pr.totals,
                    reason: None,
                };
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    handle.spawn(async move {
                        engine.set_import_status(Some(status)).await;
                    });
                }
            },
        )
        .await;

        match result {
            Ok(pr) => {
                tracing::info!(
                    likes = pr.likes,
                    playlists = pr.playlists,
                    saved = pr.saved,
                    follows = pr.follows,
                    "sc import: done"
                );
                if pr.likes > 0 || pr.playlists > 0 || pr.saved > 0 || pr.follows > 0 {
                    self.engine
                        .set_import_status(Some(ScImportStatus {
                            state: ScImportState::Done,
                            username: pr.username,
                            likes: pr.likes,
                            playlists: pr.playlists,
                            saved: pr.saved,
                            follows: pr.follows,
                            totals: pr.totals,
                            reason: None,
                        }))
                        .await;
                } else if shown {
                    self.engine.set_import_status(None).await;
                }
            }
            Err(stopped) => {
                tracing::warn!(
                    reason = stopped.reason,
                    detail = %stopped.message,
                    "sc import: stopped"
                );
                self.engine
                    .set_import_status(Some(ScImportStatus {
                        state: ScImportState::Stopped,
                        username: String::new(),
                        likes: 0,
                        playlists: 0,
                        saved: 0,
                        follows: 0,
                        totals: ScImportTotals {
                            likes: None,
                            follows: None,
                        },
                        reason: Some(stopped.reason.to_string()),
                    }))
                    .await;
            }
        }

        // Push imported items to other devices right away.
        self.engine.sync_now().await;
    }

    /// Spawns the automatic background import loop (20s initial delay, every 6 hours thereafter).
    #[must_use]
    pub fn start_background_loop(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let manager = Arc::clone(self);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(INITIAL_DELAY_SECS)).await;
            loop {
                manager.maybe_import().await;
                tokio::time::sleep(Duration::from_secs(EVERY_SECS)).await;
            }
        })
    }
}
