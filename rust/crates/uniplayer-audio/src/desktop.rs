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
use tokio::sync::{broadcast, mpsc};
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

/// High-water mark of buffered samples inside the ring buffer.
const RING_HIGH_WATER_SAMPLES: usize = 48_000 * 2 * 2;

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
            shared,
            device_tx,
            current_load: None,
            prefetched: None,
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

    /// Returns the monotonic generation counter bumped on every `Load` or `Stop` command.
    #[must_use]
    pub fn current_generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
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

struct PrefetchedItem {
    url: String,
    playlist: HlsPlaylist,
}

struct DspState {
    ring: VecDeque<f32>,
    eq: TenBandEq,
    crossfade: CrossfadeState,
    normalizer: LoudnessNormalizer,
    fft: FftAnalyzer,
    output_rate: u32,
    base_position_sec: f64,
    played_frames: u64,
}

impl DspState {
    fn new(output_rate: u32) -> Self {
        let rate_f64 = f64::from(output_rate.max(8_000));
        Self {
            ring: VecDeque::with_capacity(RING_CAPACITY_SAMPLES),
            eq: TenBandEq::new(rate_f64),
            crossfade: CrossfadeState::default(),
            normalizer: LoudnessNormalizer::new(),
            fft: FftAnalyzer::new(rate_f64),
            output_rate: output_rate.max(8_000),
            base_position_sec: 0.0,
            played_frames: 0,
        }
    }

    fn set_output_rate(&mut self, output_rate: u32) {
        let clamped = output_rate.max(8_000);
        if self.output_rate == clamped {
            return;
        }
        self.base_position_sec = self.current_position_sec();
        self.played_frames = 0;
        self.output_rate = clamped;
        let rate_f64 = f64::from(clamped);
        self.eq.set_sample_rate(rate_f64);
        self.fft.set_sample_rate(rate_f64);
    }

    fn current_position_sec(&self) -> f64 {
        self.base_position_sec + self.played_frames as f64 / f64::from(self.output_rate)
    }

    fn reset_position(&mut self, start_at_sec: f64) {
        self.ring.clear();
        self.fft.reset();
        self.eq.reset();
        self.base_position_sec = start_at_sec.max(0.0);
        self.played_frames = 0;
    }
}

struct SharedAudioState {
    playing: AtomicBool,
    decode_finished: AtomicBool,
    output_rate: AtomicU64,
    dsp: Mutex<DspState>,
}

impl SharedAudioState {
    fn new(initial_rate: u32) -> Self {
        Self {
            playing: AtomicBool::new(false),
            decode_finished: AtomicBool::new(false),
            output_rate: AtomicU64::new(u64::from(initial_rate)),
            dsp: Mutex::new(DspState::new(initial_rate)),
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
    shared: Arc<SharedAudioState>,
    device_tx: std_mpsc::Sender<OutputThreadCmd>,
    current_load: Option<LoadedTrack>,
    prefetched: Option<PrefetchedItem>,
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
                _ = fft_tick.tick() => {
                    if self.shared.playing.load(Ordering::Relaxed) && self.event_tx.receiver_count() > 0 {
                        let bands = self.shared.lock_dsp().fft.compute_bands();
                        let _ = self.event_tx.send(AudioEvent::FftFrame { bands });
                    }
                }
                _ = time_tick.tick() => {
                    if self.shared.playing.load(Ordering::Relaxed) {
                        let (position_sec, ring_empty) = {
                            let dsp = self.shared.lock_dsp();
                            (dsp.current_position_sec(), dsp.ring.is_empty())
                        };
                        let _ = self.event_tx.send(AudioEvent::Time { position_sec });
                        if ring_empty && self.shared.decode_finished.load(Ordering::Acquire) {
                            self.shared.playing.store(false, Ordering::Release);
                            self.shared.decode_finished.store(false, Ordering::Release);
                            let _ = self.event_tx.send(AudioEvent::Ended);
                        }
                    }
                }
            }
        }

