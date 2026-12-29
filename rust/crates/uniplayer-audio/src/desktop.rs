//! Desktop native audio backend built on `symphonia` decoding and `cpal` stereo output.
//!
//! Compiled only when the `desktop-audio` Cargo feature is enabled so mobile targets (Android and
//! iOS) never pull in `cpal` or `symphonia`. The `cpal::Stream` lives on a dedicated OS thread so
//! [`DesktopAudioBackend`] stays `Send + Sync` across Windows, macOS, and Linux.

use std::collections::VecDeque;
use std::fs::File;
use std::io::Cursor;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc as std_mpsc};
use std::thread;
use std::time::Duration;

use async_trait::async_trait;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Device, FromSample, Sample, SampleFormat, Stream, StreamConfig};
use serde::{Deserialize, Serialize};
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{CODEC_TYPE_NULL, DecoderOptions};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::{FormatOptions, SeekMode, SeekTo};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use symphonia::core::units::Time;
use tokio::sync::{Notify, broadcast, mpsc};
use uniplayer_core::{AudioBackend, AudioCommand, AudioEvent, AudioTrackMeta, CoreError};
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

/// Maximum number of HTTP redirects followed for remote audio fetches.
const MAX_REDIRECTS: usize = 10;

/// Allowed lowercase file extensions for `file://` progressive audio playback.
const ALLOWED_AUDIO_EXTENSIONS: &[&str] = &["mp3", "m4a", "aac", "flac", "ogg", "opus", "wav"];

/// Metadata describing an available desktop audio output device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioOutputDevice {
    /// Device identifier accepted by [`AudioCommand::SetOutputDevice`].
    pub id: String,
    /// Human-readable device name reported by the OS.
    pub name: String,
    /// `true` when this device is currently the system default output.
    pub is_default: bool,
}

/// Enumerates all audio output devices visible to `cpal` on the current host.
pub fn list_output_devices() -> Result<Vec<AudioOutputDevice>, CoreError> {
    let host = cpal::default_host();
    let default_name = host
        .default_output_device()
        .and_then(|device| device.name().ok());
    let devices = host
        .output_devices()
        .map_err(|err| CoreError::Unavailable(format!("failed to list audio devices: {err}")))?;

    let mut out = Vec::new();
    for device in devices {
        if let Ok(name) = device.name() {
            let is_default = default_name.as_deref() == Some(name.as_str());
            out.push(AudioOutputDevice {
                id: name.clone(),
                name,
                is_default,
            });
        }
    }
    Ok(out)
}

/// Desktop [`AudioBackend`] powered by `symphonia` (HLS + progressive decoding) and `cpal` output.
#[derive(Debug, Clone)]
pub struct DesktopAudioBackend {
    cmd_tx: mpsc::Sender<AudioCommand>,
    event_tx: broadcast::Sender<AudioEvent>,
    generation: Arc<AtomicU64>,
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

        let (cmd_tx, cmd_rx) = mpsc::channel(COMMAND_CAPACITY);
        let (event_tx, _) = broadcast::channel(EVENT_CAPACITY);
        let (device_tx, device_rx) = std_mpsc::channel();
        let generation = Arc::new(AtomicU64::new(0));

        let shared = Arc::new(SharedAudioState::new(48_000));
        let output_shared = Arc::clone(&shared);

        thread::Builder::new()
            .name("uniplayer-cpal-output".into())
            .spawn(move || run_output_thread(output_shared, device_rx))
            .map_err(|err| {
                CoreError::Unavailable(format!("failed to spawn audio output thread: {err}"))
            })?;

