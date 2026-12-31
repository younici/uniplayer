//! Desktop native audio backend built on `symphonia` decoding and `cpal` stereo output.
//!
//! Compiled only when the `desktop-audio` Cargo feature is enabled so mobile targets (Android and
//! iOS) never pull in `cpal` or `symphonia`. The `cpal::Stream` lives on a dedicated OS thread so
//! [`DesktopAudioBackend`] stays `Send + Sync` across Windows, macOS, and Linux.

use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::Cursor;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc as std_mpsc};
use std::thread;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Device, FromSample, Sample, SampleFormat, Stream, StreamConfig};
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{CODEC_TYPE_NULL, DecoderOptions};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::{FormatOptions, SeekMode, SeekTo};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use symphonia::core::units::Time;
use tokio::sync::{Notify, Semaphore, broadcast, mpsc, oneshot, watch};
use uniplayer_core::{
    AudioBackend, AudioCommand, AudioDiagnostics, AudioEvent, AudioTrackMeta, CoreError,
};
use uniplayer_types::{ErrorCode, StreamProtocol};
use url::{Host, Url};

use crate::dsp::{CrossfadeState, FftAnalyzer, LoudnessNormalizer, TenBandEq, volume_gain};
use crate::hls::{HlsPlaylist, best_variant, parse_playlist};

/// Command channel capacity between [`DesktopAudioBackend`] callers and its coordinator task.
const COMMAND_CAPACITY: usize = 64;

/// Event broadcast capacity for playback state, position, and FFT updates.
const EVENT_CAPACITY: usize = 128;

/// Maximum buffered stereo samples (~4 seconds at 48 kHz) before decoding pauses for backpressure.
const RING_CAPACITY_SAMPLES: usize = 48_000 * 2 * 4;

/// High-water mark of buffered samples inside the ring buffer (~2 seconds at 48 kHz).
const RING_HIGH_WATER_SAMPLES: usize = 48_000 * 2 * 2;

/// Minimum pre-buffered duration on Deck B (ms) before starting a crossfade unless EOF is reached.
const MIN_PREPARED_READY_MS: u64 = 100;

/// Minimum remaining duration on Deck A (ms) to allow a shortened late crossfade when configured >= 0.5 s.
const MIN_LATE_CROSSFADE_MS: u64 = 500;

/// Interval at which `AudioEvent::FftFrame` updates are broadcast while playing (~30 fps).
const FFT_INTERVAL_MS: u64 = 33;

/// Interval at which `AudioEvent::Time` updates are broadcast while playing.
const TIME_INTERVAL_MS: u64 = 250;

/// Maximum HLS playlist response body size (2 MiB).
const MAX_PLAYLIST_BYTES: usize = 2 * 1024 * 1024;

/// Maximum single HLS init/media segment response body size (32 MiB).
const MAX_SEGMENT_BYTES: usize = 32 * 1024 * 1024;

/// Maximum progressive remote audio response body size (128 MiB).
const MAX_PROGRESSIVE_BYTES: usize = 128 * 1024 * 1024;

/// Maximum number of concurrent remote HTTP audio fetches across decks.
const MAX_CONCURRENT_STREAMS: usize = 3;

/// Maximum number of HTTP redirects followed for remote audio fetches.
const MAX_REDIRECTS: usize = 10;

/// Maximum consecutive recovery attempts after a CPAL/WASAPI output stream error.
const MAX_RECOVERY_ATTEMPTS: usize = 3;

/// Backoff delays between consecutive output stream recovery attempts.
const RECOVERY_RETRY_DELAYS: [Duration; MAX_RECOVERY_ATTEMPTS] = [
    Duration::from_millis(150),
    Duration::from_millis(400),
    Duration::from_millis(900),
];

/// Interval at which system-default output routing changes are checked when following OS default.
const DEFAULT_DEVICE_POLL_INTERVAL: Duration = Duration::from_millis(1500);

/// Decay time constant (seconds) for lock-free pre/post-gain peak telemetry.
const PEAK_DECAY_TIME_SEC: f32 = 0.25;

/// Atomic stream error codes signaled by the CPAL error callback without allocating.
const STREAM_ERR_NONE: u8 = 0;
const STREAM_ERR_DEVICE_NOT_AVAILABLE: u8 = 1;
const STREAM_ERR_BACKEND_SPECIFIC: u8 = 2;

/// Allowed lowercase file extensions for `file://` progressive audio playback.
const ALLOWED_AUDIO_EXTENSIONS: &[&str] = &["mp3", "m4a", "aac", "flac", "ogg", "opus", "wav"];

pub use uniplayer_core::AudioOutputDevice;

type StreamErrorCallback = Box<dyn FnMut(cpal::StreamError) + Send + 'static>;

/// Builds deterministic, unique [`AudioOutputDevice`] entries from enumerated `(name, is_default_candidate)` pairs.
fn disambiguate_output_devices<T>(
    entries: Vec<(T, String)>,
    default_name: Option<&str>,
) -> Vec<(T, AudioOutputDevice)> {
    let mut name_counts: HashMap<String, usize> = HashMap::with_capacity(entries.len());
    for (_, name) in &entries {
        *name_counts.entry(name.clone()).or_insert(0) += 1;
    }

    let mut seen: HashMap<String, usize> = HashMap::with_capacity(entries.len());
    let mut default_assigned = false;
    let mut out = Vec::with_capacity(entries.len());

    for (item, name) in entries {
        let occ = seen.entry(name.clone()).or_insert(0);
        *occ += 1;
        let total = name_counts.get(&name).copied().unwrap_or(1);
        let id = if total > 1 {
            format!("{name} #{occ}")
        } else {
            name.clone()
        };
        let is_default = if !default_assigned && default_name == Some(name.as_str()) {
            default_assigned = true;
            true
        } else {
            false
        };
        out.push((
            item,
            AudioOutputDevice {
                id,
                name,
                is_default,
            },
        ));
    }

    out
}

trait OutputStreamHandle {
    fn play(&self) -> Result<(), CoreError>;
}

struct OpenedOutputStream {
    info: AudioOutputDevice,
    sample_rate: u32,
    stream: Box<dyn OutputStreamHandle>,
}

trait OutputHost: Send + Sync {
    fn list_devices(&self) -> Result<Vec<AudioOutputDevice>, CoreError>;
    fn default_device_info(&self) -> Option<AudioOutputDevice>;
    fn open_stream(
        &self,
        device_id: Option<&str>,
        shared: Arc<SharedAudioState>,
        on_error: StreamErrorCallback,
    ) -> Result<OpenedOutputStream, CoreError>;
}

struct CpalStreamHandle(Stream);

impl OutputStreamHandle for CpalStreamHandle {
    fn play(&self) -> Result<(), CoreError> {
        self.0
            .play()
            .map_err(|err| CoreError::AudioDevice(format!("failed to start audio stream: {err}")))
    }
}

struct CpalOutputHost;

impl CpalOutputHost {
    fn enumerate_cpal_devices() -> Result<Vec<(Device, AudioOutputDevice)>, CoreError> {
        let host = cpal::default_host();
        let default_name = host
            .default_output_device()
            .and_then(|device| device.name().ok());
        let devices = host.output_devices().map_err(|err| {
            CoreError::AudioDevice(format!("failed to list audio devices: {err}"))
        })?;

        let mut raw = Vec::new();
        for device in devices {
            if let Ok(name) = device.name() {
                raw.push((device, name));
            }
        }
        Ok(disambiguate_output_devices(raw, default_name.as_deref()))
    }
}

impl OutputHost for CpalOutputHost {
    fn list_devices(&self) -> Result<Vec<AudioOutputDevice>, CoreError> {
        Ok(Self::enumerate_cpal_devices()?
            .into_iter()
            .map(|(_, info)| info)
            .collect())
    }

    fn default_device_info(&self) -> Option<AudioOutputDevice> {
        Self::enumerate_cpal_devices()
            .ok()?
            .into_iter()
            .map(|(_, info)| info)
            .find(|info| info.is_default)
    }

    fn open_stream(
        &self,
        device_id: Option<&str>,
        shared: Arc<SharedAudioState>,
        on_error: StreamErrorCallback,
    ) -> Result<OpenedOutputStream, CoreError> {
        let (device, info) = match device_id.filter(|id| !id.is_empty()) {
            Some(target_id) => {
                let mut candidates = Self::enumerate_cpal_devices()?;
                if let Some(pos) = candidates.iter().position(|(_, info)| info.id == target_id) {
                    candidates.swap_remove(pos)
                } else if let Some(pos) = candidates
                    .iter()
                    .position(|(_, info)| info.name == target_id)
                {
                    candidates.swap_remove(pos)
                } else {
                    return Err(CoreError::AudioDevice(format!(
                        "audio output device not found: {target_id}"
                    )));
                }
            }
            None => {
                let host = cpal::default_host();
                let device = host.default_output_device().ok_or_else(|| {
                    CoreError::AudioDevice("no default audio output device available".into())
                })?;
                let fallback_name = device
                    .name()
                    .unwrap_or_else(|_| "Default Output".to_string());
                let info = Self::enumerate_cpal_devices()
                    .ok()
                    .and_then(|list| list.into_iter().map(|(_, d)| d).find(|d| d.is_default))
                    .unwrap_or(AudioOutputDevice {
                        id: fallback_name.clone(),
                        name: fallback_name,
                        is_default: true,
                    });
                (device, info)
            }
        };

        let supported = device.default_output_config().map_err(|err| {
            CoreError::AudioDevice(format!("no default output config for {}: {err}", info.name))
        })?;
        let sample_format = supported.sample_format();
        let config: StreamConfig = supported.into();
        let sample_rate = config.sample_rate.0.max(8_000);
        let channels = usize::from(config.channels.max(1));

        let stream = match sample_format {
            SampleFormat::F32 => {
                build_typed_stream::<f32>(&device, &config, channels, shared, on_error)?
            }
            SampleFormat::I16 => {
                build_typed_stream::<i16>(&device, &config, channels, shared, on_error)?
            }
            SampleFormat::U16 => {
                build_typed_stream::<u16>(&device, &config, channels, shared, on_error)?
            }
            SampleFormat::I32 => {
                build_typed_stream::<i32>(&device, &config, channels, shared, on_error)?
            }
            other => {
                return Err(CoreError::AudioDevice(format!(
                    "unsupported output sample format: {other:?}"
                )));
            }
        };

        Ok(OpenedOutputStream {
            info,
            sample_rate,
            stream: Box::new(CpalStreamHandle(stream)),
        })
    }
}

#[cfg(test)]
struct HeadlessOutputHost;

#[cfg(test)]
impl OutputHost for HeadlessOutputHost {
    fn list_devices(&self) -> Result<Vec<AudioOutputDevice>, CoreError> {
        Ok(Vec::new())
    }

    fn default_device_info(&self) -> Option<AudioOutputDevice> {
        None
    }

    fn open_stream(
        &self,
        _device_id: Option<&str>,
        _shared: Arc<SharedAudioState>,
        _on_error: StreamErrorCallback,
    ) -> Result<OpenedOutputStream, CoreError> {
        Err(CoreError::Unavailable("headless test output host".into()))
    }
}

/// Enumerates all audio output devices visible to `cpal` on the current host.
pub fn list_output_devices() -> Result<Vec<AudioOutputDevice>, CoreError> {
    CpalOutputHost.list_devices()
}

/// Desktop [`AudioBackend`] powered by `symphonia` (HLS + progressive decoding) and `cpal` output.
#[derive(Clone)]
pub struct DesktopAudioBackend {
    cmd_tx: mpsc::Sender<CoordinatorMsg>,
    event_tx: broadcast::Sender<AudioEvent>,
    generation: Arc<AtomicU64>,
    shared: Arc<SharedAudioState>,
    output_host: Arc<dyn OutputHost>,
}

impl std::fmt::Debug for DesktopAudioBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DesktopAudioBackend")
            .field("generation", &self.generation.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

struct OutputThreadConfig {
    poll_interval: Duration,
    retry_delays: [Duration; MAX_RECOVERY_ATTEMPTS],
}

impl Default for OutputThreadConfig {
    fn default() -> Self {
        Self {
            poll_interval: DEFAULT_DEVICE_POLL_INTERVAL,
            retry_delays: RECOVERY_RETRY_DELAYS,
        }
    }
}

impl DesktopAudioBackend {
    /// Spawns the dedicated `cpal` output thread and Tokio playback coordinator task.
    pub fn new() -> Result<Self, CoreError> {
        let redirect_policy = reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= MAX_REDIRECTS {
                return attempt.error("too many redirects");
            }
            match validate_remote_audio_url(attempt.url().as_str()) {
                Ok(_) => attempt.follow(),
                Err(reason) => attempt.error(format!("blocked redirect target: {reason}")),
            }
        });
        let http = reqwest::Client::builder()
            .user_agent("UniPlayer/4.0")
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(60))
            .redirect(redirect_policy)
            .build()
            .map_err(|err| CoreError::Other(format!("failed to build HTTP client: {err}")))?;

        let output_host: Arc<dyn OutputHost> = Arc::new(CpalOutputHost);
        Self::start_with_host(
            http,
            output_host,
            48_000,
            OutputThreadConfig::default(),
            false,
        )
    }

    fn start_with_host(
        http: reqwest::Client,
        output_host: Arc<dyn OutputHost>,
        initial_rate: u32,
        output_config: OutputThreadConfig,
        allow_test_loopback: bool,
    ) -> Result<Self, CoreError> {
        let (cmd_tx, cmd_rx) = mpsc::channel(COMMAND_CAPACITY);
        let (event_tx, _) = broadcast::channel(EVENT_CAPACITY);
        let (device_tx, device_rx) = std_mpsc::channel();
        let (decode_err_tx, decode_err_rx) = mpsc::channel(COMMAND_CAPACITY);
        let generation = Arc::new(AtomicU64::new(0));

        let shared = Arc::new(SharedAudioState::new(initial_rate, false));
        let output_shared = Arc::clone(&shared);
        let thread_host = Arc::clone(&output_host);
        let thread_events = event_tx.clone();

        thread::Builder::new()
            .name("uniplayer-cpal-output".into())
            .spawn(move || {
                run_output_thread(
                    thread_host,
                    output_shared,
                    thread_events,
                    device_rx,
                    output_config,
                );
            })
            .map_err(|err| {
                CoreError::Unavailable(format!("failed to spawn audio output thread: {err}"))
            })?;

        let coordinator = Coordinator {
            http,
            cmd_rx,
            decode_err_rx,
            decode_err_tx,
            event_tx: event_tx.clone(),
            generation: Arc::clone(&generation),
            next_deck_id: Arc::new(AtomicU64::new(1)),
            shared: Arc::clone(&shared),
            device_tx: Some(device_tx),
            stream_semaphore: Arc::new(Semaphore::new(MAX_CONCURRENT_STREAMS)),
            current_load: None,
            prepared_load: None,
            current_primary_deck_id: None,
            primary_cancel: None,
            prepared_cancel: None,
            outgoing_cancel: None,
            playing_confirmed_deck_id: None,
            awaiting_playing_confirm: false,
            allow_test_loopback,
        };
        let rt = tokio::runtime::Handle::try_current().map_err(|err| {
            CoreError::Unavailable(format!(
                "desktop audio backend requires an active Tokio runtime: {err}"
            ))
        })?;
        rt.spawn(coordinator.run());

        Ok(Self {
            cmd_tx,
            event_tx,
            generation,
            shared,
            output_host,
        })
    }

    /// Returns the monotonic generation counter bumped on every `Load`, `Seek`, or `Stop` command.
    #[must_use]
    pub fn current_generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    #[cfg(test)]
    fn new_headless(sample_rate: u32) -> Result<(Self, Arc<SharedAudioState>), CoreError> {
        Self::new_headless_inner(sample_rate, false)
    }

    #[cfg(test)]
    fn new_headless_with_loopback(
        sample_rate: u32,
    ) -> Result<(Self, Arc<SharedAudioState>), CoreError> {
        Self::new_headless_inner(sample_rate, true)
    }

    #[cfg(test)]
    fn new_headless_inner(
        sample_rate: u32,
        allow_test_loopback: bool,
    ) -> Result<(Self, Arc<SharedAudioState>), CoreError> {
        let http = reqwest::Client::builder()
            .user_agent("UniPlayer-Test/4.0")
            .build()
            .map_err(|err| CoreError::Other(format!("failed to build HTTP client: {err}")))?;

        let (cmd_tx, cmd_rx) = mpsc::channel(COMMAND_CAPACITY);
        let (event_tx, _) = broadcast::channel(EVENT_CAPACITY);
        let (decode_err_tx, decode_err_rx) = mpsc::channel(COMMAND_CAPACITY);
        let generation = Arc::new(AtomicU64::new(0));
        let shared = Arc::new(SharedAudioState::new(sample_rate.max(8_000), true));
        shared.available.store(true, Ordering::Release);

        let coordinator = Coordinator {
            http,
            cmd_rx,
            decode_err_rx,
            decode_err_tx,
            event_tx: event_tx.clone(),
            generation: Arc::clone(&generation),
            next_deck_id: Arc::new(AtomicU64::new(1)),
            shared: Arc::clone(&shared),
            device_tx: None,
            stream_semaphore: Arc::new(Semaphore::new(MAX_CONCURRENT_STREAMS)),
            current_load: None,
            prepared_load: None,
            current_primary_deck_id: None,
            primary_cancel: None,
            prepared_cancel: None,
            outgoing_cancel: None,
            playing_confirmed_deck_id: None,
            awaiting_playing_confirm: false,
            allow_test_loopback,
        };
        let rt = tokio::runtime::Handle::try_current().map_err(|err| {
            CoreError::Unavailable(format!(
                "desktop audio backend requires an active Tokio runtime: {err}"
            ))
        })?;
        rt.spawn(coordinator.run());

        Ok((
            Self {
                cmd_tx,
                event_tx,
                generation,
                shared: Arc::clone(&shared),
                output_host: Arc::new(HeadlessOutputHost),
            },
            shared,
        ))
    }

    #[cfg(test)]
    fn new_with_output_host(
        output_host: Arc<dyn OutputHost>,
        output_config: OutputThreadConfig,
    ) -> Result<(Self, Arc<SharedAudioState>), CoreError> {
        let http = reqwest::Client::builder()
            .user_agent("UniPlayer-Test/4.0")
            .build()
            .map_err(|err| CoreError::Other(format!("failed to build HTTP client: {err}")))?;
        let backend = Self::start_with_host(http, output_host, 48_000, output_config, true)?;
        let shared = Arc::clone(&backend.shared);
        Ok((backend, shared))
    }
}

#[async_trait]
impl AudioBackend for DesktopAudioBackend {
    async fn send(&self, cmd: AudioCommand) -> Result<(), CoreError> {
        if matches!(cmd, AudioCommand::SetOutputDevice { .. }) {
            let (reply_tx, reply_rx) = oneshot::channel();
            self.cmd_tx
                .send(CoordinatorMsg {
                    cmd,
                    reply: Some(reply_tx),
                })
                .await
                .map_err(|_| CoreError::Unavailable("desktop audio backend has stopped".into()))?;
            return reply_rx
                .await
                .map_err(|_| CoreError::Unavailable("desktop audio backend has stopped".into()))?;
        }

        self.cmd_tx
            .send(CoordinatorMsg { cmd, reply: None })
            .await
            .map_err(|_| CoreError::Unavailable("desktop audio backend has stopped".into()))
    }

    fn subscribe(&self) -> broadcast::Receiver<AudioEvent> {
        self.event_tx.subscribe()
    }

    fn backend_name(&self) -> &'static str {
        "desktop-symphonia-cpal"
    }

    async fn list_output_devices(&self) -> Result<Vec<AudioOutputDevice>, CoreError> {
        let host = Arc::clone(&self.output_host);
        tokio::task::spawn_blocking(move || host.list_devices())
            .await
            .map_err(|err| CoreError::AudioDevice(format!("device enumeration failed: {err}")))?
    }

    async fn diagnostics(&self) -> AudioDiagnostics {
        let (position_sec, buffer_frames, output_rate, volume, muted, gain_seq) = {
            let dsp = self.shared.lock_dsp();
            (
                dsp.current_position_sec().unwrap_or(0.0),
                dsp.primary.as_ref().map_or(0, |d| d.ring.len() / 2),
                dsp.output_rate,
                dsp.crossfade.volume(),
                dsp.crossfade.is_muted(),
                dsp.last_gain_seq,
            )
        };
        let status = self.shared.lock_output_status().clone();
        AudioDiagnostics {
            backend: self.backend_name().to_string(),
            available: self.shared.available.load(Ordering::Acquire),
            position_sec,
            buffer_frames,
            output_rate,
            callbacks_total: self.shared.callbacks_total.load(Ordering::Relaxed),
            frames_rendered: self.shared.frames_rendered_total.load(Ordering::Relaxed),
            pre_gain_peak: f32::from_bits(self.shared.pre_gain_peak_bits.load(Ordering::Relaxed)),
            post_gain_peak: f32::from_bits(self.shared.post_gain_peak_bits.load(Ordering::Relaxed)),
            volume,
            muted,
            gain_seq,
            requested_device_id: status.requested_device_id,
            active_device_id: status.active_device_id,
            active_device_name: status.active_device_name,
            output_error: status.output_error,
        }
    }
}

struct CoordinatorMsg {
    cmd: AudioCommand,
    reply: Option<oneshot::Sender<Result<(), CoreError>>>,
}

enum OutputThreadCmd {
    SetDevice {
        device_id: Option<String>,
        reply: oneshot::Sender<Result<(), CoreError>>,
    },
    Shutdown,
}

#[derive(Clone)]
struct LoadedTrack {
    url: String,
    protocol: StreamProtocol,
    meta: AudioTrackMeta,
}

struct PreparedTrack {
    loaded: LoadedTrack,
    deck_id: u64,
}

#[derive(Debug, Clone, Copy)]
struct DeckMeta {
    track_id: u64,
    duration_ms: u64,
    transition_id: Option<u64>,
}

fn resample_stereo_interleaved(samples: &[f32], old_rate: u32, new_rate: u32) -> Vec<f32> {
    let old_frames = samples.len() / 2;
    if old_frames == 0 || old_rate == new_rate {
        return samples.to_vec();
    }
    let src_rate = old_rate.max(8_000);
    let dst_rate = new_rate.max(8_000);
    let step = f64::from(src_rate) / f64::from(dst_rate);
    let new_frames =
        ((old_frames as f64 * f64::from(dst_rate) / f64::from(src_rate)).round() as usize).max(1);
    let mut out = Vec::with_capacity(new_frames * 2);
    for i in 0..new_frames {
        let src_pos = i as f64 * step;
        let idx0 = (src_pos as usize).min(old_frames - 1);
        let idx1 = (idx0 + 1).min(old_frames - 1);
        let frac = (src_pos - idx0 as f64) as f32;
        let l0 = samples.get(idx0 * 2).copied().unwrap_or(0.0);
        let r0 = samples.get(idx0 * 2 + 1).copied().unwrap_or(0.0);
        let l1 = samples.get(idx1 * 2).copied().unwrap_or(l0);
        let r1 = samples.get(idx1 * 2 + 1).copied().unwrap_or(r0);
        out.push(l0 + (l1 - l0) * frac);
        out.push(r0 + (r1 - r0) * frac);
    }
    out
}

