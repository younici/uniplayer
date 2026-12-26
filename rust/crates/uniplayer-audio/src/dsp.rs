//! Pure, zero-unsafe audio DSP primitives matching the renderer's Web Audio chain.
//!
//! Provides a Direct Form II Transposed biquad filter (RBJ Audio EQ Cookbook / Web Audio API
//! formulas), a stereo 10-band equalizer matching `EQ_BANDS`, dual-deck crossfade ramping with the
//! quadratic volume curve `volume * volume * deck_level`, and a Hann-windowed 1024-sample FFT
//! spectrum analyzer producing 64 log-spaced `u8` frequency bands.

use std::f64::consts::{FRAC_1_SQRT_2, PI};
use std::fmt;
use std::sync::Arc;

use rustfft::FftPlanner;
use rustfft::num_complex::Complex;
pub use uniplayer_types::EQ_BANDS;

/// Peaking filter quality factor matching `src/renderer/src/audio/engine.ts`.
pub const EQ_Q: f64 = 1.1;

/// Minimum allowed per-band EQ gain in decibels.
const MIN_EQ_GAIN_DB: f32 = -24.0;

/// Maximum allowed per-band EQ gain in decibels.
const MAX_EQ_GAIN_DB: f32 = 24.0;

/// Maximum supported crossfade duration in seconds (matches `engine.ts`).
const MAX_CROSSFADE_SEC: f32 = 12.0;

/// Default FFT window length matching Web Audio `AnalyserNode.fftSize = 1024`.
pub const FFT_SIZE: usize = 1024;

/// Number of log-spaced spectrum bands emitted in [`uniplayer_core::AudioEvent::FftFrame`].
pub const FFT_BANDS: usize = 64;

/// Lower frequency edge of the spectrum visualizer in Hz (matches `CoverRing.tsx`).
const FFT_MIN_HZ: f64 = 40.0;

/// Upper frequency edge of the spectrum visualizer in Hz (matches `CoverRing.tsx`).
const FFT_MAX_HZ: f64 = 14_000.0;

/// Noise floor mapped to quantized magnitude `0`.
const FFT_MIN_DB: f64 = -80.0;

/// Full-scale reference mapped to quantized magnitude `255`.
const FFT_MAX_DB: f64 = 0.0;

/// Temporal release smoothing matching `analyserNode.smoothingTimeConstant = 0.3`.
const FFT_SMOOTHING: f32 = 0.3;

/// Gain below which a filter is treated as exact bit-for-bit identity.
const FLAT_GAIN_EPSILON: f64 = 1e-6;