        // Bump generation so any in-flight decode task terminates cleanly.
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.shared.playing.store(false, Ordering::Release);
        let _ = self.device_tx.send(OutputThreadCmd::Shutdown);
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
                let loaded = LoadedTrack {
                    url,
                    protocol,
                    meta,
                };
                self.current_load = Some(loaded.clone());
                self.shared.lock_dsp().normalizer.reset();
                self.start_decode(loaded, start_at_sec.max(0.0), autoplay);
            }
            AudioCommand::Play => {
                if self.current_load.is_some() {
                    self.shared.playing.store(true, Ordering::Release);
                    let _ = self.event_tx.send(AudioEvent::Playing);
                }
            }
            AudioCommand::Pause => {
                self.shared.playing.store(false, Ordering::Release);
                let _ = self.event_tx.send(AudioEvent::Paused);
            }
            AudioCommand::Stop => {
                self.generation.fetch_add(1, Ordering::SeqCst);
                self.current_load = None;
                self.shared.playing.store(false, Ordering::Release);
                self.shared.decode_finished.store(false, Ordering::Release);
                self.shared.lock_dsp().reset_position(0.0);
                let _ = self.event_tx.send(AudioEvent::Stopped);
            }
            AudioCommand::Seek { position_sec } => {
                if let Some(loaded) = self.current_load.clone() {
                    let was_playing = self.shared.playing.load(Ordering::Acquire);
                    self.start_decode(loaded, position_sec.max(0.0), was_playing);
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
                self.shared.lock_dsp().crossfade.set_crossfade_sec(seconds);
            }
            AudioCommand::SetNormalization { enabled, level } => {
                self.shared.lock_dsp().normalizer.set_config(enabled, level);
            }
            AudioCommand::SetOutputDevice { device_id } => {
                let _ = self.device_tx.send(OutputThreadCmd::SetDevice(device_id));
            }
            AudioCommand::Prefetch { url, protocol, .. } => {
                if url.is_empty() {
                    self.prefetched = None;
                } else if protocol == StreamProtocol::Hls {
                    if let Ok(playlist) = fetch_and_parse_hls(&self.http, &url).await {
                        self.prefetched = Some(PrefetchedItem { url, playlist });
                    }
                }
            }
            AudioCommand::UpdateMetadata(_) => {
                // Desktop OS media integration updates are handled by the shell layer.
            }
        }
    }

    fn start_decode(&mut self, loaded: LoadedTrack, start_at_sec: f64, autoplay: bool) {
        let target_generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        self.shared.playing.store(false, Ordering::Release);
        self.shared.decode_finished.store(false, Ordering::Release);
        self.shared.lock_dsp().reset_position(start_at_sec);
        let _ = self.event_tx.send(AudioEvent::Loading);

        let cached_hls = self
            .prefetched
            .take()
            .filter(|item| item.url == loaded.url)
            .map(|item| item.playlist);

        let http = self.http.clone();
        let shared = Arc::clone(&self.shared);
        let generation = Arc::clone(&self.generation);
        let event_tx = self.event_tx.clone();

        if autoplay {
            shared.playing.store(true, Ordering::Release);
            let _ = event_tx.send(AudioEvent::Playing);
        } else {
            let _ = event_tx.send(AudioEvent::Paused);
        }

        tokio::spawn(async move {
            let result = match loaded.protocol {
                StreamProtocol::Hls => {
                    stream_hls(
                        http,
                        loaded,
                        start_at_sec,
                        target_generation,
                        generation.clone(),
                        shared.clone(),
                        event_tx.clone(),
                        cached_hls,
                    )
                    .await
                }
                StreamProtocol::Progressive => {
                    stream_progressive(
                        http,
                        loaded,
                        start_at_sec,
                        target_generation,
                        generation.clone(),
                        shared.clone(),
                        event_tx.clone(),
                    )
                    .await
                }
            };

            if generation.load(Ordering::SeqCst) != target_generation {
                return;
            }
            match result {
                Ok(()) => {
                    shared.decode_finished.store(true, Ordering::Release);
                }
                Err((code, message)) => {
                    shared.playing.store(false, Ordering::Release);
                    let _ = event_tx.send(AudioEvent::Error { code, message });
                }
            }
        });
    }
}