        let coordinator = Coordinator {
            http,
            cmd_rx,
            event_tx: event_tx.clone(),
            generation: Arc::clone(&generation),
            next_deck_id: Arc::new(AtomicU64::new(1)),
            shared,
            device_tx,
            current_load: None,
            prepared_load: None,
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
        })
    }

    /// Returns the monotonic generation counter bumped on every `Load`, `Seek`, or `Stop` command.
    #[must_use]
    pub fn current_generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    #[cfg(test)]
    fn new_headless(sample_rate: u32) -> Result<(Self, Arc<SharedAudioState>), CoreError> {
        let http = reqwest::Client::builder()
            .user_agent("UniPlayer-Test/4.0")
            .build()
            .map_err(|err| CoreError::Other(format!("failed to build HTTP client: {err}")))?;

        let (cmd_tx, cmd_rx) = mpsc::channel(COMMAND_CAPACITY);
        let (event_tx, _) = broadcast::channel(EVENT_CAPACITY);
        let (device_tx, _device_rx) = std_mpsc::channel();
        let generation = Arc::new(AtomicU64::new(0));
        let shared = Arc::new(SharedAudioState::new(sample_rate.max(8_000)));

        let coordinator = Coordinator {
            http,
            cmd_rx,
            event_tx: event_tx.clone(),
            generation: Arc::clone(&generation),
            next_deck_id: Arc::new(AtomicU64::new(1)),
            shared: Arc::clone(&shared),
            device_tx,
            current_load: None,
            prepared_load: None,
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
            },
            shared,
        ))
    }
}

#[async_trait]
impl AudioBackend for DesktopAudioBackend {
    async fn send(&self, cmd: AudioCommand) -> Result<(), CoreError> {
        self.cmd_tx
            .send(cmd)
            .await
            .map_err(|_| CoreError::Unavailable("desktop audio backend has stopped".into()))
    }

    fn subscribe(&self) -> broadcast::Receiver<AudioEvent> {
        self.event_tx.subscribe()
    }

    fn backend_name(&self) -> &'static str {
        "desktop-symphonia-cpal"
    }
}

enum OutputThreadCmd {
    SetDevice(Option<String>),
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
        let ratio = f64::from(clamped) / f64::from(self.output_rate);
        self.base_frames = (self.base_frames as f64 * ratio).round() as u64;
        self.rendered_frames = (self.rendered_frames as f64 * ratio).round() as u64;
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

struct SharedAudioState {
    playing: AtomicBool,
    output_rate: AtomicU64,
    state_notify: Arc<Notify>,
    dsp: Mutex<DspState>,
}

impl SharedAudioState {
    fn new(initial_rate: u32) -> Self {
        let rate = initial_rate.max(8_000);
        Self {
            playing: AtomicBool::new(false),
            output_rate: AtomicU64::new(u64::from(rate)),
            state_notify: Arc::new(Notify::new()),
            dsp: Mutex::new(DspState::new(rate)),
        }
    }

