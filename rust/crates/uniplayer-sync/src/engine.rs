//! Two-way encrypted sync engine mirroring `src/main/sync/engine.ts`.
//!
//! Coordinates pull, legacy `SCB1` backup folding, playlist deduplication, CRDT merge planning,
//! optimistic-concurrency writes (`If-Match` single-doc `PUT` and batched `POST`), conflict retry,
//! and debounced background syncing while emitting live [`SyncStatus`] snapshots.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use reqwest::Method;
use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue, USER_AGENT};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio::sync::{Notify, broadcast, watch};
use uniplayer_net::HttpClientFactory;
use uniplayer_store::{AtomicWriteOptions, SecretVault, write_file_atomic};
use uniplayer_types::{
    ListeningHistory, ScImportStatus, SyncBrought, SyncMode, SyncState, SyncStatus, is_local_track,
};
use zeroize::Zeroizing;

use crate::crypto::{
    clean_code, code_keys, doc_id, format_code, hex_decode_32, hex_encode, new_code, open_doc,
    open_legacy_backup, random_bytes, seal_doc,
};
use crate::docs::{
    FollowShape, LYRICS_SHARDS, LikesShape, ListItemShape, ListShape, LyricEntry, empty_doc,
    follows_changes, follows_from, friend_from, history_changes, history_from, history_sync_view,
    is_valid_playlist_id, likes_changes, likes_from, list_key, lyrics_changes, lyrics_from,
    lyrics_shard, playlist_changes, playlist_from, sc_token_from, secrets_changes,
};
use crate::error::SyncError;
use crate::merge::{
    ClockState, Doc, SCHEMA_V, Stamp, TOMB_DAYS, canon, cap_for, gc_doc, hlc_observe, hlc_tick,
    merge_docs, same_content, stamps_of,
};

/// Secret vault key holding the hex-encoded vault DEK when signed into an account.
pub const SECRET_VAULT_KEY: &str = "vaultKey";
/// Secret vault key holding the active account session token.
pub const SECRET_ACCOUNT_SESSION: &str = "accountSession";
/// Secret vault key holding the device cookie issued by the server.
pub const SECRET_DEVICE_COOKIE: &str = "deviceCookie";
/// Secret vault key holding the formatted 32-character transfer/recovery code.
pub const SECRET_BACKUP_KEY: &str = "backupKey";

const DEBOUNCE_MS: u64 = 1500;
const HISTORY_DEBOUNCE_MS: u64 = 400;
const POLL_MS: u64 = 15_000;
const POLL_HIDDEN_MS: u64 = 60_000;
const INITIAL_SYNC_DELAY_MS: u64 = 3_000;
const BATCH_CHUNK_SIZE: usize = 40;
const MAX_CONFLICT_ATTEMPTS: usize = 6;
const MAX_PULL_PAGES: usize = 100;
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const BATCH_REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// Local domains that trigger debounced sync passes when modified.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DirtyKind {
    /// Liked tracks, hidden tracks, or saved playlists changed.
    Likes,
    /// User-owned playlists changed.
    Playlists,
    /// User-written lyrics changed.
    Lyrics,
    /// Followed artists changed.
    Follows,
    /// Listening history changed.
    History,
}

/// Presence of a key inside the synced vault (used by SoundCloud import to avoid re-adding removals).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VaultEntryState {
    /// Entry exists and is live.
    Live,
    /// Entry exists as a tombstone (removed on some device).
    Tomb,
}

/// High-level events emitted by [`SyncEngine`] for UI shells.
#[derive(Debug, Clone)]
pub enum SyncEvent {
    /// Updated [`SyncStatus`] snapshot.
    Status(SyncStatus),
    /// One or more synced documents were updated.
    Changed,
    /// Merged listening history replaced the local copy.
    HistoryChanged(ListeningHistory),
}

/// Account metadata persisted in `sync-state.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountInfo {
    /// Normalized account login.
    pub login: String,
    /// Hex vault identifier associated with this account.
    pub vault: String,
}

/// Configuration required to construct a [`SyncEngine`].
pub struct SyncEngineConfig {
    /// Path to `sync-state.json`.
    pub state_path: PathBuf,
    /// Base URL of the UniPlayer API server, or `None` when disabled in this build.
    pub server_base: Option<String>,
    /// Application version sent in the `User-Agent` header (`uniplayer/<version>`).
    pub app_version: String,
}

/// Host storage callbacks implemented by the app library layer (or mocks in tests).
#[async_trait]
pub trait SyncStore: Send + Sync {
    /// Current likes state.
    fn likes_data(&self) -> LikesShape;
    /// Replaces likes state with the merged document.
    fn apply_likes(&self, likes: LikesShape);
    /// Additively merges likes extracted from a legacy `SCB1` backup.
    fn merge_likes(&self, likes: LikesShape);

    /// Current user-owned playlists.
    fn playlists_data(&self) -> Vec<ListShape>;
    /// Replaces user-owned playlists with the merged list.
    fn apply_playlists(&self, lists: Vec<ListShape>);
    /// Renames a restored playlist ID to match an existing vault playlist.
    fn rename_playlist_id(&self, old_id: &str, new_id: &str);
    /// Additively imports playlists JSON extracted from a legacy `SCB1` backup.
    fn import_local_playlists_json(&self, json: &str);

    /// Current user-written lyrics.
    fn own_lyrics_data(&self) -> BTreeMap<String, LyricEntry>;
    /// Replaces user-written lyrics with merged shards.
    fn apply_own_lyrics(&self, lyrics: BTreeMap<String, LyricEntry>);
    /// Additively merges lyrics extracted from a legacy `SCB1` backup.
    fn merge_own_lyrics(&self, lyrics: BTreeMap<String, LyricEntry>);

    /// Current followed artists map.
    fn follows_data(&self) -> BTreeMap<String, FollowShape>;
    /// Replaces followed artists with the merged document.
    fn apply_follows(&self, follows: BTreeMap<String, FollowShape>);

    /// Current listening history.
    fn history_data(&self) -> ListeningHistory;
    /// Replaces listening history with the merged document.
    fn apply_history(&self, history: ListeningHistory);
    /// Returns `true` when listening history sync is enabled in preferences.
    fn sync_history_enabled(&self) -> bool;

    /// Returns the local friend secret, if any.
    fn friend_secret(&self) -> Option<String>;
    /// Adopts a friend secret pulled from the encrypted `secrets` document.
    async fn adopt_friend_secret(&self, secret: String);

    /// Returns the local SoundCloud session token, if any.
    fn sc_token(&self) -> Option<String>;
    /// Adopts a SoundCloud session token pulled from the encrypted `secrets` document.
    async fn adopt_sc_token(&self, token: String);
}

/// HTTP response envelope returned by [`SyncEngine::request`].
#[derive(Debug, Clone)]
pub struct Answer {
    /// HTTP status code.
    pub status: u16,
    /// Parsed JSON object body, when non-binary and valid JSON.
    pub body: Option<Map<String, Value>>,
    /// Raw response body bytes when `binary` was requested and status is 2xx.
    pub bytes: Option<Vec<u8>>,
    /// Response headers.
    pub headers: HeaderMap,
}

impl Answer {
    /// Extracts the error message from the JSON body or falls back to `HTTP <status>`.
    #[must_use]
    pub fn error_message(&self) -> String {
        self.body
            .as_ref()
            .and_then(|b| b.get("error"))
            .and_then(Value::as_str)
            .map_or_else(|| format!("HTTP {}", self.status), ToString::to_string)
    }
}

/// Options for [`SyncEngine::request`].
#[derive(Debug, Default)]
pub struct RequestOptions {
    /// Optional JSON payload (sets `content-type: application/json`).
    pub json: Option<Value>,
    /// Optional raw binary payload.
    pub raw: Option<Vec<u8>>,
    /// Additional request headers.
    pub headers: Vec<(String, String)>,
    /// Read raw bytes instead of decoding JSON on 2xx responses.
    pub binary: bool,
    /// Optional per-request timeout (defaults to 30 seconds).
    pub timeout: Option<Duration>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct DocState {
    #[serde(default)]
    name: String,
    #[serde(default)]
    version: u64,
    #[serde(default)]
    server: Option<Doc>,
    #[serde(default)]
    shadow: Option<Doc>,
    #[serde(default)]
    rev: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedState {
    #[serde(default)]
    tag: String,
    #[serde(default)]
    clock: i64,
    #[serde(default)]
    offset: i64,
    #[serde(default)]
    vault: Option<String>,
    #[serde(default)]
    seq: u64,
    #[serde(default)]
    docs: BTreeMap<String, DocState>,
    #[serde(default)]
    legacy_at: u64,
    #[serde(default)]
    account: Option<AccountInfo>,
    #[serde(default)]
    no_auto_key: bool,
    #[serde(default)]
    drop_key_after_sync: bool,
    #[serde(default)]
    last_at: Option<u64>,
}

impl PersistedState {
    fn new_empty() -> Self {
        Self {
            tag: random_tag(),
            clock: 0,
            offset: 0,
            vault: None,
            seq: 0,
            docs: BTreeMap::new(),
            legacy_at: 0,
            account: None,
            no_auto_key: false,
            drop_key_after_sync: false,
            last_at: None,
        }
    }

    fn ensure_tag(&mut self) {
        let valid = self.tag.len() == 6
            && self
                .tag
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
        if !valid {
            self.tag = random_tag();
        }
    }

    fn reset_docs(&mut self, vault: Option<String>) {
        self.vault = vault;
        self.seq = 0;
        self.docs.clear();
        self.legacy_at = 0;
    }
}

fn random_tag() -> String {
    const ALPHABET: &[u8; 36] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let bytes: [u8; 6] = random_bytes();
    let mut out = String::with_capacity(6);
    for b in bytes {
        out.push(char::from(ALPHABET[usize::from(b % 36)]));
    }
    out
}

fn load_state(path: &Path) -> PersistedState {
    let mut st = match std::fs::read(path) {
        Ok(bytes) => match serde_json::from_slice::<PersistedState>(&bytes) {
            Ok(parsed) => parsed,
            Err(err) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %err,
                    "failed to parse persisted sync state; starting fresh"
                );
                PersistedState::new_empty()
            }
        },
        Err(_) => PersistedState::new_empty(),
    };
    st.ensure_tag();
    st
}

fn now_ms_u64() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

fn now_ms_i64() -> i64 {
    i64::try_from(now_ms_u64()).unwrap_or(0)
}

fn value_as_i64(v: &Value) -> Option<i64> {
    v.as_i64()
        .or_else(|| v.as_u64().and_then(|n| i64::try_from(n).ok()))
}

fn value_as_u64(v: &Value) -> Option<u64> {
    v.as_u64()
        .or_else(|| v.as_i64().and_then(|n| u64::try_from(n).ok()))
}

fn lock_unpoison<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

fn known_name(name: &str) -> bool {
    if matches!(name, "likes" | "secrets" | "follows" | "history") {
        return true;
    }
    if let Some(rest) = name.strip_prefix("pl:") {
        return is_valid_playlist_id(rest);
    }
    if let Some(rest) = name.strip_prefix("lyrics:") {
        return rest.len() == 1
            && rest
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    }
    false
}

fn is_empty_doc(doc: &Doc) -> bool {
    doc.iter().all(|(k, v)| {
        matches!(k.as_str(), "v" | "kind" | "name" | "rev" | "by")
            || v.as_object().is_some_and(Map::is_empty)
    })
}