struct DeckBuffer {
    id: u64,
    meta: DeckMeta,
    cancel: Arc<AtomicBool>,
    ring: VecDeque<f32>,
    total_frames: Option<u64>,
    duration_sec: Option<f64>,
    base_frames: u64,
    rendered_frames: u64,
    decoded_frames: u64,
    decode_finished: bool,
    decode_failed: bool,
    output_rate: u32,
}

impl DeckBuffer {
    fn new(
        id: u64,
        meta: DeckMeta,
        cancel: Arc<AtomicBool>,
        start_at_sec: f64,
        output_rate: u32,
    ) -> Self {
        let rate = output_rate.max(8_000);
        let base_frames = (start_at_sec.max(0.0) * f64::from(rate)).round() as u64;
        let (total_frames, duration_sec) = if meta.duration_ms > 0 {
            let secs = meta.duration_ms as f64 / 1000.0;
            let frames = (secs * f64::from(rate)).round() as u64;
            ((frames > 0).then_some(frames), Some(secs))
        } else {
            (None, None)
        };
        Self {
            id,
            meta,
            cancel,
            ring: VecDeque::with_capacity(RING_CAPACITY_SAMPLES + 16_384),
            total_frames,
            duration_sec,
            base_frames,
            rendered_frames: 0,
            decoded_frames: 0,
            decode_finished: false,
            decode_failed: false,
            output_rate: rate,
        }
    }

    fn set_output_rate(&mut self, new_rate: u32) {
        let clamped = new_rate.max(8_000);
        if self.output_rate == clamped {
            return;
        }
        let old_rate = self.output_rate;
        if !self.ring.is_empty() {
            let contiguous = self.ring.make_contiguous();
            let mut resampled =
                VecDeque::from(resample_stereo_interleaved(contiguous, old_rate, clamped));
            let min_cap = RING_CAPACITY_SAMPLES + 16_384;
            if resampled.capacity() < min_cap {
                resampled.reserve(min_cap - resampled.capacity());
            }
            self.ring = resampled;
        }
        let ratio = f64::from(clamped) / f64::from(old_rate);
        self.base_frames = (self.base_frames as f64 * ratio).round() as u64;
        self.rendered_frames = (self.rendered_frames as f64 * ratio).round() as u64;
        self.decoded_frames = (self.decoded_frames as f64 * ratio).round() as u64;
        if let Some(total) = self.total_frames {
            self.total_frames = Some((total as f64 * ratio).round() as u64);
        }
        self.output_rate = clamped;
    }

    fn current_position_sec(&self) -> f64 {
        self.base_frames.saturating_add(self.rendered_frames) as f64 / f64::from(self.output_rate)
    }

    fn remaining_frames(&self) -> Option<u64> {
        if self.decode_finished {
            return Some((self.ring.len() / 2) as u64);
        }
        let total = self.total_frames?;
        let played = self.base_frames.saturating_add(self.rendered_frames);
        Some(total.saturating_sub(played))
    }

    fn effective_total_frames(&self) -> Option<u64> {
        if self.decode_finished {
            return Some(
                self.base_frames
                    .saturating_add(self.rendered_frames)
                    .saturating_add((self.ring.len() / 2) as u64),
            );
        }
        self.total_frames
    }

    fn is_ready_for_transition(&self) -> bool {
        if self.decode_failed || self.ring.len() < 2 {
            return false;
        }
        if self.decode_finished {
            return true;
        }
        let min_frames = (u64::from(self.output_rate) * MIN_PREPARED_READY_MS / 1000).max(1);
        (self.ring.len() / 2) as u64 >= min_frames
    }

    fn pop_frame(&mut self) -> Option<(f32, f32)> {
        if self.ring.len() < 2 {
            return None;
        }
        let left = self.ring.pop_front().unwrap_or(0.0);
        let right = self.ring.pop_front().unwrap_or(0.0);
        self.rendered_frames = self.rendered_frames.saturating_add(1);
        Some((left, right))
    }
}

#[derive(Debug, Clone, Copy)]
struct TransitionNotice {
    deck_id: u64,
    track_id: u64,
    transition_id: Option<u64>,
    position_sec: f64,
    duration_sec: Option<f64>,
}

fn retire_deck_no_alloc(retired: &mut Vec<DeckBuffer>, deck: DeckBuffer) {
    deck.cancel.store(true, Ordering::Release);
    if retired.len() < retired.capacity() {
        retired.push(deck);
    }
}

struct DspState {
    primary: Option<DeckBuffer>,
    prepared: Option<DeckBuffer>,
    outgoing: Option<DeckBuffer>,
    retired: Vec<DeckBuffer>,
    pending_transition: Option<TransitionNotice>,
    pending_ended: bool,
    last_gain_seq: u64,
    eq: TenBandEq,
    crossfade: CrossfadeState,
    normalizer: LoudnessNormalizer,
    fft: FftAnalyzer,
    output_rate: u32,
}

impl DspState {
    fn new(output_rate: u32) -> Self {
        let clamped = output_rate.max(8_000);
        let rate_f64 = f64::from(clamped);
        Self {
            primary: None,
            prepared: None,
            outgoing: None,
            retired: Vec::with_capacity(4),
            pending_transition: None,
            pending_ended: false,
            last_gain_seq: 0,
            eq: TenBandEq::new(rate_f64),
            crossfade: CrossfadeState::default(),
            normalizer: LoudnessNormalizer::new(),
            fft: FftAnalyzer::new(rate_f64),
            output_rate: clamped,
        }
    }

    fn set_output_rate(&mut self, output_rate: u32) {
        let clamped = output_rate.max(8_000);
        if self.output_rate == clamped {
            return;
        }
        self.cancel_prepared();
        self.cancel_outgoing();
        self.crossfade.cancel_fade();
        if let Some(primary) = self.primary.as_mut() {
            primary.set_output_rate(clamped);
        }
        self.output_rate = clamped;
        let rate_f64 = f64::from(clamped);
        self.eq.set_sample_rate(rate_f64);
        self.fft.set_sample_rate(rate_f64);
    }

    fn current_position_sec(&self) -> Option<f64> {
        self.primary.as_ref().map(DeckBuffer::current_position_sec)
    }

    fn is_primary(&self, deck_id: u64) -> bool {
        self.primary.as_ref().is_some_and(|d| d.id == deck_id)
    }

    fn find_deck_mut(&mut self, deck_id: u64) -> Option<&mut DeckBuffer> {
        if let Some(deck) = self.primary.as_mut().filter(|d| d.id == deck_id) {
            return Some(deck);
        }
        if let Some(deck) = self.prepared.as_mut().filter(|d| d.id == deck_id) {
            return Some(deck);
        }
        if let Some(deck) = self.outgoing.as_mut().filter(|d| d.id == deck_id) {
            return Some(deck);
        }
        None
    }

    fn cancel_prepared(&mut self) {
        if let Some(deck) = self.prepared.take() {
            deck.cancel.store(true, Ordering::Release);
        }
    }

    fn cancel_outgoing(&mut self) {
        if let Some(deck) = self.outgoing.take() {
            deck.cancel.store(true, Ordering::Release);
        }
    }

    fn cancel_all(&mut self) {
        if let Some(deck) = self.primary.take() {
            deck.cancel.store(true, Ordering::Release);
        }
        self.cancel_prepared();
        self.cancel_outgoing();
        for deck in self.retired.drain(..) {
            deck.cancel.store(true, Ordering::Release);
        }
        self.pending_transition = None;
        self.pending_ended = false;
        self.crossfade.cancel_fade();
        self.fft.reset();
        self.eq.reset();
    }
}

#[derive(Debug, Clone, Default)]
struct OutputStatus {
    requested_device_id: Option<String>,
    active_device_id: Option<String>,
    active_device_name: Option<String>,
    output_error: Option<String>,
}

struct SharedAudioState {
    playing: AtomicBool,
    available: AtomicBool,
    headless: bool,
    output_rate: AtomicU64,
    callbacks_total: AtomicU64,
    frames_rendered_total: AtomicU64,
    pre_gain_peak_bits: AtomicU32,
    post_gain_peak_bits: AtomicU32,
    rendered_deck_id: AtomicU64,
    state_notify: Arc<Notify>,
    dsp: Mutex<DspState>,
    output_status: Mutex<OutputStatus>,
}

impl SharedAudioState {
    fn new(initial_rate: u32, headless: bool) -> Self {
        let rate = initial_rate.max(8_000);
        Self {
            playing: AtomicBool::new(false),
            available: AtomicBool::new(false),
            headless,
            output_rate: AtomicU64::new(u64::from(rate)),
            callbacks_total: AtomicU64::new(0),
            frames_rendered_total: AtomicU64::new(0),
            pre_gain_peak_bits: AtomicU32::new(0.0_f32.to_bits()),
            post_gain_peak_bits: AtomicU32::new(0.0_f32.to_bits()),
            rendered_deck_id: AtomicU64::new(0),
            state_notify: Arc::new(Notify::new()),
            dsp: Mutex::new(DspState::new(rate)),
            output_status: Mutex::new(OutputStatus::default()),
        }
    }

    fn lock_dsp(&self) -> std::sync::MutexGuard<'_, DspState> {
        self.dsp
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn lock_output_status(&self) -> std::sync::MutexGuard<'_, OutputStatus> {
        self.output_status
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn set_output_rate(&self, rate: u32) {
        let clamped = rate.max(8_000);
        self.output_rate
            .store(u64::from(clamped), Ordering::Relaxed);
        self.lock_dsp().set_output_rate(clamped);
    }

    fn update_peaks(&self, block_pre: f32, block_post: f32, block_frames: usize, rate: u32) {
        let dt = block_frames as f32 / rate.max(8_000) as f32;
        let decay = (1.0 - (dt / PEAK_DECAY_TIME_SEC)).clamp(0.0, 0.99);
        update_decaying_peak(&self.pre_gain_peak_bits, block_pre, decay);
        update_decaying_peak(&self.post_gain_peak_bits, block_post, decay);
    }

    fn decay_peaks_zero(&self, block_frames: usize, rate: u32) {
        self.update_peaks(0.0, 0.0, block_frames, rate);
    }
}

fn update_decaying_peak(atom: &AtomicU32, block_peak: f32, decay: f32) {
    let prev = f32::from_bits(atom.load(Ordering::Relaxed));
    let prev_clean = if prev.is_finite() { prev } else { 0.0 };
    let peak_clean = if block_peak.is_finite() {
        block_peak.max(0.0)
    } else {
        0.0
    };
    let next = peak_clean.max(prev_clean * decay);
    let snapped = if next < 1e-6 { 0.0 } else { next };
    atom.store(snapped.to_bits(), Ordering::Relaxed);
}

struct DecodeErrorNotice {
    load_generation: u64,
    deck_id: u64,
    code: ErrorCode,
    message: String,
}

#[derive(Clone)]
struct CancelSignal {
    flag: Arc<AtomicBool>,
    rx: watch::Receiver<bool>,
}

impl CancelSignal {
    fn new() -> (Self, watch::Sender<bool>) {
        let (tx, rx) = watch::channel(false);
        (
            Self {
                flag: Arc::new(AtomicBool::new(false)),
                rx,
            },
            tx,
        )
    }

    fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::Relaxed) || *self.rx.borrow()
    }

    fn subscribe(&self) -> watch::Receiver<bool> {
        self.rx.clone()
    }
}

struct Coordinator {
    http: reqwest::Client,
    cmd_rx: mpsc::Receiver<CoordinatorMsg>,
    decode_err_rx: mpsc::Receiver<DecodeErrorNotice>,
    decode_err_tx: mpsc::Sender<DecodeErrorNotice>,
    event_tx: broadcast::Sender<AudioEvent>,
    generation: Arc<AtomicU64>,
    next_deck_id: Arc<AtomicU64>,
    shared: Arc<SharedAudioState>,
    device_tx: Option<std_mpsc::Sender<OutputThreadCmd>>,
    stream_semaphore: Arc<Semaphore>,
    current_load: Option<LoadedTrack>,
    prepared_load: Option<PreparedTrack>,
    current_primary_deck_id: Option<u64>,
    primary_cancel: Option<watch::Sender<bool>>,
    prepared_cancel: Option<watch::Sender<bool>>,
    outgoing_cancel: Option<watch::Sender<bool>>,
    playing_confirmed_deck_id: Option<u64>,
    awaiting_playing_confirm: bool,
    allow_test_loopback: bool,
}

#[derive(Clone)]
struct DecodeTarget {
    load_generation: u64,
    deck_id: u64,
    cancel: CancelSignal,
    shared: Arc<SharedAudioState>,
    event_tx: broadcast::Sender<AudioEvent>,
    decode_err_tx: mpsc::Sender<DecodeErrorNotice>,
    stream_semaphore: Arc<Semaphore>,
    allow_test_loopback: bool,
}

impl Coordinator {
    async fn run(mut self) {
        let mut fft_tick = tokio::time::interval(Duration::from_millis(FFT_INTERVAL_MS));
        let mut time_tick = tokio::time::interval(Duration::from_millis(TIME_INTERVAL_MS));
        fft_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        time_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                msg = self.cmd_rx.recv() => {
                    match msg {
                        Some(CoordinatorMsg { cmd, reply }) => self.handle_command(cmd, reply).await,
                        None => break,
                    }
                }
                err_notice = self.decode_err_rx.recv() => {
                    if let Some(err) = err_notice {
                        self.handle_decode_error(err);
                    }
                }
                _ = self.shared.state_notify.notified() => {
                    self.flush_playback_notifications();
                }
                _ = fft_tick.tick() => {
                    if self.shared.playing.load(Ordering::Relaxed) && self.event_tx.receiver_count() > 0 {
                        let bands = self.shared.lock_dsp().fft.compute_bands();
                        let _ = self.event_tx.send(AudioEvent::FftFrame { bands });
                    }
                }
                _ = time_tick.tick() => {
                    self.flush_playback_notifications();
                    if self.shared.playing.load(Ordering::Relaxed) {
                        if let Some(position_sec) = self.shared.lock_dsp().current_position_sec() {
                            let _ = self.event_tx.send(AudioEvent::Time { position_sec });
                        }
                    }
                }
            }
        }

        self.shutdown_cleanup();
    }

    fn shutdown_cleanup(&mut self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.shared.playing.store(false, Ordering::Release);
        self.cancel_all_watches();
        self.shared.lock_dsp().cancel_all();
        if let Some(tx) = &self.device_tx {
            let _ = tx.send(OutputThreadCmd::Shutdown);
        }
    }

    fn cancel_primary_watch(&mut self) {
        if let Some(tx) = self.primary_cancel.take() {
            let _ = tx.send(true);
        }
    }

    fn cancel_prepared_watch(&mut self) {
        if let Some(tx) = self.prepared_cancel.take() {
            let _ = tx.send(true);
        }
    }

    fn cancel_outgoing_watch(&mut self) {
        if let Some(tx) = self.outgoing_cancel.take() {
            let _ = tx.send(true);
        }
    }

    fn cancel_all_watches(&mut self) {
        self.cancel_primary_watch();
        self.cancel_prepared_watch();
        self.cancel_outgoing_watch();
    }

    fn handle_decode_error(&mut self, err: DecodeErrorNotice) {
        let current_gen = self.generation.load(Ordering::SeqCst);
        let is_current_primary = self.current_primary_deck_id == Some(err.deck_id)
            && self.shared.lock_dsp().is_primary(err.deck_id);
        if is_current_primary && err.load_generation == current_gen {
            self.shared.playing.store(false, Ordering::Release);
            self.shared.rendered_deck_id.store(0, Ordering::Release);
            self.playing_confirmed_deck_id = None;
            self.awaiting_playing_confirm = false;
            let _ = self.event_tx.send(AudioEvent::Error {
                code: err.code,
                message: err.message,
            });
        }
    }

    fn flush_playback_notifications(&mut self) {
        let (pending_transition, pending_ended, has_outgoing) = {
            let mut dsp = self.shared.lock_dsp();
            dsp.retired.clear();
            (
                dsp.pending_transition.take(),
                std::mem::take(&mut dsp.pending_ended),
                dsp.outgoing.is_some(),
            )
        };

        if let Some(notice) = pending_transition {
            self.cancel_outgoing_watch();
            if has_outgoing {
                self.outgoing_cancel = self.primary_cancel.take();
            } else {
                self.cancel_primary_watch();
            }
            self.primary_cancel = self.prepared_cancel.take();
            self.current_primary_deck_id = Some(notice.deck_id);
            self.playing_confirmed_deck_id = Some(notice.deck_id);
            self.awaiting_playing_confirm = false;
            if let Some(prepared) = self
                .prepared_load
                .take()
                .filter(|p| p.deck_id == notice.deck_id)
            {
                self.current_load = Some(prepared.loaded);
            }
            let _ = self.event_tx.send(AudioEvent::Advanced {
                track_id: notice.track_id,
                transition_id: notice.transition_id,
                position_sec: Some(notice.position_sec),
            });
            if let Some(duration_sec) = notice.duration_sec.filter(|d| d.is_finite() && *d > 0.0) {
                let _ = self.event_tx.send(AudioEvent::Duration { duration_sec });
            }
        } else if !has_outgoing {
            self.cancel_outgoing_watch();
        }

        if self.awaiting_playing_confirm
            && !pending_ended
            && self.shared.playing.load(Ordering::Acquire)
        {
            if let Some(deck_id) = self.current_primary_deck_id {
                if self.shared.rendered_deck_id.load(Ordering::Acquire) == deck_id
                    && self.playing_confirmed_deck_id != Some(deck_id)
                {
                    self.playing_confirmed_deck_id = Some(deck_id);
                    self.awaiting_playing_confirm = false;
                    let _ = self.event_tx.send(AudioEvent::Playing);
                }
            }
        }

        if pending_ended {
            self.cancel_primary_watch();
            self.current_load = None;
            self.current_primary_deck_id = None;
            self.playing_confirmed_deck_id = None;
            self.awaiting_playing_confirm = false;
            self.shared.rendered_deck_id.store(0, Ordering::Release);
            let _ = self.event_tx.send(AudioEvent::Ended);
        }
    }

    async fn handle_command(
        &mut self,
        cmd: AudioCommand,
        reply: Option<oneshot::Sender<Result<(), CoreError>>>,
    ) {
        match cmd {
            AudioCommand::Load {
                url,
                protocol,
                start_at_sec,
                autoplay,
                meta,
            } => {
                let load_gen = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
                self.cancel_all_watches();
                self.prepared_load = None;
                let loaded = LoadedTrack {
                    url,
                    protocol,
                    meta,
                };
                self.current_load = Some(loaded.clone());
                self.shared.lock_dsp().normalizer.reset();
                self.start_primary_decode(loaded, start_at_sec.max(0.0), autoplay, load_gen);
            }
            AudioCommand::Play => {
                self.flush_playback_notifications();
                if self.current_load.is_some() {
                    self.shared.playing.store(true, Ordering::Release);
                    if self.shared.headless {
                        self.playing_confirmed_deck_id = self.current_primary_deck_id;
                        self.awaiting_playing_confirm = false;
                        let _ = self.event_tx.send(AudioEvent::Playing);
                    } else if let Some(deck_id) = self.current_primary_deck_id {
                        if self.shared.rendered_deck_id.load(Ordering::Acquire) == deck_id
                            && self.playing_confirmed_deck_id == Some(deck_id)
                        {
                            let _ = self.event_tx.send(AudioEvent::Playing);
                        } else {
                            self.awaiting_playing_confirm = true;
                        }
                    }
                }
            }
            AudioCommand::Pause => {
                self.flush_playback_notifications();
                self.shared.playing.store(false, Ordering::Release);
                self.shared.rendered_deck_id.store(0, Ordering::Release);
                self.playing_confirmed_deck_id = None;
                self.awaiting_playing_confirm = false;
                let _ = self.event_tx.send(AudioEvent::Paused);
            }
            AudioCommand::Stop => {
                self.generation.fetch_add(1, Ordering::SeqCst);
                self.cancel_all_watches();
                self.current_load = None;
                self.prepared_load = None;
                self.current_primary_deck_id = None;
                self.playing_confirmed_deck_id = None;
                self.awaiting_playing_confirm = false;
                self.shared.playing.store(false, Ordering::Release);
                self.shared.rendered_deck_id.store(0, Ordering::Release);
                self.shared.lock_dsp().cancel_all();
                let _ = self.event_tx.send(AudioEvent::Stopped);
            }
            AudioCommand::Seek { position_sec } => {
                self.flush_playback_notifications();
                if let Some(loaded) = self.current_load.clone() {
                    let load_gen = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
                    let was_playing = self.shared.playing.load(Ordering::Acquire);
                    self.cancel_all_watches();
                    self.prepared_load = None;
                    self.start_primary_decode(loaded, position_sec.max(0.0), was_playing, load_gen);
                }
            }
            AudioCommand::SetVolume { volume } => {
                let (applied_vol, applied_muted, seq) = {
                    let mut dsp = self.shared.lock_dsp();
                    dsp.crossfade.set_volume(volume);
                    (
                        dsp.crossfade.volume(),
                        dsp.crossfade.is_muted(),
                        dsp.last_gain_seq,
                    )
                };
                let _ = self.event_tx.send(AudioEvent::GainApplied {
                    volume: applied_vol,
                    muted: applied_muted,
                    seq,
                });
            }
            AudioCommand::SetMuted { muted } => {
                let (applied_vol, applied_muted, seq) = {
                    let mut dsp = self.shared.lock_dsp();
                    dsp.crossfade.set_muted(muted);
                    (
                        dsp.crossfade.volume(),
                        dsp.crossfade.is_muted(),
                        dsp.last_gain_seq,
                    )
                };
                let _ = self.event_tx.send(AudioEvent::GainApplied {
                    volume: applied_vol,
                    muted: applied_muted,
                    seq,
                });
            }
            AudioCommand::SetGain { volume, muted, seq } => {
                let applied = {
                    let mut dsp = self.shared.lock_dsp();
                    if seq > 0 && seq < dsp.last_gain_seq {
                        None
                    } else {
                        dsp.last_gain_seq = seq;
                        dsp.crossfade.set_volume(volume);
                        dsp.crossfade.set_muted(muted);
                        Some((dsp.crossfade.volume(), dsp.crossfade.is_muted(), seq))
                    }
                };
                if let Some((applied_vol, applied_muted, applied_seq)) = applied {
                    let _ = self.event_tx.send(AudioEvent::GainApplied {
                        volume: applied_vol,
                        muted: applied_muted,
                        seq: applied_seq,
                    });
                }
            }
            AudioCommand::SetEq { enabled, gains } => {
                let mut dsp = self.shared.lock_dsp();
                dsp.eq.set_enabled(enabled);
                dsp.eq.set_gains(gains);
            }
            AudioCommand::SetCrossfade { seconds } => {
                self.flush_playback_notifications();
                self.shared.lock_dsp().crossfade.set_crossfade_sec(seconds);
            }
            AudioCommand::SetNormalization { enabled, level } => {
                self.shared.lock_dsp().normalizer.set_config(enabled, level);
            }
            AudioCommand::SetOutputDevice { device_id } => {
                self.flush_playback_notifications();
                self.cancel_prepared_watch();
                self.cancel_outgoing_watch();
                self.prepared_load = None;
                {
                    let mut dsp = self.shared.lock_dsp();
                    dsp.cancel_prepared();
                    dsp.cancel_outgoing();
                    dsp.crossfade.cancel_fade();
                }
                match (&self.device_tx, reply) {
                    (Some(tx), Some(reply_tx)) => {
                        if tx
                            .send(OutputThreadCmd::SetDevice {
                                device_id,
                                reply: reply_tx,
                            })
                            .is_err()
                        {
                            tracing::warn!("output thread stopped before handling SetDevice");
                        }
                    }
                    (Some(tx), None) => {
                        let (discard_tx, _) = oneshot::channel();
                        let _ = tx.send(OutputThreadCmd::SetDevice {
                            device_id,
                            reply: discard_tx,
                        });
                    }
                    (None, Some(reply_tx)) => {
                        let normalized = device_id.filter(|id| !id.is_empty());
                        self.shared.lock_output_status().requested_device_id = normalized;
                        let _ = reply_tx.send(Ok(()));
                    }
                    (None, None) => {
                        let normalized = device_id.filter(|id| !id.is_empty());
                        self.shared.lock_output_status().requested_device_id = normalized;
                    }
                }
                return;
            }
            AudioCommand::Prefetch {
                url,
                protocol,
                meta,
                transition_id,
            } => {
                self.flush_playback_notifications();
                self.cancel_prepared_watch();
                self.prepared_load = None;
                self.shared.lock_dsp().cancel_prepared();
                if !url.is_empty() {
                    let load_gen = self.generation.load(Ordering::SeqCst);
                    self.start_prepared_decode(url, protocol, meta, transition_id, load_gen);
                }
            }
            AudioCommand::UpdateMetadata(_) => {
                // Desktop OS media integration updates are handled by the shell layer.
            }
        }

        if let Some(reply_tx) = reply {
            let _ = reply_tx.send(Ok(()));
        }
    }

    fn start_primary_decode(
        &mut self,
        loaded: LoadedTrack,
        start_at_sec: f64,
        autoplay: bool,
        load_generation: u64,
    ) {
        self.shared.playing.store(false, Ordering::Release);
        self.shared.rendered_deck_id.store(0, Ordering::Release);
        let deck_id = self.next_deck_id.fetch_add(1, Ordering::SeqCst);
        let (cancel_signal, cancel_tx) = CancelSignal::new();
        let deck_cancel = Arc::clone(&cancel_signal.flag);
        let deck_meta = DeckMeta {
            track_id: loaded.meta.id,
            duration_ms: loaded.meta.duration_ms,
            transition_id: None,
        };

        {
            let mut dsp = self.shared.lock_dsp();
            dsp.cancel_all();
            let rate = dsp.output_rate;
            dsp.primary = Some(DeckBuffer::new(
                deck_id,
                deck_meta,
                deck_cancel,
                start_at_sec,
                rate,
            ));
        }

        self.current_primary_deck_id = Some(deck_id);
        self.primary_cancel = Some(cancel_tx);
        self.playing_confirmed_deck_id = None;

        let _ = self.event_tx.send(AudioEvent::Loading);
        if autoplay {
            self.shared.playing.store(true, Ordering::Release);
            if self.shared.headless {
                self.playing_confirmed_deck_id = Some(deck_id);
                self.awaiting_playing_confirm = false;
                let _ = self.event_tx.send(AudioEvent::Playing);
            } else {
                self.awaiting_playing_confirm = true;
            }
        } else {
            self.awaiting_playing_confirm = false;
            let _ = self.event_tx.send(AudioEvent::Paused);
        }

        self.spawn_deck_decode(
            loaded,
            start_at_sec,
            deck_id,
            load_generation,
            cancel_signal,
        );
    }

    fn start_prepared_decode(
        &mut self,
        url: String,
        protocol: StreamProtocol,
        meta: Option<AudioTrackMeta>,
        transition_id: Option<u64>,
        load_generation: u64,
    ) {
        let resolved_meta = meta.unwrap_or(AudioTrackMeta {
            id: 0,
            title: String::new(),
            artist: String::new(),
            artwork_url: None,
            duration_ms: 0,
        });
        let loaded = LoadedTrack {
            url,
            protocol,
            meta: resolved_meta.clone(),
        };
        let deck_id = self.next_deck_id.fetch_add(1, Ordering::SeqCst);
        let (cancel_signal, cancel_tx) = CancelSignal::new();
        let deck_cancel = Arc::clone(&cancel_signal.flag);
        let deck_meta = DeckMeta {
            track_id: resolved_meta.id,
            duration_ms: resolved_meta.duration_ms,
            transition_id,
        };

        {
            let mut dsp = self.shared.lock_dsp();
            let rate = dsp.output_rate;
            dsp.prepared = Some(DeckBuffer::new(deck_id, deck_meta, deck_cancel, 0.0, rate));
        }

        self.prepared_cancel = Some(cancel_tx);
        self.prepared_load = Some(PreparedTrack {
            loaded: loaded.clone(),
            deck_id,
        });
        self.spawn_deck_decode(loaded, 0.0, deck_id, load_generation, cancel_signal);
    }

    fn spawn_deck_decode(
        &self,
        loaded: LoadedTrack,
        start_at_sec: f64,
        deck_id: u64,
        load_generation: u64,
        cancel: CancelSignal,
    ) {
        let http = self.http.clone();
        let target = DecodeTarget {
            load_generation,
            deck_id,
            cancel,
            shared: Arc::clone(&self.shared),
            event_tx: self.event_tx.clone(),
            decode_err_tx: self.decode_err_tx.clone(),
            stream_semaphore: Arc::clone(&self.stream_semaphore),
            allow_test_loopback: self.allow_test_loopback,
        };

        tokio::spawn(async move {
            let result = match loaded.protocol {
                StreamProtocol::Hls => stream_hls(http, loaded, start_at_sec, &target).await,
                StreamProtocol::Progressive => {
                    stream_progressive(http, loaded, start_at_sec, &target).await
                }
            };

            if target.cancel.is_cancelled() {
                return;
            }
            match result {
                Ok(()) => {
                    let mut dsp = target.shared.lock_dsp();
                    if let Some(deck) = dsp.find_deck_mut(target.deck_id) {
                        deck.decode_finished = true;
                        let exact_total = deck.base_frames.saturating_add(deck.decoded_frames);
                        deck.total_frames = Some(exact_total);
                    }
                }
                Err((code, message)) => {
                    {
                        let mut dsp = target.shared.lock_dsp();
                        if let Some(deck) = dsp.find_deck_mut(target.deck_id) {
                            deck.decode_failed = true;
                            deck.decode_finished = true;
                        }
                    }
                    let _ = target
                        .decode_err_tx
                        .send(DecodeErrorNotice {
                            load_generation: target.load_generation,
                            deck_id: target.deck_id,
                            code,
                            message,
                        })
                        .await;
                }
            }
        });
    }
}