/// Maps normalized linear volume (`0.0..=1.0`), mute flag, and deck crossfade level (`0.0..=1.0`)
/// to an output sample multiplier using the same quadratic curve as `engine.ts`.
#[must_use]
pub fn volume_gain(volume: f32, muted: bool, deck_level: f32) -> f32 {
    if muted {
        0.0
    } else {
        let v = if volume.is_finite() {
            volume.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let l = if deck_level.is_finite() {
            deck_level.clamp(0.0, 1.0)
        } else {
            0.0
        };
        v * v * l
    }
}

/// Normalized Direct Form II Transposed biquad filter using `f64` state for low-frequency stability.
#[derive(Debug, Clone, Copy)]
pub struct BiquadFilter {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1: f64,
    z2: f64,
}

impl Default for BiquadFilter {
    fn default() -> Self {
        Self::identity()
    }
}

impl BiquadFilter {
    /// Returns a pass-through identity filter with zeroed state.
    #[must_use]
    pub const fn identity() -> Self {
        Self {
            b0: 1.0,
            b1: 0.0,
            b2: 0.0,
            a1: 0.0,
            a2: 0.0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    /// Creates a low-shelf filter following the Web Audio API / RBJ Audio EQ Cookbook (`S = 1`).
    #[must_use]
    pub fn low_shelf(sample_rate: f64, freq_hz: f64, gain_db: f64) -> Self {
        let mut filter = Self::identity();
        filter.set_low_shelf(sample_rate, freq_hz, gain_db);
        filter
    }

    /// Creates a peaking EQ filter following the Web Audio API / RBJ Audio EQ Cookbook.
    #[must_use]
    pub fn peaking(sample_rate: f64, freq_hz: f64, q: f64, gain_db: f64) -> Self {
        let mut filter = Self::identity();
        filter.set_peaking(sample_rate, freq_hz, q, gain_db);
        filter
    }

    /// Creates a high-shelf filter following the Web Audio API / RBJ Audio EQ Cookbook (`S = 1`).
    #[must_use]
    pub fn high_shelf(sample_rate: f64, freq_hz: f64, gain_db: f64) -> Self {
        let mut filter = Self::identity();
        filter.set_high_shelf(sample_rate, freq_hz, gain_db);
        filter
    }

    /// Updates coefficients in-place for a low-shelf filter while preserving state to avoid clicks.
    pub fn set_low_shelf(&mut self, sample_rate: f64, freq_hz: f64, gain_db: f64) {
        if !gain_db.is_finite() || gain_db.abs() < FLAT_GAIN_EPSILON || sample_rate <= 0.0 {
            self.set_identity_coeffs();
            return;
        }
        let w0 = clamped_omega(sample_rate, freq_hz);
        let cos_w0 = w0.cos();
        let sin_w0 = w0.sin();
        let a = 10.0_f64.powf(gain_db / 40.0);
        // Web Audio API fixes shelf slope S = 1, giving alpha = sin(w0) / sqrt(2).
        let alpha = sin_w0 * FRAC_1_SQRT_2;
        let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;

        let b0 = a * ((a + 1.0) - (a - 1.0) * cos_w0 + two_sqrt_a_alpha);
        let b1 = 2.0 * a * ((a - 1.0) - (a + 1.0) * cos_w0);
        let b2 = a * ((a + 1.0) - (a - 1.0) * cos_w0 - two_sqrt_a_alpha);
        let a0 = (a + 1.0) + (a - 1.0) * cos_w0 + two_sqrt_a_alpha;
        let a1 = -2.0 * ((a - 1.0) + (a + 1.0) * cos_w0);
        let a2 = (a + 1.0) + (a - 1.0) * cos_w0 - two_sqrt_a_alpha;
        self.set_normalized(b0, b1, b2, a0, a1, a2);
    }

    /// Updates coefficients in-place for a peaking filter while preserving state to avoid clicks.
    pub fn set_peaking(&mut self, sample_rate: f64, freq_hz: f64, q: f64, gain_db: f64) {
        if !gain_db.is_finite() || gain_db.abs() < FLAT_GAIN_EPSILON || sample_rate <= 0.0 {
            self.set_identity_coeffs();
            return;
        }
        let w0 = clamped_omega(sample_rate, freq_hz);
        let cos_w0 = w0.cos();
        let sin_w0 = w0.sin();
        let a = 10.0_f64.powf(gain_db / 40.0);
        let safe_q = if q.is_finite() { q.max(0.05) } else { EQ_Q };
        let alpha = sin_w0 / (2.0 * safe_q);

        let b0 = 1.0 + alpha * a;
        let b1 = -2.0 * cos_w0;
        let b2 = 1.0 - alpha * a;
        let a0 = 1.0 + alpha / a;
        let a1 = -2.0 * cos_w0;
        let a2 = 1.0 - alpha / a;
        self.set_normalized(b0, b1, b2, a0, a1, a2);
    }

    /// Updates coefficients in-place for a high-shelf filter while preserving state to avoid clicks.
    pub fn set_high_shelf(&mut self, sample_rate: f64, freq_hz: f64, gain_db: f64) {
        if !gain_db.is_finite() || gain_db.abs() < FLAT_GAIN_EPSILON || sample_rate <= 0.0 {
            self.set_identity_coeffs();
            return;
        }
        let w0 = clamped_omega(sample_rate, freq_hz);
        let cos_w0 = w0.cos();
        let sin_w0 = w0.sin();
        let a = 10.0_f64.powf(gain_db / 40.0);
        let alpha = sin_w0 * FRAC_1_SQRT_2;
        let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;

        let b0 = a * ((a + 1.0) + (a - 1.0) * cos_w0 + two_sqrt_a_alpha);
        let b1 = -2.0 * a * ((a - 1.0) + (a + 1.0) * cos_w0);
        let b2 = a * ((a + 1.0) + (a - 1.0) * cos_w0 - two_sqrt_a_alpha);
        let a0 = (a + 1.0) - (a - 1.0) * cos_w0 + two_sqrt_a_alpha;
        let a1 = 2.0 * ((a - 1.0) - (a + 1.0) * cos_w0);
        let a2 = (a + 1.0) - (a - 1.0) * cos_w0 - two_sqrt_a_alpha;
        self.set_normalized(b0, b1, b2, a0, a1, a2);
    }

    /// Filters a single sample using Direct Form II Transposed.
    #[inline]
    pub fn process(&mut self, sample: f32) -> f32 {
        let x = f64::from(sample);
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y as f32
    }

    /// Clears internal delay registers without modifying filter coefficients.
    pub fn reset(&mut self) {
        self.z1 = 0.0;
        self.z2 = 0.0;
    }

    /// Evaluates the filter's magnitude response at `freq_hz` in decibels.
    #[must_use]
    pub fn magnitude_db(&self, freq_hz: f64, sample_rate: f64) -> f64 {
        if sample_rate <= 0.0 {
            return 0.0;
        }
        let w = 2.0 * PI * freq_hz.clamp(0.0, sample_rate * 0.5) / sample_rate;
        let cos_w = w.cos();
        let sin_w = w.sin();
        let cos_2w = (2.0 * w).cos();
        let sin_2w = (2.0 * w).sin();

        let num_re = self.b0 + self.b1 * cos_w + self.b2 * cos_2w;
        let num_im = -(self.b1 * sin_w + self.b2 * sin_2w);
        let den_re = 1.0 + self.a1 * cos_w + self.a2 * cos_2w;
        let den_im = -(self.a1 * sin_w + self.a2 * sin_2w);

        let num_sq = num_re * num_re + num_im * num_im;
        let den_sq = den_re * den_re + den_im * den_im;
        if den_sq <= 1e-24 || num_sq <= 1e-24 {
            return -120.0;
        }
        10.0 * (num_sq / den_sq).log10()
    }

    fn set_identity_coeffs(&mut self) {
        self.b0 = 1.0;
        self.b1 = 0.0;
        self.b2 = 0.0;
        self.a1 = 0.0;
        self.a2 = 0.0;
    }

    fn set_normalized(&mut self, b0: f64, b1: f64, b2: f64, a0: f64, a1: f64, a2: f64) {
        if !a0.is_finite() || a0.abs() < 1e-18 {
            self.set_identity_coeffs();
            return;
        }
        let inv = 1.0 / a0;
        self.b0 = b0 * inv;
        self.b1 = b1 * inv;
        self.b2 = b2 * inv;
        self.a1 = a1 * inv;
        self.a2 = a2 * inv;
    }
}

fn clamped_omega(sample_rate: f64, freq_hz: f64) -> f64 {
    let clamped = freq_hz.clamp(10.0, (sample_rate * 0.49).max(10.0));
    2.0 * PI * clamped / sample_rate
}

/// Stereo 10-band equalizer matching `EQ_BANDS` (`32 Hz..16 kHz`, `Q = 1.1`, shelf/peaking/shelf).
#[derive(Debug, Clone)]
pub struct TenBandEq {
    enabled: bool,
    sample_rate: f64,
    gains: [f32; 10],
    left: [BiquadFilter; 10],
    right: [BiquadFilter; 10],
}

impl TenBandEq {
    /// Creates a flat, disabled equalizer configured for `sample_rate`.
    #[must_use]
    pub fn new(sample_rate: f64) -> Self {
        let rate = if sample_rate.is_finite() && sample_rate > 0.0 {
            sample_rate
        } else {
            48_000.0
        };
        Self {
            enabled: false,
            sample_rate: rate,
            gains: [0.0; 10],
            left: [BiquadFilter::identity(); 10],
            right: [BiquadFilter::identity(); 10],
        }
    }

    /// Reconfigures all bands for a new output sample rate and clears filter delay lines.
    pub fn set_sample_rate(&mut self, sample_rate: f64) {
        if !sample_rate.is_finite() || sample_rate <= 0.0 {
            return;
        }
        self.sample_rate = sample_rate;
        self.rebuild_coefficients();
        self.reset();
    }

    /// Enables or disables equalizer processing, clearing state when turned off.
    pub fn set_enabled(&mut self, enabled: bool) {
        if self.enabled && !enabled {
            self.reset();
        }
        self.enabled = enabled;
    }

    /// Returns `true` when filtering is currently active.
    #[must_use]
    pub const fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Updates per-band gains (in dB), clamped to `-24.0..=24.0`, without resetting delay lines.
    pub fn set_gains(&mut self, gains: [f32; 10]) {
        for (dst, src) in self.gains.iter_mut().zip(gains.iter()) {
            *dst = if src.is_finite() {
                src.clamp(MIN_EQ_GAIN_DB, MAX_EQ_GAIN_DB)
            } else {
                0.0
            };
        }
        self.rebuild_coefficients();
    }

    /// Returns the current per-band gains in decibels.
    #[must_use]
    pub const fn gains(&self) -> [f32; 10] {
        self.gains
    }

    /// Resets the delay state for all left and right filters.
    pub fn reset(&mut self) {
        for filter in self.left.iter_mut().chain(self.right.iter_mut()) {
            filter.reset();
        }
    }

    /// Processes a stereo sample pair in place; leaves samples untouched when disabled.
    #[inline]
    pub fn process_stereo(&mut self, left: &mut f32, right: &mut f32) {
        if !self.enabled {
            return;
        }
        let mut l = *left;
        let mut r = *right;
        for (lf, rf) in self.left.iter_mut().zip(self.right.iter_mut()) {
            l = lf.process(l);
            r = rf.process(r);
        }
        *left = l;
        *right = r;
    }

    /// Computes the combined magnitude response of all active bands at `freq_hz` in decibels.
    #[must_use]
    pub fn magnitude_db(&self, freq_hz: f64) -> f64 {
        if !self.enabled {
            return 0.0;
        }
        self.left
            .iter()
            .map(|filter| filter.magnitude_db(freq_hz, self.sample_rate))
            .sum()
    }

    fn rebuild_coefficients(&mut self) {
        let last = EQ_BANDS.len() - 1;
        for (idx, &band_hz) in EQ_BANDS.iter().enumerate() {
            let freq = f64::from(band_hz);
            let gain = f64::from(self.gains[idx]);
            if idx == 0 {
                self.left[idx].set_low_shelf(self.sample_rate, freq, gain);
                self.right[idx].set_low_shelf(self.sample_rate, freq, gain);
            } else if idx == last {
                self.left[idx].set_high_shelf(self.sample_rate, freq, gain);
                self.right[idx].set_high_shelf(self.sample_rate, freq, gain);
            } else {
                self.left[idx].set_peaking(self.sample_rate, freq, EQ_Q, gain);
                self.right[idx].set_peaking(self.sample_rate, freq, EQ_Q, gain);
            }
        }
    }
}

/// Fade curve used when overlapping outgoing and incoming decks during a crossfade.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CrossfadeCurve {
    /// Linear ramp matching `engine.ts` (`from = 1 - k`, `to = k`).
    #[default]
    Linear,
    /// Constant-power sine/cosine ramp (`from = cos(k * pi/2)`, `to = sin(k * pi/2)`).
    EqualPower,
}

#[derive(Debug, Clone, Copy)]
struct ActiveFade {
    elapsed_sec: f64,
    duration_sec: f64,
}

/// Dual-deck crossfade and master volume ramp state using `volume * volume * deck_level`.
#[derive(Debug, Clone)]
pub struct CrossfadeState {
    volume: f32,
    muted: bool,
    crossfade_sec: f32,
    curve: CrossfadeCurve,
    active_fade: Option<ActiveFade>,
}

impl Default for CrossfadeState {
    fn default() -> Self {
        Self::new(0.8, 0.0)
    }
}

impl CrossfadeState {
    /// Creates crossfade state initialized to `volume` (`0.0..=1.0`) and `crossfade_sec` (`0.0..=12.0`).
    #[must_use]
    pub fn new(volume: f32, crossfade_sec: f32) -> Self {
        let mut state = Self {
            volume: 0.8,
            muted: false,
            crossfade_sec: 0.0,
            curve: CrossfadeCurve::Linear,
            active_fade: None,
        };
        state.set_volume(volume);
        state.set_crossfade_sec(crossfade_sec);
        state
    }

    /// Sets the normalized master volume (`0.0..=1.0`).
    pub fn set_volume(&mut self, volume: f32) {
        self.volume = if volume.is_finite() {
            volume.clamp(0.0, 1.0)
        } else {
            0.0
        };
    }

    /// Returns the normalized master volume.
    #[must_use]
    pub const fn volume(&self) -> f32 {
        self.volume
    }

    /// Sets whether output audio is muted without modifying the stored volume.
    pub fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
    }

    /// Returns `true` when output is muted.
    #[must_use]
    pub const fn is_muted(&self) -> bool {
        self.muted
    }

    /// Sets the crossfade overlap duration in seconds, clamped to `0.0..=12.0`.
    pub fn set_crossfade_sec(&mut self, seconds: f32) {
        self.crossfade_sec = if seconds.is_finite() {
            seconds.clamp(0.0, MAX_CROSSFADE_SEC)
        } else {
            0.0
        };
    }

    /// Returns the configured crossfade overlap duration in seconds.
    #[must_use]
    pub const fn crossfade_sec(&self) -> f32 {
        self.crossfade_sec
    }

    /// Selects the fade curve used during deck transitions.
    pub fn set_curve(&mut self, curve: CrossfadeCurve) {
        self.curve = curve;
    }

    /// Begins a crossfade over `duration_sec`; durations `<= 0.0` immediately cancel fading.
    pub fn start_fade(&mut self, duration_sec: f64) {
        if !duration_sec.is_finite() || duration_sec <= 0.0 {
            self.active_fade = None;
            return;
        }
        self.active_fade = Some(ActiveFade {
            elapsed_sec: 0.0,
            duration_sec,
        });
    }

    /// Cancels any in-progress fade and restores the active deck to full level.
    pub fn cancel_fade(&mut self) {
        self.active_fade = None;
    }

    /// Returns `true` while a dual-deck crossfade is currently ramping.
    #[must_use]
    pub const fn is_fading(&self) -> bool {
        self.active_fade.is_some()
    }

    /// Returns the current `(outgoing_level, incoming_level)` deck multipliers in `0.0..=1.0`.
    #[must_use]
    pub fn current_levels(&self) -> (f32, f32) {
        let Some(fade) = self.active_fade else {
            return (0.0, 1.0);
        };
        let k = (fade.elapsed_sec / fade.duration_sec).clamp(0.0, 1.0);
        match self.curve {
            CrossfadeCurve::Linear => ((1.0 - k) as f32, k as f32),
            CrossfadeCurve::EqualPower => {
                let angle = k * (PI * 0.5);
                (angle.cos() as f32, angle.sin() as f32)
            }
        }
    }

    /// Returns the current `(outgoing_gain, incoming_gain)` sample multipliers after the volume curve.
    #[must_use]
    pub fn current_gains(&self) -> (f32, f32) {
        let (out_level, in_level) = self.current_levels();
        (
            volume_gain(self.volume, self.muted, out_level),
            volume_gain(self.volume, self.muted, in_level),
        )
    }

    /// Advances the active fade by `frames` samples at `sample_rate` and returns `(outgoing_gain, incoming_gain)`.
    pub fn advance_samples(&mut self, frames: usize, sample_rate: f64) -> (f32, f32) {
        if let Some(fade) = &mut self.active_fade {
            if sample_rate.is_finite() && sample_rate > 0.0 {
                fade.elapsed_sec += frames as f64 / sample_rate;
            }
            if fade.elapsed_sec >= fade.duration_sec {
                self.active_fade = None;
            }
        }
        self.current_gains()
    }
}

/// Hann-windowed 1024-sample FFT analyzer emitting 64 log-spaced `u8` spectrum bands (`0..=255`).
pub struct FftAnalyzer {
    sample_rate: f64,
    fft: Arc<dyn rustfft::Fft<f32>>,
    window: [f32; FFT_SIZE],
    window_gain: f64,
    ring: [f32; FFT_SIZE],
    write_pos: usize,
    buffer: Vec<Complex<f32>>,
    scratch: Vec<Complex<f32>>,
    edges: [(usize, usize); FFT_BANDS],
    prev_bands: [f32; FFT_BANDS],
}

impl fmt::Debug for FftAnalyzer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FftAnalyzer")
            .field("sample_rate", &self.sample_rate)
            .field("fft_size", &FFT_SIZE)
            .field("bands", &FFT_BANDS)
            .finish()
    }
}