fn is_local_track_key(key: &str) -> bool {
    key.parse::<u64>().is_ok_and(is_local_track)
}

/// Re-inserts local-only tracks (`is_local_track`) from `local_items` into `remote_items`
/// at their original positions relative to surviving neighboring remote tracks.
fn merge_local_playlist_items(
    mut remote_items: Vec<ListItemShape>,
    local_items: &[ListItemShape],
) -> Vec<ListItemShape> {
    remote_items.retain(|i| !is_local_track(i.id));
    if !local_items.iter().any(|i| is_local_track(i.id)) {
        return remote_items;
    }
    let remote_ids: BTreeSet<u64> = remote_items.iter().map(|i| i.id).collect();
    let mut leading: Vec<ListItemShape> = Vec::new();
    let mut after_remote: BTreeMap<u64, Vec<ListItemShape>> = BTreeMap::new();
    let mut last_surviving_remote: Option<u64> = None;

    for item in local_items {
        if is_local_track(item.id) {
            match last_surviving_remote {
                Some(anchor) => after_remote.entry(anchor).or_default().push(item.clone()),
                None => leading.push(item.clone()),
            }
        } else if remote_ids.contains(&item.id) {
            last_surviving_remote = Some(item.id);
        }
    }

    let mut merged = Vec::with_capacity(remote_items.len() + local_items.len());
    merged.extend(leading);
    for item in remote_items {
        let id = item.id;
        merged.push(item);
        if let Some(attached) = after_remote.remove(&id) {
            merged.extend(attached);
        }
    }
    merged
}

struct Creds {
    vault: String,
    dek: Zeroizing<[u8; 32]>,
    headers: Vec<(String, String)>,
    write: Option<Zeroizing<String>>,
}

#[derive(Default)]
struct DirtyCounters {
    likes: u64,
    playlists: u64,
    lyrics: u64,
    follows: u64,
    history: u64,
}

impl DirtyCounters {
    fn snapshot(&self) -> (u64, u64, u64, u64, u64) {
        (
            self.likes,
            self.playlists,
            self.lyrics,
            self.follows,
            self.history,
        )
    }
}

struct StatusFields {
    state: SyncState,
    error: Option<String>,
    account_login: Option<String>,
    needs_update: bool,
    signed_out: bool,
    brought: Option<SyncBrought>,
    sc_import: Option<ScImportStatus>,
}

impl Default for StatusFields {
    fn default() -> Self {
        Self {
            state: SyncState::Idle,
            error: None,
            account_login: None,
            needs_update: false,
            signed_out: false,
            brought: None,
            sc_import: None,
        }
    }
}

struct SyncRunState {
    running: bool,
    again: bool,
}

struct Plan {
    id: String,
    name: String,
    kind: String,
    changes: Option<Doc>,
    merged: Doc,
}

struct ConflictItem {
    doc: String,
    version: u64,
    data: Option<String>,
}

struct SealedPlan {
    id: String,
    name: String,
    doc: Doc,
    data: Vec<u8>,
}

struct BroughtCounts {
    likes: u64,
    playlists: u64,
    lyrics: u64,
}

#[derive(Serialize)]
struct PlaylistsBackup {
    lists: Vec<ListShape>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LyricsBackup {
    by_track: BTreeMap<String, LyricEntry>,
}

struct RunResetGuard<'a> {
    run_state: &'a Mutex<SyncRunState>,
}

impl Drop for RunResetGuard<'_> {
    fn drop(&mut self) {
        let mut guard = lock_unpoison(self.run_state);
        guard.running = false;
    }
}

/// Core two-way E2EE synchronization engine.
pub struct SyncEngine {
    state_path: PathBuf,
    server_base: Option<String>,
    user_agent: String,
    http: Arc<HttpClientFactory>,
    secrets: Arc<dyn SecretVault>,
    store: Arc<dyn SyncStore>,
    state: Mutex<PersistedState>,
    status_fields: Mutex<StatusFields>,
    dirty: Mutex<DirtyCounters>,
    ignored_sc_token: Mutex<Option<String>>,
    run_state: Mutex<SyncRunState>,
    debounce_notify: Notify,
    debounce_ms: AtomicU64,
    debounce_pending: AtomicBool,
    cached_mode: Mutex<(SyncMode, Option<String>, Option<String>)>,
    mode_hydrated: AtomicBool,
    status_tx: watch::Sender<SyncStatus>,
    events_tx: broadcast::Sender<SyncEvent>,
}

impl SyncEngine {
    /// Creates a new [`SyncEngine`], loading persisted state from `config.state_path` if present.
    pub fn new(
        config: SyncEngineConfig,
        http: Arc<HttpClientFactory>,
        secrets: Arc<dyn SecretVault>,
        store: Arc<dyn SyncStore>,
    ) -> Self {
        let persisted = load_state(&config.state_path);
        let server_base = config
            .server_base
            .map(|s| s.trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty());
        let initial_status = SyncStatus {
            available: server_base.is_some(),
            mode: SyncMode::None,
            login: None,
            key: None,
            state: SyncState::Idle,
            at: persisted.last_at,
            error: None,
            account_login: None,
            needs_update: false,
            signed_out: false,
            brought: None,
            sc_import: None,
        };
        let (status_tx, _) = watch::channel(initial_status);
        let (events_tx, _) = broadcast::channel(64);
        let user_agent = format!("uniplayer/{}", config.app_version);

        Self {
            state_path: config.state_path,
            server_base,
            user_agent,
            http,
            secrets,
            store,
            state: Mutex::new(persisted),
            status_fields: Mutex::new(StatusFields::default()),
            dirty: Mutex::new(DirtyCounters::default()),
            ignored_sc_token: Mutex::new(None),
            run_state: Mutex::new(SyncRunState {
                running: false,
                again: false,
            }),
            debounce_notify: Notify::new(),
            debounce_ms: AtomicU64::new(DEBOUNCE_MS),
            debounce_pending: AtomicBool::new(false),
            cached_mode: Mutex::new((SyncMode::None, None, None)),
            mode_hydrated: AtomicBool::new(false),
            status_tx,
            events_tx,
        }
    }

    /// Returns the shared HTTP client factory.
    #[must_use]
    pub fn http(&self) -> Arc<HttpClientFactory> {
        Arc::clone(&self.http)
    }

    /// Returns the shared secret vault.
    #[must_use]
    pub fn secrets(&self) -> Arc<dyn SecretVault> {
        Arc::clone(&self.secrets)
    }

    /// Returns the configured server base URL, if any.
    #[must_use]
    pub fn server_base(&self) -> Option<&str> {
        self.server_base.as_deref()
    }

    /// Returns the currently signed-in account metadata, if any.
    #[must_use]
    pub fn account_info(&self) -> Option<AccountInfo> {
        lock_unpoison(&self.state).account.clone()
    }

    /// Returns `true` when an account and session token are both present locally.
    pub async fn account_ready(&self) -> bool {
        let has_account = lock_unpoison(&self.state).account.is_some();
        if !has_account {
            return false;
        }
        matches!(
            self.secrets.get(SECRET_ACCOUNT_SESSION).await,
            Ok(Some(s)) if !s.is_empty()
        )
    }

    /// Updates persisted account metadata and refreshes the cached sync status.
    pub async fn set_account(
        &self,
        account: Option<AccountInfo>,
        no_auto_key: bool,
        drop_key_after_sync: bool,
    ) {
        if account.is_none() {
            let _ = self.secrets.delete(SECRET_ACCOUNT_SESSION).await;
        }
        {
            let mut st = lock_unpoison(&self.state);
            st.account = account;
            st.no_auto_key = no_auto_key;
            st.drop_key_after_sync = drop_key_after_sync;
        }
        self.save_state();
        self.refresh_mode_cache().await;
        self.emit_status();
    }

    /// Updates the SoundCloud library import status shown inside [`SyncStatus`].
    pub async fn set_import_status(&self, import_status: Option<ScImportStatus>) {
        lock_unpoison(&self.status_fields).sc_import = import_status;
        self.refresh_mode_cache().await;
        self.emit_status();
    }

    /// Prevents a locally signed-out or rejected SoundCloud token from being re-adopted on sync.
    pub fn ignore_sc_token(&self, token: Option<String>) {
        *lock_unpoison(&self.ignored_sc_token) = token;
    }

    /// Checks whether the vault has seen a live entry or tombstone at `(name, field, key)`.
    #[must_use]
    pub fn vault_entry(&self, name: &str, field: &str, key: &str) -> Option<VaultEntryState> {
        let st = lock_unpoison(&self.state);
        for d in st.docs.values() {
            if d.name != name {
                continue;
            }
            let doc = d.server.as_ref().or(d.shadow.as_ref())?;
            let entry = doc.get(field)?.as_object()?.get(key)?.as_object()?;
            let is_tombstone = entry.get("on").and_then(Value::as_bool) == Some(false)
                || entry.get("text").is_some_and(Value::is_null);
            return Some(if is_tombstone {
                VaultEntryState::Tomb
            } else {
                VaultEntryState::Live
            });
        }
        None
    }

    /// Returns `true` when any playlist document in the vault originated from `from`.
    #[must_use]
    pub fn vault_has_playlist_from(&self, from: &str) -> bool {
        let st = lock_unpoison(&self.state);
        st.docs.values().any(|d| {
            d.name.starts_with("pl:")
                && d.server
                    .as_ref()
                    .or(d.shadow.as_ref())
                    .and_then(|doc| doc.get("from"))
                    .and_then(Value::as_str)
                    == Some(from)
        })
    }

    /// Returns the latest [`SyncStatus`] snapshot.
    #[must_use]
    pub fn status(&self) -> SyncStatus {
        self.status_tx.borrow().clone()
    }

    /// Subscribes to live [`SyncStatus`] updates.
    #[must_use]
    pub fn subscribe_status(&self) -> watch::Receiver<SyncStatus> {
        self.status_tx.subscribe()
    }

    /// Subscribes to [`SyncEvent`] notifications.
    #[must_use]
    pub fn subscribe_events(&self) -> broadcast::Receiver<SyncEvent> {
        self.events_tx.subscribe()
    }

    /// Marks a local domain dirty and schedules a debounced sync pass.
    pub fn notify_changed(&self, kind: DirtyKind) {
        if kind == DirtyKind::History && !self.store.sync_history_enabled() {
            return;
        }
        {
            let mut dirty = lock_unpoison(&self.dirty);
            match kind {
                DirtyKind::Likes => dirty.likes = dirty.likes.saturating_add(1),
                DirtyKind::Playlists => dirty.playlists = dirty.playlists.saturating_add(1),
                DirtyKind::Lyrics => dirty.lyrics = dirty.lyrics.saturating_add(1),
                DirtyKind::Follows => dirty.follows = dirty.follows.saturating_add(1),
                DirtyKind::History => dirty.history = dirty.history.saturating_add(1),
            }
        }
        let delay = if kind == DirtyKind::History {
            HISTORY_DEBOUNCE_MS
        } else {
            DEBOUNCE_MS
        };
        self.debounce_ms.store(delay, Ordering::SeqCst);
        self.debounce_pending.store(true, Ordering::SeqCst);
        self.debounce_notify.notify_one();
    }

    /// Marks listening history dirty and triggers an immediate sync pass.
    pub async fn push_history_now(&self) {
        if !self.store.sync_history_enabled() {
            return;
        }
        lock_unpoison(&self.dirty).history = lock_unpoison(&self.dirty).history.saturating_add(1);
        self.sync_now().await;
    }

