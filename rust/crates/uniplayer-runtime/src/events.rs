//! Runtime event envelope and channel constants matching `src/shared/ipc.ts` `EventMap`.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// All `EventMap` channel names from `src/shared/ipc.ts` plus `"audio:event"` and
/// `"offline:changed"`.
pub mod channels {
    /// Window focus/visibility state changed.
    pub const WIN_ACTIVITY: &str = "win:activity";
    /// Window maximize state changed.
    pub const WIN_MAXIMIZED: &str = "win:maximized";
    /// SoundCloud authentication status changed.
    pub const AUTH_CHANGED: &str = "auth:changed";
    /// Browser sign-in callback arrived with a token rejected by SoundCloud.
    pub const AUTH_BROWSER_REFUSED: &str = "auth:browserRefused";
    /// Playback command from tray menu or global hotkeys.
    pub const PLAYER_COMMAND: &str = "player:command";
    /// Global hotkeys that failed to register.
    pub const HOTKEYS_FAILED: &str = "hotkeys:failed";
    /// Auto-updater lifecycle status update.
    pub const UPDATE_STATUS: &str = "update:status";
    /// Sync restored the messenger identity after the initial profile check.
    pub const SOCIAL_STATUS: &str = "social:status";
    /// Incremental messenger update from a poll cycle.
    pub const SOCIAL_UPDATE: &str = "social:update";
    /// User clicked a track notification popup to open the inbox at a friend code.
    pub const SOCIAL_OPEN: &str = "social:open";
    /// App was launched or focused via a friend invite deep link.
    pub const SOCIAL_FRIEND_LINK: &str = "social:friendLink";
    /// Active listening room state snapshot changed.
    pub const ROOM_STATE: &str = "room:state";
    /// Local lyrics auto-sync status update.
    pub const LYRICS_SYNC_STATUS: &str = "lyricsSync:status";
    /// Encrypted sync engine status snapshot changed.
    pub const SYNC_STATUS: &str = "sync:status";
    /// Sync pulled changes affecting likes, playlists, lyrics, or follows.
    pub const SYNC_CHANGED: &str = "sync:changed";
    /// Listening history changed locally or via sync.
    pub const HISTORY_CHANGED: &str = "history:changed";
    /// Multi-device Connect state snapshot changed.
    pub const CONNECT_STATE: &str = "connect:state";
    /// Remote Connect playback command received.
    pub const CONNECT_COMMAND: &str = "connect:command";
    /// Native audio backend event (`uniplayer_core::AudioEvent`).
    pub const AUDIO_EVENT: &str = "audio:event";
    /// Offline playlist download progress or cache inventory changed.
    pub const OFFLINE_CHANGED: &str = "offline:changed";

    /// Complete list of event channels emitted by [`crate::UniPlayerRuntime`].
    pub const ALL: &[&str] = &[
        WIN_ACTIVITY,
        WIN_MAXIMIZED,
        AUTH_CHANGED,
        AUTH_BROWSER_REFUSED,
        PLAYER_COMMAND,
        HOTKEYS_FAILED,
        UPDATE_STATUS,
        SOCIAL_STATUS,
        SOCIAL_UPDATE,
        SOCIAL_OPEN,
        SOCIAL_FRIEND_LINK,
        ROOM_STATE,
        LYRICS_SYNC_STATUS,
        SYNC_STATUS,
        SYNC_CHANGED,
        HISTORY_CHANGED,
        CONNECT_STATE,
        CONNECT_COMMAND,
        AUDIO_EVENT,
        OFFLINE_CHANGED,
    ];
}

/// Typed envelope broadcast by [`crate::UniPlayerRuntime`] to any UI shell bridge.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RuntimeEvent {
    /// IPC event channel name (one of [`channels::ALL`]).
    pub channel: String,
    /// JSON-serialized event payload matching the corresponding `EventMap` entry.
    pub payload: Value,
}

impl RuntimeEvent {
    /// Creates a new [`RuntimeEvent`] by serializing `payload` to JSON.
    #[must_use]
    pub fn from_serializable<T: Serialize>(channel: &str, payload: &T) -> Self {
        let value = serde_json::to_value(payload).unwrap_or(Value::Null);
        Self {
            channel: channel.to_string(),
            payload: value,
        }
    }

    /// Creates a new [`RuntimeEvent`] carrying a pre-encoded JSON value.
    #[must_use]
    pub fn new(channel: &str, payload: Value) -> Self {
        Self {
            channel: channel.to_string(),
            payload,
        }
    }
}
