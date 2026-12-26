//! Waveform resampling onto a shared 100 ms grid and shifted correlation scoring.

use serde::{Deserialize, Serialize};

/// Time resolution of the shared loudness grid, in milliseconds.
const STEP_MS: u64 = 100;

/// Default maximum alignment shift searched between two waveforms, in milliseconds.
pub const DEFAULT_MAX_SHIFT_MS: u64 = 2500;

/// Minimum overlapping 100 ms bins required before a shift produces a valid correlation.
const MIN_OVERLAP_BINS: usize = 50;

/// Result of aligning two normalized loudness curves over candidate time shifts.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WaveFit {
    /// Pearson correlation at the best offset (`-1.0..=1.0`).
    pub corr: f64,
    /// Mean absolute difference of the normalized curves at that offset (`0.0..=1.0`).
    pub mad: f64,
    /// Offset in milliseconds (silence added or trimmed at the start).
    pub shift_ms: i64,
}

/// Resamples a waveform onto a 100 ms grid scaled `0.0..=1.0` by its own loudest sample.
fn on_grid(samples: &[f64], duration_ms: u64) -> Vec<f64> {
    let mut max = 0.0_f64;
    for &s in samples {
        if s > max {
            max = s;
        }
    }
    if max == 0.0 {
        max = 1.0;
    }

    let n = (duration_ms / STEP_MS).max(1) as usize;
    let mut out = vec![0.0_f64; n];
    if samples.is_empty() {
        return out;
    }

    let len_f = samples.len() as f64;
    let n_f = n as f64;
    for (i, slot) in out.iter_mut().enumerate() {
        let a = ((i as f64 / n_f) * len_f).floor() as usize;
        let b = ((((i + 1) as f64 / n_f) * len_f).floor() as usize).max(a + 1);
        let mut sum = 0.0_f64;
        if let Some(slice) = samples.get(a..b.min(samples.len())) {
            for &v in slice {
                sum += v;
            }
        }
        *slot = sum / (b - a) as f64 / max;
    }
    out
}

/// Aligns two waveforms on a 100 ms grid across shifts of `±max_shift_ms` and returns the best fit.
pub fn wave_fit(
    a: &[f64],
    a_duration_ms: u64,
    b: &[f64],
    b_duration_ms: u64,
    max_shift_ms: u64,
) -> WaveFit {
    let grid_a = on_grid(a, a_duration_ms);
    let grid_b = on_grid(b, b_duration_ms);
    let mut best = WaveFit {
        corr: -1.0,
        mad: 1.0,
        shift_ms: 0,
    };

    let max_shift = (max_shift_ms as f64 / STEP_MS as f64).round() as isize;
    let a_len = grid_a.len() as isize;
    let b_len = grid_b.len() as isize;

    for s in -max_shift..=max_shift {
        let i_start = (-s).max(0) as usize;
        let i_end = a_len.min(b_len - s).max(0) as usize;
        let n = i_end.saturating_sub(i_start);
        if n < MIN_OVERLAP_BINS {
            continue;
        }
        let j_start = (i_start as isize + s) as usize;
        let j_end = j_start + n;
        let (Some(sa_slice), Some(sb_slice)) =
            (grid_a.get(i_start..i_end), grid_b.get(j_start..j_end))
        else {
            continue;
        };

        let mut sa = 0.0_f64;
        let mut sb = 0.0_f64;
        let mut saa = 0.0_f64;
        let mut sbb = 0.0_f64;
        let mut sab = 0.0_f64;
        let mut diff = 0.0_f64;
        for (&x, &y) in sa_slice.iter().zip(sb_slice.iter()) {
            sa += x;
            sb += y;
            saa += x * x;
            sbb += y * y;
            sab += x * y;
            diff += (x - y).abs();
        }

        let n_f = n as f64;
        let ma = sa / n_f;
        let mb = sb / n_f;
        let va = saa / n_f - ma * ma;
        let vb = sbb / n_f - mb * mb;
        let corr = if va > 1e-6 && vb > 1e-6 {
            (sab / n_f - ma * mb) / (va * vb).sqrt()
        } else {
            0.0
        };
        if corr > best.corr {
            best = WaveFit {
                corr,
                mad: diff / n_f,
                shift_ms: s as i64 * STEP_MS as i64,
            };
        }
    }
    best
}

/// Computes the best shifted Pearson correlation between two waveforms (`-1.0..=1.0`).
///
/// Shifts up to ±2.5 seconds are tested on a shared 100 ms grid. Returns `-1.0` when fewer
/// than 5 seconds of overlap exist.
pub fn wave_similarity(a: &[f64], a_duration_ms: u64, b: &[f64], b_duration_ms: u64) -> f64 {
    wave_fit(a, a_duration_ms, b, b_duration_ms, DEFAULT_MAX_SHIFT_MS).corr
}