impl Drop for Coordinator {
    fn drop(&mut self) {
        self.shutdown_cleanup();
    }
}

fn is_blocked_ipv4(ip: Ipv4Addr) -> bool {
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.octets()[0] == 0
        || ip.is_multicast()
        || ip.is_broadcast()
}

fn is_blocked_ipv6(ip: Ipv6Addr) -> bool {
    if let Some(mapped) = ip.to_ipv4_mapped() {
        return is_blocked_ipv4(mapped);
    }
    let seg0 = ip.segments()[0];
    let is_ula = (seg0 & 0xfe00) == 0xfc00;
    let is_link_local = (seg0 & 0xffc0) == 0xfe80;
    ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() || is_ula || is_link_local
}

fn is_blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_blocked_ipv4(v4),
        IpAddr::V6(v6) => is_blocked_ipv6(v6),
    }
}

/// Validates that a remote audio or playlist URL uses HTTPS and does not target local, private,
/// link-local, unspecified, or multicast hosts/IPs.
fn validate_remote_audio_url(url: &str) -> Result<Url, String> {
    let parsed = Url::parse(url).map_err(|err| format!("invalid URL: {err}"))?;
    if parsed.scheme() != "https" {
        return Err("only https URLs are allowed".into());
    }
    let host = parsed
        .host()
        .ok_or_else(|| "URL is missing a host".to_string())?;
    match host {
        Host::Ipv4(v4) => {
            if is_blocked_ipv4(v4) {
                return Err("disallowed IPv4 host".into());
            }
        }
        Host::Ipv6(v6) => {
            if is_blocked_ipv6(v6) {
                return Err("disallowed IPv6 host".into());
            }
        }
        Host::Domain(domain) => {
            let trimmed = domain.trim_end_matches('.').to_ascii_lowercase();
            if trimmed.is_empty()
                || trimmed == "localhost"
                || trimmed.ends_with(".localhost")
                || trimmed.ends_with(".local")
                || trimmed.ends_with(".internal")
            {
                return Err("disallowed hostname".into());
            }
            if let Ok(ip) = trimmed.parse::<IpAddr>() {
                if is_blocked_ip(ip) {
                    return Err("disallowed IP literal host".into());
                }
            }
        }
    }
    Ok(parsed)
}

fn validate_playlist_urls(playlist: &HlsPlaylist) -> Result<(), String> {
    match playlist {
        HlsPlaylist::Master(variants) => {
            for variant in variants {
                validate_remote_audio_url(&variant.uri)?;
            }
        }
        HlsPlaylist::Media(media) => {
            if let Some(init) = &media.init_segment {
                validate_remote_audio_url(&init.uri)?;
            }
            for seg in &media.segments {
                validate_remote_audio_url(&seg.uri)?;
            }
        }
    }
    Ok(())
}

fn has_allowed_audio_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase())
        .is_some_and(|ext| ALLOWED_AUDIO_EXTENSIONS.contains(&ext.as_str()))
}

fn validate_local_path_components(path: &Path) -> Result<PathBuf, (ErrorCode, String)> {
    if path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err((
            ErrorCode::Unavailable,
            "file path must not contain parent directory traversal".into(),
        ));
    }
    if !has_allowed_audio_extension(path) {
        return Err((
            ErrorCode::Unavailable,
            "file path does not have an allowed audio extension".into(),
        ));
    }
    let canonical = std::fs::canonicalize(path).map_err(|err| {
        (
            ErrorCode::NotFound,
            format!("cannot resolve local file: {err}"),
        )
    })?;
    if !has_allowed_audio_extension(&canonical) {
        return Err((
            ErrorCode::Unavailable,
            "resolved local file does not have an allowed audio extension".into(),
        ));
    }
    let metadata = std::fs::metadata(&canonical).map_err(|err| {
        (
            ErrorCode::NotFound,
            format!("cannot inspect local file: {err}"),
        )
    })?;
    if !metadata.is_file() {
        return Err((
            ErrorCode::Unavailable,
            "local file path is not a regular file".into(),
        ));
    }
    Ok(canonical)
}

fn validate_local_audio_path(raw_url: &str) -> Result<PathBuf, (ErrorCode, String)> {
    let parsed = Url::parse(raw_url)
        .map_err(|err| (ErrorCode::NotFound, format!("invalid file URL: {err}")))?;
    let path = parsed.to_file_path().map_err(|_| {
        (
            ErrorCode::NotFound,
            "file URL is not a valid local path".into(),
        )
    })?;
    validate_local_path_components(&path)
}

#[cfg(not(test))]
fn validate_stream_url(url: &str, _allow_test_loopback: bool) -> Result<Url, String> {
    validate_remote_audio_url(url)
}

#[cfg(test)]
fn validate_stream_url(url: &str, allow_test_loopback: bool) -> Result<Url, String> {
    if allow_test_loopback {
        if let Ok(parsed) = Url::parse(url) {
            if parsed.scheme() == "http"
                && matches!(parsed.host(), Some(Host::Ipv4(v4)) if v4.is_loopback())
            {
                return Ok(parsed);
            }
        }
    }
    validate_remote_audio_url(url)
}

async fn wait_cancelled(rx: &mut watch::Receiver<bool>, cancel: &CancelSignal) {
    loop {
        if cancel.is_cancelled() {
            return;
        }
        if rx.changed().await.is_err() {
            if cancel.is_cancelled() {
                return;
            }
            std::future::pending::<()>().await;
        }
    }
}

async fn acquire_stream_permit<'a>(
    semaphore: &'a Semaphore,
    cancel: &CancelSignal,
) -> Option<tokio::sync::SemaphorePermit<'a>> {
    if cancel.is_cancelled() {
        return None;
    }
    let mut cancel_rx = cancel.subscribe();
    tokio::select! {
        biased;
        _ = wait_cancelled(&mut cancel_rx, cancel) => None,
        permit = semaphore.acquire() => permit.ok(),
    }
}

struct AbortOnDrop<T> {
    handle: Option<tokio::task::JoinHandle<T>>,
}

impl<T> AbortOnDrop<T> {
    fn new(handle: tokio::task::JoinHandle<T>) -> Self {
        Self {
            handle: Some(handle),
        }
    }

    fn abort_now(&mut self) {
        if let Some(handle) = self.handle.take() {
            handle.abort();
        }
    }

    async fn finish(&mut self) -> Option<Result<T, tokio::task::JoinError>> {
        let handle = self.handle.as_mut()?;
        let res = handle.await;
        self.handle = None;
        Some(res)
    }
}

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.abort_now();
    }
}

async fn read_bounded_bytes_cancellable(
    mut res: reqwest::Response,
    max_bytes: usize,
    cancel: &CancelSignal,
) -> Result<Option<Vec<u8>>, (ErrorCode, String)> {
    if cancel.flag.load(Ordering::Relaxed) || cancel.is_cancelled() {
        return Ok(None);
    }
    if let Some(len) = res.content_length() {
        if len > max_bytes as u64 {
            return Err((
                ErrorCode::Unavailable,
                format!("response exceeds maximum allowed size of {max_bytes} bytes"),
            ));
        }
    }
    let initial_cap = res
        .content_length()
        .and_then(|len| usize::try_from(len).ok())
        .unwrap_or(0)
        .min(max_bytes)
        .min(1024 * 1024);
    let mut out = Vec::with_capacity(initial_cap);
    let mut cancel_rx = cancel.subscribe();

    loop {
        if cancel.flag.load(Ordering::Relaxed) || cancel.is_cancelled() {
            return Ok(None);
        }
        let chunk_res = tokio::select! {
            biased;
            _ = wait_cancelled(&mut cancel_rx, cancel) => return Ok(None),
            chunk = res.chunk() => chunk,
        };
        let Some(chunk) =
            chunk_res.map_err(|err| (ErrorCode::Offline, format!("stream read failed: {err}")))?
        else {
            break;
        };
        if cancel.flag.load(Ordering::Relaxed) || cancel.is_cancelled() {
            return Ok(None);
        }
        let next_len = out.len().checked_add(chunk.len());
        match next_len {
            Some(total) if total <= max_bytes => out.extend_from_slice(&chunk),
            _ => {
                return Err((
                    ErrorCode::Unavailable,
                    format!("response exceeds maximum allowed size of {max_bytes} bytes"),
                ));
            }
        }
    }
    Ok(Some(out))
}

async fn fetch_and_parse_hls(
    http: &reqwest::Client,
    url: &str,
    target: &DecodeTarget,
) -> Result<Option<HlsPlaylist>, (ErrorCode, String)> {
    let Some(bytes) = fetch_bytes_cancellable(http, url, MAX_PLAYLIST_BYTES, target).await? else {
        return Ok(None);
    };
    let validated = validate_stream_url(url, target.allow_test_loopback)
        .map_err(|msg| (ErrorCode::Unavailable, format!("blocked HLS URL: {msg}")))?;
    let text = String::from_utf8(bytes).map_err(|err| {
        (
            ErrorCode::ApiChanged,
            format!("HLS playlist is not UTF-8: {err}"),
        )
    })?;

    let playlist = parse_playlist(&text, validated.as_str())
        .map_err(|err| (ErrorCode::ApiChanged, err.to_string()))?;
    validate_playlist_urls(&playlist)
        .map_err(|msg| (ErrorCode::Unavailable, format!("blocked HLS URI: {msg}")))?;
    Ok(Some(playlist))
}

async fn fetch_bytes_cancellable(
    http: &reqwest::Client,
    url: &str,
    max_bytes: usize,
    target: &DecodeTarget,
) -> Result<Option<Vec<u8>>, (ErrorCode, String)> {
    if target.cancel.is_cancelled() {
        return Ok(None);
    }
    let Some(_permit) = acquire_stream_permit(&target.stream_semaphore, &target.cancel).await
    else {
        return Ok(None);
    };
    let validated = validate_stream_url(url, target.allow_test_loopback)
        .map_err(|msg| (ErrorCode::Unavailable, format!("blocked stream URL: {msg}")))?;

    let mut cancel_rx = target.cancel.subscribe();
    let res = {
        let first_attempt = tokio::select! {
            biased;
            _ = wait_cancelled(&mut cancel_rx, &target.cancel) => return Ok(None),
            res = http.get(validated.clone()).send() => res,
        };
        match first_attempt {
            Ok(resp) => resp,
            // Idle HTTP/1.1 pooled connections can close server-side right as a stream request
            // reuses them (notably on Windows); retry once before surfacing Offline.
            Err(err) if err.is_request() && !err.is_connect() && !target.cancel.is_cancelled() => {
                tokio::select! {
                    biased;
                    _ = wait_cancelled(&mut cancel_rx, &target.cancel) => return Ok(None),
                    retry = http.get(validated).send() => {
                        retry.map_err(|e| (ErrorCode::Offline, format!("stream fetch failed: {e}")))?
                    }
                }
            }
            Err(err) => {
                return Err((ErrorCode::Offline, format!("stream fetch failed: {err}")));
            }
        }
    };
    let res = res
        .error_for_status()
        .map_err(|err| (ErrorCode::Unavailable, format!("stream HTTP error: {err}")))?;
    read_bounded_bytes_cancellable(res, max_bytes, &target.cancel).await
}

async fn stream_hls(
    http: reqwest::Client,
    loaded: LoadedTrack,
    start_at_sec: f64,
    target: &DecodeTarget,
) -> Result<(), (ErrorCode, String)> {
    let Some(playlist) = fetch_and_parse_hls(&http, &loaded.url, target).await? else {
        return Ok(());
    };

    let media = match playlist {
        HlsPlaylist::Media(media) => media,
        HlsPlaylist::Master(variants) => {
            let best = best_variant(&variants).ok_or_else(|| {
                (
                    ErrorCode::Unavailable,
                    "HLS master playlist has no variants".into(),
                )
            })?;
            match fetch_and_parse_hls(&http, &best.uri, target).await? {
                Some(HlsPlaylist::Media(media)) => media,
                Some(HlsPlaylist::Master(_)) => {
                    return Err((
                        ErrorCode::ApiChanged,
                        "nested HLS master playlist is not supported".into(),
                    ));
                }
                None => return Ok(()),
            }
        }
    };
    if target.cancel.is_cancelled() {
        return Ok(());
    }

    if media.total_duration_sec > 0.0 {
        let is_primary = {
            let mut dsp = target.shared.lock_dsp();
            if let Some(deck) = dsp.find_deck_mut(target.deck_id) {
                let frames =
                    (media.total_duration_sec * f64::from(deck.output_rate)).round() as u64;
                if frames > 0 {
                    deck.total_frames = Some(frames);
                }
                deck.duration_sec = Some(media.total_duration_sec);
            }
            dsp.is_primary(target.deck_id)
        };
        if is_primary {
            let _ = target.event_tx.send(AudioEvent::Duration {
                duration_sec: media.total_duration_sec,
            });
            if loaded.meta.duration_ms > 45_000 && media.total_duration_sec <= 32.0 {
                let _ = target.event_tx.send(AudioEvent::SnippetDetected {
                    track_id: loaded.meta.id,
                });
            }
        }
    }

    let init_bytes = match &media.init_segment {
        Some(init) => {
            match fetch_bytes_cancellable(&http, &init.uri, MAX_SEGMENT_BYTES, target).await? {
                Some(bytes) => bytes,
                None => return Ok(()),
            }
        }
        None => Vec::new(),
    };
    if target.cancel.is_cancelled() {
        return Ok(());
    }

    type SegmentFetchOutcome = Result<Option<Vec<u8>>, (ErrorCode, String)>;
    let (start_index, segment_offset_sec) = find_start_segment(&media.segments, start_at_sec);
    let mut prefetched_next: Option<SegmentFetchOutcome> = None;

    for idx in start_index..media.segments.len() {
        if target.cancel.is_cancelled() {
            return Ok(());
        }

        let segment_bytes = match prefetched_next.take() {
            Some(result) => match result? {
                Some(bytes) => bytes,
                None => return Ok(()),
            },
            None => {
                match fetch_bytes_cancellable(
                    &http,
                    &media.segments[idx].uri,
                    MAX_SEGMENT_BYTES,
                    target,
                )
                .await?
                {
                    Some(bytes) => bytes,
                    None => return Ok(()),
                }
            }
        };
        if target.cancel.is_cancelled() {
            return Ok(());
        }

        let mut next_task = if idx + 1 < media.segments.len() {
            let next_http = http.clone();
            let next_uri = media.segments[idx + 1].uri.clone();
            let next_target = target.clone();
            Some(AbortOnDrop::new(tokio::spawn(async move {
                fetch_bytes_cancellable(&next_http, &next_uri, MAX_SEGMENT_BYTES, &next_target)
                    .await
            })))
        } else {
            None
        };

        let mut payload = Vec::with_capacity(init_bytes.len() + segment_bytes.len());
        payload.extend_from_slice(&init_bytes);
        payload.extend_from_slice(&segment_bytes);

        let ext = url_extension(&media.segments[idx].uri).or_else(|| {
            if !init_bytes.is_empty() {
                Some("mp4".to_string())
            } else {
                None
            }
        });
        let seek_within_segment = if idx == start_index {
            segment_offset_sec
        } else {
            0.0
        };

        let decode_target = target.clone();
        let decode_result = tokio::task::spawn_blocking(move || {
            let source: Box<dyn MediaSource> = Box::new(Cursor::new(payload));
            decode_source(
                source,
                ext.as_deref(),
                seek_within_segment,
                &decode_target,
                true,
            )
        })
        .await
        .map_err(|err| (ErrorCode::Unknown, format!("decode task failed: {err}")))?;

        if let Err(err) = decode_result {
            if let Some(task) = next_task.as_mut() {
                task.abort_now();
            }
            return Err(err);
        }

        if let Some(task) = next_task.as_mut() {
            if target.cancel.flag.load(Ordering::Relaxed) || target.cancel.is_cancelled() {
                task.abort_now();
                return Ok(());
            }
            prefetched_next = task.finish().await.and_then(|res| res.ok());
        }
    }

    Ok(())
}