    fn lock_dsp(&self) -> std::sync::MutexGuard<'_, DspState> {
        self.dsp
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

struct Coordinator {
    http: reqwest::Client,
    cmd_rx: mpsc::Receiver<AudioCommand>,
    event_tx: broadcast::Sender<AudioEvent>,
    generation: Arc<AtomicU64>,
    next_deck_id: Arc<AtomicU64>,
    shared: Arc<SharedAudioState>,
    device_tx: std_mpsc::Sender<OutputThreadCmd>,
    current_load: Option<LoadedTrack>,
    prepared_load: Option<PreparedTrack>,
}

#[derive(Clone)]
struct DecodeTarget {
    deck_id: u64,
    cancel: Arc<AtomicBool>,
    shared: Arc<SharedAudioState>,
    event_tx: broadcast::Sender<AudioEvent>,
}

impl Coordinator {
    async fn run(mut self) {
        let mut fft_tick = tokio::time::interval(Duration::from_millis(FFT_INTERVAL_MS));
        let mut time_tick = tokio::time::interval(Duration::from_millis(TIME_INTERVAL_MS));
        fft_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        time_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                cmd = self.cmd_rx.recv() => {
                    match cmd {
                        Some(command) => self.handle_command(command).await,
                        None => break,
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

        self.generation.fetch_add(1, Ordering::SeqCst);
        self.shared.playing.store(false, Ordering::Release);
        self.shared.lock_dsp().cancel_all();
        let _ = self.device_tx.send(OutputThreadCmd::Shutdown);
    }

    fn flush_playback_notifications(&mut self) {
        let (pending_transition, pending_ended) = {
            let mut dsp = self.shared.lock_dsp();
            dsp.retired.clear();
            (
                dsp.pending_transition.take(),
                std::mem::take(&mut dsp.pending_ended),
            )
        };

        if let Some(notice) = pending_transition {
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
        }

        if pending_ended {
            self.current_load = None;
            let _ = self.event_tx.send(AudioEvent::Ended);
        }
    }

    async fn handle_command(&mut self, cmd: AudioCommand) {
        match cmd {
            AudioCommand::Load {
                url,
                protocol,
                start_at_sec,
                autoplay,
                meta,
            } => {
                self.generation.fetch_add(1, Ordering::SeqCst);
                self.prepared_load = None;
                let loaded = LoadedTrack {
                    url,
                    protocol,
                    meta,
                };
                self.current_load = Some(loaded.clone());
                self.shared.lock_dsp().normalizer.reset();
                self.start_primary_decode(loaded, start_at_sec.max(0.0), autoplay);
            }
            AudioCommand::Play => {
                self.flush_playback_notifications();
                if self.current_load.is_some() {
                    self.shared.playing.store(true, Ordering::Release);
                    let _ = self.event_tx.send(AudioEvent::Playing);
                }
            }
            AudioCommand::Pause => {
                self.flush_playback_notifications();
                self.shared.playing.store(false, Ordering::Release);
                let _ = self.event_tx.send(AudioEvent::Paused);
            }
            AudioCommand::Stop => {
                self.generation.fetch_add(1, Ordering::SeqCst);
                self.current_load = None;
                self.prepared_load = None;
                self.shared.playing.store(false, Ordering::Release);
                self.shared.lock_dsp().cancel_all();
                let _ = self.event_tx.send(AudioEvent::Stopped);
            }
            AudioCommand::Seek { position_sec } => {
                self.flush_playback_notifications();
                if let Some(loaded) = self.current_load.clone() {
                    self.generation.fetch_add(1, Ordering::SeqCst);
                    let was_playing = self.shared.playing.load(Ordering::Acquire);
                    self.prepared_load = None;
                    self.start_primary_decode(loaded, position_sec.max(0.0), was_playing);
                }
            }
            AudioCommand::SetVolume { volume } => {
                self.shared.lock_dsp().crossfade.set_volume(volume);
            }
            AudioCommand::SetMuted { muted } => {
                self.shared.lock_dsp().crossfade.set_muted(muted);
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
                self.prepared_load = None;
                {
                    let mut dsp = self.shared.lock_dsp();
                    dsp.cancel_prepared();
                    dsp.cancel_outgoing();
                    dsp.crossfade.cancel_fade();
                }
                let _ = self.device_tx.send(OutputThreadCmd::SetDevice(device_id));
            }
            AudioCommand::Prefetch {
                url,
                protocol,
                meta,
                transition_id,
            } => {
                self.flush_playback_notifications();
                self.prepared_load = None;
                self.shared.lock_dsp().cancel_prepared();
                if !url.is_empty() {
                    self.start_prepared_decode(url, protocol, meta, transition_id);
                }
            }
            AudioCommand::UpdateMetadata(_) => {
                // Desktop OS media integration updates are handled by the shell layer.
            }
        }
    }

    fn start_primary_decode(&mut self, loaded: LoadedTrack, start_at_sec: f64, autoplay: bool) {
        self.shared.playing.store(false, Ordering::Release);
        let deck_id = self.next_deck_id.fetch_add(1, Ordering::SeqCst);
        let cancel = Arc::new(AtomicBool::new(false));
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
                Arc::clone(&cancel),
                start_at_sec,
                rate,
            ));
        }

        let _ = self.event_tx.send(AudioEvent::Loading);
        if autoplay {
            self.shared.playing.store(true, Ordering::Release);
            let _ = self.event_tx.send(AudioEvent::Playing);
        } else {
            let _ = self.event_tx.send(AudioEvent::Paused);
        }

        self.spawn_deck_decode(loaded, start_at_sec, deck_id, cancel);
    }