    /// Switches this device to the vault identified by a 32-character transfer key and syncs.
    pub async fn use_code(&self, typed: &str) -> Result<(), SyncError> {
        let clean = clean_code(typed)
            .ok_or_else(|| SyncError::BadInput("A transfer key is 32 letters and digits".into()))?;
        self.secrets
            .set(SECRET_BACKUP_KEY, &format_code(&clean))
            .await?;
        lock_unpoison(&self.state).no_auto_key = false;
        self.save_state();
        self.sync_now().await;
        Ok(())
    }

    /// Runs a sync pass now, or coalesces onto the pass already in flight and reruns immediately after.
    pub async fn sync_now(&self) {
        {
            let mut run = lock_unpoison(&self.run_state);
            if run.running {
                run.again = true;
                return;
            }
            run.running = true;
            run.again = false;
        }
        let guard = RunResetGuard {
            run_state: &self.run_state,
        };

        loop {
            if let Err(err) = self.run_once().await {
                match err {
                    SyncError::SignedOut(_) => {}
                    SyncError::VaultHasAccount { .. } => {
                        let mut sf = lock_unpoison(&self.status_fields);
                        sf.state = SyncState::Idle;
                        sf.error = None;
                        drop(sf);
                        self.emit_status();
                    }
                    SyncError::Offline(msg) => {
                        tracing::warn!(error = %msg, "sync offline");
                        let mut sf = lock_unpoison(&self.status_fields);
                        sf.state = SyncState::Offline;
                        sf.error = Some(msg);
                        drop(sf);
                        self.emit_status();
                    }
                    other => {
                        let msg = other.to_string();
                        tracing::warn!(error = %msg, "sync error");
                        let mut sf = lock_unpoison(&self.status_fields);
                        sf.state = SyncState::Error;
                        sf.error = Some(msg);
                        drop(sf);
                        self.emit_status();
                    }
                }
            }
            self.save_state();

            let mut run = lock_unpoison(&self.run_state);
            if run.again {
                run.again = false;
                continue;
            }
            run.running = false;
            break;
        }
        drop(guard);
    }

    /// Spawns the debounced background sync and periodic polling loop.
    #[must_use]
    pub fn start_background_loop(
        self: &Arc<Self>,
        window_visible: Arc<AtomicBool>,
    ) -> tokio::task::JoinHandle<()> {
        let engine = Arc::clone(self);
        tokio::spawn(async move {
            if engine.server_base.is_none() {
                return;
            }
            let debounce_engine = Arc::clone(&engine);
            let debounce_fut = async move {
                loop {
                    debounce_engine.debounce_notify.notified().await;
                    loop {
                        let wait_ms = debounce_engine.debounce_ms.load(Ordering::SeqCst);
                        debounce_engine
                            .debounce_pending
                            .store(false, Ordering::SeqCst);
                        tokio::select! {
                            () = tokio::time::sleep(Duration::from_millis(wait_ms)) => {
                                if !debounce_engine.debounce_pending.load(Ordering::SeqCst) {
                                    break;
                                }
                            }
                            () = debounce_engine.debounce_notify.notified() => {}
                        }
                    }
                    debounce_engine.sync_now().await;
                }
            };

            let poll_engine = Arc::clone(&engine);
            let poll_fut = async move {
                tokio::time::sleep(Duration::from_millis(INITIAL_SYNC_DELAY_MS)).await;
                poll_engine.sync_now().await;

                let mut last_poll = tokio::time::Instant::now();
                loop {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    let interval_ms = if window_visible.load(Ordering::Relaxed) {
                        POLL_MS
                    } else {
                        POLL_HIDDEN_MS
                    };
                    if last_poll.elapsed() < Duration::from_millis(interval_ms.saturating_sub(1000))
                    {
                        continue;
                    }
                    last_poll = tokio::time::Instant::now();
                    poll_engine.poll().await;
                }
            };

            tokio::select! {
                () = debounce_fut => {}
                () = poll_fut => {}
            }
        })
    }

    /// Performs a lightweight `/head` check and triggers a full sync only when server state moved.
    pub async fn poll(&self) {
        if lock_unpoison(&self.run_state).running {
            return;
        }
        let Some(creds) = self.creds().await else {
            let auto_needed = {
                let st = lock_unpoison(&self.state);
                !st.no_auto_key && st.account.is_none()
            };
            if auto_needed && self.has_data() {
                self.sync_now().await;
            }
            return;
        };
        let path = format!("/v1/vault/{}/head", creds.vault);
        let Ok(answer) = self
            .request(
                Method::GET,
                &path,
                RequestOptions {
                    headers: creds.headers,
                    ..RequestOptions::default()
                },
            )
            .await
        else {
            return;
        };
        let up_to_date = if answer.status == 200 {
            let body_seq = answer
                .body
                .as_ref()
                .and_then(|b| b.get("seq"))
                .and_then(value_as_u64);
            let body_legacy = answer
                .body
                .as_ref()
                .and_then(|b| b.get("legacy"))
                .and_then(value_as_u64)
                .unwrap_or(0);
            let st = lock_unpoison(&self.state);
            let state_not_err = lock_unpoison(&self.status_fields).state != SyncState::Error;
            st.vault.as_deref() == Some(creds.vault.as_str())
                && body_seq == Some(st.seq)
                && body_legacy <= st.legacy_at
                && state_not_err
        } else {
            false
        };
        if !up_to_date {
            self.sync_now().await;
        }
    }

    /// Sends an HTTP request to the configured UniPlayer API server.
    pub async fn request(
        &self,
        method: Method,
        path: &str,
        opts: RequestOptions,
    ) -> Result<Answer, SyncError> {
        let base = self.server_base.as_deref().ok_or(SyncError::NoServer)?;
        let client = self
            .http
            .client()
            .map_err(|err| SyncError::Offline(err.to_string()))?;
        let url = format!("{base}{path}");
        let mut headers = HeaderMap::new();
        if let Ok(ua) = HeaderValue::from_str(&self.user_agent) {
            headers.insert(USER_AGENT, ua);
        }
        for (k, v) in opts.headers {
            if let (Ok(name), Ok(val)) = (
                HeaderName::from_bytes(k.as_bytes()),
                HeaderValue::from_str(&v),
            ) {
                headers.insert(name, val);
            }
        }
        if opts.json.is_some() {
            headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        }

        let method_str = method.as_str().to_owned();
        let mut req = client
            .request(method, url)
            .headers(headers)
            .timeout(opts.timeout.unwrap_or(DEFAULT_REQUEST_TIMEOUT));
        if let Some(raw) = opts.raw {
            req = req.body(raw);
        } else if let Some(json) = opts.json {
            let encoded = serde_json::to_vec(&json)?;
            req = req.body(encoded);
        }

        let res = req.send().await.map_err(|err| {
            tracing::warn!(method = %method_str, path, error = %err, "sync HTTP request failed");
            SyncError::Offline("UniPlayer's server didn't answer".to_string())
        })?;
        let status = res.status().as_u16();
        let res_headers = res.headers().clone();

        if opts.binary && (200..300).contains(&status) {
            let bytes = res.bytes().await.map_err(|err| {
                tracing::warn!(
                    method = %method_str,
                    path,
                    status,
                    error = %err,
                    "sync binary response read failed"
                );
                SyncError::Offline("UniPlayer's server didn't answer".to_string())
            })?;
            return Ok(Answer {
                status,
                body: None,
                bytes: Some(bytes.to_vec()),
                headers: res_headers,
            });
        }

        let text = res.text().await.map_err(|err| {
            tracing::warn!(
                method = %method_str,
                path,
                status,
                error = %err,
                "sync text response read failed"
            );
            SyncError::Offline("UniPlayer's server didn't answer".to_string())
        })?;
        let body = if text.is_empty() {
            None
        } else {
            serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|v| match v {
                    Value::Object(m) => Some(m),
                    _ => None,
                })
        };