async fn stream_progressive(
    http: reqwest::Client,
    loaded: LoadedTrack,
    start_at_sec: f64,
    target: &DecodeTarget,
) -> Result<(), (ErrorCode, String)> {
    let ext = url_extension(&loaded.url).or_else(|| {
        Path::new(&loaded.url)
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
    });
    let is_file_url = Url::parse(&loaded.url)
        .ok()
        .is_some_and(|parsed| parsed.scheme() == "file");
    let is_local_path = is_file_url || Path::new(&loaded.url).is_absolute();
    let source: Box<dyn MediaSource> = if is_local_path {
        let canonical = if is_file_url {
            validate_local_audio_path(&loaded.url)?
        } else {
            validate_local_path_components(Path::new(&loaded.url))?
        };
        let file = File::open(&canonical).map_err(|err| {
            (
                ErrorCode::NotFound,
                format!("cannot open local file: {err}"),
            )
        })?;
        Box::new(file)
    } else {
        let Some(bytes) =
            fetch_bytes_cancellable(&http, &loaded.url, MAX_PROGRESSIVE_BYTES, target).await?
        else {
            return Ok(());
        };
        Box::new(Cursor::new(bytes))
    };

    if target.cancel.is_cancelled() {
        return Ok(());
    }

    let decode_target = target.clone();
    tokio::task::spawn_blocking(move || {
        decode_source(source, ext.as_deref(), start_at_sec, &decode_target, false)
    })
    .await
    .map_err(|err| (ErrorCode::Unknown, format!("decode task failed: {err}")))?
}

fn find_start_segment(segments: &[crate::hls::HlsSegment], start_at_sec: f64) -> (usize, f64) {
    if start_at_sec <= 0.0 || segments.is_empty() {
        return (0, 0.0);
    }
    let mut elapsed = 0.0_f64;
    for (idx, seg) in segments.iter().enumerate() {
        let next_elapsed = elapsed + seg.duration_sec;
        if start_at_sec < next_elapsed {
            return (idx, (start_at_sec - elapsed).max(0.0));
        }
        elapsed = next_elapsed;
    }
    (segments.len() - 1, 0.0)
}

fn url_extension(raw_url: &str) -> Option<String> {
    let parsed = Url::parse(raw_url).ok()?;
    let path = parsed.path();
    let (_, ext) = path.rsplit_once('.')?;
    if ext.is_empty() || ext.len() > 8 {
        None
    } else {
        Some(ext.to_ascii_lowercase())
    }
}