    fn start_prepared_decode(
        &mut self,
        url: String,
        protocol: StreamProtocol,
        meta: Option<AudioTrackMeta>,
        transition_id: Option<u64>,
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
        let cancel = Arc::new(AtomicBool::new(false));
        let deck_meta = DeckMeta {
            track_id: resolved_meta.id,
            duration_ms: resolved_meta.duration_ms,
            transition_id,
        };

        {
            let mut dsp = self.shared.lock_dsp();
            let rate = dsp.output_rate;
            dsp.prepared = Some(DeckBuffer::new(
                deck_id,
                deck_meta,
                Arc::clone(&cancel),
                0.0,
                rate,
            ));
        }

        self.prepared_load = Some(PreparedTrack {
            loaded: loaded.clone(),
            deck_id,
        });
        self.spawn_deck_decode(loaded, 0.0, deck_id, cancel);
    }

    fn spawn_deck_decode(
        &self,
        loaded: LoadedTrack,
        start_at_sec: f64,
        deck_id: u64,
        cancel: Arc<AtomicBool>,
    ) {
        let http = self.http.clone();
        let target = DecodeTarget {
            deck_id,
            cancel,
            shared: Arc::clone(&self.shared),
            event_tx: self.event_tx.clone(),
        };

        tokio::spawn(async move {
            let result = match loaded.protocol {
                StreamProtocol::Hls => stream_hls(http, loaded, start_at_sec, &target).await,
                StreamProtocol::Progressive => {
                    stream_progressive(http, loaded, start_at_sec, &target).await
                }
            };

            if target.cancel.load(Ordering::Acquire) {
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
                    let was_primary = {
                        let mut dsp = target.shared.lock_dsp();
                        let is_primary = dsp.is_primary(target.deck_id);
                        if let Some(deck) = dsp.find_deck_mut(target.deck_id) {
                            deck.decode_failed = true;
                            deck.decode_finished = true;
                        }
                        is_primary
                    };
                    if was_primary {
                        target.shared.playing.store(false, Ordering::Release);
                        let _ = target.event_tx.send(AudioEvent::Error { code, message });
                    }
                }
            }
        });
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

async fn read_bounded_bytes(
    mut res: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, (ErrorCode, String)> {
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
    while let Some(chunk) = res
        .chunk()
        .await
        .map_err(|err| (ErrorCode::Offline, format!("stream read failed: {err}")))?
    {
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
    Ok(out)
}

async fn fetch_and_parse_hls(
    http: &reqwest::Client,
    url: &str,
) -> Result<HlsPlaylist, (ErrorCode, String)> {
    let validated = validate_remote_audio_url(url)
        .map_err(|msg| (ErrorCode::Unavailable, format!("blocked HLS URL: {msg}")))?;
    let res = http
        .get(validated.clone())
        .send()
        .await
        .map_err(|err| (ErrorCode::Offline, format!("HLS fetch failed: {err}")))?
        .error_for_status()
        .map_err(|err| (ErrorCode::Unavailable, format!("HLS HTTP error: {err}")))?;
    let bytes = read_bounded_bytes(res, MAX_PLAYLIST_BYTES).await?;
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
    Ok(playlist)
}

async fn fetch_bytes(
    http: &reqwest::Client,
    url: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, (ErrorCode, String)> {
    let validated = validate_remote_audio_url(url)
        .map_err(|msg| (ErrorCode::Unavailable, format!("blocked stream URL: {msg}")))?;
    let res = http
        .get(validated)
        .send()
        .await
        .map_err(|err| (ErrorCode::Offline, format!("stream fetch failed: {err}")))?
        .error_for_status()
        .map_err(|err| (ErrorCode::Unavailable, format!("stream HTTP error: {err}")))?;
    read_bounded_bytes(res, max_bytes).await
}

async fn stream_hls(
    http: reqwest::Client,
    loaded: LoadedTrack,
    start_at_sec: f64,
    target: &DecodeTarget,
) -> Result<(), (ErrorCode, String)> {
    let playlist = fetch_and_parse_hls(&http, &loaded.url).await?;
    if target.cancel.load(Ordering::Acquire) {
        return Ok(());
    }

    let media = match playlist {
        HlsPlaylist::Media(media) => media,
        HlsPlaylist::Master(variants) => {
            let best = best_variant(&variants).ok_or_else(|| {
                (
                    ErrorCode::Unavailable,
                    "HLS master playlist has no variants".into(),
                )
            })?;
            match fetch_and_parse_hls(&http, &best.uri).await? {
                HlsPlaylist::Media(media) => media,
                HlsPlaylist::Master(_) => {
                    return Err((
                        ErrorCode::ApiChanged,
                        "nested HLS master playlist is not supported".into(),
                    ));
                }
            }
        }
    };
    if target.cancel.load(Ordering::Acquire) {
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
        Some(init) => fetch_bytes(&http, &init.uri, MAX_SEGMENT_BYTES).await?,
        None => Vec::new(),
    };
    if target.cancel.load(Ordering::Acquire) {
        return Ok(());
    }

    let (start_index, segment_offset_sec) = find_start_segment(&media.segments, start_at_sec);
    let mut prefetched_next: Option<Result<Vec<u8>, (ErrorCode, String)>> = None;

    for idx in start_index..media.segments.len() {
        if target.cancel.load(Ordering::Acquire) {
            return Ok(());
        }

        let segment_bytes = match prefetched_next.take() {
            Some(result) => result?,
            None => fetch_bytes(&http, &media.segments[idx].uri, MAX_SEGMENT_BYTES).await?,
        };
        if target.cancel.load(Ordering::Acquire) {
            return Ok(());
        }

        let next_task = if idx + 1 < media.segments.len() {
            let next_http = http.clone();
            let next_uri = media.segments[idx + 1].uri.clone();
            Some(tokio::spawn(async move {
                fetch_bytes(&next_http, &next_uri, MAX_SEGMENT_BYTES).await
            }))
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

        decode_result?;

        if let Some(handle) = next_task {
            if !target.cancel.load(Ordering::Acquire) {
                prefetched_next = handle.await.ok();
            } else {
                handle.abort();
                return Ok(());
            }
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
        let bytes = fetch_bytes(&http, &loaded.url, MAX_PROGRESSIVE_BYTES).await?;
        if target.cancel.load(Ordering::Acquire) {
            return Ok(());
        }
        Box::new(Cursor::new(bytes))
    };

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
        if target.cancel.load(Ordering::Acquire) {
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
        let dst_rate = target.shared.output_rate.load(Ordering::Relaxed).max(8_000) as f64;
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
        while !target.cancel.load(Ordering::Acquire) {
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
        if target.cancel.load(Ordering::Acquire) {
            return Ok(());
        }

        let pushed_frames = (converted.len() / 2) as u64;
        let mut dsp = target.shared.lock_dsp();
        let Some(deck) = dsp.find_deck_mut(target.deck_id) else {
            return Ok(());
        };
        deck.ring.extend(converted);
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

fn run_output_thread(
    shared: Arc<SharedAudioState>,
    device_rx: std_mpsc::Receiver<OutputThreadCmd>,
) {
    let mut active_stream = match open_output_stream(Arc::clone(&shared), None) {
        Ok(stream) => Some(stream),
        Err(err) => {
            tracing::warn!(%err, "failed to open default audio output device");
            None
        }
    };

    while let Ok(cmd) = device_rx.recv() {
        match cmd {
            OutputThreadCmd::SetDevice(device_id) => {
                // Drop old stream before opening the new device to avoid exclusive-mode conflicts.
                active_stream = None;
                match open_output_stream(Arc::clone(&shared), device_id.as_deref()) {
                    Ok(stream) => active_stream = Some(stream),
                    Err(err) => {
                        tracing::warn!(?device_id, %err, "failed to switch audio output device");
                    }
                }
            }
            OutputThreadCmd::Shutdown => break,
        }
    }

    drop(active_stream);
}

fn select_output_device(device_id: Option<&str>) -> Result<Device, CoreError> {
    let host = cpal::default_host();
    if let Some(target_id) = device_id.filter(|id| !id.is_empty()) {
        if let Ok(devices) = host.output_devices() {
            for device in devices {
                if device.name().ok().as_deref() == Some(target_id) {
                    return Ok(device);
                }
            }
        }
    }
    host.default_output_device()
        .ok_or_else(|| CoreError::Unavailable("no audio output device available".into()))
}

fn open_output_stream(
    shared: Arc<SharedAudioState>,
    device_id: Option<&str>,
) -> Result<Stream, CoreError> {
    let device = select_output_device(device_id)?;
    let supported = device
        .default_output_config()
        .map_err(|err| CoreError::Unavailable(format!("no default output config: {err}")))?;
    let sample_format = supported.sample_format();
    let config: StreamConfig = supported.into();
    let sample_rate = config.sample_rate.0.max(8_000);
    let channels = usize::from(config.channels.max(1));

    shared
        .output_rate
        .store(u64::from(sample_rate), Ordering::Relaxed);
    shared.lock_dsp().set_output_rate(sample_rate);

    let err_fn = |err| tracing::warn!(%err, "cpal output stream error");

    let stream = match sample_format {
        SampleFormat::F32 => build_typed_stream::<f32>(&device, &config, channels, shared, err_fn)?,
        SampleFormat::I16 => build_typed_stream::<i16>(&device, &config, channels, shared, err_fn)?,
        SampleFormat::U16 => build_typed_stream::<u16>(&device, &config, channels, shared, err_fn)?,
        SampleFormat::I32 => build_typed_stream::<i32>(&device, &config, channels, shared, err_fn)?,
        other => {
            return Err(CoreError::Unavailable(format!(
                "unsupported output sample format: {other:?}"
            )));
        }
    };

    stream
        .play()
        .map_err(|err| CoreError::Unavailable(format!("failed to start audio stream: {err}")))?;
    Ok(stream)
}

fn build_typed_stream<T>(
    device: &Device,
    config: &StreamConfig,
    channels: usize,
    shared: Arc<SharedAudioState>,
    err_fn: impl FnMut(cpal::StreamError) + Send + 'static,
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
        .map_err(|err| CoreError::Unavailable(format!("failed to build output stream: {err}")))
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

    for frame in data.chunks_mut(chan_count) {
        if !shared.playing.load(Ordering::Relaxed) {
            for slot in frame.iter_mut() {
                *slot = T::from_sample(0.0);
            }
            continue;
        }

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
        let master_gain = volume_gain(dsp.crossfade.volume(), dsp.crossfade.is_muted(), 1.0);
        left = (norm_buf[0] * master_gain).clamp(-1.0, 1.0);
        right = (norm_buf[1] * master_gain).clamp(-1.0, 1.0);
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

    needs_notify
}

fn fill_output_buffer<T>(data: &mut [T], channels: usize, shared: &SharedAudioState)
where
    T: Sample + FromSample<f32>,
{
    if !shared.playing.load(Ordering::Relaxed) {
        for sample in data.iter_mut() {
            *sample = T::from_sample(0.0);
        }
        return;
    }

    let Ok(mut dsp) = shared.dsp.try_lock() else {
        for sample in data.iter_mut() {
            *sample = T::from_sample(0.0);
        }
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

    async fn wait_for_primary_track(shared: &SharedAudioState, track_id: u64) {
        let mut ready = false;
        for _ in 0..5000 {
            ready = {
                let dsp = shared.lock_dsp();
                dsp.primary.as_ref().is_some_and(|d| {
                    d.meta.track_id == track_id
                        && (d.decode_finished || d.decode_failed || d.ring.len() >= 96_000)
                })
            };
            if ready {
                break;
            }
            sleep(Duration::from_millis(1)).await;
        }
        assert!(ready, "timed out waiting for primary deck track {track_id}");
    }

    async fn wait_for_primary_ready(shared: &SharedAudioState) {
        let mut ready = false;
        for _ in 0..5000 {
            ready = {
                let dsp = shared.lock_dsp();
                dsp.primary
                    .as_ref()
                    .is_some_and(|d| d.decode_finished || d.decode_failed || d.ring.len() >= 96_000)
            };
            if ready {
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
        if !shared.playing.load(Ordering::Relaxed) {
            data.fill(0.0);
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
}
