//! Audio backend abstraction shared by desktop (`symphonia`/`cpal`) and mobile (Media3/`AVPlayer`) engines.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;
use uniplayer_types::{ErrorCode, NormalizeLevel, StreamProtocol};

use crate::error::CoreError;

/// Default capacity of the broadcast channel used by [`NoopAudioBackend`].
const NOOP_EVENT_CAPACITY: usize = 64;

/// Metadata describing an available audio output device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioOutputDevice {
    /// Stable platform-specific device identifier (e.g. Windows WASAPI endpoint ID).
    pub id: String,
    /// Human-readable device display name.
    pub name: String,
    /// `true` when this device is currently the OS default output.
    pub is_default: bool,
}

/// Snapshot of internal audio backend state and signal levels for diagnostics.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioDiagnostics {
    /// Static name of the active audio backend implementation.
    pub backend: String,
    /// `true` when the audio output engine initialized and is ready to play.
    pub available: bool,
    /// Current playback position in seconds reported by the backend.
    pub position_sec: f64,
    /// Number of frames currently buffered for playback.
    pub buffer_frames: usize,
    /// Active output sample rate in Hz.
    pub output_rate: u32,
    /// Total output callbacks processed since backend startup.
    pub callbacks_total: u64,
    /// Total audio frames rendered by the output callback.
    pub frames_rendered: u64,
    /// Peak sample amplitude observed before master gain and mute are applied.
    pub pre_gain_peak: f32,
    /// Peak sample amplitude observed after master gain and mute are applied.
    pub post_gain_peak: f32,
    /// Currently applied linear volume level (`0.0..=1.0`).
    pub volume: f32,
    /// Whether output is currently muted in the backend.
    pub muted: bool,
    /// Monotonic sequence number of the last applied gain command.
    pub gain_seq: u64,
    /// Output device identifier requested by the user/settings, or `None` for system default.
    pub requested_device_id: Option<String>,
    /// Output device identifier currently open, if known.
    pub active_device_id: Option<String>,
    /// Human-readable name of the currently open output device, if known.
    pub active_device_name: Option<String>,
    /// Last device or backend initialization error message, if any.
    pub output_error: Option<String>,
}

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
    /// Atomically sets master output gain and mute state tagged with a monotonic sequence number.
    SetGain {
        /// Linear volume level from `0.0` (silent) to `1.0` (full).
        volume: f32,
        /// Whether audio output should be muted.
        muted: bool,
        /// Monotonic sequence number used to ignore stale acknowledgements.
        seq: u64,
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
    /// Confirmation that a `SetGain` command was applied by the backend.
    GainApplied {
        /// Applied linear volume level (`0.0..=1.0`).
        volume: f32,
        /// Applied mute state.
        muted: bool,
        /// Sequence number echoed from the `SetGain` command.
        seq: u64,
    },
    /// Active audio output device changed (explicit switch, default routing, or fallback).
    OutputChanged {
        /// Requested device identifier, or `None` when following system default.
        requested_id: Option<String>,
        /// Active device identifier now open, if known.
        active_id: Option<String>,
        /// Human-readable name of the active device, if known.
        active_name: Option<String>,
        /// `true` when the backend fell back to the system default after a failure.
        fallback_to_default: bool,
        /// Optional explanation when a fallback or switch occurred unexpectedly.
        reason: Option<String>,
    },
    /// Explicitly selected audio output device disconnected or stopped working.
    DeviceLost {
        /// Identifier of the lost device, if known.
        device_id: Option<String>,
        /// Human-readable name of the lost device, if known.
        device_name: Option<String>,
        /// Error description explaining why the device was lost.
        message: String,
    },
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

    /// Lists available audio output devices reported by this backend.
    async fn list_output_devices(&self) -> Result<Vec<AudioOutputDevice>, CoreError> {
        Ok(Vec::new())
    }

    /// Returns a snapshot of internal backend diagnostics and signal levels.
    async fn diagnostics(&self) -> AudioDiagnostics {
        AudioDiagnostics {
            backend: self.backend_name().to_string(),
            available: true,
            ..AudioDiagnostics::default()
        }
    }
}

/// Headless [`AudioBackend`] implementation used in unit tests and non-audio environments.
#[derive(Debug)]
pub struct NoopAudioBackend {
    tx: broadcast::Sender<AudioEvent>,
    available: bool,
    output_error: Option<String>,
}

impl NoopAudioBackend {
    /// Creates a new headless no-op audio backend with an idle event channel.
    #[must_use]
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(NOOP_EVENT_CAPACITY);
        Self {
            tx,
            available: true,
            output_error: None,
        }
    }

    /// Creates a no-op backend representing a failed audio engine initialization.
    #[must_use]
    pub fn unavailable(reason: impl Into<String>) -> Self {
        let (tx, _) = broadcast::channel(NOOP_EVENT_CAPACITY);
        Self {
            tx,
            available: false,
            output_error: Some(reason.into()),
        }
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

    async fn diagnostics(&self) -> AudioDiagnostics {
        AudioDiagnostics {
            backend: self.backend_name().to_string(),
            available: self.available,
            output_error: self.output_error.clone(),
            ..AudioDiagnostics::default()
        }
    }
}