fn decode_source(
    source: Box<dyn MediaSource>,
    extension: Option<&str>,
    start_at_sec: f64,
    target: &DecodeTarget,
    is_hls_segment: bool,
) -> Result<(), (ErrorCode, String)> {
    let mss = MediaSourceStream::new(source, Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = extension {
        hint.with_extension(ext);
    }

    let probed = symphonia::default::get_probe()
        .format(
            &hint,
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .map_err(|err| {
            (
                ErrorCode::Unavailable,
                format!("unsupported audio format: {err}"),
            )
        })?;

    let mut format = probed.format;
    let track = format
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
        .ok_or_else(|| {
            (
                ErrorCode::Unavailable,
                "no playable audio track in stream".into(),
            )
        })?;
    let track_id = track.id;
    let codec_params = track.codec_params.clone();

    if !is_hls_segment {
        if let (Some(frames), Some(tb)) = (codec_params.n_frames, codec_params.time_base) {
            let time = tb.calc_time(frames);
            let duration_sec = time.seconds as f64 + time.frac;
            if duration_sec.is_finite() && duration_sec > 0.0 {
                let is_primary = {
                    let mut dsp = target.shared.lock_dsp();
                    if let Some(deck) = dsp.find_deck_mut(target.deck_id) {
                        let est_frames =
                            (duration_sec * f64::from(deck.output_rate)).round() as u64;
                        if est_frames > 0 {
                            deck.total_frames = Some(est_frames);
                        }
                        deck.duration_sec = Some(duration_sec);
                    }
                    dsp.is_primary(target.deck_id)
                };
                if is_primary {
                    let _ = target.event_tx.send(AudioEvent::Duration { duration_sec });
                }
            }
        }
    }

    let mut decoder = symphonia::default::get_codecs()
        .make(&codec_params, &DecoderOptions::default())
        .map_err(|err| {
            (
                ErrorCode::Unavailable,
                format!("decoder init failed: {err}"),
            )
        })?;

    if start_at_sec > 0.0 {
        let secs = start_at_sec.trunc() as u64;
        let frac = start_at_sec.fract();
        let seek_to = SeekTo::Time {
            time: Time::new(secs, frac),
            track_id: Some(track_id),
        };
        if let Ok(seeked) = format.seek(SeekMode::Coarse, seek_to) {
            decoder.reset();
            if !is_hls_segment {
                if let Some(tb) = codec_params.time_base {
                    let actual = tb.calc_time(seeked.actual_ts);
                    let actual_sec = actual.seconds as f64 + actual.frac;
                    if actual_sec.is_finite() && actual_sec >= 0.0 {
                        let mut dsp = target.shared.lock_dsp();
                        if let Some(deck) = dsp.find_deck_mut(target.deck_id) {
                            deck.base_frames =
                                (actual_sec * f64::from(deck.output_rate)).round() as u64;
                        }
                    }
                }
            }
        }
    }

    let mut sample_buf: Option<(u32, usize, SampleBuffer<f32>)> = None;
    let mut resample_pos = 0.0_f64;

    loop {
        if target.cancel.is_cancelled() {
            return Ok(());
        }

        let packet = match format.next_packet() {
            Ok(packet) => packet,
            Err(SymphoniaError::IoError(err))
                if err.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(SymphoniaError::ResetRequired) => {
                decoder.reset();
                continue;
            }
            Err(err) => {
                return Err((ErrorCode::Unknown, format!("demux error: {err}")));
            }
        };

        if packet.track_id() != track_id {
            continue;
        }

        let decoded = match decoder.decode(&packet) {
            Ok(decoded) => decoded,
            Err(SymphoniaError::DecodeError(_)) => continue,
            Err(SymphoniaError::IoError(err))
                if err.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(err) => {
                return Err((ErrorCode::Unknown, format!("decode error: {err}")));
            }
        };

        let spec = *decoded.spec();
        let frames = decoded.frames();
        if frames == 0 {
            continue;
        }

        let channels = spec.channels.count().max(1);
        let needed_samples = frames * channels;
        let needs_rebuild = match &sample_buf {
            Some((buf_rate, buf_ch, buf)) => {
                *buf_rate != spec.rate || *buf_ch != channels || buf.capacity() < needed_samples
            }
            None => true,
        };
        if needs_rebuild {
            sample_buf = Some((
                spec.rate,
                channels,
                SampleBuffer::<f32>::new(decoded.capacity() as u64, spec),
            ));
        }
        let Some((_, _, buf)) = sample_buf.as_mut() else {
            continue;
        };
        buf.copy_interleaved_ref(decoded);

        let src_rate = f64::from(spec.rate.max(8_000));
        let dst_rate_u32 = target.shared.output_rate.load(Ordering::Relaxed).max(8_000) as u32;
        let dst_rate = f64::from(dst_rate_u32);
        let samples = buf.samples();

        let mut converted =
            Vec::with_capacity(((frames as f64 * dst_rate / src_rate) as usize + 4) * 2);
        let step = src_rate / dst_rate;
        let max_frame = frames as f64;
        while resample_pos < max_frame {
            let idx0 = resample_pos as usize;
            let idx1 = (idx0 + 1).min(frames - 1);
            let frac = (resample_pos - idx0 as f64) as f32;
            let (l0, r0) = read_stereo_frame(samples, idx0, channels);
            let (l1, r1) = read_stereo_frame(samples, idx1, channels);
            converted.push(l0 + (l1 - l0) * frac);
            converted.push(r0 + (r1 - r0) * frac);
            resample_pos += step;
        }
        resample_pos -= max_frame;

        // Apply backpressure when more than ~2 seconds of stereo audio is queued.
        while !target.cancel.is_cancelled() {
            let ring_len = {
                let mut dsp = target.shared.lock_dsp();
                let Some(deck) = dsp.find_deck_mut(target.deck_id) else {
                    return Ok(());
                };
                deck.ring.len()
            };
            if ring_len < RING_HIGH_WATER_SAMPLES {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        if target.cancel.is_cancelled() {
            return Ok(());
        }

        let mut dsp = target.shared.lock_dsp();
        let Some(deck) = dsp.find_deck_mut(target.deck_id) else {
            return Ok(());
        };
        let final_samples = if deck.output_rate != dst_rate_u32 {
            resample_stereo_interleaved(&converted, dst_rate_u32, deck.output_rate)
        } else {
            converted
        };
        let pushed_frames = (final_samples.len() / 2) as u64;
        deck.ring.extend(final_samples);
        deck.decoded_frames = deck.decoded_frames.saturating_add(pushed_frames);
    }

    Ok(())
}

fn read_stereo_frame(samples: &[f32], frame_idx: usize, channels: usize) -> (f32, f32) {
    let base = frame_idx * channels;
    let left = samples.get(base).copied().unwrap_or(0.0);
    let right = if channels >= 2 {
        samples.get(base + 1).copied().unwrap_or(left)
    } else {
        left
    };
    (left, right)
}

struct OutputThreadState {
    active_stream: Option<OpenedOutputStream>,
    active_stream_err: Arc<AtomicU8>,
    requested_id: Option<String>,
    active_id: Option<String>,
    active_name: Option<String>,
}

impl OutputThreadState {
    fn sync_telemetry(&self, shared: &SharedAudioState, output_error: Option<String>) {
        shared
            .available
            .store(self.active_stream.is_some(), Ordering::Release);
        let mut status = shared.lock_output_status();
        status.requested_device_id = self.requested_id.clone();
        status.active_device_id = self.active_id.clone();
        status.active_device_name = self.active_name.clone();
        status.output_error = output_error;
    }
}

fn make_stream_error_callback(err_flag: &Arc<AtomicU8>) -> StreamErrorCallback {
    let flag = Arc::clone(err_flag);
    Box::new(move |err: cpal::StreamError| {
        let code = match err {
            cpal::StreamError::DeviceNotAvailable => STREAM_ERR_DEVICE_NOT_AVAILABLE,
            cpal::StreamError::BackendSpecific { .. } => STREAM_ERR_BACKEND_SPECIFIC,
        };
        flag.store(code, Ordering::Release);
    })
}

fn try_open_and_play(
    host: &Arc<dyn OutputHost>,
    device_id: Option<&str>,
    shared: &Arc<SharedAudioState>,
) -> Result<(OpenedOutputStream, Arc<AtomicU8>), CoreError> {
    let err_flag = Arc::new(AtomicU8::new(STREAM_ERR_NONE));
    let opened = host.open_stream(
        device_id,
        Arc::clone(shared),
        make_stream_error_callback(&err_flag),
    )?;
    shared.set_output_rate(opened.sample_rate);
    opened.stream.play()?;
    Ok((opened, err_flag))
}

fn handle_set_device(
    host: &Arc<dyn OutputHost>,
    shared: &Arc<SharedAudioState>,
    event_tx: &broadcast::Sender<AudioEvent>,
    state: &mut OutputThreadState,
    requested_id: Option<String>,
) -> Result<(), CoreError> {
    let normalized = requested_id.filter(|id| !id.is_empty());

    let target_matches_active = match (&normalized, &state.active_id) {
        (Some(req), Some(act)) => req == act,
        (None, Some(act)) => host.default_device_info().is_some_and(|def| def.id == *act),
        _ => false,
    };

    if state.active_stream.is_some()
        && target_matches_active
        && state.active_stream_err.load(Ordering::Acquire) == STREAM_ERR_NONE
    {
        state.requested_id = normalized;
        state.sync_telemetry(shared, None);
        let _ = event_tx.send(AudioEvent::OutputChanged {
            requested_id: state.requested_id.clone(),
            active_id: state.active_id.clone(),
            active_name: state.active_name.clone(),
            fallback_to_default: false,
            reason: None,
        });
        return Ok(());
    }

    // Validate and build the new stream before closing the previous working stream.
    let new_err_flag = Arc::new(AtomicU8::new(STREAM_ERR_NONE));
    let opened = match host.open_stream(
        normalized.as_deref(),
        Arc::clone(shared),
        make_stream_error_callback(&new_err_flag),
    ) {
        Ok(opened) => opened,
        Err(err) => {
            let msg = err.to_string();
            tracing::warn!(device_id = ?normalized, %msg, "failed to open requested audio output device");
            state.sync_telemetry(shared, Some(msg.clone()));
            let _ = event_tx.send(AudioEvent::OutputChanged {
                requested_id: state.requested_id.clone(),
                active_id: state.active_id.clone(),
                active_name: state.active_name.clone(),
                fallback_to_default: false,
                reason: Some(format!("switch_failed: {msg}")),
            });
            let _ = event_tx.send(AudioEvent::Error {
                code: ErrorCode::AudioDevice,
                message: msg.clone(),
            });
            return Err(CoreError::AudioDevice(msg));
        }
    };

    let prev_active_id = state.active_id.clone();
    state.active_stream = None;
    shared.set_output_rate(opened.sample_rate);

    if let Err(play_err) = opened.stream.play() {
        let msg = play_err.to_string();
        tracing::warn!(device_id = ?normalized, %msg, "failed to start new audio output stream");
        if let Some(prev_id) = prev_active_id.as_deref() {
            if let Ok((restored, restored_err)) = try_open_and_play(host, Some(prev_id), shared) {
                state.active_id = Some(restored.info.id.clone());
                state.active_name = Some(restored.info.name.clone());
                state.active_stream = Some(restored);
                state.active_stream_err = restored_err;
            } else {
                state.active_id = None;
                state.active_name = None;
            }
        } else {
            state.active_id = None;
            state.active_name = None;
        }
        state.sync_telemetry(shared, Some(msg.clone()));
        let _ = event_tx.send(AudioEvent::OutputChanged {
            requested_id: state.requested_id.clone(),
            active_id: state.active_id.clone(),
            active_name: state.active_name.clone(),
            fallback_to_default: false,
            reason: Some(format!("switch_failed: {msg}")),
        });
        let _ = event_tx.send(AudioEvent::Error {
            code: ErrorCode::AudioDevice,
            message: msg.clone(),
        });
        return Err(CoreError::AudioDevice(msg));
    }

    state.requested_id = normalized;
    state.active_id = Some(opened.info.id.clone());
    state.active_name = Some(opened.info.name.clone());
    state.active_stream = Some(opened);
    state.active_stream_err = new_err_flag;
    state.sync_telemetry(shared, None);

    let _ = event_tx.send(AudioEvent::OutputChanged {
        requested_id: state.requested_id.clone(),
        active_id: state.active_id.clone(),
        active_name: state.active_name.clone(),
        fallback_to_default: false,
        reason: None,
    });
    Ok(())
}

/// Performs a single bounded recovery cycle outside the audio callback; returns `false` on shutdown.
fn recover_output_stream(
    host: &Arc<dyn OutputHost>,
    shared: &Arc<SharedAudioState>,
    event_tx: &broadcast::Sender<AudioEvent>,
    device_rx: &std_mpsc::Receiver<OutputThreadCmd>,
    config: &OutputThreadConfig,
    state: &mut OutputThreadState,
    err_code: u8,
) -> bool {
    let err_label = match err_code {
        STREAM_ERR_DEVICE_NOT_AVAILABLE => "device not available",
        _ => "audio stream error",
    };
    tracing::warn!(
        reason = err_label,
        requested_id = ?state.requested_id,
        "output stream error signaled; starting bounded recovery"
    );

    // Drop the broken stream before attempting recovery.
    state.active_stream = None;
    let mut last_err: Option<CoreError> = None;

    for delay in config.retry_delays {
        match device_rx.recv_timeout(delay) {
            Ok(OutputThreadCmd::Shutdown) | Err(std_mpsc::RecvTimeoutError::Disconnected) => {
                return false;
            }
            Ok(OutputThreadCmd::SetDevice { device_id, reply }) => {
                state
                    .active_stream_err
                    .store(STREAM_ERR_NONE, Ordering::Release);
                let res = handle_set_device(host, shared, event_tx, state, device_id);
                let _ = reply.send(res);
                return true;
            }
            Err(std_mpsc::RecvTimeoutError::Timeout) => {}
        }

        // Coalesce any duplicate errors signaled while tearing down.
        state
            .active_stream_err
            .store(STREAM_ERR_NONE, Ordering::Release);

        match try_open_and_play(host, state.requested_id.as_deref(), shared) {
            Ok((opened, new_err_flag)) => {
                state.active_id = Some(opened.info.id.clone());
                state.active_name = Some(opened.info.name.clone());
                state.active_stream = Some(opened);
                state.active_stream_err = new_err_flag;
                state.sync_telemetry(shared, None);
                let _ = event_tx.send(AudioEvent::OutputChanged {
                    requested_id: state.requested_id.clone(),
                    active_id: state.active_id.clone(),
                    active_name: state.active_name.clone(),
                    fallback_to_default: false,
                    reason: Some("stream_recovered".into()),
                });
                return true;
            }
            Err(err) => {
                last_err = Some(err);
            }
        }
    }

    let msg = last_err
        .map(|e| e.to_string())
        .unwrap_or_else(|| format!("audio output lost ({err_label})"));
    let lost_id = state
        .requested_id
        .clone()
        .or_else(|| state.active_id.clone());
    let lost_name = state.active_name.clone();

    state.active_stream = None;
    state.active_id = None;
    state.active_name = None;
    state.sync_telemetry(shared, Some(msg.clone()));

    // Never silently fall back to speakers when a fixed device is lost.
    shared.playing.store(false, Ordering::Release);
    shared.rendered_deck_id.store(0, Ordering::Release);
    let _ = event_tx.send(AudioEvent::Paused);
    let _ = event_tx.send(AudioEvent::DeviceLost {
        device_id: lost_id,
        device_name: lost_name,
        message: msg.clone(),
    });
    let _ = event_tx.send(AudioEvent::Error {
        code: ErrorCode::AudioDevice,
        message: msg,
    });
    true
}

fn check_system_default_change(
    host: &Arc<dyn OutputHost>,
    shared: &Arc<SharedAudioState>,
    event_tx: &broadcast::Sender<AudioEvent>,
    state: &mut OutputThreadState,
) {
    if state.requested_id.is_some() {
        return;
    }

    let current_default = host.default_device_info();
    let changed = match (&state.active_stream, &state.active_id, &current_default) {
        (Some(_), Some(active), Some(def)) => def.id != *active,
        (None, _, Some(_)) => true,
        _ => false,
    };
    if !changed {
        return;
    }

    let new_err_flag = Arc::new(AtomicU8::new(STREAM_ERR_NONE));
    let opened = match host.open_stream(
        None,
        Arc::clone(shared),
        make_stream_error_callback(&new_err_flag),
    ) {
        Ok(opened) => opened,
        Err(err) => {
            tracing::warn!(%err, "failed to open updated system default audio device");
            return;
        }
    };

    let prev_active_id = state.active_id.clone();
    state.active_stream = None;
    shared.set_output_rate(opened.sample_rate);

    if let Err(play_err) = opened.stream.play() {
        let msg = play_err.to_string();
        tracing::warn!(%msg, "failed to start updated system default audio stream");
        if let Some(prev_id) = prev_active_id.as_deref() {
            if let Ok((restored, restored_err)) = try_open_and_play(host, Some(prev_id), shared) {
                state.active_id = Some(restored.info.id.clone());
                state.active_name = Some(restored.info.name.clone());
                state.active_stream = Some(restored);
                state.active_stream_err = restored_err;
                state.sync_telemetry(shared, None);
                return;
            }
        }
        state.active_id = None;
        state.active_name = None;
        state.sync_telemetry(shared, Some(msg));
        return;
    }

    state.active_id = Some(opened.info.id.clone());
    state.active_name = Some(opened.info.name.clone());
    state.active_stream = Some(opened);
    state.active_stream_err = new_err_flag;
    state.sync_telemetry(shared, None);

    let _ = event_tx.send(AudioEvent::OutputChanged {
        requested_id: None,
        active_id: state.active_id.clone(),
        active_name: state.active_name.clone(),
        fallback_to_default: false,
        reason: Some("system_default_changed".into()),
    });
}

fn run_output_thread(
    host: Arc<dyn OutputHost>,
    shared: Arc<SharedAudioState>,
    event_tx: broadcast::Sender<AudioEvent>,
    device_rx: std_mpsc::Receiver<OutputThreadCmd>,
    config: OutputThreadConfig,
) {
    let mut state = OutputThreadState {
        active_stream: None,
        active_stream_err: Arc::new(AtomicU8::new(STREAM_ERR_NONE)),
        requested_id: None,
        active_id: None,
        active_name: None,
    };

    match try_open_and_play(&host, None, &shared) {
        Ok((opened, err_flag)) => {
            state.active_id = Some(opened.info.id.clone());
            state.active_name = Some(opened.info.name.clone());
            state.active_stream = Some(opened);
            state.active_stream_err = err_flag;
            state.sync_telemetry(&shared, None);
        }
        Err(err) => {
            let msg = err.to_string();
            tracing::warn!(%msg, "failed to open default audio output device");
            state.sync_telemetry(&shared, Some(msg));
        }
    }

    let wait_step = Duration::from_millis(25).min(config.poll_interval);
    let mut last_default_check = Instant::now();

    loop {
        match device_rx.recv_timeout(wait_step) {
            Ok(OutputThreadCmd::SetDevice { device_id, reply }) => {
                let res = handle_set_device(&host, &shared, &event_tx, &mut state, device_id);
                let _ = reply.send(res);
                last_default_check = Instant::now();
                continue;
            }
            Ok(OutputThreadCmd::Shutdown) | Err(std_mpsc::RecvTimeoutError::Disconnected) => {
                break;
            }
            Err(std_mpsc::RecvTimeoutError::Timeout) => {}
        }

        let err_code = state
            .active_stream_err
            .swap(STREAM_ERR_NONE, Ordering::AcqRel);
        if err_code != STREAM_ERR_NONE {
            if !recover_output_stream(
                &host, &shared, &event_tx, &device_rx, &config, &mut state, err_code,
            ) {
                break;
            }
            last_default_check = Instant::now();
        }

        if state.requested_id.is_none() && last_default_check.elapsed() >= config.poll_interval {
            last_default_check = Instant::now();
            check_system_default_change(&host, &shared, &event_tx, &mut state);
        }
    }

    drop(state.active_stream);
}

fn build_typed_stream<T>(
    device: &Device,
    config: &StreamConfig,
    channels: usize,
    shared: Arc<SharedAudioState>,
    err_fn: StreamErrorCallback,
) -> Result<Stream, CoreError>
where
    T: Sample + cpal::SizedSample + FromSample<f32>,
{
    device
        .build_output_stream(
            config,
            move |data: &mut [T], _| fill_output_buffer(data, channels, &shared),
            err_fn,
            None,
        )
        .map_err(|err| CoreError::AudioDevice(format!("failed to build output stream: {err}")))
}

fn promote_prepared_to_primary(dsp: &mut DspState, effective_fade_frames: u64) {
    let Some(new_primary) = dsp.prepared.take() else {
        return;
    };
    let old_primary = dsp.primary.take();
    if effective_fade_frames > 0 {
        dsp.outgoing = old_primary;
        dsp.crossfade.start_fade_frames(effective_fade_frames);
    } else {
        if let Some(old) = old_primary {
            retire_deck_no_alloc(&mut dsp.retired, old);
        }
        dsp.crossfade.cancel_fade();
    }
    dsp.pending_transition = Some(TransitionNotice {
        deck_id: new_primary.id,
        track_id: new_primary.meta.track_id,
        transition_id: new_primary.meta.transition_id,
        position_sec: new_primary.current_position_sec(),
        duration_sec: new_primary.duration_sec,
    });
    dsp.primary = Some(new_primary);
}

fn check_transition_or_end(dsp: &mut DspState, shared: &SharedAudioState) -> bool {
    let Some(primary) = dsp.primary.as_ref() else {
        return false;
    };
    if primary.decode_failed {
        if let Some(failed) = dsp.primary.take() {
            retire_deck_no_alloc(&mut dsp.retired, failed);
        }
        dsp.crossfade.cancel_fade();
        shared.playing.store(false, Ordering::Release);
        return false;
    }

    let output_rate = dsp.output_rate.max(8_000);
    let at_eof = primary.decode_finished && primary.ring.len() < 2;

    if at_eof {
        let prepared_ready = dsp
            .prepared
            .as_ref()
            .is_some_and(DeckBuffer::is_ready_for_transition);
        if prepared_ready {
            promote_prepared_to_primary(dsp, 0);
            return true;
        }
        if let Some(finished) = dsp.primary.take() {
            retire_deck_no_alloc(&mut dsp.retired, finished);
        }
        dsp.crossfade.cancel_fade();
        dsp.pending_ended = true;
        shared.playing.store(false, Ordering::Release);
        return true;
    }

    let configured_sec = dsp.crossfade.crossfade_sec();
    if configured_sec <= 0.0 {
        return false;
    }
    let Some(remaining_a) = primary.remaining_frames() else {
        return false;
    };
    if remaining_a == 0 {
        return false;
    }
    let Some(prepared) = dsp.prepared.as_ref() else {
        return false;
    };
    if !prepared.is_ready_for_transition() {
        return false;
    }
    let Some(b_total) = prepared.effective_total_frames() else {
        return false;
    };
    if b_total == 0 {
        return false;
    }

    let configured_frames = (f64::from(configured_sec) * f64::from(output_rate)).round() as u64;
    if configured_frames == 0 {
        return false;
    }
    let a_total = primary.effective_total_frames().unwrap_or(remaining_a);
    let target_fade = configured_frames.min(b_total).min(a_total);
    if target_fade == 0 {
        return false;
    }

    let min_late_frames = (u64::from(output_rate) * MIN_LATE_CROSSFADE_MS / 1000).min(target_fade);
    if remaining_a <= target_fade && remaining_a >= min_late_frames {
        let effective_fade = remaining_a.min(target_fade);
        promote_prepared_to_primary(dsp, effective_fade);
        return true;
    }

    false
}

fn render_frames_locked<T>(
    data: &mut [T],
    channels: usize,
    dsp: &mut DspState,
    shared: &SharedAudioState,
) -> bool
where
    T: Sample + FromSample<f32>,
{
    let mut needs_notify = false;
    let output_rate = dsp.output_rate.max(8_000);
    let chan_count = channels.max(1);
    let total_block_frames = data.len() / chan_count;
    let mut rendered_count: u64 = 0;
    let mut block_pre_peak: f32 = 0.0;
    let mut block_post_peak: f32 = 0.0;

    for frame in data.chunks_mut(chan_count) {
        if !shared.playing.load(Ordering::Relaxed) {
            for slot in frame.iter_mut() {
                *slot = T::from_sample(0.0);
            }
            continue;
        }

        rendered_count = rendered_count.saturating_add(1);

        if dsp.outgoing.is_none()
            && !dsp.crossfade.is_fading()
            && check_transition_or_end(dsp, shared)
        {
            needs_notify = true;
        }

        let (mut left, mut right) = if dsp.crossfade.is_fading() {
            let (gain_out, gain_in) = dsp.crossfade.step();
            let (out_l, out_r) = dsp
                .outgoing
                .as_mut()
                .and_then(DeckBuffer::pop_frame)
                .unwrap_or((0.0, 0.0));
            let (in_l, in_r) = dsp
                .primary
                .as_mut()
                .and_then(DeckBuffer::pop_frame)
                .unwrap_or((0.0, 0.0));
            if !dsp.crossfade.is_fading() {
                let retired_out = dsp.outgoing.take();
                if let Some(old_out) = retired_out {
                    retire_deck_no_alloc(&mut dsp.retired, old_out);
                    needs_notify = true;
                }
            }
            (
                out_l * gain_out + in_l * gain_in,
                out_r * gain_out + in_r * gain_in,
            )
        } else if let Some((l, r)) = dsp.primary.as_mut().and_then(DeckBuffer::pop_frame) {
            (l, r)
        } else {
            (0.0, 0.0)
        };

        dsp.eq.process_stereo(&mut left, &mut right);
        let mut norm_buf = [left, right];
        dsp.normalizer
            .process_interleaved_stereo(&mut norm_buf, output_rate);
        block_pre_peak = block_pre_peak.max(norm_buf[0].abs()).max(norm_buf[1].abs());
        let master_gain = volume_gain(dsp.crossfade.volume(), dsp.crossfade.is_muted(), 1.0);
        left = (norm_buf[0] * master_gain).clamp(-1.0, 1.0);
        right = (norm_buf[1] * master_gain).clamp(-1.0, 1.0);
        block_post_peak = block_post_peak.max(left.abs()).max(right.abs());
        dsp.fft.push_stereo(left, right);

        for (ch, slot) in frame.iter_mut().enumerate() {
            let value = match ch {
                0 => left,
                1 => right,
                _ => (left + right) * 0.5,
            };
            *slot = T::from_sample(value);
        }

        if dsp.outgoing.is_none()
            && !dsp.crossfade.is_fading()
            && !dsp
                .prepared
                .as_ref()
                .is_some_and(DeckBuffer::is_ready_for_transition)
            && dsp
                .primary
                .as_ref()
                .is_some_and(|p| !p.decode_failed && p.decode_finished && p.ring.len() < 2)
        {
            if let Some(finished) = dsp.primary.take() {
                retire_deck_no_alloc(&mut dsp.retired, finished);
            }
            dsp.crossfade.cancel_fade();
            dsp.pending_ended = true;
            shared.playing.store(false, Ordering::Release);
            needs_notify = true;
        }
    }

    if rendered_count > 0 {
        shared
            .frames_rendered_total
            .fetch_add(rendered_count, Ordering::Relaxed);
    }
    shared.update_peaks(
        block_pre_peak,
        block_post_peak,
        total_block_frames,
        output_rate,
    );

    if let Some(primary) = dsp.primary.as_ref() {
        if primary.rendered_frames > 0
            && shared.rendered_deck_id.load(Ordering::Relaxed) != primary.id
        {
            shared.rendered_deck_id.store(primary.id, Ordering::Release);
            needs_notify = true;
        }
    }

    needs_notify
}

fn fill_output_buffer<T>(data: &mut [T], channels: usize, shared: &SharedAudioState)
where
    T: Sample + FromSample<f32>,
{
    shared.callbacks_total.fetch_add(1, Ordering::Relaxed);
    let chan_count = channels.max(1);
    let block_frames = data.len() / chan_count;
    let rate = shared.output_rate.load(Ordering::Relaxed).max(8_000) as u32;

    if !shared.playing.load(Ordering::Relaxed) {
        for sample in data.iter_mut() {
            *sample = T::from_sample(0.0);
        }
        shared.decay_peaks_zero(block_frames, rate);
        return;
    }

    let Ok(mut dsp) = shared.dsp.try_lock() else {
        for sample in data.iter_mut() {
            *sample = T::from_sample(0.0);
        }
        shared.decay_peaks_zero(block_frames, rate);
        return;
    };

    let needs_notify = render_frames_locked(data, channels, &mut dsp, shared);
    drop(dsp);
    if needs_notify {
        shared.state_notify.notify_one();
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::FFT_BANDS;
    use std::f64::consts::PI;
    use std::io::Write;
    use tokio::time::sleep;
    use uniplayer_types::NormalizeLevel;

    const TEST_RATE: u32 = 48_000;
    const TEST_CHUNK_FRAMES: usize = 960;

    struct TestTempDir {
        path: PathBuf,
    }

    impl TestTempDir {
        fn new(prefix: &str) -> std::io::Result<Self> {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "uniplayer-audio-{prefix}-{}-{id}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir)?;
            Ok(Self { path: dir })
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TestTempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn write_stereo_wav(
        path: &Path,
        sample_rate: u32,
        frames: usize,
        left_amp: f32,
        right_amp: f32,
        freq_hz: f64,
    ) -> String {
        let data_bytes = (frames * 4) as u32;
        let chunk_size = 36 + data_bytes;
        let byte_rate = sample_rate * 4;
        let mut buf = Vec::with_capacity(44 + data_bytes as usize);
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&chunk_size.to_le_bytes());
        buf.extend_from_slice(b"WAVE");
        buf.extend_from_slice(b"fmt ");
        buf.extend_from_slice(&16_u32.to_le_bytes());
        buf.extend_from_slice(&1_u16.to_le_bytes());
        buf.extend_from_slice(&2_u16.to_le_bytes());
        buf.extend_from_slice(&sample_rate.to_le_bytes());
        buf.extend_from_slice(&byte_rate.to_le_bytes());
        buf.extend_from_slice(&4_u16.to_le_bytes());
        buf.extend_from_slice(&16_u16.to_le_bytes());
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&data_bytes.to_le_bytes());

        for i in 0..frames {
            let phase = (2.0 * PI * freq_hz * i as f64 / f64::from(sample_rate)).cos();
            let l_i16 = if left_amp == 0.0 {
                0_i16
            } else {
                (f64::from(left_amp) * phase * 32_768.0)
                    .round()
                    .clamp(-32_768.0, 32_767.0) as i16
            };
            let r_i16 = if right_amp == 0.0 {
                0_i16
            } else {
                (f64::from(right_amp) * phase * 32_768.0)
                    .round()
                    .clamp(-32_768.0, 32_767.0) as i16
            };
            buf.extend_from_slice(&l_i16.to_le_bytes());
            buf.extend_from_slice(&r_i16.to_le_bytes());
        }

        let mut file = File::create(path).unwrap();
        file.write_all(&buf).unwrap();
        file.flush().unwrap();
        Url::from_file_path(path).unwrap().to_string()
    }

    fn test_meta(id: u64, duration_ms: u64) -> AudioTrackMeta {
        AudioTrackMeta {
            id,
            title: format!("Track {id}"),
            artist: "UniPlayer Test".into(),
            artwork_url: None,
            duration_ms,
        }
    }

    fn drain_events(rx: &mut broadcast::Receiver<AudioEvent>, out: &mut Vec<AudioEvent>) {
        loop {
            match rx.try_recv() {
                Ok(ev) => out.push(ev),
                Err(broadcast::error::TryRecvError::Lagged(_)) => continue,
                Err(broadcast::error::TryRecvError::Empty)
                | Err(broadcast::error::TryRecvError::Closed) => break,
            }
        }
    }

    fn read_http_request_head(stream: &mut std::net::TcpStream) {
        let mut req_buf = Vec::with_capacity(1024);
        let mut chunk = [0_u8; 256];
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        while !req_buf.windows(4).any(|w| w == b"\r\n\r\n") && req_buf.len() < 8192 {
            match std::io::Read::read(stream, &mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => req_buf.extend_from_slice(&chunk[..n]),
            }
        }
    }

    async fn wait_for_primary_track(shared: &SharedAudioState, track_id: u64) {
        let mut ready = false;
        for _ in 0..5000 {
            let (is_ready, failed) = {
                let dsp = shared.lock_dsp();
                match dsp.primary.as_ref().filter(|d| d.meta.track_id == track_id) {
                    Some(d) => (d.decode_finished || d.ring.len() >= 96_000, d.decode_failed),
                    None => (false, false),
                }
            };
            assert!(
                !failed,
                "primary deck track {track_id} decode failed while waiting"
            );
            if is_ready {
                ready = true;
                break;
            }
            sleep(Duration::from_millis(1)).await;
        }
        assert!(ready, "timed out waiting for primary deck track {track_id}");
    }

    async fn wait_for_primary_ready(shared: &SharedAudioState) {
        let mut ready = false;
        for _ in 0..5000 {
            let (is_ready, failed) = {
                let dsp = shared.lock_dsp();
                match dsp.primary.as_ref() {
                    Some(d) => (d.decode_finished || d.ring.len() >= 96_000, d.decode_failed),
                    None => (false, false),
                }
            };
            assert!(!failed, "primary deck decode failed while waiting");
            if is_ready {
                ready = true;
                break;
            }
            sleep(Duration::from_millis(1)).await;
        }
        assert!(ready, "timed out waiting for primary deck decode");
    }

    async fn wait_for_prepared_ready(shared: &SharedAudioState) {
        let mut ready = false;
        for _ in 0..5000 {
            ready = {
                let dsp = shared.lock_dsp();
                dsp.prepared
                    .as_ref()
                    .is_some_and(|d| d.decode_finished || d.decode_failed || d.ring.len() >= 96_000)
            };
            if ready {
                break;
            }
            sleep(Duration::from_millis(1)).await;
        }
        assert!(ready, "timed out waiting for prepared deck decode");
    }

    async fn wait_for_decoder_chunk(shared: &SharedAudioState, needed_frames: usize) {
        let needed_samples = needed_frames * 2;
        let mut ready = false;
        for _ in 0..5000 {
            if !shared.playing.load(Ordering::Acquire) {
                return;
            }
            ready = {
                let dsp = shared.lock_dsp();
                let primary_ok = dsp.primary.as_ref().is_none_or(|d| {
                    d.decode_finished || d.decode_failed || d.ring.len() > needed_samples
                });
                let outgoing_ok = dsp.outgoing.as_ref().is_none_or(|d| {
                    d.decode_finished || d.decode_failed || d.ring.len() > needed_samples
                });
                primary_ok && outgoing_ok
            };
            if ready {
                break;
            }
            sleep(Duration::from_millis(1)).await;
        }
        assert!(ready, "timed out waiting for decoder buffer refill");
    }

    fn fill_output_buffer_deterministic(
        data: &mut [f32],
        channels: usize,
        shared: &SharedAudioState,
    ) {
        shared.callbacks_total.fetch_add(1, Ordering::Relaxed);
        let chan_count = channels.max(1);
        let block_frames = data.len() / chan_count;
        let rate = shared.output_rate.load(Ordering::Relaxed).max(8_000) as u32;
        if !shared.playing.load(Ordering::Relaxed) {
            data.fill(0.0);
            shared.decay_peaks_zero(block_frames, rate);
            return;
        }
        let mut dsp = shared.lock_dsp();
        let needs_notify = render_frames_locked(data, channels, &mut dsp, shared);
        drop(dsp);
        if needs_notify {
            shared.state_notify.notify_one();
        }
    }

    async fn flush_coordinator_notifications(
        shared: &SharedAudioState,
        rx: &mut broadcast::Receiver<AudioEvent>,
        events: &mut Vec<AudioEvent>,
        expect_advanced_from_count: Option<usize>,
    ) {
        for _ in 0..200 {
            let pending = {
                let dsp = shared.lock_dsp();
                dsp.pending_transition.is_some() || dsp.pending_ended
            };
            drain_events(rx, events);
            let advanced_ok = expect_advanced_from_count.is_none_or(|prev| {
                events
                    .iter()
                    .filter(|ev| matches!(ev, AudioEvent::Advanced { .. }))
                    .count()
                    > prev
            });
            if !pending && advanced_ok {
                break;
            }
            sleep(Duration::from_millis(1)).await;
        }
        drain_events(rx, events);
    }

    async fn wait_for_ended_event(
        rx: &mut broadcast::Receiver<AudioEvent>,
        events: &mut Vec<AudioEvent>,
    ) {
        for _ in 0..2000 {
            drain_events(rx, events);
            if events.iter().any(|ev| matches!(ev, AudioEvent::Ended)) {
                return;
            }
            if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_millis(25), rx.recv()).await {
                events.push(ev);
                drain_events(rx, events);
                if events.iter().any(|ev| matches!(ev, AudioEvent::Ended)) {
                    return;
                }
            }
        }
    }

    async fn render_exact_frames(
        shared: &SharedAudioState,
        rx: &mut broadcast::Receiver<AudioEvent>,
        events: &mut Vec<AudioEvent>,
        total_frames: usize,
    ) -> Vec<f32> {
        let mut rendered = Vec::with_capacity(total_frames * 2);
        let mut done = 0;
        while done < total_frames {
            let chunk_frames = (total_frames - done).min(TEST_CHUNK_FRAMES);
            wait_for_decoder_chunk(shared, chunk_frames).await;
            let had_pending_before = shared.lock_dsp().pending_transition.is_some();
            let prev_advanced = events
                .iter()
                .filter(|ev| matches!(ev, AudioEvent::Advanced { .. }))
                .count();
            let mut buf = vec![0.0_f32; chunk_frames * 2];
            fill_output_buffer_deterministic(&mut buf, 2, shared);
            rendered.extend_from_slice(&buf);
            done += chunk_frames;
            let expect_adv =
                if !had_pending_before && shared.lock_dsp().pending_transition.is_some() {
                    Some(prev_advanced)
                } else {
                    None
                };
            flush_coordinator_notifications(shared, rx, events, expect_adv).await;
        }
        rendered
    }

    async fn render_until_ended(
        shared: &SharedAudioState,
        rx: &mut broadcast::Receiver<AudioEvent>,
        events: &mut Vec<AudioEvent>,
        max_frames: usize,
    ) -> Vec<f32> {
        let mut rendered = Vec::new();
        let mut done = 0;
        while done < max_frames {
            if events.iter().any(|ev| matches!(ev, AudioEvent::Ended)) {
                break;
            }
            if !shared.playing.load(Ordering::Acquire) && shared.lock_dsp().primary.is_none() {
                wait_for_ended_event(rx, events).await;
                break;
            }
            wait_for_decoder_chunk(shared, TEST_CHUNK_FRAMES).await;
            let had_pending_before = shared.lock_dsp().pending_transition.is_some();
            let prev_advanced = events
                .iter()
                .filter(|ev| matches!(ev, AudioEvent::Advanced { .. }))
                .count();
            let mut buf = vec![0.0_f32; TEST_CHUNK_FRAMES * 2];
            fill_output_buffer_deterministic(&mut buf, 2, shared);
            rendered.extend_from_slice(&buf);
            done += TEST_CHUNK_FRAMES;
            let expect_adv =
                if !had_pending_before && shared.lock_dsp().pending_transition.is_some() {
                    Some(prev_advanced)
                } else {
                    None
                };
            flush_coordinator_notifications(shared, rx, events, expect_adv).await;
            if !shared.playing.load(Ordering::Acquire) && shared.lock_dsp().primary.is_none() {
                wait_for_ended_event(rx, events).await;
                break;
            }
        }
        rendered
    }

    #[test]
    fn validates_remote_audio_urls_against_ssrf() {
        assert!(validate_remote_audio_url("https://cf-hls-media.sndcdn.com/track.m3u8").is_ok());
        assert!(validate_remote_audio_url("http://cf-hls-media.sndcdn.com/track.m3u8").is_err());
        assert!(validate_remote_audio_url("file:///etc/passwd").is_err());
        assert!(validate_remote_audio_url("https://localhost/audio.mp3").is_err());
        assert!(validate_remote_audio_url("https://localhost./audio.mp3").is_err());
        assert!(validate_remote_audio_url("https://printer.local/audio.mp3").is_err());
        assert!(validate_remote_audio_url("https://service.internal/audio.mp3").is_err());
        assert!(validate_remote_audio_url("https://127.0.0.1/audio.mp3").is_err());
        assert!(validate_remote_audio_url("https://10.0.0.1/audio.mp3").is_err());
        assert!(validate_remote_audio_url("https://172.16.5.4/audio.mp3").is_err());
        assert!(validate_remote_audio_url("https://192.168.1.10/audio.mp3").is_err());
        assert!(validate_remote_audio_url("https://169.254.169.254/latest/meta-data").is_err());
        assert!(validate_remote_audio_url("https://0.0.0.0/audio.mp3").is_err());
        assert!(validate_remote_audio_url("https://224.0.0.1/audio.mp3").is_err());
        assert!(validate_remote_audio_url("https://[::1]/audio.mp3").is_err());
        assert!(validate_remote_audio_url("https://[::ffff:127.0.0.1]/audio.mp3").is_err());
        assert!(validate_remote_audio_url("https://[fc00::1]/audio.mp3").is_err());
        assert!(validate_remote_audio_url("https://[fe80::1]/audio.mp3").is_err());
        assert!(validate_remote_audio_url("https://[ff02::1]/audio.mp3").is_err());
    }

    #[test]
    fn rejects_non_audio_and_traversal_file_urls() {
        assert!(validate_local_audio_path("file:///etc/passwd").is_err());
        assert!(validate_local_audio_path("file:///tmp/../tmp/song.mp3").is_err());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn section5_crossfade_0s_1s_4s_12s_wav_acceptance() {
        let dir = TestTempDir::new("sec5").unwrap();
        let track_frames = 24 * TEST_RATE as usize;
        let orig_amp = 0.5_f32;
        let url_a = write_stereo_wav(
            &dir.path().join("track_a.wav"),
            TEST_RATE,
            track_frames,
            orig_amp,
            0.0,
            1000.0,
        );
        let url_b = write_stereo_wav(
            &dir.path().join("track_b.wav"),
            TEST_RATE,
            track_frames,
            0.0,
            orig_amp,
            1000.0,
        );

        for crossfade_sec in [0_u64, 1, 4, 12] {
            let (backend, shared) = DesktopAudioBackend::new_headless(TEST_RATE).unwrap();
            let mut rx = backend.subscribe();
            let mut events = Vec::new();

            backend
                .send(AudioCommand::SetEq {
                    enabled: false,
                    gains: [0.0; 10],
                })
                .await
                .unwrap();
            backend
                .send(AudioCommand::SetNormalization {
                    enabled: false,
                    level: NormalizeLevel::Normal,
                })
                .await
                .unwrap();
            backend
                .send(AudioCommand::SetVolume { volume: 1.0 })
                .await
                .unwrap();
            backend
                .send(AudioCommand::SetMuted { muted: false })
                .await
                .unwrap();
            backend
                .send(AudioCommand::SetCrossfade {
                    seconds: crossfade_sec as f32,
                })
                .await
                .unwrap();

            backend
                .send(AudioCommand::Load {
                    url: url_a.clone(),
                    protocol: StreamProtocol::Progressive,
                    start_at_sec: 0.0,
                    autoplay: true,
                    meta: test_meta(101, 24_000),
                })
                .await
                .unwrap();
            wait_for_primary_ready(&shared).await;

            backend
                .send(AudioCommand::Prefetch {
                    url: url_b.clone(),
                    protocol: StreamProtocol::Progressive,
                    meta: Some(test_meta(202, 24_000)),
                    transition_id: Some(700 + crossfade_sec),
                })
                .await
                .unwrap();
            wait_for_prepared_ready(&shared).await;
            drain_events(&mut rx, &mut events);

            let expected_b_start = (24 - crossfade_sec as usize) * TEST_RATE as usize;
            let expected_a_end = 24 * TEST_RATE as usize;
            let expected_total = (48 - crossfade_sec as usize) * TEST_RATE as usize;

            let rendered = if crossfade_sec == 4 {
                // Render exactly up to the end of A (24 s) and verify B's reported position is 4.0 s.
                let mut part1 =
                    render_exact_frames(&shared, &mut rx, &mut events, expected_a_end).await;
                let pos_at_a_end = shared.lock_dsp().current_position_sec().unwrap_or(-1.0);
                assert!(
                    (pos_at_a_end - 4.0).abs() <= 1.0 / f64::from(TEST_RATE),
                    "expected B position 4.0 s at end of A, got {pos_at_a_end:.6} s"
                );
                assert!(
                    !events.iter().any(|ev| matches!(ev, AudioEvent::Ended)),
                    "AudioEvent::Ended must not fire when A finishes fading out"
                );
                let part2 = render_until_ended(
                    &shared,
                    &mut rx,
                    &mut events,
                    expected_total - expected_a_end + TEST_RATE as usize,
                )
                .await;
                part1.extend_from_slice(&part2);
                part1
            } else {
                render_until_ended(
                    &shared,
                    &mut rx,
                    &mut events,
                    expected_total + TEST_RATE as usize,
                )
                .await
            };

            let total_frames = rendered.len() / 2;
            assert!(
                (total_frames as isize - expected_total as isize).abs() <= 1,
                "crossfade {crossfade_sec}s: expected {expected_total} total frames, got {total_frames}"
            );

            let eps = 1e-7_f32;
            let first_b = (0..total_frames)
                .find(|&f| rendered[f * 2 + 1].abs() > eps)
                .unwrap();
            let last_a = (0..total_frames)
                .rfind(|&f| rendered[f * 2].abs() > eps)
                .unwrap();
            let last_b = (0..total_frames)
                .rfind(|&f| rendered[f * 2 + 1].abs() > eps)
                .unwrap();

            assert!(
                (first_b as isize - expected_b_start as isize).abs() <= 1,
                "crossfade {crossfade_sec}s: expected B start at {expected_b_start}, got {first_b}"
            );
            assert!(
                (last_a as isize - (expected_a_end as isize - 1)).abs() <= 1,
                "crossfade {crossfade_sec}s: expected A end at {}, got {last_a}",
                expected_a_end - 1
            );
            assert!(
                (last_b as isize - (expected_total as isize - 1)).abs() <= 1,
                "crossfade {crossfade_sec}s: expected B end at {}, got {last_b}",
                expected_total - 1
            );

            if crossfade_sec == 0 {
                let overlap_frames = (0..total_frames)
                    .filter(|&f| rendered[f * 2].abs() > eps && rendered[f * 2 + 1].abs() > eps)
                    .count();
                assert_eq!(overlap_frames, 0, "0s crossfade must have zero L+R overlap");
            } else {
                let mid_frame =
                    expected_b_start + (crossfade_sec as usize * TEST_RATE as usize) / 2;
                let mid_l = rendered[mid_frame * 2];
                let mid_r = rendered[mid_frame * 2 + 1];
                assert!(
                    (mid_l - 0.5 * orig_amp).abs() < 1e-4,
                    "crossfade {crossfade_sec}s midpoint L expected {}, got {mid_l}",
                    0.5 * orig_amp
                );
                assert!(
                    (mid_r - 0.5 * orig_amp).abs() < 1e-4,
                    "crossfade {crossfade_sec}s midpoint R expected {}, got {mid_r}",
                    0.5 * orig_amp
                );

                // After A ends, only B remains at full original amplitude.
                let solo_b_frame = expected_a_end + 48;
                assert_eq!(rendered[solo_b_frame * 2], 0.0);
                assert!((rendered[solo_b_frame * 2 + 1] - orig_amp).abs() < 1e-4);
            }

            let advanced_events: Vec<_> = events
                .iter()
                .filter(|ev| matches!(ev, AudioEvent::Advanced { .. }))
                .collect();
            assert_eq!(
                advanced_events.len(),
                1,
                "crossfade {crossfade_sec}s: expected exactly 1 Advanced event"
            );
            assert!(matches!(
                advanced_events[0],
                AudioEvent::Advanced {
                    track_id: 202,
                    transition_id: Some(tid),
                    position_sec: Some(pos),
                } if *tid == 700 + crossfade_sec && pos.abs() < 1e-6
            ));

            let ended_count = events
                .iter()
                .filter(|ev| matches!(ev, AudioEvent::Ended))
                .count();
            assert_eq!(
                ended_count, 1,
                "crossfade {crossfade_sec}s: expected exactly 1 Ended event"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn late_and_unavailable_deck_b_never_dims_deck_a_prematurely() {
        let dir = TestTempDir::new("late_b").unwrap();
        let frames = 24 * TEST_RATE as usize;
        let orig_amp = 0.5_f32;
        let url_a = write_stereo_wav(
            &dir.path().join("a.wav"),
            TEST_RATE,
            frames,
            orig_amp,
            0.0,
            1000.0,
        );
        let url_b = write_stereo_wav(
            &dir.path().join("b.wav"),
            TEST_RATE,
            frames,
            0.0,
            orig_amp,
            1000.0,
        );

        // Part 1: B arrives 2 seconds late (at 22s with 4s crossfade configured).
        let (backend, shared) = DesktopAudioBackend::new_headless(TEST_RATE).unwrap();
        let mut rx = backend.subscribe();
        let mut events = Vec::new();
        backend
            .send(AudioCommand::SetVolume { volume: 1.0 })
            .await
            .unwrap();
        backend
            .send(AudioCommand::SetCrossfade { seconds: 4.0 })
            .await
            .unwrap();
        backend
            .send(AudioCommand::Load {
                url: url_a.clone(),
                protocol: StreamProtocol::Progressive,
                start_at_sec: 0.0,
                autoplay: true,
                meta: test_meta(1, 24_000),
            })
            .await
            .unwrap();
        wait_for_primary_ready(&shared).await;

        let part1 =
            render_exact_frames(&shared, &mut rx, &mut events, 22 * TEST_RATE as usize).await;
        // During 20..22s when B was absent, A must stay at full 1.0 level (no premature dimming).
        let check_frame = 21 * TEST_RATE as usize;
        assert!((part1[check_frame * 2] - orig_amp).abs() < 1e-4);

        backend
            .send(AudioCommand::Prefetch {
                url: url_b,
                protocol: StreamProtocol::Progressive,
                meta: Some(test_meta(2, 24_000)),
                transition_id: Some(11),
            })
            .await
            .unwrap();
        wait_for_prepared_ready(&shared).await;

        let part2 =
            render_until_ended(&shared, &mut rx, &mut events, 26 * TEST_RATE as usize).await;
        let total_frames = (part1.len() + part2.len()) / 2;
        let expected_total = 46 * TEST_RATE as usize;
        assert!(
            (total_frames as isize - expected_total as isize).abs() <= 1,
            "late B shortened overlap should yield 46s total, got {total_frames} frames"
        );
        // Midpoint of the shortened 2s fade (22..24s) is at 23s (1s into part2).
        let mid_idx = TEST_RATE as usize;
        assert!((part2[mid_idx * 2] - 0.5 * orig_amp).abs() < 1e-4);
        assert!((part2[mid_idx * 2 + 1] - 0.5 * orig_amp).abs() < 1e-4);

        // Part 2: Unavailable Deck B fails quietly without aborting Deck A.
        let (backend2, shared2) = DesktopAudioBackend::new_headless(TEST_RATE).unwrap();
        let mut rx2 = backend2.subscribe();
        let mut events2 = Vec::new();
        backend2
            .send(AudioCommand::SetVolume { volume: 1.0 })
            .await
            .unwrap();
        backend2
            .send(AudioCommand::SetCrossfade { seconds: 4.0 })
            .await
            .unwrap();
        backend2
            .send(AudioCommand::Load {
                url: url_a.clone(),
                protocol: StreamProtocol::Progressive,
                start_at_sec: 0.0,
                autoplay: true,
                meta: test_meta(10, 24_000),
            })
            .await
            .unwrap();
        wait_for_primary_ready(&shared2).await;

        let missing_url = Url::from_file_path(dir.path().join("missing.wav"))
            .unwrap()
            .to_string();
        backend2
            .send(AudioCommand::Prefetch {
                url: missing_url,
                protocol: StreamProtocol::Progressive,
                meta: Some(test_meta(20, 24_000)),
                transition_id: Some(99),
            })
            .await
            .unwrap();
        wait_for_prepared_ready(&shared2).await;

        let rendered2 =
            render_until_ended(&shared2, &mut rx2, &mut events2, 25 * TEST_RATE as usize).await;
        assert_eq!(rendered2.len() / 2, frames);
        assert!((rendered2[(22 * TEST_RATE as usize) * 2] - orig_amp).abs() < 1e-4);
        assert!(
            !events2
                .iter()
                .any(|e| matches!(e, AudioEvent::Error { .. }))
        );
        assert!(
            !events2
                .iter()
                .any(|e| matches!(e, AudioEvent::Advanced { .. }))
        );
        assert_eq!(
            events2
                .iter()
                .filter(|e| matches!(e, AudioEvent::Ended))
                .count(),
            1
        );

        // Part 3: Super-late B (< 0.5s remaining) falls back to sequential transition with 0 overlap.
        let url_b2 = write_stereo_wav(
            &dir.path().join("b2.wav"),
            TEST_RATE,
            frames,
            0.0,
            orig_amp,
            1000.0,
        );
        let (backend3, shared3) = DesktopAudioBackend::new_headless(TEST_RATE).unwrap();
        let mut rx3 = backend3.subscribe();
        let mut events3 = Vec::new();
        backend3
            .send(AudioCommand::SetVolume { volume: 1.0 })
            .await
            .unwrap();
        backend3
            .send(AudioCommand::SetCrossfade { seconds: 4.0 })
            .await
            .unwrap();
        backend3
            .send(AudioCommand::Load {
                url: url_a,
                protocol: StreamProtocol::Progressive,
                start_at_sec: 0.0,
                autoplay: true,
                meta: test_meta(30, 24_000),
            })
            .await
            .unwrap();
        wait_for_primary_ready(&shared3).await;

        let part3a = render_exact_frames(
            &shared3,
            &mut rx3,
            &mut events3,
            23_760 * (TEST_RATE as usize / 1000),
        )
        .await;
        backend3
            .send(AudioCommand::Prefetch {
                url: url_b2,
                protocol: StreamProtocol::Progressive,
                meta: Some(test_meta(31, 24_000)),
                transition_id: Some(12),
            })
            .await
            .unwrap();
        wait_for_prepared_ready(&shared3).await;
        let part3b =
            render_until_ended(&shared3, &mut rx3, &mut events3, 26 * TEST_RATE as usize).await;
        let total3 = (part3a.len() + part3b.len()) / 2;
        assert_eq!(total3, 48 * TEST_RATE as usize);
        let mut combined3 = part3a;
        combined3.extend_from_slice(&part3b);
        let overlap3 = (0..total3)
            .filter(|&f| combined3[f * 2].abs() > 1e-7 && combined3[f * 2 + 1].abs() > 1e-7)
            .count();
        assert_eq!(overlap3, 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn short_track_and_unknown_duration_clamp_crossfade() {
        let dir = TestTempDir::new("short_clamp").unwrap();
        let frames_a = 6 * TEST_RATE as usize;
        let frames_b = 3 * TEST_RATE as usize;
        let orig_amp = 0.5_f32;
        let url_a = write_stereo_wav(
            &dir.path().join("short_a.wav"),
            TEST_RATE,
            frames_a,
            orig_amp,
            0.0,
            1000.0,
        );
        let url_b = write_stereo_wav(
            &dir.path().join("short_b.wav"),
            TEST_RATE,
            frames_b,
            0.0,
            orig_amp,
            1000.0,
        );

        let (backend, shared) = DesktopAudioBackend::new_headless(TEST_RATE).unwrap();
        let mut rx = backend.subscribe();
        let mut events = Vec::new();
        backend
            .send(AudioCommand::SetVolume { volume: 1.0 })
            .await
            .unwrap();
        backend
            .send(AudioCommand::SetCrossfade { seconds: 12.0 })
            .await
            .unwrap();

        // Pass duration_ms = 0 so decoder header + EOF determine exact clamping (min(12, 6, 3) = 3s).
        backend
            .send(AudioCommand::Load {
                url: url_a,
                protocol: StreamProtocol::Progressive,
                start_at_sec: 0.0,
                autoplay: true,
                meta: test_meta(1, 0),
            })
            .await
            .unwrap();
        wait_for_primary_ready(&shared).await;
        backend
            .send(AudioCommand::Prefetch {
                url: url_b,
                protocol: StreamProtocol::Progressive,
                meta: Some(test_meta(2, 0)),
                transition_id: Some(55),
            })
            .await
            .unwrap();
        wait_for_prepared_ready(&shared).await;

        let rendered =
            render_until_ended(&shared, &mut rx, &mut events, 12 * TEST_RATE as usize).await;
        let total_frames = rendered.len() / 2;
        // 6s A + 3s B with 3s clamped crossfade = 6s total.
        assert!((total_frames as isize - frames_a as isize).abs() <= 1);
        let first_b = (0..total_frames)
            .find(|&f| rendered[f * 2 + 1].abs() > 1e-7)
            .unwrap();
        assert!((first_b as isize - (3 * TEST_RATE as isize)).abs() <= 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn pause_and_resume_mid_crossfade_freeze_both_decks() {
        let dir = TestTempDir::new("pause_fade").unwrap();
        let frames = 10 * TEST_RATE as usize;
        let orig_amp = 0.5_f32;
        let url_a = write_stereo_wav(
            &dir.path().join("pa.wav"),
            TEST_RATE,
            frames,
            orig_amp,
            0.0,
            1000.0,
        );
        let url_b = write_stereo_wav(
            &dir.path().join("pb.wav"),
            TEST_RATE,
            frames,
            0.0,
            orig_amp,
            1000.0,
        );

        let (backend, shared) = DesktopAudioBackend::new_headless(TEST_RATE).unwrap();
        let mut rx = backend.subscribe();
        let mut events = Vec::new();
        backend
            .send(AudioCommand::SetVolume { volume: 1.0 })
            .await
            .unwrap();
        backend
            .send(AudioCommand::SetCrossfade { seconds: 4.0 })
            .await
            .unwrap();
        backend
            .send(AudioCommand::Load {
                url: url_a,
                protocol: StreamProtocol::Progressive,
                start_at_sec: 0.0,
                autoplay: true,
                meta: test_meta(1, 10_000),
            })
            .await
            .unwrap();
        wait_for_primary_ready(&shared).await;
        backend
            .send(AudioCommand::Prefetch {
                url: url_b,
                protocol: StreamProtocol::Progressive,
                meta: Some(test_meta(2, 10_000)),
                transition_id: Some(77),
            })
            .await
            .unwrap();
        wait_for_prepared_ready(&shared).await;

        // Render 8s (2s into the 4s fade: 6..10s -> midpoint).
        let before_pause =
            render_exact_frames(&shared, &mut rx, &mut events, 8 * TEST_RATE as usize).await;
        let (frozen_pos, frozen_levels) = {
            let dsp = shared.lock_dsp();
            assert!(dsp.crossfade.is_fading());
            (
                dsp.current_position_sec().unwrap(),
                dsp.crossfade.current_levels(),
            )
        };
        assert!((frozen_pos - 2.0).abs() < 1e-4);
        assert!((frozen_levels.0 - 0.5).abs() < 1e-4);
        assert!((frozen_levels.1 - 0.5).abs() < 1e-4);

        backend.send(AudioCommand::Pause).await.unwrap();
        for _ in 0..100 {
            if !shared.playing.load(Ordering::Acquire) {
                break;
            }
            sleep(Duration::from_millis(1)).await;
        }
        let mut paused_buf = vec![1.0_f32; 4096];
        fill_output_buffer(&mut paused_buf, 2, &shared);
        assert!(paused_buf.iter().all(|&s| s == 0.0));
        {
            let dsp = shared.lock_dsp();
            assert_eq!(dsp.current_position_sec().unwrap(), frozen_pos);
            assert_eq!(dsp.crossfade.current_levels(), frozen_levels);
        }

        backend.send(AudioCommand::Play).await.unwrap();
        for _ in 0..100 {
            if shared.playing.load(Ordering::Acquire) {
                break;
            }
            sleep(Duration::from_millis(1)).await;
        }
        let after_resume =
            render_until_ended(&shared, &mut rx, &mut events, 10 * TEST_RATE as usize).await;
        let total_frames = (before_pause.len() + after_resume.len()) / 2;
        assert!((total_frames as isize - (16 * TEST_RATE as isize)).abs() <= 1);
        // First frame after resume continues immediately at 0.5 * orig_amp on both channels.
        assert!((after_resume[0] - 0.5 * orig_amp).abs() < 1e-4);
        assert!((after_resume[1] - 0.5 * orig_amp).abs() < 1e-4);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn set_crossfade_mid_fade_applies_only_to_next_transition() {
        let dir = TestTempDir::new("mid_change").unwrap();
        let frames = 10 * TEST_RATE as usize;
        let orig_amp = 0.5_f32;
        let url_a = write_stereo_wav(
            &dir.path().join("ca.wav"),
            TEST_RATE,
            frames,
            orig_amp,
            0.0,
            1000.0,
        );
        let url_b = write_stereo_wav(
            &dir.path().join("cb.wav"),
            TEST_RATE,
            frames,
            0.0,
            orig_amp,
            1000.0,
        );
        let url_c = write_stereo_wav(
            &dir.path().join("cc.wav"),
            TEST_RATE,
            frames,
            orig_amp,
            0.0,
            1000.0,
        );

        let (backend, shared) = DesktopAudioBackend::new_headless(TEST_RATE).unwrap();
        let mut rx = backend.subscribe();
        let mut events = Vec::new();
        backend
            .send(AudioCommand::SetVolume { volume: 1.0 })
            .await
            .unwrap();
        backend
            .send(AudioCommand::SetCrossfade { seconds: 4.0 })
            .await
            .unwrap();
        backend
            .send(AudioCommand::Load {
                url: url_a,
                protocol: StreamProtocol::Progressive,
                start_at_sec: 0.0,
                autoplay: true,
                meta: test_meta(1, 10_000),
            })
            .await
            .unwrap();
        wait_for_primary_ready(&shared).await;
        backend
            .send(AudioCommand::Prefetch {
                url: url_b,
                protocol: StreamProtocol::Progressive,
                meta: Some(test_meta(2, 10_000)),
                transition_id: Some(1),
            })
            .await
            .unwrap();
        wait_for_prepared_ready(&shared).await;

        // Render 8s (midway through the 4s A->B fade), then change SetCrossfade to 1s.
        let p1 = render_exact_frames(&shared, &mut rx, &mut events, 8 * TEST_RATE as usize).await;
        backend
            .send(AudioCommand::SetCrossfade { seconds: 1.0 })
            .await
            .unwrap();
        backend
            .send(AudioCommand::Prefetch {
                url: url_c,
                protocol: StreamProtocol::Progressive,
                meta: Some(test_meta(3, 10_000)),
                transition_id: Some(2),
            })
            .await
            .unwrap();
        wait_for_prepared_ready(&shared).await;

        let p2 = render_until_ended(&shared, &mut rx, &mut events, 20 * TEST_RATE as usize).await;
        let total_frames = (p1.len() + p2.len()) / 2;
        // 10s A + 10s B + 10s C - 4s (A->B) - 1s (B->C) = 25s total.
        let expected_total = 25 * TEST_RATE as usize;
        assert!(
            (total_frames as isize - expected_total as isize).abs() <= 1,
            "expected 25s (4s then 1s fade), got {total_frames} frames"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn seek_stop_load_and_empty_prefetch_cancel_deck_b_and_crossfade() {
        let dir = TestTempDir::new("cancel").unwrap();
        let frames = 10 * TEST_RATE as usize;
        let url_a = write_stereo_wav(
            &dir.path().join("xa.wav"),
            TEST_RATE,
            frames,
            0.5,
            0.0,
            1000.0,
        );
        let url_b = write_stereo_wav(
            &dir.path().join("xb.wav"),
            TEST_RATE,
            frames,
            0.0,
            0.5,
            1000.0,
        );

        let (backend, shared) = DesktopAudioBackend::new_headless(TEST_RATE).unwrap();
        let mut rx = backend.subscribe();
        let mut events = Vec::new();
        backend
            .send(AudioCommand::SetVolume { volume: 1.0 })
            .await
            .unwrap();
        backend
            .send(AudioCommand::SetCrossfade { seconds: 4.0 })
            .await
            .unwrap();
        backend
            .send(AudioCommand::Load {
                url: url_a.clone(),
                protocol: StreamProtocol::Progressive,
                start_at_sec: 0.0,
                autoplay: true,
                meta: test_meta(1, 10_000),
            })
            .await
            .unwrap();
        wait_for_primary_ready(&shared).await;

        // 1. Empty Prefetch clears Deck B.
        backend
            .send(AudioCommand::Prefetch {
                url: url_b.clone(),
                protocol: StreamProtocol::Progressive,
                meta: Some(test_meta(2, 10_000)),
                transition_id: Some(10),
            })
            .await
            .unwrap();
        wait_for_prepared_ready(&shared).await;
        backend
            .send(AudioCommand::Prefetch {
                url: String::new(),
                protocol: StreamProtocol::Progressive,
                meta: None,
                transition_id: None,
            })
            .await
            .unwrap();
        for _ in 0..100 {
            if shared.lock_dsp().prepared.is_none() {
                break;
            }
            sleep(Duration::from_millis(1)).await;
        }
        assert!(shared.lock_dsp().prepared.is_none());

        // 2. Seek mid-crossfade cancels outgoing A & fade, and seeks current primary B.
        backend
            .send(AudioCommand::Prefetch {
                url: url_b.clone(),
                protocol: StreamProtocol::Progressive,
                meta: Some(test_meta(2, 10_000)),
                transition_id: Some(11),
            })
            .await
            .unwrap();
        wait_for_prepared_ready(&shared).await;
        let _ = render_exact_frames(&shared, &mut rx, &mut events, 8 * TEST_RATE as usize).await;
        assert!(shared.lock_dsp().crossfade.is_fading());

        backend
            .send(AudioCommand::Seek { position_sec: 5.0 })
            .await
            .unwrap();
        for _ in 0..100 {
            let cleared = {
                let dsp = shared.lock_dsp();
                !dsp.crossfade.is_fading() && dsp.outgoing.is_none() && dsp.prepared.is_none()
            };
            if cleared {
                break;
            }
            sleep(Duration::from_millis(1)).await;
        }
        wait_for_primary_ready(&shared).await;
        let seek_out = render_exact_frames(&shared, &mut rx, &mut events, TEST_CHUNK_FRAMES).await;
        // Track B is Right-only; old Track A (Left-only) must be completely gone.
        assert!(seek_out.chunks_exact(2).all(|s| s[0] == 0.0));
        assert!(seek_out.chunks_exact(2).any(|s| s[1].abs() > 0.1));

        // 3. Manual Load cancels prepared B & active fade.
        backend
            .send(AudioCommand::Prefetch {
                url: url_b.clone(),
                protocol: StreamProtocol::Progressive,
                meta: Some(test_meta(3, 10_000)),
                transition_id: Some(12),
            })
            .await
            .unwrap();
        wait_for_prepared_ready(&shared).await;
        backend
            .send(AudioCommand::Load {
                url: url_a,
                protocol: StreamProtocol::Progressive,
                start_at_sec: 0.0,
                autoplay: true,
                meta: test_meta(4, 10_000),
            })
            .await
            .unwrap();
        wait_for_primary_track(&shared, 4).await;
        assert!(shared.lock_dsp().prepared.is_none());
        assert!(shared.lock_dsp().outgoing.is_none());
        assert!(!shared.lock_dsp().crossfade.is_fading());

        // 4. SetOutputDevice cancels prepared B.
        backend
            .send(AudioCommand::Prefetch {
                url: url_b,
                protocol: StreamProtocol::Progressive,
                meta: Some(test_meta(5, 10_000)),
                transition_id: Some(13),
            })
            .await
            .unwrap();
        wait_for_prepared_ready(&shared).await;
        backend
            .send(AudioCommand::SetOutputDevice { device_id: None })
            .await
            .unwrap();
        for _ in 0..100 {
            if shared.lock_dsp().prepared.is_none() {
                break;
            }
            sleep(Duration::from_millis(1)).await;
        }
        assert!(shared.lock_dsp().prepared.is_none());

        // 5. Stop clears everything and emits Stopped.
        backend.send(AudioCommand::Stop).await.unwrap();
        for _ in 0..100 {
            drain_events(&mut rx, &mut events);
            if events.iter().any(|e| matches!(e, AudioEvent::Stopped)) {
                break;
            }
            sleep(Duration::from_millis(1)).await;
        }
        assert!(events.iter().any(|e| matches!(e, AudioEvent::Stopped)));
        let dsp = shared.lock_dsp();
        assert!(dsp.primary.is_none());
        assert!(dsp.prepared.is_none());
        assert!(dsp.outgoing.is_none());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn mixed_signal_applies_eq_normalizer_limiter_master_volume_and_fft_once() {
        let dir = TestTempDir::new("dsp_mix").unwrap();
        let frames = 4 * TEST_RATE as usize;
        let url_a = write_stereo_wav(
            &dir.path().join("da.wav"),
            TEST_RATE,
            frames,
            0.9,
            0.0,
            1000.0,
        );
        let url_b = write_stereo_wav(
            &dir.path().join("db.wav"),
            TEST_RATE,
            frames,
            0.0,
            0.9,
            1000.0,
        );

        let (backend, shared) = DesktopAudioBackend::new_headless(TEST_RATE).unwrap();
        let mut rx = backend.subscribe();
        let mut events = Vec::new();
        backend
            .send(AudioCommand::SetEq {
                enabled: true,
                gains: [0.0, 0.0, 0.0, 0.0, 0.0, 6.0, 0.0, 0.0, 0.0, 0.0],
            })
            .await
            .unwrap();
        backend
            .send(AudioCommand::SetNormalization {
                enabled: true,
                level: NormalizeLevel::Loud,
            })
            .await
            .unwrap();
        backend
            .send(AudioCommand::SetVolume { volume: 0.5 })
            .await
            .unwrap();
        backend
            .send(AudioCommand::SetMuted { muted: false })
            .await
            .unwrap();
        backend
            .send(AudioCommand::SetCrossfade { seconds: 2.0 })
            .await
            .unwrap();
        backend
            .send(AudioCommand::Load {
                url: url_a,
                protocol: StreamProtocol::Progressive,
                start_at_sec: 0.0,
                autoplay: true,
                meta: test_meta(1, 4_000),
            })
            .await
            .unwrap();
        wait_for_primary_ready(&shared).await;
        backend
            .send(AudioCommand::Prefetch {
                url: url_b,
                protocol: StreamProtocol::Progressive,
                meta: Some(test_meta(2, 4_000)),
                transition_id: Some(9),
            })
            .await
            .unwrap();
        wait_for_prepared_ready(&shared).await;

        // Render through 3s (1s into the 2s fade: both L and R active, EQ + Normalizer + Limiter + 0.5^2 volume).
        let mixed =
            render_exact_frames(&shared, &mut rx, &mut events, 3 * TEST_RATE as usize).await;
        let overlap_tail = &mixed[2 * TEST_RATE as usize * 2..];
        let peak_l = overlap_tail
            .chunks_exact(2)
            .map(|s| s[0].abs())
            .fold(0.0_f32, f32::max);
        let peak_r = overlap_tail
            .chunks_exact(2)
            .map(|s| s[1].abs())
            .fold(0.0_f32, f32::max);
        assert!(peak_l > 0.01 && peak_r > 0.01);
        // Master volume 0.5 -> quadratic gain 0.25 applied ONCE after soft limiter (<= 1.0).
        assert!(peak_l <= 0.25 + 1e-4 && peak_r <= 0.25 + 1e-4);

        let bands = shared.lock_dsp().fft.compute_bands();
        assert_eq!(bands.len(), FFT_BANDS);
        assert!(bands.iter().any(|&b| b > 0));

        // Muting silences the mixed signal completely.
        backend
            .send(AudioCommand::SetMuted { muted: true })
            .await
            .unwrap();
        for _ in 0..100 {
            if shared.lock_dsp().crossfade.is_muted() {
                break;
            }
            sleep(Duration::from_millis(1)).await;
        }
        let muted_out = render_exact_frames(&shared, &mut rx, &mut events, TEST_CHUNK_FRAMES).await;
        assert!(muted_out.iter().all(|&s| s == 0.0));
    }

    struct MockStreamEntry {
        shared: Arc<SharedAudioState>,
        channels: usize,
        on_error: Option<StreamErrorCallback>,
        played: bool,
    }

    struct MockHostState {
        devices: Vec<(String, u32)>,
        default_index: Option<usize>,
        fail_names: std::collections::HashSet<String>,
        fail_next_opens: usize,
        open_attempts: usize,
        next_stream_seq: u64,
        streams: HashMap<u64, MockStreamEntry>,
        current_playing_stream: Option<u64>,
    }

    struct MockOutputHost {
        state: Arc<Mutex<MockHostState>>,
    }

    impl MockOutputHost {
        fn new(devices: Vec<(&str, u32)>, default_index: Option<usize>) -> Arc<Self> {
            Arc::new(Self {
                state: Arc::new(Mutex::new(MockHostState {
                    devices: devices
                        .into_iter()
                        .map(|(n, r)| (n.to_string(), r))
                        .collect(),
                    default_index,
                    fail_names: std::collections::HashSet::new(),
                    fail_next_opens: 0,
                    open_attempts: 0,
                    next_stream_seq: 1,
                    streams: HashMap::new(),
                    current_playing_stream: None,
                })),
            })
        }

        fn set_fail_name(&self, name: &str, fail: bool) {
            let mut st = self.state.lock().unwrap();
            if fail {
                st.fail_names.insert(name.to_string());
            } else {
                st.fail_names.remove(name);
            }
        }

        fn set_fail_next_opens(&self, count: usize) {
            self.state.lock().unwrap().fail_next_opens = count;
        }

        fn remove_devices_named(&self, name: &str) {
            let mut st = self.state.lock().unwrap();
            let default_name = st
                .default_index
                .and_then(|idx| st.devices.get(idx).map(|(n, _)| n.clone()));
            st.devices.retain(|(n, _)| n != name);
            st.default_index =
                default_name.and_then(|dn| st.devices.iter().position(|(n, _)| *n == dn));
        }

        fn set_default_index(&self, idx: Option<usize>) {
            self.state.lock().unwrap().default_index = idx;
        }

        fn open_attempts(&self) -> usize {
            self.state.lock().unwrap().open_attempts
        }

        fn pump_frames(&self, frames: usize) -> Vec<f32> {
            let target = {
                let st = self.state.lock().unwrap();
                st.current_playing_stream
                    .and_then(|seq| st.streams.get(&seq))
                    .filter(|entry| entry.played)
                    .map(|entry| (Arc::clone(&entry.shared), entry.channels))
            };
            let Some((shared, channels)) = target else {
                return Vec::new();
            };
            let mut buf = vec![0.0_f32; frames * channels];
            // Wait deterministically for dsp lock in tests so concurrent decoder pushes never
            // turn a healthy stream into a spurious silent frame.
            fill_output_buffer_deterministic(&mut buf, channels, &shared);
            buf
        }

        fn trigger_stream_error(&self, err: cpal::StreamError) {
            let mut cb = {
                let mut st = self.state.lock().unwrap();
                st.current_playing_stream
                    .and_then(|seq| st.streams.get_mut(&seq))
                    .and_then(|entry| entry.on_error.take())
            };
            if let Some(ref mut f) = cb {
                f(err);
            }
            let mut st = self.state.lock().unwrap();
            if let Some(seq) = st.current_playing_stream {
                if let Some(entry) = st.streams.get_mut(&seq) {
                    entry.on_error = cb;
                }
            }
        }
    }

    struct MockStreamHandle {
        state: Arc<Mutex<MockHostState>>,
        stream_seq: u64,
    }

    impl OutputStreamHandle for MockStreamHandle {
        fn play(&self) -> Result<(), CoreError> {
            let mut st = self.state.lock().unwrap();
            if let Some(entry) = st.streams.get_mut(&self.stream_seq) {
                entry.played = true;
                st.current_playing_stream = Some(self.stream_seq);
                Ok(())
            } else {
                Err(CoreError::AudioDevice("mock stream missing".into()))
            }
        }
    }

    impl Drop for MockStreamHandle {
        fn drop(&mut self) {
            let mut st = self.state.lock().unwrap();
            st.streams.remove(&self.stream_seq);
            if st.current_playing_stream == Some(self.stream_seq) {
                st.current_playing_stream = None;
            }
        }
    }

    impl OutputHost for MockOutputHost {
        fn list_devices(&self) -> Result<Vec<AudioOutputDevice>, CoreError> {
            let st = self.state.lock().unwrap();
            let default_name = st
                .default_index
                .and_then(|idx| st.devices.get(idx).map(|(n, _)| n.clone()));
            let raw: Vec<(u32, String)> = st
                .devices
                .iter()
                .map(|(name, rate)| (*rate, name.clone()))
                .collect();
            Ok(disambiguate_output_devices(raw, default_name.as_deref())
                .into_iter()
                .map(|(_, info)| info)
                .collect())
        }

        fn default_device_info(&self) -> Option<AudioOutputDevice> {
            self.list_devices()
                .ok()?
                .into_iter()
                .find(|info| info.is_default)
        }

        fn open_stream(
            &self,
            device_id: Option<&str>,
            shared: Arc<SharedAudioState>,
            on_error: StreamErrorCallback,
        ) -> Result<OpenedOutputStream, CoreError> {
            let mut st = self.state.lock().unwrap();
            st.open_attempts += 1;
            if st.fail_next_opens > 0 {
                st.fail_next_opens -= 1;
                return Err(CoreError::AudioDevice(
                    "simulated transient open failure".into(),
                ));
            }
            let default_name = st
                .default_index
                .and_then(|idx| st.devices.get(idx).map(|(n, _)| n.clone()));
            let raw: Vec<(u32, String)> = st
                .devices
                .iter()
                .map(|(name, rate)| (*rate, name.clone()))
                .collect();
            let enumerated = disambiguate_output_devices(raw, default_name.as_deref());

            let (sample_rate, info) = match device_id.filter(|id| !id.is_empty()) {
                Some(target_id) => enumerated
                    .iter()
                    .find(|(_, info)| info.id == target_id)
                    .or_else(|| enumerated.iter().find(|(_, info)| info.name == target_id))
                    .cloned()
                    .ok_or_else(|| {
                        CoreError::AudioDevice(format!(
                            "audio output device not found: {target_id}"
                        ))
                    })?,
                None => enumerated
                    .into_iter()
                    .find(|(_, info)| info.is_default)
                    .ok_or_else(|| {
                        CoreError::AudioDevice("no default audio output device available".into())
                    })?,
            };

            if st.fail_names.contains(&info.name) || st.fail_names.contains(&info.id) {
                return Err(CoreError::AudioDevice(format!(
                    "failed to open mock device {}",
                    info.name
                )));
            }

            let seq = st.next_stream_seq;
            st.next_stream_seq += 1;
            st.streams.insert(
                seq,
                MockStreamEntry {
                    shared,
                    channels: 2,
                    on_error: Some(on_error),
                    played: false,
                },
            );

            Ok(OpenedOutputStream {
                info,
                sample_rate,
                stream: Box::new(MockStreamHandle {
                    state: Arc::clone(&self.state),
                    stream_seq: seq,
                }),
            })
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn set_gain_orders_sequences_ignores_stale_and_recovers_signal_from_mute() {
        let dir = TestTempDir::new("gain_seq").unwrap();
        let frames = 4 * TEST_RATE as usize;
        let url = write_stereo_wav(
            &dir.path().join("tone.wav"),
            TEST_RATE,
            frames,
            0.5,
            0.5,
            1000.0,
        );

        let (backend, shared) = DesktopAudioBackend::new_headless(TEST_RATE).unwrap();
        let mut rx = backend.subscribe();
        let mut events = Vec::new();

        backend
            .send(AudioCommand::SetGain {
                volume: 0.65,
                muted: true,
                seq: 1,
            })
            .await
            .unwrap();
        for _ in 0..100 {
            drain_events(&mut rx, &mut events);
            if events.iter().any(|ev| {
                matches!(
                    ev,
                    AudioEvent::GainApplied {
                        muted: true,
                        seq: 1,
                        ..
                    }
                )
            }) {
                break;
            }
            sleep(Duration::from_millis(1)).await;
        }
        assert!(events.iter().any(|ev| matches!(
            ev,
            AudioEvent::GainApplied { volume, muted: true, seq: 1 } if (*volume - 0.65).abs() < 1e-6
        )));

        backend
            .send(AudioCommand::Load {
                url,
                protocol: StreamProtocol::Progressive,
                start_at_sec: 0.0,
                autoplay: true,
                meta: test_meta(1, 4_000),
            })
            .await
            .unwrap();
        wait_for_primary_ready(&shared).await;

        let muted_pcm = render_exact_frames(&shared, &mut rx, &mut events, TEST_CHUNK_FRAMES).await;
        assert!(muted_pcm.iter().all(|&s| s == 0.0));

        let diag_muted = backend.diagnostics().await;
        assert!(diag_muted.muted);
        assert!((diag_muted.volume - 0.65).abs() < 1e-6);
        assert_eq!(diag_muted.gain_seq, 1);
        assert!(diag_muted.pre_gain_peak > 0.1);
        assert_eq!(diag_muted.post_gain_peak, 0.0);

        backend
            .send(AudioCommand::SetGain {
                volume: 0.80,
                muted: true,
                seq: 5,
            })
            .await
            .unwrap();
        for _ in 0..100 {
            drain_events(&mut rx, &mut events);
            if events
                .iter()
                .any(|ev| matches!(ev, AudioEvent::GainApplied { seq: 5, .. }))
            {
                break;
            }
            sleep(Duration::from_millis(1)).await;
        }

        // Stale out-of-order command (seq 3 < 5) must be ignored.
        backend
            .send(AudioCommand::SetGain {
                volume: 0.10,
                muted: false,
                seq: 3,
            })
            .await
            .unwrap();
        sleep(Duration::from_millis(15)).await;
        drain_events(&mut rx, &mut events);
        assert!(
            !events
                .iter()
                .any(|ev| matches!(ev, AudioEvent::GainApplied { seq: 3, .. }))
        );

        let still_muted_pcm =
            render_exact_frames(&shared, &mut rx, &mut events, TEST_CHUNK_FRAMES).await;
        assert!(still_muted_pcm.iter().all(|&s| s == 0.0));
        let diag_stale = backend.diagnostics().await;
        assert_eq!(diag_stale.gain_seq, 5);
        assert!(diag_stale.muted);
        assert!((diag_stale.volume - 0.80).abs() < 1e-6);

        // Unmuting at 65% with seq 6 immediately restores signal.
        backend
            .send(AudioCommand::SetGain {
                volume: 0.65,
                muted: false,
                seq: 6,
            })
            .await
            .unwrap();
        for _ in 0..100 {
            drain_events(&mut rx, &mut events);
            if events.iter().any(|ev| {
                matches!(
                    ev,
                    AudioEvent::GainApplied {
                        muted: false,
                        seq: 6,
                        ..
                    }
                )
            }) {
                break;
            }
            sleep(Duration::from_millis(1)).await;
        }
        let unmuted_pcm =
            render_exact_frames(&shared, &mut rx, &mut events, TEST_CHUNK_FRAMES).await;
        let peak = unmuted_pcm.iter().map(|s| s.abs()).fold(0.0_f32, f32::max);
        assert!(peak > 0.1, "expected restored PCM after unmute, got {peak}");

        let diag_unmuted = backend.diagnostics().await;
        assert!(!diag_unmuted.muted);
        assert_eq!(diag_unmuted.gain_seq, 6);
        assert!(diag_unmuted.pre_gain_peak > 0.1);
        assert!(diag_unmuted.post_gain_peak > 0.05);
        assert!(diag_unmuted.callbacks_total >= 3);
        assert!(diag_unmuted.frames_rendered >= (3 * TEST_CHUNK_FRAMES) as u64);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn device_switch_failure_preserves_previous_output_and_fixed_device_loss_pauses_without_speaker_fallback()
     {
        let dir = TestTempDir::new("dev_switch").unwrap();
        let url = write_stereo_wav(
            &dir.path().join("tone.wav"),
            TEST_RATE,
            4 * TEST_RATE as usize,
            0.5,
            0.5,
            1000.0,
        );

        let mock = MockOutputHost::new(
            vec![
                ("Built-in Speakers", TEST_RATE),
                ("USB Headphones", TEST_RATE),
                ("USB Headphones", TEST_RATE),
                ("Broken DAC", TEST_RATE),
            ],
            Some(0),
        );
        mock.set_fail_name("Broken DAC", true);

        let config = OutputThreadConfig {
            poll_interval: Duration::from_millis(20),
            retry_delays: [
                Duration::from_millis(10),
                Duration::from_millis(10),
                Duration::from_millis(10),
            ],
        };
        let (backend, shared) = DesktopAudioBackend::new_with_output_host(
            Arc::clone(&mock) as Arc<dyn OutputHost>,
            config,
        )
        .unwrap();
        let mut rx = backend.subscribe();
        let mut events = Vec::new();

        let devices = backend.list_output_devices().await.unwrap();
        assert_eq!(devices.len(), 4);
        assert!(devices.iter().any(|d| d.id == "USB Headphones #1"));
        assert!(devices.iter().any(|d| d.id == "USB Headphones #2"));

        backend
            .send(AudioCommand::SetOutputDevice {
                device_id: Some("USB Headphones #1".into()),
            })
            .await
            .unwrap();

        backend
            .send(AudioCommand::Load {
                url,
                protocol: StreamProtocol::Progressive,
                start_at_sec: 0.0,
                autoplay: true,
                meta: test_meta(1, 4_000),
            })
            .await
            .unwrap();
        wait_for_primary_ready(&shared).await;

        let pcm_before = mock.pump_frames(TEST_CHUNK_FRAMES);
        assert!(pcm_before.iter().any(|&s| s.abs() > 0.1));
        for _ in 0..100 {
            drain_events(&mut rx, &mut events);
            if events.iter().any(|ev| matches!(ev, AudioEvent::Playing)) {
                break;
            }
            sleep(Duration::from_millis(2)).await;
        }
        assert!(events.iter().any(|ev| matches!(ev, AudioEvent::Playing)));

        // Switching to a broken device must return Err and keep USB Headphones #1 alive.
        let err = backend
            .send(AudioCommand::SetOutputDevice {
                device_id: Some("Broken DAC".into()),
            })
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::AudioDevice);

        let diag_after_fail = backend.diagnostics().await;
        assert_eq!(
            diag_after_fail.active_device_id.as_deref(),
            Some("USB Headphones #1")
        );
        assert!(diag_after_fail.output_error.is_some());
        let pcm_still_working = mock.pump_frames(TEST_CHUNK_FRAMES);
        assert!(pcm_still_working.iter().any(|&s| s.abs() > 0.1));

        // Removing the fixed device while speakers still exist must pause and NOT fall back.
        events.clear();
        mock.remove_devices_named("USB Headphones");
        mock.trigger_stream_error(cpal::StreamError::DeviceNotAvailable);

        for _ in 0..200 {
            drain_events(&mut rx, &mut events);
            if events
                .iter()
                .any(|ev| matches!(ev, AudioEvent::DeviceLost { .. }))
            {
                break;
            }
            sleep(Duration::from_millis(5)).await;
        }

        assert!(!shared.playing.load(Ordering::Acquire));
        assert!(events.iter().any(|ev| matches!(ev, AudioEvent::Paused)));
        assert!(events.iter().any(|ev| matches!(
            ev,
            AudioEvent::DeviceLost {
                device_id: Some(id),
                ..
            } if id == "USB Headphones #1"
        )));
        assert!(events.iter().any(|ev| matches!(
            ev,
            AudioEvent::Error {
                code: ErrorCode::AudioDevice,
                ..
            }
        )));

        let diag_lost = backend.diagnostics().await;
        assert!(!diag_lost.available);
        assert_eq!(diag_lost.active_device_id, None);
        assert_eq!(
            diag_lost.requested_device_id.as_deref(),
            Some("USB Headphones #1")
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn system_default_switch_and_sample_rate_change_44100_to_48000_recover_without_restart() {
        let dir = TestTempDir::new("default_rate").unwrap();
        let rate_44 = 44_100_u32;
        let url = write_stereo_wav(
            &dir.path().join("song44.wav"),
            rate_44,
            3 * rate_44 as usize,
            0.5,
            0.5,
            1000.0,
        );

        let mock = MockOutputHost::new(
            vec![("Device 44k", 44_100), ("Device 48k", 48_000)],
            Some(0),
        );
        let config = OutputThreadConfig {
            poll_interval: Duration::from_millis(20),
            retry_delays: [
                Duration::from_millis(10),
                Duration::from_millis(10),
                Duration::from_millis(10),
            ],
        };
        let (backend, shared) = DesktopAudioBackend::new_with_output_host(
            Arc::clone(&mock) as Arc<dyn OutputHost>,
            config,
        )
        .unwrap();
        let mut rx = backend.subscribe();
        let mut events = Vec::new();

        // Wait for initial 44.1 kHz default output stream to finish opening and start playing.
        for _ in 0..500 {
            let diag = backend.diagnostics().await;
            if diag.available && diag.output_rate == 44_100 {
                break;
            }
            sleep(Duration::from_millis(2)).await;
        }
        let diag_init = backend.diagnostics().await;
        assert!(diag_init.available);
        assert_eq!(diag_init.output_rate, 44_100);

        backend
            .send(AudioCommand::Load {
                url,
                protocol: StreamProtocol::Progressive,
                start_at_sec: 0.0,
                autoplay: true,
                meta: test_meta(1, 3_000),
            })
            .await
            .unwrap();
        wait_for_primary_ready(&shared).await;

        for _ in 0..20 {
            let pcm = mock.pump_frames(882);
            assert!(pcm.iter().any(|&s| s.abs() > 0.05));
        }
        for _ in 0..100 {
            drain_events(&mut rx, &mut events);
            if events.iter().any(|ev| matches!(ev, AudioEvent::Playing)) {
                break;
            }
            sleep(Duration::from_millis(2)).await;
        }
        assert!(events.iter().any(|ev| matches!(ev, AudioEvent::Playing)));

        // Change OS default to 48 kHz while Device 44k is still connected.
        mock.set_default_index(Some(1));
        for _ in 0..200 {
            drain_events(&mut rx, &mut events);
            if events.iter().any(|ev| {
                matches!(
                    ev,
                    AudioEvent::OutputChanged {
                        requested_id: None,
                        active_id: Some(id),
                        reason: Some(r),
                        ..
                    } if id == "Device 48k" && r == "system_default_changed"
                )
            }) {
                break;
            }
            sleep(Duration::from_millis(5)).await;
        }

        let diag_switched = backend.diagnostics().await;
        assert_eq!(diag_switched.output_rate, 48_000);
        assert_eq!(
            diag_switched.active_device_id.as_deref(),
            Some("Device 48k")
        );
        assert!(shared.playing.load(Ordering::Acquire));
        assert!(events.iter().any(|ev| matches!(
            ev,
            AudioEvent::OutputChanged {
                requested_id: None,
                active_id: Some(id),
                fallback_to_default: false,
                reason: Some(r),
                ..
            } if id == "Device 48k" && r == "system_default_changed"
        )));

        // Continue pumping at 48 kHz until Ended without restart.
        let mut saw_pcm_48k = false;
        for _ in 0..300 {
            if !shared.playing.load(Ordering::Acquire) && shared.lock_dsp().primary.is_none() {
                break;
            }
            wait_for_decoder_chunk(&shared, 960).await;
            let pcm = mock.pump_frames(960);
            if pcm.iter().any(|&s| s.abs() > 0.05) {
                saw_pcm_48k = true;
            }
            sleep(Duration::from_millis(1)).await;
        }
        assert!(saw_pcm_48k);
        wait_for_ended_event(&mut rx, &mut events).await;
        assert!(events.iter().any(|ev| matches!(ev, AudioEvent::Ended)));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stale_decoder_error_from_cancelled_load_never_stops_new_track() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                read_http_request_head(&mut stream);
                std::thread::sleep(Duration::from_millis(80));
                let _ = std::io::Write::write_all(
                    &mut stream,
                    b"HTTP/1.1 404 Not Found\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
                );
                let _ = std::io::Write::flush(&mut stream);
                let _ = stream.shutdown(std::net::Shutdown::Write);
            }
        });

        let dir = TestTempDir::new("stale_err").unwrap();
        let valid_url = write_stereo_wav(
            &dir.path().join("valid.wav"),
            TEST_RATE,
            TEST_RATE as usize,
            0.5,
            0.5,
            1000.0,
        );

        let (backend, shared) = DesktopAudioBackend::new_headless_with_loopback(TEST_RATE).unwrap();
        let mut rx = backend.subscribe();
        let mut events = Vec::new();

        backend
            .send(AudioCommand::Load {
                url: format!("http://{addr}/slow-404.wav"),
                protocol: StreamProtocol::Progressive,
                start_at_sec: 0.0,
                autoplay: true,
                meta: test_meta(1, 2_000),
            })
            .await
            .unwrap();
        sleep(Duration::from_millis(15)).await;

        backend
            .send(AudioCommand::Load {
                url: valid_url,
                protocol: StreamProtocol::Progressive,
                start_at_sec: 0.0,
                autoplay: true,
                meta: test_meta(2, 1_000),
            })
            .await
            .unwrap();
        wait_for_primary_track(&shared, 2).await;

        // Wait past Track 1's delayed HTTP 404 failure.
        sleep(Duration::from_millis(120)).await;
        drain_events(&mut rx, &mut events);

        assert!(shared.playing.load(Ordering::Acquire));
        assert!(
            !events
                .iter()
                .any(|ev| matches!(ev, AudioEvent::Error { .. }))
        );

        let rendered =
            render_until_ended(&shared, &mut rx, &mut events, 2 * TEST_RATE as usize).await;
        assert!(rendered.iter().any(|&s| s.abs() > 0.1));
        assert!(
            !events
                .iter()
                .any(|ev| matches!(ev, AudioEvent::Error { .. }))
        );
        assert_eq!(
            events
                .iter()
                .filter(|ev| matches!(ev, AudioEvent::Ended))
                .count(),
            1
        );

        let _ = server.join();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn repeat_one_and_replay_after_ended_work_for_three_consecutive_repeats_at_0s_and_4s() {
        let dir = TestTempDir::new("repeat_three").unwrap();
        let frames = 2 * TEST_RATE as usize;
        let url = write_stereo_wav(
            &dir.path().join("rep.wav"),
            TEST_RATE,
            frames,
            0.5,
            0.5,
            1000.0,
        );

        for crossfade_sec in [0.0_f32, 4.0_f32] {
            let (backend, shared) = DesktopAudioBackend::new_headless(TEST_RATE).unwrap();
            let mut rx = backend.subscribe();
            let mut events = Vec::new();

            backend
                .send(AudioCommand::SetCrossfade {
                    seconds: crossfade_sec,
                })
                .await
                .unwrap();

            backend
                .send(AudioCommand::Load {
                    url: url.clone(),
                    protocol: StreamProtocol::Progressive,
                    start_at_sec: 0.0,
                    autoplay: true,
                    meta: test_meta(1, 2_000),
                })
                .await
                .unwrap();
            wait_for_primary_ready(&shared).await;
            let first =
                render_until_ended(&shared, &mut rx, &mut events, 3 * TEST_RATE as usize).await;
            assert!(first.iter().any(|&s| s.abs() > 0.1));
            assert_eq!(
                events
                    .iter()
                    .filter(|ev| matches!(ev, AudioEvent::Ended))
                    .count(),
                1
            );

            // Seek + Play after Ended without a new Load must be clean and not double-emit Ended.
            backend
                .send(AudioCommand::Seek { position_sec: 0.0 })
                .await
                .unwrap();
            backend.send(AudioCommand::Play).await.unwrap();
            sleep(Duration::from_millis(15)).await;
            drain_events(&mut rx, &mut events);
            assert!(!shared.playing.load(Ordering::Acquire));
            assert_eq!(
                events
                    .iter()
                    .filter(|ev| matches!(ev, AudioEvent::Ended))
                    .count(),
                1
            );

            // Three consecutive Load replays after Ended.
            for repeat in 1..=3 {
                let prev_ended = events
                    .iter()
                    .filter(|ev| matches!(ev, AudioEvent::Ended))
                    .count();
                backend
                    .send(AudioCommand::Load {
                        url: url.clone(),
                        protocol: StreamProtocol::Progressive,
                        start_at_sec: 0.0,
                        autoplay: true,
                        meta: test_meta(1, 2_000),
                    })
                    .await
                    .unwrap();
                wait_for_primary_ready(&shared).await;
                let mut replay_events = Vec::new();
                let pcm = render_until_ended(
                    &shared,
                    &mut rx,
                    &mut replay_events,
                    3 * TEST_RATE as usize,
                )
                .await;
                events.extend(replay_events);
                assert!(
                    pcm.iter().any(|&s| s.abs() > 0.1),
                    "crossfade {crossfade_sec}s repeat {repeat} produced silence"
                );
                let now_ended = events
                    .iter()
                    .filter(|ev| matches!(ev, AudioEvent::Ended))
                    .count();
                assert_eq!(
                    now_ended,
                    prev_ended + 1,
                    "crossfade {crossfade_sec}s repeat {repeat} must emit Ended"
                );
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn progressive_stream_cancels_promptly_without_reading_entire_body() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let bytes_sent = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let disconnected = Arc::new(AtomicBool::new(false));
        let bytes_sent_srv = Arc::clone(&bytes_sent);
        let disconnected_srv = Arc::clone(&disconnected);

        let server = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                read_http_request_head(&mut stream);
                let header =
                    b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 10485760\r\nContent-Type: audio/wav\r\n\r\n";
                if std::io::Write::write_all(&mut stream, header).is_err() {
                    disconnected_srv.store(true, Ordering::Release);
                    return;
                }
                let chunk = [0_u8; 4096];
                for _ in 0..2560 {
                    if std::io::Write::write_all(&mut stream, &chunk).is_err() {
                        disconnected_srv.store(true, Ordering::Release);
                        return;
                    }
                    bytes_sent_srv.fetch_add(chunk.len(), Ordering::Release);
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        });

        let (backend, _shared) =
            DesktopAudioBackend::new_headless_with_loopback(TEST_RATE).unwrap();
        backend
            .send(AudioCommand::Load {
                url: format!("http://{addr}/slow-10mb.wav"),
                protocol: StreamProtocol::Progressive,
                start_at_sec: 0.0,
                autoplay: true,
                meta: test_meta(1, 60_000),
            })
            .await
            .unwrap();

        for _ in 0..200 {
            if bytes_sent.load(Ordering::Acquire) > 0 {
                break;
            }
            sleep(Duration::from_millis(5)).await;
        }
        assert!(bytes_sent.load(Ordering::Acquire) > 0);

        let t0 = Instant::now();
        backend.send(AudioCommand::Stop).await.unwrap();

        for _ in 0..200 {
            if disconnected.load(Ordering::Acquire) {
                break;
            }
            sleep(Duration::from_millis(5)).await;
        }
        let elapsed = t0.elapsed();
        assert!(
            disconnected.load(Ordering::Acquire),
            "server connection was not closed promptly on cancel"
        );
        assert!(
            elapsed < Duration::from_millis(500),
            "cancel took too long: {elapsed:?}"
        );
        assert!(
            bytes_sent.load(Ordering::Acquire) < 512 * 1024,
            "stream read too much data before cancelling: {} bytes",
            bytes_sent.load(Ordering::Acquire)
        );
        let _ = server.join();

        // Also verify that MAX_CONCURRENT_STREAMS bounds concurrent HTTP stream fetches.
        let conc_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let conc_addr = conc_listener.local_addr().unwrap();
        let active_reqs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let max_active_reqs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let active_srv = Arc::clone(&active_reqs);
        let max_srv = Arc::clone(&max_active_reqs);

        let conc_server = std::thread::spawn(move || {
            let mut workers = Vec::new();
            for _ in 0..5 {
                if let Ok((mut stream, _)) = conc_listener.accept() {
                    let act = Arc::clone(&active_srv);
                    let max = Arc::clone(&max_srv);
                    workers.push(std::thread::spawn(move || {
                        let cur = act.fetch_add(1, Ordering::AcqRel) + 1;
                        max.fetch_max(cur, Ordering::AcqRel);
                        read_http_request_head(&mut stream);
                        std::thread::sleep(Duration::from_millis(50));
                        let _ = std::io::Write::write_all(
                            &mut stream,
                            b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 4\r\n\r\nRIFF",
                        );
                        let _ = std::io::Write::flush(&mut stream);
                        let _ = stream.shutdown(std::net::Shutdown::Write);
                        act.fetch_sub(1, Ordering::AcqRel);
                    }));
                }
            }
            for w in workers {
                let _ = w.join();
            }
        });

        let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_STREAMS));
        let client = reqwest::Client::new();
        let (decode_err_tx, _decode_err_rx) = mpsc::channel(8);
        let (ev_tx, _) = broadcast::channel(8);
        let shared_dummy = Arc::new(SharedAudioState::new(TEST_RATE, true));
        let mut handles = Vec::new();
        for i in 0..5 {
            let (cancel, _tx) = CancelSignal::new();
            let target = DecodeTarget {
                load_generation: 1,
                deck_id: i + 1,
                cancel,
                shared: Arc::clone(&shared_dummy),
                event_tx: ev_tx.clone(),
                decode_err_tx: decode_err_tx.clone(),
                stream_semaphore: Arc::clone(&sem),
                allow_test_loopback: true,
            };
            let http = client.clone();
            let url = format!("http://{conc_addr}/item-{i}.wav");
            handles.push(tokio::spawn(async move {
                fetch_bytes_cancellable(&http, &url, 1024, &target).await
            }));
        }
        for h in handles {
            let res = h.await.unwrap().unwrap().unwrap();
            assert_eq!(res, b"RIFF");
        }
        let _ = conc_server.join();
        assert!(
            max_active_reqs.load(Ordering::Acquire) <= MAX_CONCURRENT_STREAMS,
            "exceeded MAX_CONCURRENT_STREAMS: {}",
            max_active_reqs.load(Ordering::Acquire)
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn output_stream_recovery_retries_bounded_and_one_attempt_at_a_time() {
        let dir = TestTempDir::new("stream_recover").unwrap();
        let url = write_stereo_wav(
            &dir.path().join("rec.wav"),
            TEST_RATE,
            4 * TEST_RATE as usize,
            0.5,
            0.5,
            1000.0,
        );

        let mock = MockOutputHost::new(vec![("Speakers", TEST_RATE)], Some(0));
        let config = OutputThreadConfig {
            poll_interval: Duration::from_secs(5),
            retry_delays: [
                Duration::from_millis(10),
                Duration::from_millis(15),
                Duration::from_millis(20),
            ],
        };
        let (backend, shared) = DesktopAudioBackend::new_with_output_host(
            Arc::clone(&mock) as Arc<dyn OutputHost>,
            config,
        )
        .unwrap();
        let mut rx = backend.subscribe();
        let mut events = Vec::new();

        for _ in 0..100 {
            if backend.diagnostics().await.available {
                break;
            }
            sleep(Duration::from_millis(2)).await;
        }
        assert_eq!(mock.open_attempts(), 1);

        backend
            .send(AudioCommand::Load {
                url,
                protocol: StreamProtocol::Progressive,
                start_at_sec: 0.0,
                autoplay: true,
                meta: test_meta(1, 4_000),
            })
            .await
            .unwrap();
        wait_for_primary_ready(&shared).await;
        let _ = mock.pump_frames(TEST_CHUNK_FRAMES);

        // Fail first 2 recovery opens; 3rd succeeds. Two rapid errors coalesce into one attempt cycle.
        mock.set_fail_next_opens(2);
        mock.trigger_stream_error(cpal::StreamError::BackendSpecific {
            err: cpal::BackendSpecificError {
                description: "glitch 1".into(),
            },
        });
        mock.trigger_stream_error(cpal::StreamError::BackendSpecific {
            err: cpal::BackendSpecificError {
                description: "glitch 2".into(),
            },
        });

        for _ in 0..200 {
            drain_events(&mut rx, &mut events);
            if events.iter().any(|ev| {
                matches!(
                    ev,
                    AudioEvent::OutputChanged {
                        reason: Some(r),
                        ..
                    } if r == "stream_recovered"
                )
            }) {
                break;
            }
            sleep(Duration::from_millis(5)).await;
        }

        assert_eq!(mock.open_attempts(), 4);
        assert!(shared.playing.load(Ordering::Acquire));
        let diag_ok = backend.diagnostics().await;
        assert!(diag_ok.available);
        assert!(diag_ok.output_error.is_none());
        let resumed_pcm = mock.pump_frames(TEST_CHUNK_FRAMES);
        assert!(resumed_pcm.iter().any(|&s| s.abs() > 0.1));

        // Exhausting all 3 bounded attempts stops cleanly and emits DeviceLost.
        events.clear();
        mock.set_fail_next_opens(10);
        mock.trigger_stream_error(cpal::StreamError::DeviceNotAvailable);
        for _ in 0..200 {
            drain_events(&mut rx, &mut events);
            if events
                .iter()
                .any(|ev| matches!(ev, AudioEvent::DeviceLost { .. }))
            {
                break;
            }
            sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(mock.open_attempts(), 4 + MAX_RECOVERY_ATTEMPTS);
        assert!(!shared.playing.load(Ordering::Acquire));
        assert!(events.iter().any(|ev| matches!(ev, AudioEvent::Paused)));
        assert!(
            events
                .iter()
                .any(|ev| matches!(ev, AudioEvent::DeviceLost { .. }))
        );
        assert!(events.iter().any(|ev| matches!(
            ev,
            AudioEvent::Error {
                code: ErrorCode::AudioDevice,
                ..
            }
        )));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fetch_bytes_cancellable_retries_stale_pooled_connection() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            if let Ok((mut stream1, _)) = listener.accept() {
                read_http_request_head(&mut stream1);
                // Omit Connection: close so reqwest caches this socket in the keep-alive pool,
                // then close immediately to trigger a stale-pool race on sequential requests.
                let _ = std::io::Write::write_all(
                    &mut stream1,
                    b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nRIFF",
                );
                let _ = std::io::Write::flush(&mut stream1);
                drop(stream1);
            }
            if let Ok((mut stream2, _)) = listener.accept() {
                read_http_request_head(&mut stream2);
                let _ = std::io::Write::write_all(
                    &mut stream2,
                    b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 4\r\n\r\nWAVE",
                );
                let _ = std::io::Write::flush(&mut stream2);
                let _ = stream2.shutdown(std::net::Shutdown::Write);
            }
        });

        let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_STREAMS));
        let client = reqwest::Client::new();
        let (decode_err_tx, _decode_err_rx) = mpsc::channel(8);
        let (ev_tx, _) = broadcast::channel(8);
        let shared_dummy = Arc::new(SharedAudioState::new(TEST_RATE, true));

        let (cancel1, _tx1) = CancelSignal::new();
        let target1 = DecodeTarget {
            load_generation: 1,
            deck_id: 1,
            cancel: cancel1,
            shared: Arc::clone(&shared_dummy),
            event_tx: ev_tx.clone(),
            decode_err_tx: decode_err_tx.clone(),
            stream_semaphore: Arc::clone(&sem),
            allow_test_loopback: true,
        };
        let first =
            fetch_bytes_cancellable(&client, &format!("http://{addr}/one.wav"), 1024, &target1)
                .await
                .unwrap()
                .unwrap();
        assert_eq!(first, b"RIFF");

        // Give the server worker a brief moment to drop stream1 while idle in the client pool.
        sleep(Duration::from_millis(20)).await;

        let (cancel2, _tx2) = CancelSignal::new();
        let target2 = DecodeTarget {
            load_generation: 1,
            deck_id: 2,
            cancel: cancel2,
            shared: Arc::clone(&shared_dummy),
            event_tx: ev_tx,
            decode_err_tx,
            stream_semaphore: sem,
            allow_test_loopback: true,
        };
        let second =
            fetch_bytes_cancellable(&client, &format!("http://{addr}/two.wav"), 1024, &target2)
                .await
                .unwrap()
                .unwrap();
        assert_eq!(second, b"WAVE");
        let _ = server.join();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn mock_pump_frames_does_not_drop_audio_under_decoder_ring_contention() {
        let dir = TestTempDir::new("pump_contention").unwrap();
        let rate_44 = 44_100_u32;
        let url = write_stereo_wav(
            &dir.path().join("long44.wav"),
            rate_44,
            4 * rate_44 as usize,
            0.5,
            0.5,
            1000.0,
        );
        let mock = MockOutputHost::new(vec![("Device 44k", 44_100)], Some(0));
        let (backend, shared) = DesktopAudioBackend::new_with_output_host(
            Arc::clone(&mock) as Arc<dyn OutputHost>,
            OutputThreadConfig::default(),
        )
        .unwrap();

        for _ in 0..500 {
            let diag = backend.diagnostics().await;
            if diag.available && diag.output_rate == 44_100 {
                break;
            }
            sleep(Duration::from_millis(2)).await;
        }
        assert!(backend.diagnostics().await.available);

        backend
            .send(AudioCommand::Load {
                url,
                protocol: StreamProtocol::Progressive,
                start_at_sec: 0.0,
                autoplay: true,
                meta: test_meta(1, 4_000),
            })
            .await
            .unwrap();
        wait_for_primary_ready(&shared).await;

        for idx in 0..40 {
            let pcm = mock.pump_frames(882);
            assert!(
                pcm.iter().any(|&s| s.abs() > 0.05),
                "pump chunk {idx} unexpectedly silent under decoder ring contention"
            );
        }
    }
}