impl FftAnalyzer {
    /// Creates an analyzer calibrated for `sample_rate` with zeroed history buffers.
    #[must_use]
    pub fn new(sample_rate: f64) -> Self {
        let rate = if sample_rate.is_finite() && sample_rate > 0.0 {
            sample_rate
        } else {
            48_000.0
        };
        let mut planner = FftPlanner::<f32>::new();
        let fft = planner.plan_fft_forward(FFT_SIZE);
        let scratch_len = fft.get_inplace_scratch_len();

        let mut window = [0.0_f32; FFT_SIZE];
        let denom = (FFT_SIZE - 1) as f64;
        let mut window_sum = 0.0_f64;
        for (idx, coeff) in window.iter_mut().enumerate() {
            let w = 0.5 * (1.0 - (2.0 * PI * idx as f64 / denom).cos());
            *coeff = w as f32;
            window_sum += w;
        }
        // Coherent gain for a full-scale sine wave under this Hann window.
        let window_gain = (window_sum * 0.5).max(1.0);

        Self {
            sample_rate: rate,
            fft,
            window,
            window_gain,
            ring: [0.0; FFT_SIZE],
            write_pos: 0,
            buffer: vec![Complex::new(0.0, 0.0); FFT_SIZE],
            scratch: vec![Complex::new(0.0, 0.0); scratch_len],
            edges: compute_band_edges(rate),
            prev_bands: [0.0; FFT_BANDS],
        }
    }