fn is_current(generation: &AtomicU64, target_generation: u64) -> bool {
    generation.load(Ordering::SeqCst) == target_generation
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

fn validate_local_audio_path(raw_url: &str) -> Result<PathBuf, (ErrorCode, String)> {
    let parsed = Url::parse(raw_url)
        .map_err(|err| (ErrorCode::NotFound, format!("invalid file URL: {err}")))?;
    let path = parsed.to_file_path().map_err(|_| {
        (
            ErrorCode::NotFound,
            "file URL is not a valid local path".into(),
        )
    })?;
    if path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err((
            ErrorCode::Unavailable,
            "file URL must not contain parent directory traversal".into(),
        ));
    }
    if !has_allowed_audio_extension(&path) {
        return Err((
            ErrorCode::Unavailable,
            "file URL does not have an allowed audio extension".into(),
        ));
    }
    let canonical = std::fs::canonicalize(&path).map_err(|err| {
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

#[allow(clippy::too_many_arguments)]
async fn stream_hls(
    http: reqwest::Client,
    loaded: LoadedTrack,
    start_at_sec: f64,
    target_generation: u64,
    generation: Arc<AtomicU64>,
    shared: Arc<SharedAudioState>,
    event_tx: broadcast::Sender<AudioEvent>,
    cached: Option<HlsPlaylist>,
) -> Result<(), (ErrorCode, String)> {
    let playlist = match cached {
        Some(p) => p,
        None => fetch_and_parse_hls(&http, &loaded.url).await?,
    };
    if !is_current(&generation, target_generation) {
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
    if !is_current(&generation, target_generation) {
        return Ok(());
    }

    if media.total_duration_sec > 0.0 {
        let _ = event_tx.send(AudioEvent::Duration {
            duration_sec: media.total_duration_sec,
        });
        if loaded.meta.duration_ms > 45_000 && media.total_duration_sec <= 32.0 {
            let _ = event_tx.send(AudioEvent::SnippetDetected {
                track_id: loaded.meta.id,
            });
        }
    }

    let init_bytes = match &media.init_segment {
        Some(init) => fetch_bytes(&http, &init.uri, MAX_SEGMENT_BYTES).await?,
        None => Vec::new(),
    };
    if !is_current(&generation, target_generation) {
        return Ok(());
    }

    let (start_index, segment_offset_sec) = find_start_segment(&media.segments, start_at_sec);
    let mut prefetched_next: Option<Result<Vec<u8>, (ErrorCode, String)>> = None;

    for idx in start_index..media.segments.len() {
        if !is_current(&generation, target_generation) {
            return Ok(());
        }

        let segment_bytes = match prefetched_next.take() {
            Some(result) => result?,
            None => fetch_bytes(&http, &media.segments[idx].uri, MAX_SEGMENT_BYTES).await?,
        };
        if !is_current(&generation, target_generation) {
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

        let decode_gen = Arc::clone(&generation);
        let decode_shared = Arc::clone(&shared);
        let decode_result = tokio::task::spawn_blocking(move || {
            let source: Box<dyn MediaSource> = Box::new(Cursor::new(payload));
            decode_source(
                source,
                ext.as_deref(),
                seek_within_segment,
                target_generation,
                &decode_gen,
                &decode_shared,
                None,
            )
        })
        .await
        .map_err(|err| (ErrorCode::Unknown, format!("decode task failed: {err}")))?;

        decode_result?;

        if let Some(handle) = next_task {
            if is_current(&generation, target_generation) {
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
    target_generation: u64,
    generation: Arc<AtomicU64>,
    shared: Arc<SharedAudioState>,
    event_tx: broadcast::Sender<AudioEvent>,
) -> Result<(), (ErrorCode, String)> {
    let ext = url_extension(&loaded.url);
    let is_file_url = Url::parse(&loaded.url)
        .ok()
        .is_some_and(|parsed| parsed.scheme() == "file");
    let source: Box<dyn MediaSource> = if is_file_url {
        let canonical = validate_local_audio_path(&loaded.url)?;
        let file = File::open(&canonical).map_err(|err| {
            (
                ErrorCode::NotFound,
                format!("cannot open local file: {err}"),
            )
        })?;
        Box::new(file)
    } else {
        let bytes = fetch_bytes(&http, &loaded.url, MAX_PROGRESSIVE_BYTES).await?;
        if !is_current(&generation, target_generation) {
            return Ok(());
        }
        Box::new(Cursor::new(bytes))
    };

    let decode_gen = Arc::clone(&generation);
    let decode_shared = Arc::clone(&shared);
    tokio::task::spawn_blocking(move || {
        decode_source(
            source,
            ext.as_deref(),
            start_at_sec,
            target_generation,
            &decode_gen,
            &decode_shared,
            Some(&event_tx),
        )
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
    target_generation: u64,
    generation: &AtomicU64,
    shared: &SharedAudioState,
    duration_tx: Option<&broadcast::Sender<AudioEvent>>,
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

    if let Some(tx) = duration_tx {
        if let (Some(frames), Some(tb)) = (codec_params.n_frames, codec_params.time_base) {
            let time = tb.calc_time(frames);
            let duration_sec = time.seconds as f64 + time.frac;
            if duration_sec.is_finite() && duration_sec > 0.0 {
                let _ = tx.send(AudioEvent::Duration { duration_sec });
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
        if format.seek(SeekMode::Coarse, seek_to).is_ok() {
            decoder.reset();
        }
    }

    let mut sample_buf: Option<(u32, usize, SampleBuffer<f32>)> = None;
    let mut resample_pos = 0.0_f64;

    loop {
        if !is_current(generation, target_generation) {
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
        let dst_rate = shared.output_rate.load(Ordering::Relaxed).max(8_000) as f64;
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
        while is_current(generation, target_generation) {
            let ring_len = shared.lock_dsp().ring.len();
            if ring_len < RING_HIGH_WATER_SAMPLES {
                break;
            }
            thread::sleep(Duration::from_millis(15));
        }
        if !is_current(generation, target_generation) {
            return Ok(());
        }

        let mut dsp = shared.lock_dsp();
        dsp.ring.extend(converted);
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

    let sample_rate = f64::from(dsp.output_rate.max(8_000));
    for frame in data.chunks_mut(channels.max(1)) {
        let (mut left, mut right) = if dsp.ring.len() >= 2 {
            let l = dsp.ring.pop_front().unwrap_or(0.0);
            let r = dsp.ring.pop_front().unwrap_or(0.0);
            dsp.played_frames = dsp.played_frames.saturating_add(1);
            (l, r)
        } else {
            (0.0, 0.0)
        };

        dsp.eq.process_stereo(&mut left, &mut right);
        let _ = dsp.crossfade.advance_samples(1, sample_rate);
        let (_out_level, in_level) = dsp.crossfade.current_levels();
        left *= in_level;
        right *= in_level;
        let mut norm_buf = [left, right];
        let output_rate = dsp.output_rate;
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