        Ok(Answer {
            status,
            body,
            bytes: None,
            headers: res_headers,
        })
    }

    async fn run_once(&self) -> Result<(), SyncError> {
        if self.server_base.is_none() {
            return Ok(());
        }
        if self.creds().await.is_none() {
            let should_auto = {
                let st = lock_unpoison(&self.state);
                !st.no_auto_key && st.account.is_none()
            };
            if should_auto && self.has_data() {
                let code = format_code(&new_code());
                let _ = self.secrets.set(SECRET_BACKUP_KEY, &code).await;
            }
        }
        let Some(creds) = self.creds().await else {
            self.refresh_mode_cache().await;
            self.emit_status();
            return Ok(());
        };
        {
            let mut st = lock_unpoison(&self.state);
            if st.vault.as_deref() != Some(creds.vault.as_str()) {
                st.reset_docs(Some(creds.vault.clone()));
            }
        }
        {
            let mut sf = lock_unpoison(&self.status_fields);
            sf.state = SyncState::Syncing;
            sf.error = None;
            sf.account_login = None;
        }
        self.refresh_mode_cache().await;
        self.emit_status();

        let head_path = format!("/v1/vault/{}/head", creds.vault);
        let mut head = self
            .request(
                Method::GET,
                &head_path,
                RequestOptions {
                    headers: creds.headers.clone(),
                    ..RequestOptions::default()
                },
            )
            .await?;
        if head.status == 404 {
            if let Some(write) = &creds.write {
                let create = self
                    .request(
                        Method::POST,
                        "/v1/vault",
                        RequestOptions {
                            json: Some(serde_json::json!({
                                "id": creds.vault,
                                "writeToken": write.as_str(),
                            })),
                            ..RequestOptions::default()
                        },
                    )
                    .await?;
                self.check_answer(&create).await?;
                head = self
                    .request(
                        Method::GET,
                        &head_path,
                        RequestOptions {
                            headers: creds.headers.clone(),
                            ..RequestOptions::default()
                        },
                    )
                    .await?;
            }
        }
        self.check_answer(&head).await?;

        let legacy = head
            .body
            .as_ref()
            .and_then(|b| b.get("legacy"))
            .and_then(value_as_u64);
        let first = {
            let st = lock_unpoison(&self.state);
            !st.docs.values().any(|d| d.shadow.is_some())
        };

        self.pull(&creds).await?;
        self.fold_legacy(&creds, legacy).await;
        self.match_playlists();

        let seen = lock_unpoison(&self.dirty).snapshot();
        lock_unpoison(&self.status_fields).needs_update = false;
        let (plans, new_clock_last, skipped_future) = self.build_plan(&creds);
        self.write_plans(&creds, &plans).await?;
        lock_unpoison(&self.state).clock = new_clock_last;

        let (brought, history_updated) = self.apply_plans(&plans, seen, &skipped_future).await;
        let should_drop_key = {
            let mut st = lock_unpoison(&self.state);
            st.last_at = Some(now_ms_u64());
            if st.drop_key_after_sync && st.account.is_some() {
                st.drop_key_after_sync = false;
                true
            } else {
                false
            }
        };
        if should_drop_key {
            let _ = self.secrets.delete(SECRET_BACKUP_KEY).await;
        }
        self.save_state();

        {
            let mut sf = lock_unpoison(&self.status_fields);
            sf.state = SyncState::Idle;
            sf.error = None;
            sf.signed_out = false;
            if first && (brought.likes > 0 || brought.playlists > 0 || brought.lyrics > 0) {
                sf.brought = Some(SyncBrought {
                    likes: brought.likes,
                    playlists: brought.playlists,
                    lyrics: brought.lyrics,
                });
            }
        }
        self.refresh_mode_cache().await;
        self.emit_status();
        if let Some(history) = history_updated {
            let _ = self.events_tx.send(SyncEvent::HistoryChanged(history));
        }
        if brought.likes > 0 || brought.playlists > 0 || brought.lyrics > 0 || !plans.is_empty() {
            let _ = self.events_tx.send(SyncEvent::Changed);
        }
        let now_dirty = lock_unpoison(&self.dirty).snapshot();
        if now_dirty != seen {
            lock_unpoison(&self.run_state).again = true;
        }
        Ok(())
    }

    async fn creds(&self) -> Option<Creds> {
        let account = lock_unpoison(&self.state).account.clone();
        if let Some(acc) = account {
            let session = self.secrets.get(SECRET_ACCOUNT_SESSION).await.ok()??;
            let vault_key_hex = self.secrets.get(SECRET_VAULT_KEY).await.ok()??;
            if let Some(dek) = hex_decode_32(&vault_key_hex) {
                return Some(Creds {
                    vault: acc.vault,
                    dek,
                    headers: vec![("x-account-session".to_string(), session)],
                    write: None,
                });
            }
        }
        let backup_key = self.secrets.get(SECRET_BACKUP_KEY).await.ok()??;
        let clean = clean_code(&backup_key)?;
        let keys = code_keys(&clean);
        let write_header = keys.write_token.as_str().to_string();
        Some(Creds {
            vault: keys.vault_id,
            dek: keys.dek,
            headers: vec![("x-vault-write".to_string(), write_header)],
            write: Some(keys.write_token),
        })
    }

    /// Refreshes the cached sync mode from the secret vault and publishes the updated status.
    ///
    /// Called at startup right after secret migration so the UI immediately sees signed-in or
    /// migrated accounts instead of waiting for the delayed background sync loop.
    pub async fn refresh_status(&self) {
        self.refresh_mode_cache().await;
        self.emit_status();
    }

    /// Hydrates the cached sync status from the secret vault on first query if not yet loaded.
    pub async fn ensure_status_hydrated(&self) {
        if !self.mode_hydrated.load(Ordering::Acquire) {
            self.refresh_mode_cache().await;
            if self.mode_hydrated.load(Ordering::Acquire) {
                self.emit_status();
            }
        }
    }

    async fn refresh_mode_cache(&self) {
        let account_login = lock_unpoison(&self.state)
            .account
            .as_ref()
            .map(|a| a.login.clone());
        let session = match self.secrets.get(SECRET_ACCOUNT_SESSION).await {
            Ok(val) => val.filter(|s| !s.is_empty()),
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "sync: failed to read account session from vault; keeping cached mode"
                );
                return;
            }
        };
        let backup_key = match self.secrets.get(SECRET_BACKUP_KEY).await {
            Ok(val) => val.filter(|s| !s.is_empty()),
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "sync: failed to read backup key from vault; keeping cached mode"
                );
                return;
            }
        };
        let next = if let (Some(login), Some(_)) = (account_login, session) {
            (SyncMode::Account, Some(login), None)
        } else if let Some(key) = backup_key {
            (SyncMode::Key, None, Some(key))
        } else {
            (SyncMode::None, None, None)
        };
        *lock_unpoison(&self.cached_mode) = next;
        self.status_tx.send_replace(self.build_status());
        self.mode_hydrated.store(true, Ordering::Release);
    }

    fn build_status(&self) -> SyncStatus {
        let (mode, login, key) = lock_unpoison(&self.cached_mode).clone();
        let last_at = lock_unpoison(&self.state).last_at;
        let sf = lock_unpoison(&self.status_fields);
        SyncStatus {
            available: self.server_base.is_some(),
            mode,
            login,
            key,
            state: sf.state,
            at: last_at,
            error: sf.error.clone(),
            account_login: sf.account_login.clone(),
            needs_update: sf.needs_update,
            signed_out: sf.signed_out,
            brought: sf.brought,
            sc_import: sf.sc_import.clone(),
        }
    }

    fn emit_status(&self) {
        let status = self.build_status();
        self.status_tx.send_replace(status.clone());
        let _ = self.events_tx.send(SyncEvent::Status(status));
    }

    async fn session_ended(&self, why: &str) {
        tracing::warn!(reason = %why, "sync: signed out");
        let _ = self.secrets.delete(SECRET_ACCOUNT_SESSION).await;
        let _ = self.secrets.delete(SECRET_VAULT_KEY).await;
        {
            let mut st = lock_unpoison(&self.state);
            st.account = None;
            st.no_auto_key = true;
        }
        self.save_state();
        {
            let mut sf = lock_unpoison(&self.status_fields);
            sf.state = SyncState::Idle;
            sf.signed_out = true;
            sf.error = None;
        }
        self.refresh_mode_cache().await;
        self.emit_status();
    }

    async fn check_answer(&self, answer: &Answer) -> Result<(), SyncError> {
        if answer.status < 400 {
            return Ok(());
        }
        let msg = answer.error_message();
        let has_account = lock_unpoison(&self.state).account.is_some();
        if answer.status == 401
            && has_account
            && answer
                .body
                .as_ref()
                .and_then(|b| b.get("error"))
                .and_then(Value::as_str)
                .is_some()
        {
            self.session_ended(&msg).await;
            return Err(SyncError::SignedOut(msg));
        }
        if answer.status == 401 && has_account {
            tracing::warn!(
                status = answer.status,
                message = %msg,
                "sync: ignoring non-API 401 without JSON error field; preserving local session"
            );
            return Err(SyncError::Api {
                status: 401,
                message: msg,
            });
        }
        if answer.status == 410 {
            self.session_ended("the account has a new recovery code")
                .await;
            return Err(SyncError::SignedOut(
                "the account has a new recovery code".to_string(),
            ));
        }
        if answer.status == 423 {
            let login = answer
                .body
                .as_ref()
                .and_then(|b| b.get("login"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            lock_unpoison(&self.status_fields).account_login = Some(login.clone());
            return Err(SyncError::VaultHasAccount { login });
        }
        Err(SyncError::Api {
            status: answer.status,
            message: msg,
        })
    }

    fn read_doc(&self, creds: &Creds, id: &str, b64: &str) -> Option<Doc> {
        let raw = B64.decode(b64).ok()?;
        let json = match open_doc(&creds.dek, &creds.vault, id, &raw) {
            Ok(s) => s,
            Err(err) => {
                tracing::warn!(error = %err, "sync: a document didn't open");
                return None;
            }
        };
        let value: Value = serde_json::from_str(&json).ok()?;
        let doc = match value {
            Value::Object(m) => m,
            _ => return None,
        };
        let name = doc.get("name").and_then(Value::as_str)?;
        if !doc.get("kind").is_some_and(Value::is_string) {
            return None;
        }
        if doc_id(&creds.dek, name) != id {
            return None;
        }
        Some(doc)
    }

    async fn pull(&self, creds: &Creds) -> Result<(), SyncError> {
        for _ in 0..MAX_PULL_PAGES {
            let seq = lock_unpoison(&self.state).seq;
            let path = format!("/v1/vault/{}/changes?since={seq}", creds.vault);
            let answer = self
                .request(
                    Method::GET,
                    &path,
                    RequestOptions {
                        headers: creds.headers.clone(),
                        ..RequestOptions::default()
                    },
                )
                .await?;
            self.check_answer(&answer).await?;
            let body = answer
                .body
                .ok_or_else(|| SyncError::BadFormat("empty changes response".to_string()))?;
            let server_time = body
                .get("serverTime")
                .and_then(value_as_i64)
                .unwrap_or_else(now_ms_i64);
            let reset = body.get("reset").and_then(Value::as_bool).unwrap_or(false);
            let next_seq = body.get("seq").and_then(value_as_u64).unwrap_or(seq);
            let more = body.get("more").and_then(Value::as_bool).unwrap_or(false);

            {
                let mut st = lock_unpoison(&self.state);
                st.offset = server_time.saturating_sub(now_ms_i64());
                if reset {
                    tracing::info!("sync: away too long, syncing everything again");
                    st.reset_docs(Some(creds.vault.clone()));
                    continue;
                }
            }

            let items = body
                .get("docs")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            for item in items {
                let Some(obj) = item.as_object() else {
                    continue;
                };
                let Some(doc_key) = obj.get("doc").and_then(Value::as_str) else {
                    continue;
                };
                let version = obj.get("version").and_then(value_as_u64).unwrap_or(0);
                let data_b64 = obj.get("data").and_then(Value::as_str);
                let decoded = data_b64.and_then(|b64| self.read_doc(creds, doc_key, b64));

                let mut st = lock_unpoison(&self.state);
                let was = st.docs.get(doc_key).cloned();
                if let (Some(d), Some(w)) = (&decoded, &was) {
                    let rev = d.get("rev").and_then(value_as_i64).unwrap_or(0);
                    if rev < w.rev {
                        tracing::warn!(name = %w.name, "sync: refused an older version");
                        continue;
                    }
                }
                if data_b64.is_some() && decoded.is_none() {
                    let next = DocState {
                        name: was.as_ref().map_or_else(String::new, |w| w.name.clone()),
                        version,
                        server: was.as_ref().and_then(|w| w.server.clone()),
                        shadow: was.as_ref().and_then(|w| w.shadow.clone()),
                        rev: was.as_ref().map_or(0, |w| w.rev),
                    };
                    st.docs.insert(doc_key.to_string(), next);
                    continue;
                }
                let next_name = decoded
                    .as_ref()
                    .and_then(|d| d.get("name").and_then(Value::as_str))
                    .map(ToString::to_string)
                    .or_else(|| was.as_ref().map(|w| w.name.clone()))
                    .unwrap_or_default();
                let next_rev = decoded
                    .as_ref()
                    .and_then(|d| d.get("rev").and_then(value_as_i64))
                    .unwrap_or(0)
                    .max(was.as_ref().map_or(0, |w| w.rev));
                let next = DocState {
                    name: next_name,
                    version,
                    server: decoded,
                    shadow: was.and_then(|w| w.shadow),
                    rev: next_rev,
                };
                st.docs.insert(doc_key.to_string(), next);
            }

            lock_unpoison(&self.state).seq = next_seq;
            if !more {
                return Ok(());
            }
        }
        Ok(())
    }

    async fn fold_legacy(&self, creds: &Creds, updated: Option<u64>) {
        let Some(updated_at) = updated else {
            return;
        };
        let after = {
            let st = lock_unpoison(&self.state);
            if updated_at == 0 || updated_at <= st.legacy_at {
                return;
            }
            st.legacy_at
        };

        let path = format!("/v1/vault/{}/legacy", creds.vault);
        let Ok(answer) = self
            .request(
                Method::GET,
                &path,
                RequestOptions {
                    headers: creds.headers.clone(),
                    binary: true,
                    ..RequestOptions::default()
                },
            )
            .await
        else {
            return;
        };
        if answer.status == 404 {
            lock_unpoison(&self.state).legacy_at = updated_at;
            return;
        }
        let Some(bytes) = answer.bytes else {
            let _ = self.check_answer(&answer).await;
            return;
        };

        match open_legacy_backup(&creds.dek, &bytes)
            .and_then(|json| serde_json::from_str::<Value>(&json).map_err(SyncError::from))
        {
            Ok(Value::Object(payload)) => {
                self.apply_legacy_payload(&payload, after).await;
                tracing::info!("sync: folded in the old backup");
            }
            Ok(_) => {
                tracing::warn!("sync: the old backup was not a JSON object");
            }
            Err(err) => {
                tracing::warn!(error = %err, "sync: the old backup didn't open");
            }
        }
        lock_unpoison(&self.state).legacy_at = updated_at;
    }

    async fn apply_legacy_payload(&self, payload: &Map<String, Value>, after: u64) {
        if let Some(likes_obj) = payload.get("likes").and_then(Value::as_object) {
            let liked = likes_obj
                .get("liked")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| {
                            let obj = v.as_object()?;
                            let at = obj.get("at").and_then(value_as_u64).unwrap_or(0);
                            if at <= after {
                                return None;
                            }
                            let id = obj.get("id").and_then(value_as_u64)?;
                            Some(crate::docs::LikedTrack { id, at })
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let playlists = likes_obj
                .get("playlists")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| {
                            let obj = v.as_object()?;
                            let at = obj.get("at").and_then(value_as_u64).unwrap_or(0);
                            if at <= after {
                                return None;
                            }
                            let pl = obj.get("playlist")?.as_object()?.clone();
                            Some(crate::docs::LikedPlaylist { playlist: pl, at })
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            self.store.merge_likes(LikesShape {
                liked,
                hidden: Vec::new(),
                playlists,
                hidden_playlists: Vec::new(),
            });
        }
        if let Some(playlists_str) = payload.get("playlists").and_then(Value::as_str) {
            if let Ok(Value::Object(mut file)) = serde_json::from_str::<Value>(playlists_str) {
                let filtered = file
                    .get("playlists")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter(|v| {
                                v.as_object()
                                    .and_then(|o| o.get("created"))
                                    .and_then(value_as_u64)
                                    .unwrap_or(0)
                                    > after
                            })
                            .cloned()
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                file.insert("playlists".to_string(), Value::Array(filtered));
                if let Ok(serialized) = serde_json::to_string(&Value::Object(file)) {
                    self.store.import_local_playlists_json(&serialized);
                }
            }
        }
        if let Some(lyrics_obj) = payload.get("ownLyrics").and_then(Value::as_object) {
            let mut merged = BTreeMap::new();
            for (k, v) in lyrics_obj {
                if let Some(obj) = v.as_object() {
                    let at = obj.get("at").and_then(value_as_u64).unwrap_or(0);
                    if at > after {
                        if let Some(text) = obj.get("text").and_then(Value::as_str) {
                            merged.insert(
                                k.clone(),
                                LyricEntry {
                                    text: text.to_string(),
                                    at,
                                },
                            );
                        }
                    }
                }
            }
            if !merged.is_empty() {
                self.store.merge_own_lyrics(merged);
            }
        }
        if let Some(friend) = payload.get("friend").and_then(Value::as_str) {
            if !friend.is_empty() && self.store.friend_secret().is_none() {
                self.store.adopt_friend_secret(friend.to_string()).await;
            }
        }
    }

    fn match_playlists(&self) {
        let (known, by_key): (BTreeSet<String>, BTreeMap<String, String>) = {
            let st = lock_unpoison(&self.state);
            let mut known = BTreeSet::new();
            let mut by_key = BTreeMap::new();
            for d in st.docs.values() {
                known.insert(d.name.clone());
                if let Some(server) = &d.server {
                    if server.get("kind").and_then(Value::as_str) == Some("playlist") {
                        if let Some(list) = playlist_from(server) {
                            let ids: Vec<u64> = list.items.iter().map(|i| i.id).collect();
                            by_key.insert(list_key(&list.title, &ids), list.id);
                        }
                    }
                }
            }
            (known, by_key)
        };

        let existing = self.store.playlists_data();
        let existing_ids: BTreeSet<String> = existing.iter().map(|l| l.id.clone()).collect();
        for l in &existing {
            if known.contains(&format!("pl:{}", l.id)) {
                continue;
            }
            let ids: Vec<u64> = l
                .items
                .iter()
                .filter(|i| !is_local_track(i.id))
                .map(|i| i.id)
                .collect();
            if let Some(target_id) = by_key.get(&list_key(&l.title, &ids)) {
                if !existing_ids.contains(target_id) {
                    self.store.rename_playlist_id(&l.id, target_id);
                }
            }
        }
    }

    fn build_plan(&self, creds: &Creds) -> (Vec<Plan>, i64, BTreeSet<String>) {
        let (tag, mut clock, offset, docs_snapshot, by_name) = {
            let st = lock_unpoison(&self.state);
            let mut by_name = BTreeMap::new();
            for (id, d) in &st.docs {
                by_name.insert(d.name.clone(), id.clone());
            }
            (
                st.tag.clone(),
                ClockState {
                    last: st.clock,
                    offset: st.offset,
                },
                st.offset,
                st.docs.clone(),
                by_name,
            )
        };

        for d in docs_snapshot.values() {
            if let Some(server) = &d.server {
                for at in stamps_of(server) {
                    hlc_observe(&mut clock, at);
                }
            }
        }

        let server_now_ms = now_ms_i64().saturating_add(offset);
        let cap = Some(cap_for(server_now_ms));
        let gc_before = server_now_ms
            .saturating_sub(TOMB_DAYS.saturating_mul(86_400_000))
            .saturating_mul(1000);
        let mut needs_update = false;
        let mut skipped_future = BTreeSet::new();
        let mut plans = Vec::new();

        type ChangeBuilder<'a> =
            &'a mut dyn FnMut(Option<&Doc>, Option<&Doc>, &mut ClockState) -> Option<Doc>;
        let mut add_plan = |name: &str, kind: &str, build_changes: ChangeBuilder<'_>| {
            if !known_name(name) {
                return;
            }
            let id = doc_id(&creds.dek, name);
            let doc_state = by_name
                .get(name)
                .and_then(|existing_id| docs_snapshot.get(existing_id))
                .or_else(|| docs_snapshot.get(&id));
            let server = doc_state.and_then(|d| d.server.as_ref());
            if let Some(s) = server {
                if s.get("v").and_then(value_as_i64).unwrap_or(0) > SCHEMA_V {
                    needs_update = true;
                    skipped_future.insert(name.to_string());
                    return;
                }
            }
            let shadow = doc_state.and_then(|d| d.shadow.as_ref());
            let changes = build_changes(shadow, server, &mut clock);
            let base = server.cloned().unwrap_or_else(|| empty_doc(kind, name));
            let overlay = changes.clone().unwrap_or_else(|| empty_doc(kind, name));
            let merged = gc_doc(&merge_docs(&base, &overlay, cap), gc_before);
            plans.push(Plan {
                id,
                name: name.to_string(),
                kind: kind.to_string(),
                changes,
                merged,
            });
        };

        // Likes
        let mut likes = self.store.likes_data();
        likes.liked.retain(|l| !is_local_track(l.id));
        add_plan("likes", "likes", &mut |shadow, _server, clk| {
            let tag_ref = &tag;
            let mut stamp = || Stamp {
                at: hlc_tick(clk, now_ms_i64()),
                by: tag_ref.clone(),
            };
            Some(likes_changes(&likes, shadow, &mut stamp, shadow.is_none()))
        });

        // Own lyrics shards (local-file lyrics stay local and are never uploaded).
        let own: BTreeMap<String, LyricEntry> = self
            .store
            .own_lyrics_data()
            .into_iter()
            .filter(|(id, _)| !is_local_track_key(id))
            .collect();
        let mut active_shards = BTreeSet::new();
        for id in own.keys() {
            active_shards.insert(lyrics_shard(id));
        }
        for name in by_name.keys() {
            if let Some(shard) = name.strip_prefix("lyrics:") {
                active_shards.insert(shard.to_string());
            }
        }
        for shard in LYRICS_SHARDS {
            if !active_shards.contains(shard) {
                continue;
            }
            let doc_name = format!("lyrics:{shard}");
            add_plan(&doc_name, "lyrics", &mut |shadow, _server, clk| {
                let tag_ref = &tag;
                let mut stamp = || Stamp {
                    at: hlc_tick(clk, now_ms_i64()),
                    by: tag_ref.clone(),
                };
                Some(lyrics_changes(
                    &own,
                    shard,
                    shadow,
                    &mut stamp,
                    shadow.is_none(),
                ))
            });
        }

        // Own playlists
        let lists_vec = self.store.playlists_data();
        let mut lists_map: BTreeMap<String, ListShape> = BTreeMap::new();
        for l in lists_vec {
            lists_map.insert(l.id.clone(), l);
        }
        let mut pl_names = BTreeSet::new();
        for id in lists_map.keys() {
            pl_names.insert(format!("pl:{id}"));
        }
        for name in by_name.keys() {
            if name.starts_with("pl:") {
                pl_names.insert(name.clone());
            }
        }
        for name in pl_names {
            let id = name.strip_prefix("pl:").unwrap_or("");
            let filtered = lists_map.get(id).map(|l| {
                let mut copy = l.clone();
                copy.items.retain(|i| !is_local_track(i.id));
                copy
            });
            add_plan(&name, "playlist", &mut |shadow, server, clk| {
                let tag_ref = &tag;
                let mut stamp = || Stamp {
                    at: hlc_tick(clk, now_ms_i64()),
                    by: tag_ref.clone(),
                };
                if filtered.is_some() || shadow.is_some() {
                    let effective_shadow =
                        shadow.or(if filtered.is_none() { server } else { None });
                    playlist_changes(
                        filtered.as_ref(),
                        effective_shadow,
                        &mut stamp,
                        shadow.is_none(),
                    )
                } else {
                    None
                }
            });
        }

        // Follows
        let follows = self.store.follows_data();
        add_plan("follows", "follows", &mut |shadow, _server, clk| {
            let tag_ref = &tag;
            let mut stamp = || Stamp {
                at: hlc_tick(clk, now_ms_i64()),
                by: tag_ref.clone(),
            };
            Some(follows_changes(
                &follows,
                shadow,
                &mut stamp,
                shadow.is_none(),
            ))
        });

        // History (opt-in)
        if self.store.sync_history_enabled() {
            let history = self.store.history_data();
            let now = now_ms_u64();
            add_plan("history", "history", &mut |shadow, _server, clk| {
                let tag_ref = &tag;
                let mut stamp = || Stamp {
                    at: hlc_tick(clk, now_ms_i64()),
                    by: tag_ref.clone(),
                };
                Some(history_changes(
                    &history,
                    shadow,
                    &mut stamp,
                    shadow.is_none(),
                    now,
                ))
            });
        }

        // Secrets (friend code + SoundCloud session token)
        let friend = self.store.friend_secret();
        let ignored = lock_unpoison(&self.ignored_sc_token).clone();
        let sc_token = self
            .store
            .sc_token()
            .filter(|tok| ignored.as_deref() != Some(tok.as_str()));
        add_plan("secrets", "secrets", &mut |shadow, server, clk| {
            let tag_ref = &tag;
            let mut stamp = || Stamp {
                at: hlc_tick(clk, now_ms_i64()),
                by: tag_ref.clone(),
            };
            Some(secrets_changes(
                friend.as_deref(),
                sc_token.as_deref(),
                shadow,
                server,
                &mut stamp,
            ))
        });

        if needs_update {
            lock_unpoison(&self.status_fields).needs_update = true;
        }
        (plans, clock.last, skipped_future)
    }

    async fn write_plans(&self, creds: &Creds, plans: &[Plan]) -> Result<(), SyncError> {
        let mut todo: Vec<(usize, Doc)> = {
            let st = lock_unpoison(&self.state);
            plans
                .iter()
                .enumerate()
                .filter_map(|(idx, p)| {
                    let server = st.docs.get(&p.id).and_then(|d| d.server.as_ref());
                    if same_content(Some(&p.merged), server) {
                        return None;
                    }
                    if is_empty_doc(&p.merged) && server.is_none() {
                        return None;
                    }
                    Some((idx, p.merged.clone()))
                })
                .collect()
        };

        for attempt in 0..MAX_CONFLICT_ATTEMPTS {
            if todo.is_empty() {
                return Ok(());
            }
            let sealed: Vec<SealedPlan> = {
                let st = lock_unpoison(&self.state);
                let mut out = Vec::with_capacity(todo.len());
                for (idx, merged) in &todo {
                    let p = &plans[*idx];
                    let prev_rev = st.docs.get(&p.id).map_or(0, |d| d.rev);
                    let merged_rev = merged.get("rev").and_then(value_as_i64).unwrap_or(0);
                    let mut doc = merged.clone();
                    doc.insert("rev".to_string(), Value::from(prev_rev.max(merged_rev) + 1));
                    doc.insert("by".to_string(), Value::String(st.tag.clone()));
                    let json = serde_json::to_string(&Value::Object(doc.clone()))?;
                    let compress = doc.get("kind").and_then(Value::as_str) != Some("secrets");
                    let data = seal_doc(&creds.dek, &creds.vault, &p.id, &json, compress)?;
                    out.push(SealedPlan {
                        id: p.id.clone(),
                        name: p.name.clone(),
                        doc,
                        data,
                    });
                }
                out
            };

            let mut conflicts: Vec<ConflictItem> = Vec::new();
            for chunk in sealed.chunks(BATCH_CHUNK_SIZE) {
                if chunk.len() == 1 {
                    let item = &chunk[0];
                    let ver = lock_unpoison(&self.state)
                        .docs
                        .get(&item.id)
                        .map_or(0, |d| d.version);
                    let mut headers = creds.headers.clone();
                    headers.push(("if-match".to_string(), format!("\"{ver}\"")));
                    let path = format!("/v1/vault/{}/docs/{}", creds.vault, item.id);
                    let answer = self
                        .request(
                            Method::PUT,
                            &path,
                            RequestOptions {
                                raw: Some(item.data.clone()),
                                headers,
                                ..RequestOptions::default()
                            },
                        )
                        .await?;
                    if answer.status == 409 {
                        let version = answer
                            .body
                            .as_ref()
                            .and_then(|b| b.get("version"))
                            .and_then(value_as_u64)
                            .unwrap_or(0);
                        let data = answer
                            .body
                            .as_ref()
                            .and_then(|b| b.get("data"))
                            .and_then(Value::as_str)
                            .map(ToString::to_string);
                        conflicts.push(ConflictItem {
                            doc: item.id.clone(),
                            version,
                            data,
                        });
                    } else {
                        self.check_answer(&answer).await?;
                        if answer.status == 200 {
                            let new_ver = answer
                                .body
                                .as_ref()
                                .and_then(|b| b.get("version"))
                                .and_then(value_as_u64)
                                .unwrap_or(ver + 1);
                            self.mark_written(&item.id, &item.name, item.doc.clone(), new_ver);
                        }
                    }
                } else {
                    let docs_payload: Vec<Value> = {
                        let st = lock_unpoison(&self.state);
                        chunk
                            .iter()
                            .map(|item| {
                                let ver = st.docs.get(&item.id).map_or(0, |d| d.version);
                                serde_json::json!({
                                    "doc": item.id,
                                    "ifMatch": ver,
                                    "data": B64.encode(&item.data),
                                })
                            })
                            .collect()
                    };
                    let path = format!("/v1/vault/{}/batch", creds.vault);
                    let answer = self
                        .request(
                            Method::POST,
                            &path,
                            RequestOptions {
                                json: Some(serde_json::json!({ "docs": docs_payload })),
                                headers: creds.headers.clone(),
                                timeout: Some(BATCH_REQUEST_TIMEOUT),
                                ..RequestOptions::default()
                            },
                        )
                        .await?;
                    if answer.status == 409 {
                        if let Some(arr) = answer
                            .body
                            .as_ref()
                            .and_then(|b| b.get("conflicts"))
                            .and_then(Value::as_array)
                        {
                            for c in arr {
                                if let Some(obj) = c.as_object() {
                                    if let Some(doc_id_str) = obj.get("doc").and_then(Value::as_str)
                                    {
                                        conflicts.push(ConflictItem {
                                            doc: doc_id_str.to_string(),
                                            version: obj
                                                .get("version")
                                                .and_then(value_as_u64)
                                                .unwrap_or(0),
                                            data: obj
                                                .get("data")
                                                .and_then(Value::as_str)
                                                .map(ToString::to_string),
                                        });
                                    }
                                }
                            }
                        }
                    } else {
                        self.check_answer(&answer).await?;
                        if answer.status == 200 {
                            let versions = answer
                                .body
                                .as_ref()
                                .and_then(|b| b.get("versions"))
                                .and_then(Value::as_object);
                            for item in chunk {
                                let new_ver = versions
                                    .and_then(|m| m.get(&item.id))
                                    .and_then(value_as_u64)
                                    .unwrap_or(0);
                                self.mark_written(&item.id, &item.name, item.doc.clone(), new_ver);
                            }
                        }
                    }
                }
            }

            if conflicts.is_empty() {
                return Ok(());
            }

            let conflict_ids: BTreeSet<String> = conflicts.iter().map(|c| c.doc.clone()).collect();
            let offset = lock_unpoison(&self.state).offset;
            let cap = Some(cap_for(now_ms_i64().saturating_add(offset)));
            for k in conflicts {
                let decoded = k
                    .data
                    .as_deref()
                    .and_then(|b64| self.read_doc(creds, &k.doc, b64));
                let mut st = lock_unpoison(&self.state);
                let was = st.docs.get(&k.doc).cloned();
                let next_name = was
                    .as_ref()
                    .map(|w| w.name.clone())
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        decoded
                            .as_ref()
                            .and_then(|d| d.get("name").and_then(Value::as_str))
                            .map(ToString::to_string)
                    })
                    .unwrap_or_default();
                let next_rev = was.as_ref().map_or(0, |w| w.rev).max(
                    decoded
                        .as_ref()
                        .and_then(|d| d.get("rev").and_then(value_as_i64))
                        .unwrap_or(0),
                );
                st.docs.insert(
                    k.doc,
                    DocState {
                        name: next_name,
                        version: k.version,
                        server: decoded,
                        shadow: was.and_then(|w| w.shadow),
                        rev: next_rev,
                    },
                );
            }

            todo = {
                let st = lock_unpoison(&self.state);
                todo.into_iter()
                    .filter_map(|(idx, _)| {
                        let p = &plans[idx];
                        if !conflict_ids.contains(&p.id) {
                            return None;
                        }
                        let server = st.docs.get(&p.id).and_then(|d| d.server.as_ref());
                        let base = server
                            .cloned()
                            .unwrap_or_else(|| empty_doc(&p.kind, &p.name));
                        let overlay = p
                            .changes
                            .clone()
                            .unwrap_or_else(|| empty_doc(&p.kind, &p.name));
                        let remerged = merge_docs(&base, &overlay, cap);
                        if same_content(Some(&remerged), server) {
                            None
                        } else {
                            Some((idx, remerged))
                        }
                    })
                    .collect()
            };

            let backoff_ms = 300_u64.saturating_mul(u64::try_from(attempt + 1).unwrap_or(1));
            tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
        }

        if todo.is_empty() {
            Ok(())
        } else {
            Err(SyncError::ConflictRetryExhausted)
        }
    }

    fn mark_written(&self, id: &str, name: &str, doc: Doc, version: u64) {
        let rev = doc.get("rev").and_then(value_as_i64).unwrap_or(0);
        let mut st = lock_unpoison(&self.state);
        let shadow = st.docs.get(id).and_then(|d| d.shadow.clone());
        st.docs.insert(
            id.to_string(),
            DocState {
                name: name.to_string(),
                version,
                server: Some(doc),
                shadow,
                rev,
            },
        );
    }

    async fn apply_plans(
        &self,
        plans: &[Plan],
        seen: (u64, u64, u64, u64, u64),
        skipped_future: &BTreeSet<String>,
    ) -> (BroughtCounts, Option<ListeningHistory>) {
        let now_dirty = lock_unpoison(&self.dirty).snapshot();
        let mut brought = BroughtCounts {
            likes: 0,
            playlists: 0,
            lyrics: 0,
        };
        let mut history_updated = None;

        let doc_of = |p: &Plan| -> Doc {
            let st = lock_unpoison(&self.state);
            st.docs
                .get(&p.id)
                .and_then(|d| d.server.clone())
                .unwrap_or_else(|| p.merged.clone())
        };
        let settle = |selected: &[&Plan]| {
            let mut st = lock_unpoison(&self.state);
            for p in selected {
                if let Some(d) = st.docs.get_mut(&p.id) {
                    d.shadow = d.server.clone().or_else(|| Some(p.merged.clone()));
                }
            }
        };

        // Likes
        let likes_plans: Vec<&Plan> = plans.iter().filter(|p| p.name == "likes").collect();
        if now_dirty.0 == seen.0 {
            if let Some(lp) = likes_plans.first() {
                let before = self.store.likes_data().liked.len() as u64;
                let mut next = likes_from(&doc_of(lp));
                let local_only: Vec<_> = self
                    .store
                    .likes_data()
                    .liked
                    .into_iter()
                    .filter(|l| is_local_track(l.id))
                    .collect();
                next.liked.extend(local_only);
                self.store.apply_likes(next);
                let after = self.store.likes_data().liked.len() as u64;
                brought.likes = after.saturating_sub(before);
                settle(&likes_plans);
            }
        }

        // Playlists
        let list_plans: Vec<&Plan> = plans.iter().filter(|p| p.name.starts_with("pl:")).collect();
        if now_dirty.1 == seen.1 {
            let current = self.store.playlists_data();
            let here: BTreeMap<String, ListShape> =
                current.iter().map(|l| (l.id.clone(), l.clone())).collect();
            let mut next = Vec::new();
            for p in &list_plans {
                let Some(mut pl) = playlist_from(&doc_of(p)) else {
                    continue;
                };
                if let Some(local_pl) = here.get(&pl.id) {
                    pl.items = merge_local_playlist_items(pl.items, &local_pl.items);
                }
                next.push(pl);
            }
            if !skipped_future.is_empty() {
                for local_pl in &current {
                    if skipped_future.contains(&format!("pl:{}", local_pl.id)) {
                        next.push(local_pl.clone());
                    }
                }
            }
            next.sort_by_key(|a| a.created);
            brought.playlists = (next.len() as u64).saturating_sub(here.len() as u64);
            let next_val = serde_json::to_value(&next).unwrap_or(Value::Null);
            let here_val = serde_json::to_value(&current).unwrap_or(Value::Null);
            if canon(&next_val) != canon(&here_val) {
                let next_by_id: BTreeMap<&str, &ListShape> =
                    next.iter().map(|l| (l.id.as_str(), l)).collect();
                let local_changed = current
                    .iter()
                    .any(|prev| next_by_id.get(prev.id.as_str()).copied() != Some(prev));
                if local_changed {
                    self.save_backup_snapshot(
                        "local-playlists.json",
                        PlaylistsBackup { lists: current },
                    )
                    .await;
                }
                self.store.apply_playlists(next);
            }
            settle(&list_plans);
        }

        // Lyrics
        let lyrics_plans: Vec<&Plan> = plans
            .iter()
            .filter(|p| p.name.starts_with("lyrics:"))
            .collect();
        if now_dirty.2 == seen.2 {
            let current = self.store.own_lyrics_data();
            let before = current.len() as u64;
            let mut all = BTreeMap::new();
            for p in &lyrics_plans {
                for (id, entry) in lyrics_from(&doc_of(p)) {
                    if !is_local_track_key(&id) {
                        all.insert(id, entry);
                    }
                }
            }
            for (id, entry) in &current {
                if is_local_track_key(id)
                    || (!skipped_future.is_empty()
                        && skipped_future.contains(&format!("lyrics:{}", lyrics_shard(id))))
                {
                    all.insert(id.clone(), entry.clone());
                }
            }
            let all_val = serde_json::to_value(&all).unwrap_or(Value::Null);
            let cur_val = serde_json::to_value(&current).unwrap_or(Value::Null);
            if canon(&all_val) != canon(&cur_val) {
                let local_changed = current.iter().any(|(id, prev)| all.get(id) != Some(prev));
                if local_changed {
                    self.save_backup_snapshot(
                        "lyrics-own.json",
                        LyricsBackup { by_track: current },
                    )
                    .await;
                }
                self.store.apply_own_lyrics(all.clone());
            }
            brought.lyrics = (all.len() as u64).saturating_sub(before);
            settle(&lyrics_plans);
        }

        // Follows
        let follows_plans: Vec<&Plan> = plans.iter().filter(|p| p.name == "follows").collect();
        if now_dirty.3 == seen.3 {
            if let Some(fp) = follows_plans.first() {
                let all = follows_from(&doc_of(fp));
                let current = self.store.follows_data();
                let all_val = serde_json::to_value(&all).unwrap_or(Value::Null);
                let cur_val = serde_json::to_value(&current).unwrap_or(Value::Null);
                if canon(&all_val) != canon(&cur_val) {
                    self.store.apply_follows(all);
                }
                settle(&follows_plans);
            }
        }

        // History
        let history_plans: Vec<&Plan> = plans.iter().filter(|p| p.name == "history").collect();
        if now_dirty.4 == seen.4 && self.store.sync_history_enabled() {
            if let Some(hp) = history_plans.first() {
                let all = history_from(&doc_of(hp));
                let current = self.store.history_data();
                if canon(&history_sync_view(&all)) != canon(&history_sync_view(&current)) {
                    self.store.apply_history(all.clone());
                    history_updated = Some(all);
                }
                settle(&history_plans);
            }
        }

        // Secrets
        let secrets_plans: Vec<&Plan> = plans.iter().filter(|p| p.name == "secrets").collect();
        if let Some(sp) = secrets_plans.first() {
            let doc = doc_of(sp);
            if let Some(friend) = friend_from(Some(&doc)) {
                if self.store.friend_secret().is_none() {
                    self.store.adopt_friend_secret(friend).await;
                }
            }
            if let Some(tok) = sc_token_from(Some(&doc)) {
                let ignored = lock_unpoison(&self.ignored_sc_token).clone();
                if ignored.as_deref() != Some(tok.as_str()) && self.store.sc_token().is_none() {
                    self.store.adopt_sc_token(tok).await;
                }
            }
            settle(&secrets_plans);
        }

        (brought, history_updated)
    }

    fn has_data(&self) -> bool {
        let likes = self.store.likes_data();
        if likes.liked.iter().any(|l| !is_local_track(l.id)) || !likes.playlists.is_empty() {
            return true;
        }
        if !self.store.playlists_data().is_empty() || !self.store.own_lyrics_data().is_empty() {
            return true;
        }
        if self.store.sync_history_enabled() {
            let h = self.store.history_data();
            if h.tracks.iter().any(|x| !is_local_track(x.track.id))
                || !h.playlists.is_empty()
                || h.stations.iter().any(|x| !is_local_track(x.seed.id))
            {
                return true;
            }
        }
        false
    }

    async fn save_backup_snapshot<T: Serialize + Send + 'static>(
        &self,
        file_name: &str,
        payload: T,
    ) {
        let Some(data_dir) = self.state_path.parent() else {
            return;
        };
        if data_dir.as_os_str().is_empty() {
            return;
        }
        let path = data_dir.join("sync-backups").join(file_name);
        let file_name_owned = file_name.to_string();
        let join = tokio::task::spawn_blocking(move || {
            let bytes = match serde_json::to_vec(&payload) {
                Ok(b) => b,
                Err(err) => {
                    tracing::warn!(
                        file = %file_name_owned,
                        error = %err,
                        "sync: failed to serialize backup snapshot"
                    );
                    return;
                }
            };
            if let Err(err) = write_file_atomic(
                &path,
                &bytes,
                &AtomicWriteOptions {
                    mode: None,
                    backup: false,
                },
            ) {
                tracing::warn!(
                    path = %path.display(),
                    error = %err,
                    "sync: failed to write backup snapshot"
                );
            }
        })
        .await;
        if let Err(err) = join {
            tracing::warn!(
                file = file_name,
                error = %err,
                "sync: backup snapshot task failed"
            );
        }
    }

    fn save_state(&self) {
        let bytes = {
            let st = lock_unpoison(&self.state);
            match serde_json::to_vec(&*st) {
                Ok(b) => b,
                Err(err) => {
                    tracing::warn!(error = %err, "sync: failed to serialize state");
                    return;
                }
            }
        };
        if let Err(err) = write_file_atomic(
            &self.state_path,
            &bytes,
            &AtomicWriteOptions {
                mode: None,
                backup: true,
            },
        ) {
            tracing::warn!(error = %err, "sync: failed to persist state");
        }
    }
}

