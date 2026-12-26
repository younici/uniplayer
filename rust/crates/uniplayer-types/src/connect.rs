//! Multi-device playback synchronization and remote control (Connect) types.

use serde::{Deserialize, Serialize};

use crate::prefs::RepeatMode;
use crate::track::Track;

/// One device signed in to the same UniPlayer account for remote playback control.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectDevice {
    /// Device identifier.
    pub id: u64,
    /// Human-readable device name.
    pub name: String,
    /// Platform string.
    pub platform: String,
    /// `true` when the device is currently online.
    pub online: bool,
    /// Timestamp (ms since epoch) when last seen.
    pub last_seen: u64,
}

/// Synchronized playback snapshot of the active Connect device.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConnectPlayback {
    /// Active track, or `null` when nothing is loaded.
    pub track: Option<Track>,
    /// Active queue.
    pub queue: Vec<Track>,
    /// Current index within `queue` (may be `-1` when empty).
    pub index: i64,
    /// Playback position in seconds at timestamp `at`.
    pub position: f64,
    /// `true` when audio is playing.
    pub playing: bool,
    /// Output volume in `0.0..=1.0`.
    pub volume: f64,
    /// `true` when output is muted.
    pub muted: bool,
    /// `true` when shuffle is enabled.
    pub shuffle: bool,
    /// Active repeat mode.
    pub repeat: RepeatMode,
    /// Server timestamp (ms since epoch) when `position` was recorded.
    pub at: u64,
}

/// Live Connect hub state delivered over SSE to every signed-in device.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectState {
    /// `true` when connected to the Connect hub.
    pub connected: bool,
    /// This device's identifier, if known.
    pub self_id: Option<u64>,
    /// Currently active playback device identifier.
    pub active_device: Option<u64>,
    /// Devices registered on the account.
    pub devices: Vec<ConnectDevice>,
    /// Latest playback snapshot from the active device.
    pub playback: Option<ConnectPlayback>,
    /// Server timestamp (ms since epoch).
    pub now: u64,
}

/// Remote playback command dispatched between Connect devices.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum ConnectCommand {
    /// Resume playback.
    Play,
    /// Pause playback.
    Pause,
    /// Toggle between play and pause.
    Toggle,
    /// Skip to the next track.
    Next,
    /// Return to the previous track.
    Prev,
    /// Seek to `position` seconds.
    Seek {
        /// Target position in seconds.
        position: f64,
    },
    /// Change output volume and optional mute flag.
    Volume {
        /// Output volume in `0.0..=1.0`.
        volume: f64,
        /// Optional new mute state.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        muted: Option<bool>,
    },
    /// Set shuffle state.
    Shuffle {
        /// Desired shuffle flag.
        shuffle: bool,
    },
    /// Set repeat mode.
    Repeat {
        /// Desired repeat mode.
        repeat: RepeatMode,
    },
    /// Start playing a track with an optional queue replacement.
    PlayTrack {
        /// Track to play.
        track: Track,
        /// Optional replacement queue.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        queue: Option<Vec<Track>>,
        /// Optional starting index in `queue`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        index: Option<i64>,
    },
    /// Add a track to the queue.
    QueueAdd {
        /// Track to add.
        track: Track,
        /// Insert immediately after the current track when `true`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        next: Option<bool>,
    },
    /// Transfer active playback state to the target device.
    Transfer {
        /// Playback snapshot to hand over.
        playback: ConnectPlayback,
        /// Device ID that handed playback off, if known.
        #[serde(rename = "fromDevice")]
        from_device: Option<u64>,
    },
}