    /// Recomputes log-spaced frequency bin edges for a new sample rate.
    pub fn set_sample_rate(&mut self, sample_rate: f64) {
        if !sample_rate.is_finite() || sample_rate <= 0.0 {
            return;
        }
        self.sample_rate = sample_rate;
        self.edges = compute_band_edges(sample_rate);
    }

    /// Returns the configured sample rate in Hz.
    #[must_use]
    pub const fn sample_rate(&self) -> f64 {
        self.sample_rate
    }

    /// Appends one mono sample into the analysis ring buffer.
    #[inline]
    pub fn push_mono(&mut self, sample: f32) {
        let s = if sample.is_finite() { sample } else { 0.0 };
        self.ring[self.write_pos] = s;
        self.write_pos = (self.write_pos + 1) % FFT_SIZE;
    }

    /// Appends the mid-sum `(left + right) * 0.5` of a stereo sample pair.
    #[inline]
    pub fn push_stereo(&mut self, left: f32, right: f32) {
        self.push_mono((left + right) * 0.5);
    }

    /// Appends interleaved stereo L/R samples into the analysis ring buffer.
    pub fn push_stereo_slice(&mut self, interleaved: &[f32]) {
        for pair in interleaved.chunks_exact(2) {
            self.push_stereo(pair[0], pair[1]);
        }
    }

