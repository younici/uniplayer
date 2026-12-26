//! Account sync, SoundCloud library import, and signed-in device types.

use serde::{Deserialize, Serialize};

/// Synchronization mode configured on this device.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SyncMode {
    /// Sync is not configured.
    #[default]
    None,
    /// Syncing with a transfer key only.
    Key,
    /// Syncing with a full UniPlayer account.
    Account,
}

/// Live state of the sync engine.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SyncState {
    /// Waiting between sync passes.
    #[default]
    Idle,
    /// A sync pass is running.
    Syncing,
    /// The last sync failed with an error.
    Error,
    /// The server could not be reached.
    Offline,
}

/// Counts imported from other devices during the first sync.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncBrought {
    /// Number of liked tracks brought in.
    pub likes: u64,
    /// Number of playlists brought in.
    pub playlists: u64,
    /// Number of lyrics entries brought in.
    pub lyrics: u64,
}

/// Progress state of the automatic SoundCloud-to-UniPlayer import.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScImportState {
    /// Import is currently running.
    Running,
    /// Import finished.
    Done,
    /// Import paused or stopped early.
    Stopped,
}

/// Total counts reported by SoundCloud for the account being imported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScImportTotals {
    /// Total likes reported by SoundCloud, if known.
    pub likes: Option<u64>,
    /// Total followings reported by SoundCloud, if known.
    pub follows: Option<u64>,
}

/// Status snapshot for the SoundCloud library import job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScImportStatus {
    /// Current state of the import.
    pub state: ScImportState,
    /// SoundCloud username being imported.
    pub username: String,
    /// Liked tracks imported so far.
    pub likes: u64,
    /// Own playlists imported so far.
    pub playlists: u64,
    /// Saved albums/playlists imported so far.
    pub saved: u64,
    /// Followed accounts imported so far.
    pub follows: u64,
    /// Totals reported by SoundCloud.
    pub totals: ScImportTotals,
    /// Reason the import stopped (`"verify"`, `"signed_out"`, `"offline"`, `"rate_limited"`, or a message).
    pub reason: Option<String>,
}

/// Full status snapshot of cross-device library sync.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncStatus {
    /// `true` when this build is configured with a sync server.
    pub available: bool,
    /// Active sync mode.
    pub mode: SyncMode,
    /// Signed-in account login, if in account mode.
    pub login: Option<String>,
    /// Transfer key shown in key mode.
    pub key: Option<String>,
    /// Current sync engine state.
    pub state: SyncState,
    /// Timestamp (ms since epoch) of the last successful sync.
    pub at: Option<u64>,
    /// Error message when `state` is `Error`.
    pub error: Option<String>,
    /// In key mode, the account login that now owns this key's vault.
    pub account_login: Option<String>,
    /// `true` when a newer client wrote vault data this version cannot read.
    pub needs_update: bool,
    /// `true` when the account session was revoked or expired.
    pub signed_out: bool,
    /// Counts fetched on the initial sync, if applicable.
    pub brought: Option<SyncBrought>,
    /// Active or recent SoundCloud library import status.
    pub sc_import: Option<ScImportStatus>,
}

/// A device currently signed in to the UniPlayer account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountDevice {
    /// Server-assigned device ID.
    pub id: u64,
    /// Human-readable device name.
    pub name: String,
    /// Platform string (e.g., `"darwin"`, `"win32"`, `"linux"`).
    pub platform: String,
    /// Timestamp (ms since epoch) when the session was created.
    pub created: u64,
    /// Timestamp (ms since epoch) when the device was last seen.
    pub seen: u64,
    /// `true` for the device making the request.
    pub current: bool,
}
