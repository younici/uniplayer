//! Linear timing fit mapping source lyric timestamps onto another upload of the same song.
//!
//! Ports `src/shared/fitTiming.ts` so slowed, sped-up, and intro-shifted uploads can reuse
//! synced lyrics without re-aligning every line.

use serde::{Deserialize, Serialize};
use uniplayer_types::LyricsFitted;

/// Linear transform `heard = scale * source + shift`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Timing {
    /// Time stretch factor (`1.0` for a pure offset).
    pub scale: f64,
    /// Offset in seconds.
    pub shift: f64,
}

impl From<Timing> for LyricsFitted {
    fn from(value: Timing) -> Self {
        Self {
            scale: value.scale,
            shift: value.shift,
        }
    }
}

/// Agreement window in seconds for a line to count as an inlier.
const NEAR: f64 = 1.0;

/// Fits `heard = scale * source + shift` by consensus across paired line timestamps.
///
/// Returns `None` when fewer than three points are given, slice lengths differ, or fewer than
/// half of the lines agree with the best candidate within [`NEAR`] second.
#[must_use]
pub fn fit_timing(source: &[f64], heard: &[f64]) -> Option<Timing> {
    let n = source.len();
    if n < 3 || n != heard.len() {
        return None;
    }

    let mut diffs: Vec<f64> = source
        .iter()
        .zip(heard.iter())
        .map(|(s, h)| h - s)
        .collect();
    diffs.sort_by(f64::total_cmp);
    let median_shift = diffs.get(n >> 1).copied()?;

    let mut candidates = vec![Timing {
        scale: 1.0,
        shift: median_shift,
    }];
    for i in 0..n {
        for j in (i + 1)..n {
            let (Some(&si), Some(&sj), Some(&hi), Some(&hj)) =
                (source.get(i), source.get(j), heard.get(i), heard.get(j))
            else {
                continue;
            };
            let span = sj - si;
            if span.abs() < 15.0 {
                continue;
            }
            let scale = (hj - hi) / span;
            // Slowed to 0.75 … sped up to 1.35, the usual range of such uploads.
            if !(0.75..=1.35).contains(&scale) {
                continue;
            }
            candidates.push(Timing {
                scale,
                shift: hi - scale * si,
            });
        }
    }

    let mut best: Option<(Timing, Vec<usize>)> = None;
    for t in candidates {
        let idx: Vec<usize> = source
            .iter()
            .zip(heard.iter())
            .enumerate()
            .filter_map(|(i, (s, h))| ((t.scale * s + t.shift - h).abs() <= NEAR).then_some(i))
            .collect();
        // More agreeing lines wins; on a tie, the plain shift (first candidate) stays.
        let better = match &best {
            None => true,
            Some((_, prev)) => idx.len() > prev.len(),
        };
        if better {
            best = Some((t, idx));
        }
    }

    let (best_t, best_idx) = best?;
    if best_idx.len() * 2 < n {
        return None;
    }

    let count = best_idx.len() as f64;
    let mx = best_idx.iter().filter_map(|&i| source.get(i)).sum::<f64>() / count;
    let my = best_idx.iter().filter_map(|&i| heard.get(i)).sum::<f64>() / count;

    if best_t.scale == 1.0 {
        return Some(Timing {
            scale: 1.0,
            shift: my - mx,
        });
    }

    let sxx: f64 = best_idx
        .iter()
        .filter_map(|&i| source.get(i))
        .map(|x| (x - mx) * (x - mx))
        .sum();
    let scale = if sxx > 0.0 {
        let sxy: f64 = best_idx
            .iter()
            .filter_map(|&i| Some((*source.get(i)?, *heard.get(i)?)))
            .map(|(x, y)| (x - mx) * (y - my))
            .sum();
        sxy / sxx
    } else {
        best_t.scale
    };
    Some(Timing {
        scale,
        shift: my - scale * mx,
    })
}

/// Returns the maximum shift in seconds introduced by `t` across `[0, duration]`.
#[must_use]
pub fn largest_move(t: Timing, duration: f64) -> f64 {
    t.shift
        .abs()
        .max(((t.scale - 1.0) * duration + t.shift).abs())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn assert_near(a: f64, b: f64, eps: f64) {
        assert!((a - b).abs() <= eps, "{a} vs {b} (eps {eps})");
    }

    #[test]
    fn longer_intro_shares_one_shift_despite_outliers() {
        let t = fit_timing(
            &[6.0, 9.0, 12.0, 15.0, 18.0, 21.0, 24.0, 27.0],
            &[12.0, 15.0, 18.2, 21.0, 30.0, 31.0, 30.0, 33.0],
        )
        .unwrap();
        assert_eq!(t.scale, 1.0);
        assert_near(t.shift, 6.04, 0.05);
    }

    #[test]
    fn slower_upload_stretches_lines() {
        let t = fit_timing(
            &[30.0, 60.6, 97.9, 100.3, 104.9],
            &[30.9, 62.3, 100.8, 103.4, 108.1],
        )
        .unwrap();
        assert_near(t.scale, 1.03, 0.01);
        assert_near(t.scale * 30.0 + t.shift, 30.9, 0.6);
        assert_near(t.scale * 104.9 + t.shift, 108.1, 0.6);
    }

    #[test]
    fn no_consensus_returns_none() {
        assert_eq!(
            fit_timing(&[1.0, 20.0, 40.0, 60.0], &[5.0, 10.0, 70.0, 30.0]),
            None
        );
        assert_eq!(fit_timing(&[1.0, 2.0], &[1.0, 2.0]), None);
    }

    #[test]
    fn largest_move_checks_both_ends() {
        assert_near(
            largest_move(
                Timing {
                    scale: 1.0,
                    shift: -0.3,
                },
                120.0,
            ),
            0.3,
            0.05,
        );
        assert_near(
            largest_move(
                Timing {
                    scale: 1.03,
                    shift: 0.0,
                },
                120.0,
            ),
            3.6,
            0.05,
        );
    }
}
