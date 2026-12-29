//! Audio backend abstraction shared by desktop (`symphonia`/`cpal`) and mobile (Media3/`AVPlayer`) engines.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;
use uniplayer_types::{ErrorCode, NormalizeLevel, StreamProtocol};

use crate::error::CoreError;

/// Default capacity of the broadcast channel used by [`NoopAudioBackend`].
const NOOP_EVENT_CAPACITY: usize = 64;

/// Metadata describing the track loaded into an audio backend for OS media controls and notifications.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioTrackMeta {
    /// Numeric track identifier (SoundCloud ID or local track ID above `LOCAL_TRACK_BASE`).
    pub id: u64,
    /// Display title of the track.
    pub title: String,
    /// Display artist or uploader name.
    pub artist: String,
    /// Optional artwork URL shown in system media notifications.
    pub artwork_url: Option<String>,
    /// Track duration in milliseconds.
    pub duration_ms: u64,
}

/// Commands dispatched from `uniplayer-core` to the active platform [`AudioBackend`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum AudioCommand {
    /// Loads a media stream URL into the active deck and optionally begins playback.
    Load {
        /// Signed or local URL for the audio stream.
        url: String,
        /// Delivery protocol (`hls` or `progressive`).
        protocol: StreamProtocol,
        /// Initial playback offset in seconds.
        start_at_sec: f64,
        /// Whether playback should start as soon as buffering allows.
        autoplay: bool,
        /// Metadata for system media session integration.
        meta: AudioTrackMeta,
    },
    /// Resumes playback of the current track.
    Play,
    /// Pauses playback without clearing the loaded track.
    Pause,
    /// Stops playback and releases the active stream.
    Stop,
    /// Seeks playback to the given position in seconds.
    Seek {
        /// Target offset in seconds from the start of the track.
        position_sec: f64,
    },
    /// Sets master output gain in the normalized `0.0..=1.0` range.
    SetVolume {
        /// Linear volume level from `0.0` (silent) to `1.0` (full).
        volume: f32,
    },
    /// Toggles output muting without overwriting the saved volume level.
    SetMuted {
        /// Whether audio output should be muted.
        muted: bool,
    },
    /// Configures the 10-band equalizer.
    SetEq {
        /// Whether equalizer filtering is active.
        enabled: bool,
        /// Per-band gain adjustments in decibels across the 10 fixed EQ bands.
        gains: [f32; 10],
    },
    /// Sets the dual-deck crossfade duration in seconds (`0.0` disables crossfading).
    SetCrossfade {
        /// Overlap duration between outgoing and incoming tracks, in seconds.
        seconds: f32,
    },
    /// Configures Spotify-style loudness normalization.
    SetNormalization {
        /// Whether loudness normalization is active.
        enabled: bool,
        /// Target loudness level (`quiet`, `normal`, or `loud`).
        level: NormalizeLevel,
    },
    /// Selects a specific output device identifier, or `None` to follow the OS default.
    SetOutputDevice {
        /// Platform-specific device identifier, or `None` for the default output.
        device_id: Option<String>,
    },
    /// Hints the backend to warm up or buffer the upcoming stream ahead of a transition.
    /// An empty `url` clears any previously queued upcoming item.
    Prefetch {
        /// Stream URL for the upcoming track, or empty string to clear the prefetched item.
        url: String,
        /// Delivery protocol (`hls` or `progressive`).
        protocol: StreamProtocol,
        /// Optional metadata used by native desktop and mobile queues for gapless/crossfade transitions.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        meta: Option<AudioTrackMeta>,
        /// Optional monotonic transition token distinguishing duplicate track IDs and cancelled preparations.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        transition_id: Option<u64>,
    },
    /// Updates system media session metadata for the currently loaded track without reloading audio.
    UpdateMetadata(AudioTrackMeta),
}

/// Transport actions initiated outside the UI, such as lockscreen controls, headsets, or media keys.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum RemoteMediaAction {
    /// Toggles between playing and paused states.
    PlayPause,
    /// Explicitly resumes playback.
    Play,
    /// Explicitly pauses playback.
    Pause,
    /// Skips to the next track in the queue.
    Next,
    /// Returns to the previous track or restarts the current one.
    Previous,
    /// Seeks to the requested offset in seconds.
    Seek {
        /// Target playback position in seconds.
        position_sec: f64,
    },
}

/// Events emitted by an [`AudioBackend`] back to `uniplayer-core` and the UI shell.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum AudioEvent {
    /// The backend is buffering or switching streams.
    Loading,
    /// Audio playback is actively advancing.
    Playing,
    /// Audio playback is paused.
    Paused,
    /// Playback has stopped and no stream is active.
    Stopped,
    /// Periodic playback position update in seconds.
    Time {
        /// Current playback offset in seconds.
        position_sec: f64,
    },
    /// Reported media duration in seconds.
    Duration {
        /// Total stream duration in seconds.
        duration_sec: f64,
    },
    /// The current track reached the end naturally.
    Ended,
    /// Playback encountered a recoverable or fatal error.
    Error {
        /// Categorized error code.
        code: ErrorCode,
        /// Human-readable error message.
        message: String,
    },
    /// The stream turned out to be a 30-second preview snippet rather than the full track.
    SnippetDetected {
        /// Identifier of the track whose stream was snipped.
        track_id: u64,
    },
    /// A crossfade automatically transitioned playback to the next queued track.
    Advanced {
        /// Identifier of the track now playing.
        track_id: u64,
        /// Optional transition token echoed from the triggering `Prefetch` command.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        transition_id: Option<u64>,
        /// Playback position in seconds already elapsed on the incoming track when the event fires.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        position_sec: Option<f64>,
    },
    /// Quantized spectrum analyzer frame for cover rings and visualizers.
    FftFrame {
        /// Frequency band magnitudes quantized to `0..=255`.
        bands: Vec<u8>,
    },
    /// Transport command received from the OS media session or a hardware accessory.
    RemoteAction(RemoteMediaAction),
}

/// Platform-agnostic interface implemented by each OS audio engine.
///
/// Desktop targets implement this with `symphonia` and `cpal`, Android uses AndroidX Media3/ExoPlayer
/// inside a foreground `MediaSessionService`, and iOS can bind `AVPlayer` behind the same trait.
#[async_trait]
pub trait AudioBackend: Send + Sync {
    /// Sends a playback or configuration command to the backend.
    async fn send(&self, cmd: AudioCommand) -> Result<(), CoreError>;

    /// Subscribes to the backend's stream of playback and remote-control events.
    fn subscribe(&self) -> broadcast::Receiver<AudioEvent>;

    /// Returns a static diagnostic name identifying this backend implementation.
    fn backend_name(&self) -> &'static str;
}

/// Headless [`AudioBackend`] implementation used in unit tests and non-audio environments.
#[derive(Debug)]
pub struct NoopAudioBackend {
    tx: broadcast::Sender<AudioEvent>,
}

impl NoopAudioBackend {
    /// Creates a new headless no-op audio backend with an idle event channel.
    #[must_use]
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(NOOP_EVENT_CAPACITY);
        Self { tx }
    }
}

impl Default for NoopAudioBackend {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl AudioBackend for NoopAudioBackend {
    async fn send(&self, cmd: AudioCommand) -> Result<(), CoreError> {
        tracing::trace!(backend = self.backend_name(), ?cmd, "noop audio command");
        Ok(())
    }

    fn subscribe(&self) -> broadcast::Receiver<AudioEvent> {
        self.tx.subscribe()
    }

    fn backend_name(&self) -> &'static str {
        "noop"
    }
}