    /// Clears captured audio history and smoothed band levels.
    pub fn reset(&mut self) {
        self.ring.fill(0.0);
        self.prev_bands.fill(0.0);
        self.write_pos = 0;
    }

    /// Runs the forward FFT and returns 64 log-spaced band magnitudes quantized to `0..=255`.
    pub fn compute_bands(&mut self) -> Vec<u8> {
        let mut out = [0_u8; FFT_BANDS];
        self.compute_bands_into(&mut out);
        out.to_vec()
    }

    /// Runs the forward FFT into a caller-provided 64-byte slice without allocating.
    pub fn compute_bands_into(&mut self, out: &mut [u8; FFT_BANDS]) {
        for (i, (dst, &win)) in self.buffer.iter_mut().zip(self.window.iter()).enumerate() {
            let sample_idx = (self.write_pos + i) % FFT_SIZE;
            *dst = Complex::new(self.ring[sample_idx] * win, 0.0);
        }

        self.fft
            .process_with_scratch(&mut self.buffer, &mut self.scratch);

        let db_span = FFT_MAX_DB - FFT_MIN_DB;
        for ((dst, &(start, end)), prev) in out
            .iter_mut()
            .zip(self.edges.iter())
            .zip(self.prev_bands.iter_mut())
        {
            let mut peak = 0.0_f64;
            for bin in &self.buffer[start..=end] {
                let mag = f64::from(bin.norm()) / self.window_gain;
                if mag > peak {
                    peak = mag;
                }
            }
            let db = if peak > 1e-10 {
                20.0 * peak.log10()
            } else {
                FFT_MIN_DB
            };
            let normalized = ((db - FFT_MIN_DB) / db_span).clamp(0.0, 1.0) as f32;
            // Fast attack with Web Audio-style release smoothing.
            let smoothed = if normalized > *prev {
                normalized
            } else {
                *prev * FFT_SMOOTHING + normalized * (1.0 - FFT_SMOOTHING)
            };
            *prev = smoothed;
            *dst = (smoothed * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }

    /// Returns the center frequency in Hz for a given band index (`0..FFT_BANDS`).
    #[must_use]
    pub fn band_center_hz(&self, band_index: usize) -> f64 {
        let clamped = band_index.min(FFT_BANDS - 1);
        let max_hz = FFT_MAX_HZ
            .min(self.sample_rate * 0.49)
            .max(FFT_MIN_HZ + 1.0);
        let ratio = max_hz / FFT_MIN_HZ;
        FFT_MIN_HZ * ratio.powf((clamped as f64 + 0.5) / FFT_BANDS as f64)
    }
}

fn compute_band_edges(sample_rate: f64) -> [(usize, usize); FFT_BANDS] {
    let mut edges = [(1_usize, 1_usize); FFT_BANDS];
    let hz_per_bin = sample_rate / FFT_SIZE as f64;
    let max_hz = FFT_MAX_HZ.min(sample_rate * 0.49).max(FFT_MIN_HZ + 1.0);
    let ratio = max_hz / FFT_MIN_HZ;
    let max_bin = (FFT_SIZE / 2) - 1;

    for (idx, edge) in edges.iter_mut().enumerate() {
        let lo = FFT_MIN_HZ * ratio.powf(idx as f64 / FFT_BANDS as f64);
        let hi = FFT_MIN_HZ * ratio.powf((idx + 1) as f64 / FFT_BANDS as f64);
        let a = ((lo / hz_per_bin).floor() as usize).clamp(1, max_bin);
        let b = ((hi / hz_per_bin).ceil() as usize).clamp(a, max_bin);
        *edge = (a, b);
    }
    edges
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn flat_eq_is_bit_exact_passthrough() {
        let mut eq = TenBandEq::new(48_000.0);
        eq.set_enabled(true);
        eq.set_gains([0.0; 10]);

        for i in 0..256 {
            let orig_l = ((i as f32) * 0.1).sin() * 0.7;
            let orig_r = ((i as f32) * 0.17).cos() * 0.5;
            let mut l = orig_l;
            let mut r = orig_r;
            eq.process_stereo(&mut l, &mut r);
            assert_eq!(l, orig_l);
            assert_eq!(r, orig_r);
        }
        assert!(eq.magnitude_db(1000.0).abs() < 1e-6);
    }

    #[test]
    fn disabled_eq_ignores_nonzero_gains() {
        let mut eq = TenBandEq::new(48_000.0);
        eq.set_gains([12.0; 10]);
        eq.set_enabled(false);

        let mut l = 0.42_f32;
        let mut r = -0.31_f32;
        eq.process_stereo(&mut l, &mut r);
        assert_eq!(l, 0.42);
        assert_eq!(r, -0.31);
        assert_eq!(eq.magnitude_db(1000.0), 0.0);
    }

    #[test]
    fn peaking_shelf_boost_and_cut_match_target_db() {
        let sr = 48_000.0;
        let peak_boost = BiquadFilter::peaking(sr, 1000.0, EQ_Q, 6.0);
        let peak_cut = BiquadFilter::peaking(sr, 1000.0, EQ_Q, -9.0);
        assert!((peak_boost.magnitude_db(1000.0, sr) - 6.0).abs() < 0.05);
        assert!((peak_cut.magnitude_db(1000.0, sr) + 9.0).abs() < 0.05);
        assert!(peak_boost.magnitude_db(100.0, sr).abs() < 0.3);

        let low_boost = BiquadFilter::low_shelf(sr, 32.0, 8.0);
        assert!((low_boost.magnitude_db(5.0, sr) - 8.0).abs() < 0.3);
        assert!(low_boost.magnitude_db(10_000.0, sr).abs() < 0.1);

        let high_cut = BiquadFilter::high_shelf(sr, 16_000.0, -6.0);
        assert!((high_cut.magnitude_db(22_000.0, sr) + 6.0).abs() < 0.5);
        assert!(high_cut.magnitude_db(500.0, sr).abs() < 0.1);
    }

    #[test]
    fn ten_band_eq_clamps_gains_and_alters_signal() {
        let mut eq = TenBandEq::new(48_000.0);
        eq.set_enabled(true);
        eq.set_gains([0.0, 0.0, 0.0, 0.0, 0.0, 40.0, 0.0, 0.0, 0.0, -40.0]);
        assert_eq!(eq.gains()[5], 24.0);
        assert_eq!(eq.gains()[9], -24.0);
        assert!((eq.magnitude_db(1000.0) - 24.0).abs() < 0.5);

        let mut energy = 0.0_f64;
        for i in 0..1024 {
            let s = (2.0 * PI * 1000.0 * i as f64 / 48_000.0).sin() as f32 * 0.05;
            let mut l = s;
            let mut r = s;
            eq.process_stereo(&mut l, &mut r);
            energy += f64::from(l * l);
        }
        assert!(energy > 10.0);
    }

    #[test]
    fn crossfade_volume_curve_and_ramps() {
        assert_eq!(volume_gain(0.5, true, 1.0), 0.0);
        assert!((volume_gain(0.5, false, 1.0) - 0.25).abs() < 1e-6);
        assert!((volume_gain(0.5, false, 0.5) - 0.125).abs() < 1e-6);

        let mut cf = CrossfadeState::new(1.0, 4.0);
        cf.set_curve(CrossfadeCurve::Linear);
        cf.start_fade(4.0);
        let (out_mid, in_mid) = cf.advance_samples(96_000, 48_000.0);
        assert!((out_mid - 0.5).abs() < 1e-5);
        assert!((in_mid - 0.5).abs() < 1e-5);
        assert!(cf.is_fading());

        let (out_end, in_end) = cf.advance_samples(96_000, 48_000.0);
        assert_eq!(out_end, 0.0);
        assert!((in_end - 1.0).abs() < 1e-5);
        assert!(!cf.is_fading());

        cf.set_curve(CrossfadeCurve::EqualPower);
        cf.set_volume(0.8);
        cf.start_fade(2.0);
        let (ep_out, ep_in) = cf.advance_samples(48_000, 48_000.0);
        let expected = 0.64 * FRAC_1_SQRT_2 as f32;
        assert!((ep_out - expected).abs() < 1e-4);
        assert!((ep_in - expected).abs() < 1e-4);
    }

    #[test]
    fn fft_detects_sine_peak_and_outputs_64_bands() {
        let sr = 48_000.0;
        let freq = 1000.0;
        let mut analyzer = FftAnalyzer::new(sr);

        let silent = analyzer.compute_bands();
        assert_eq!(silent.len(), FFT_BANDS);
        assert!(silent.iter().all(|&b| b == 0));

        for i in 0..FFT_SIZE {
            let sample = (2.0 * PI * freq * i as f64 / sr).sin() as f32;
            analyzer.push_mono(sample);
        }

        let bands = analyzer.compute_bands();
        assert_eq!(bands.len(), FFT_BANDS);

        let (peak_idx, &peak_val) = bands
            .iter()
            .enumerate()
            .max_by_key(|(_, val)| **val)
            .unwrap();
        let peak_hz = analyzer.band_center_hz(peak_idx);
        assert!(
            peak_val > 230,
            "expected near-full-scale peak, got {peak_val}"
        );
        assert!(
            (peak_hz - freq).abs() < 150.0,
            "expected peak near {freq} Hz, got {peak_hz:.1} Hz (band {peak_idx})"
        );
        // Distant high-frequency band should remain well below the peak.
        assert!(bands[FFT_BANDS - 1] < 20);
    }
}