/// Convenience helper encoding a 32-byte key as lowercase hex wrapped in [`Zeroizing`].
#[must_use]
pub fn encode_key_hex(key: &[u8; 32]) -> Zeroizing<String> {
    Zeroizing::new(hex_encode(key))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use uniplayer_store::{MemoryVault, StoreError};
    use uniplayer_types::LOCAL_TRACK_BASE;

    #[derive(Default)]
    struct DummySyncStore {
        lists: Mutex<Vec<ListShape>>,
        lyrics: Mutex<BTreeMap<String, LyricEntry>>,
    }

    #[async_trait]
    impl SyncStore for DummySyncStore {
        fn likes_data(&self) -> LikesShape {
            LikesShape::default()
        }

        fn apply_likes(&self, _likes: LikesShape) {}

        fn merge_likes(&self, _likes: LikesShape) {}

        fn playlists_data(&self) -> Vec<ListShape> {
            lock_unpoison(&self.lists).clone()
        }

        fn apply_playlists(&self, lists: Vec<ListShape>) {
            *lock_unpoison(&self.lists) = lists;
        }

        fn rename_playlist_id(&self, _old_id: &str, _new_id: &str) {}

        fn import_local_playlists_json(&self, _json: &str) {}

        fn own_lyrics_data(&self) -> BTreeMap<String, LyricEntry> {
            lock_unpoison(&self.lyrics).clone()
        }

        fn apply_own_lyrics(&self, lyrics: BTreeMap<String, LyricEntry>) {
            *lock_unpoison(&self.lyrics) = lyrics;
        }

        fn merge_own_lyrics(&self, _lyrics: BTreeMap<String, LyricEntry>) {}

        fn follows_data(&self) -> BTreeMap<String, FollowShape> {
            BTreeMap::new()
        }

        fn apply_follows(&self, _follows: BTreeMap<String, FollowShape>) {}

        fn history_data(&self) -> ListeningHistory {
            ListeningHistory::default()
        }

        fn apply_history(&self, _history: ListeningHistory) {}

        fn sync_history_enabled(&self) -> bool {
            false
        }

        fn friend_secret(&self) -> Option<String> {
            None
        }

        async fn adopt_friend_secret(&self, _secret: String) {}

        fn sc_token(&self) -> Option<String> {
            None
        }

        async fn adopt_sc_token(&self, _token: String) {}
    }

    struct FlakyVault {
        inner: MemoryVault,
        fail_reads: AtomicBool,
    }

    impl FlakyVault {
        fn new(fail_reads: bool) -> Self {
            Self {
                inner: MemoryVault::new(),
                fail_reads: AtomicBool::new(fail_reads),
            }
        }
    }

    #[async_trait]
    impl SecretVault for FlakyVault {
        async fn get(&self, key: &str) -> Result<Option<String>, StoreError> {
            if self.fail_reads.load(Ordering::Acquire) {
                return Err(StoreError::Vault("transient keyring failure".to_string()));
            }
            self.inner.get(key).await
        }

        async fn set(&self, key: &str, value: &str) -> Result<(), StoreError> {
            self.inner.set(key, value).await
        }

        async fn delete(&self, key: &str) -> Result<(), StoreError> {
            self.inner.delete(key).await
        }

        async fn keys(&self) -> Result<Vec<String>, StoreError> {
            self.inner.keys().await
        }
    }

    fn make_engine(state_path: PathBuf, secrets: Arc<dyn SecretVault>) -> SyncEngine {
        SyncEngine::new(
            SyncEngineConfig {
                state_path,
                server_base: Some("http://127.0.0.1:8099".to_string()),
                app_version: "4.2.1".to_string(),
            },
            Arc::new(HttpClientFactory::new(None)),
            secrets,
            Arc::new(DummySyncStore::default()),
        )
    }

    fn sync_fixture(dir: &tempfile::TempDir) -> (SyncEngine, Creds) {
        let engine = make_engine(
            dir.path().join("sync-state.json"),
            Arc::new(MemoryVault::default()),
        );
        let creds = Creds {
            vault: String::new(),
            dek: Zeroizing::new([0; 32]),
            headers: Vec::new(),
            write: None,
        };
        (engine, creds)
    }

    fn playlist(n: u64, ids: &[u64]) -> ListShape {
        ListShape {
            id: format!("local-{n:016x}"),
            title: format!("List {n}"),
            items: ids
                .iter()
                .map(|&id| ListItemShape {
                    id,
                    duration_ms: 5000,
                    artwork_url: None,
                })
                .collect(),
            created: n,
            from: None,
        }
    }

    fn lyric(text: &str) -> LyricEntry {
        LyricEntry {
            text: text.into(),
            at: 1,
        }
    }

    #[tokio::test]
    async fn mixed_schemas_preserve_skipped_lists_and_shards_but_apply_supported_deletions() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, creds) = sync_fixture(&dir);
        let kept = playlist(1, &[1, LOCAL_TRACK_BASE, 2]);
        let removed = playlist(2, &[3]);
        let lists = vec![kept.clone(), removed.clone()];
        let lyrics = BTreeMap::from([
            ("1".into(), lyric("keep")),
            ("17".into(), lyric("same shard")),
            ("2".into(), lyric("remove")),
        ]);
        engine.store.apply_playlists(lists.clone());
        engine.store.apply_own_lyrics(lyrics.clone());
        for (kind, name) in [
            ("playlist", format!("pl:{}", kept.id)),
            ("lyrics", "lyrics:1".into()),
        ] {
            let mut future = empty_doc(kind, &name);
            future.insert("v".into(), (SCHEMA_V + 1).into());
            engine.mark_written(&doc_id(&creds.dek, &name), &name, future, 1);
        }
        let deleted_name = format!("pl:{}", removed.id);
        let mut deleted = empty_doc("playlist", &deleted_name);
        deleted.insert(
            "deleted".into(),
            serde_json::json!({"v": true, "at": 10000, "by":"other"}),
        );
        engine.mark_written(
            &doc_id(&creds.dek, &deleted_name),
            &deleted_name,
            deleted,
            1,
        );
        let mut shard = empty_doc("lyrics", "lyrics:2");
        shard.insert(
            "byTrack".into(),
            serde_json::json!({"2":{"text":null,"at":10000,"by":"other"}}),
        );
        engine.mark_written(&doc_id(&creds.dek, "lyrics:2"), "lyrics:2", shard, 1);

        let (plans, _, skipped_future) = engine.build_plan(&creds);
        let _ = engine
            .apply_plans(&plans, (0, 0, 0, 0, 0), &skipped_future)
            .await;
        assert!(lock_unpoison(&engine.status_fields).needs_update);
        assert_eq!(engine.store.playlists_data(), [kept]);
        assert_eq!(
            engine.store.own_lyrics_data(),
            BTreeMap::from([
                ("1".into(), lyric("keep")),
                ("17".into(), lyric("same shard"))
            ])
        );
        let backups = dir.path().join("sync-backups");
        let read = |file: &str| -> Value {
            serde_json::from_slice(&std::fs::read(backups.join(file)).unwrap()).unwrap()
        };
        assert_eq!(
            read("local-playlists.json"),
            serde_json::json!({"lists": lists})
        );
        assert_eq!(
            read("lyrics-own.json"),
            serde_json::json!({"byTrack": lyrics})
        );
    }

    #[tokio::test]
    async fn repeated_sync_preserves_mixed_track_order_without_uploading_local_ids() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, creds) = sync_fixture(&dir);
        let mixed = playlist(1, &[1, LOCAL_TRACK_BASE, 2, LOCAL_TRACK_BASE + 1, 3]);
        engine.store.apply_playlists(vec![mixed.clone()]);
        let lyrics = BTreeMap::from([(LOCAL_TRACK_BASE.to_string(), lyric("private"))]);
        engine.store.apply_own_lyrics(lyrics.clone());
        for _ in 0..2 {
            let (plans, _, skipped_future) = engine.build_plan(&creds);
            for p in &plans {
                if p.kind == "playlist" {
                    assert_eq!(playlist_from(&p.merged).unwrap(), playlist(1, &[1, 2, 3]));
                }
                engine.mark_written(&p.id, &p.name, p.merged.clone(), 1);
            }
            let _ = engine
                .apply_plans(&plans, (0, 0, 0, 0, 0), &skipped_future)
                .await;
            assert_eq!(engine.store.playlists_data(), std::slice::from_ref(&mixed));
            assert_eq!(engine.store.own_lyrics_data(), lyrics);
            assert!(!plans.iter().any(|p| p.kind == "lyrics"));
        }
        assert!(!dir.path().join("sync-backups").exists());
    }

    #[tokio::test]
    async fn additive_sync_adds_remote_entries_without_creating_backups() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, creds) = sync_fixture(&dir);
        let local_pl = playlist(1, &[1]);
        let local_lyrics = BTreeMap::from([("1".into(), lyric("local"))]);
        engine.store.apply_playlists(vec![local_pl.clone()]);
        engine.store.apply_own_lyrics(local_lyrics.clone());

        let remote_pl = playlist(2, &[20]);
        let remote_pl_name = format!("pl:{}", remote_pl.id);
        let remote_pl_doc = playlist_changes(
            Some(&remote_pl),
            None,
            || Stamp {
                at: 5_000,
                by: "other".into(),
            },
            true,
        )
        .unwrap();
        engine.mark_written(
            &doc_id(&creds.dek, &remote_pl_name),
            &remote_pl_name,
            remote_pl_doc,
            1,
        );

        let mut remote_lyrics_doc = empty_doc("lyrics", "lyrics:3");
        remote_lyrics_doc.insert(
            "byTrack".into(),
            serde_json::json!({ "3": { "text": "remote", "at": 5_000, "by": "other" } }),
        );
        engine.mark_written(
            &doc_id(&creds.dek, "lyrics:3"),
            "lyrics:3",
            remote_lyrics_doc,
            1,
        );

        let (plans, _, skipped_future) = engine.build_plan(&creds);
        let _ = engine
            .apply_plans(&plans, (0, 0, 0, 0, 0), &skipped_future)
            .await;

        assert_eq!(engine.store.playlists_data(), vec![local_pl, remote_pl]);
        assert_eq!(
            engine.store.own_lyrics_data(),
            BTreeMap::from([
                ("1".into(), lyric("local")),
                (
                    "3".into(),
                    LyricEntry {
                        text: "remote".into(),
                        at: 5,
                    }
                ),
            ])
        );
        assert!(!dir.path().join("sync-backups").exists());
    }

    #[tokio::test]
    async fn in_place_modifying_sync_creates_backup_snapshots() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, creds) = sync_fixture(&dir);
        let local_pl = playlist(1, &[1]);
        let local_lyrics = BTreeMap::from([("1".into(), lyric("before"))]);
        engine.store.apply_playlists(vec![local_pl.clone()]);
        engine.store.apply_own_lyrics(local_lyrics.clone());

        // Settle the initial local state so shadow matches local before the remote edits arrive.
        let (initial_plans, _, initial_skipped) = engine.build_plan(&creds);
        for p in &initial_plans {
            engine.mark_written(&p.id, &p.name, p.merged.clone(), 1);
        }
        let _ = engine
            .apply_plans(&initial_plans, (0, 0, 0, 0, 0), &initial_skipped)
            .await;
        assert!(!dir.path().join("sync-backups").exists());

        let pl_name = format!("pl:{}", local_pl.id);
        let pl_id = doc_id(&creds.dek, &pl_name);
        let prev_pl_doc = initial_plans
            .iter()
            .find(|p| p.name == pl_name)
            .unwrap()
            .merged
            .clone();
        let mut updated_pl = playlist(1, &[1, 2]);
        updated_pl.title = "List 1 Renamed".into();
        let pl_delta = playlist_changes(
            Some(&updated_pl),
            Some(&prev_pl_doc),
            || Stamp {
                at: 50_000,
                by: "other".into(),
            },
            false,
        )
        .unwrap();
        let updated_pl_doc = merge_docs(&prev_pl_doc, &pl_delta, None);
        engine.mark_written(&pl_id, &pl_name, updated_pl_doc, 2);

        let mut updated_lyrics_doc = empty_doc("lyrics", "lyrics:1");
        updated_lyrics_doc.insert(
            "byTrack".into(),
            serde_json::json!({ "1": { "text": "after", "at": 50_000, "by": "other" } }),
        );
        engine.mark_written(
            &doc_id(&creds.dek, "lyrics:1"),
            "lyrics:1",
            updated_lyrics_doc,
            2,
        );

        let (plans, _, skipped_future) = engine.build_plan(&creds);
        let _ = engine
            .apply_plans(&plans, (0, 0, 0, 0, 0), &skipped_future)
            .await;

        assert_eq!(engine.store.playlists_data(), vec![updated_pl]);
        assert_eq!(
            engine.store.own_lyrics_data(),
            BTreeMap::from([(
                "1".into(),
                LyricEntry {
                    text: "after".into(),
                    at: 50,
                }
            )])
        );

        let backups = dir.path().join("sync-backups");
        let read = |file: &str| -> Value {
            serde_json::from_slice(&std::fs::read(backups.join(file)).unwrap()).unwrap()
        };
        assert_eq!(
            read("local-playlists.json"),
            serde_json::json!({ "lists": [local_pl] })
        );
        assert_eq!(
            read("lyrics-own.json"),
            serde_json::json!({ "byTrack": local_lyrics })
        );
    }

    #[tokio::test]
    async fn ensure_status_hydrated_loads_account_and_skips_transient_vault_error() {
        let dir = tempfile::tempdir().unwrap();
        let state_path = dir.path().join("sync-state.json");
        let mut persisted = PersistedState::new_empty();
        persisted.account = Some(AccountInfo {
            login: "alice".to_string(),
            vault: "vault-1".to_string(),
        });
        std::fs::write(&state_path, serde_json::to_vec(&persisted).unwrap()).unwrap();

        let vault = Arc::new(FlakyVault::new(true));
        vault.set(SECRET_ACCOUNT_SESSION, "sess-123").await.unwrap();

        let engine = make_engine(state_path, vault.clone());
        assert_eq!(engine.status().mode, SyncMode::None);
        assert!(!engine.mode_hydrated.load(Ordering::Acquire));

        // Transient vault error must not mark mode_hydrated=true or clear cached state.
        engine.ensure_status_hydrated().await;
        assert!(!engine.mode_hydrated.load(Ordering::Acquire));
        assert_eq!(engine.status().mode, SyncMode::None);

        // Once the vault recovers, ensure_status_hydrated populates Account mode.
        vault.fail_reads.store(false, Ordering::Release);
        engine.ensure_status_hydrated().await;
        assert!(engine.mode_hydrated.load(Ordering::Acquire));
        let status = engine.status();
        assert_eq!(status.mode, SyncMode::Account);
        assert_eq!(status.login.as_deref(), Some("alice"));
    }

    #[tokio::test]
    async fn check_answer_non_json_401_does_not_wipe_account_session() {
        let dir = tempfile::tempdir().unwrap();
        let state_path = dir.path().join("sync-state.json");
        let vault = Arc::new(MemoryVault::new());
        vault.set(SECRET_ACCOUNT_SESSION, "sess-abc").await.unwrap();
        vault.set(SECRET_VAULT_KEY, "dek-abc").await.unwrap();

        let engine = make_engine(state_path, vault.clone());
        engine
            .set_account(
                Some(AccountInfo {
                    login: "bob".to_string(),
                    vault: "vault-2".to_string(),
                }),
                false,
                false,
            )
            .await;

        // Proxy / captive-portal 401 with empty body must NOT wipe local session.
        let non_json_401 = Answer {
            status: 401,
            body: None,
            bytes: None,
            headers: HeaderMap::new(),
        };
        let err = engine.check_answer(&non_json_401).await.unwrap_err();
        assert!(matches!(err, SyncError::Api { status: 401, .. }));
        assert!(engine.account_info().is_some());
        assert_eq!(
            vault.get(SECRET_ACCOUNT_SESSION).await.unwrap().as_deref(),
            Some("sess-abc")
        );
        assert!(!engine.status().signed_out);

        // JSON 401 without an "error" string field must also preserve local session.
        let mut no_error_field = Map::new();
        no_error_field.insert("message".to_string(), Value::String("proxy".to_string()));
        let missing_error_401 = Answer {
            status: 401,
            body: Some(no_error_field),
            bytes: None,
            headers: HeaderMap::new(),
        };
        let err = engine.check_answer(&missing_error_401).await.unwrap_err();
        assert!(matches!(err, SyncError::Api { status: 401, .. }));
        assert!(engine.account_info().is_some());

        // Real API 401 with JSON {"error": "session_gone"} must sign out and clear secrets.
        let mut api_body = Map::new();
        api_body.insert(
            "error".to_string(),
            Value::String("session_gone".to_string()),
        );
        let api_401 = Answer {
            status: 401,
            body: Some(api_body),
            bytes: None,
            headers: HeaderMap::new(),
        };
        let err = engine.check_answer(&api_401).await.unwrap_err();
        assert!(matches!(err, SyncError::SignedOut(ref m) if m == "session_gone"));
        assert!(engine.account_info().is_none());
        assert!(vault.get(SECRET_ACCOUNT_SESSION).await.unwrap().is_none());
        assert!(vault.get(SECRET_VAULT_KEY).await.unwrap().is_none());
        assert!(engine.status().signed_out);
    }
}
