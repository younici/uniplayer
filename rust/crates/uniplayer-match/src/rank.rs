//! Text scoring, sound scoring, shortlisting, ranking, and consensus matching.

use std::collections::HashMap;

use crate::Candidate;
use crate::text::{
    artist_presence, extra_word_count_with_uploader, is_uploader_prod_remake, normalize,
    same_version, title_overlap,
};
use crate::wave::{DEFAULT_MAX_SHIFT_MS, wave_fit};

/// Minimum strict text score accepted by [`rank_candidates`].
const DEFAULT_MIN_STRICT_SCORE: f64 = 0.55;

/// Loose Step-1 score asking whether `c` could be the same recording (`0.0` = reject).
///
/// Checks duration tolerance, version-word parity, and at least 50% title overlap (or full
/// normalized phrase containment). Intended to shortlist candidates for waveform comparison.
pub fn text_score(
    want_title: &str,
    want_artist: &str,
    want_duration_ms: u64,
    c: &Candidate,
    tolerance_s: f64,
) -> f64 {
    let diff_ms = want_duration_ms.abs_diff(c.duration_ms) as f64;
    let tol_ms = tolerance_s * 1000.0;
    if !tolerance_s.is_finite() || diff_ms > tol_ms {
        return 0.0;
    }
    if !same_version(want_title, want_artist, c) {
        return 0.0;
    }

    let own = normalize(want_title);
    let cand_norm = normalize(&c.title);
    let phrase = !own.is_empty() && format!(" {cand_norm} ").contains(&format!(" {own} "));
    let fit = if phrase {
        1.0
    } else {
        title_overlap(want_title, &c.title)
    };
    if fit < 0.5 {
        return 0.0;
    }

    let (in_title, is_by_artist) = artist_presence(want_artist, c);
    let length_fit = 1.0 - diff_ms / (tol_ms + 1.0);
    let artist_bonus = if is_by_artist {
        0.25
    } else if in_title {
        0.2
    } else {
        0.0
    };
    0.55 * fit + artist_bonus + 0.15 * length_fit
}

/// Strict words-only score used when no waveform is available (`0.0` = reject, up to `1.0`).
///
/// Requires [`text_score`] > 0, close title match (`>= 0.85` overlap or phrase match),
/// artist presence in title or uploader, no third-party `(Prod. <uploader>)` remake credit,
/// and at most three unexplained extra words.
pub fn strict_text_score(
    want_title: &str,
    want_artist: &str,
    want_duration_ms: u64,
    c: &Candidate,
    tolerance_s: f64,
) -> f64 {
    if text_score(want_title, want_artist, want_duration_ms, c, tolerance_s) == 0.0 {
        return 0.0;
    }

    let own = normalize(want_title);
    let cand_norm = normalize(&c.title);
    let phrase = !own.is_empty() && format!(" {cand_norm} ").contains(&format!(" {own} "));
    let title_fit = title_overlap(want_title, &c.title);
    if !phrase && title_fit < 0.85 {
        return 0.0;
    }

    let (in_title, is_by_artist) = artist_presence(want_artist, c);
    if !in_title && !is_by_artist {
        return 0.0;
    }
    if is_uploader_prod_remake(c, is_by_artist) {
        return 0.0;
    }
    if extra_word_count_with_uploader(want_title, want_artist, c) > 3 {
        return 0.0;
    }

    let diff_ms = want_duration_ms.abs_diff(c.duration_ms) as f64;
    let length_fit = 1.0 - diff_ms / (tolerance_s * 1000.0 + 1.0);
    let artist_bonus = if is_by_artist {
        0.25
    } else if in_title {
        0.15
    } else {
        0.0
    };
    (0.45 * title_fit + 0.2 * length_fit + artist_bonus).min(1.0)
}

/// Step-2 score combining text checks with waveform alignment (`0.0` = reject, up to `1.0`).
///
/// Accepts candidates whose loudness curves strongly coincide (`corr >= 0.93` with
/// `mad <= 0.05`, or `corr >= 0.90` with `mad <= 0.04`, within `±1.5 s` shift), or closely
/// match (`corr >= 0.85`, `mad <= 0.065`, shift `<= 1.6 s`, duration within `1.5 s`) when
/// [`strict_text_score`] also passes.
pub fn sound_score(
    want_title: &str,
    want_artist: &str,
    want_duration_ms: u64,
    want_wave: &[f64],
    c: &Candidate,
    cand_wave: &[f64],
    tolerance_s: f64,
) -> f64 {
    let text = text_score(want_title, want_artist, want_duration_ms, c, tolerance_s);
    if text == 0.0 {
        return 0.0;
    }

    let fit = wave_fit(
        want_wave,
        want_duration_ms,
        cand_wave,
        c.duration_ms,
        DEFAULT_MAX_SHIFT_MS,
    );
    let strong = ((fit.corr >= 0.93 && fit.mad <= 0.05) || (fit.corr >= 0.9 && fit.mad <= 0.04))
        && fit.shift_ms.abs() <= 1500;
    let close = fit.corr >= 0.85
        && fit.mad <= 0.065
        && fit.shift_ms.abs() <= 1600
        && want_duration_ms.abs_diff(c.duration_ms) <= 1500
        && strict_text_score(want_title, want_artist, want_duration_ms, c, tolerance_s) > 0.0;
    if !strong && !close {
        return 0.0;
    }
    (0.75 * fit.corr + 0.2 * text).min(1.0)
}

/// Selects up to `limit` candidates worth comparing by waveform, ordered by descending [`text_score`].
pub fn shortlist(
    want_title: &str,
    want_artist: &str,
    want_duration_ms: u64,
    candidates: &[Candidate],
    tolerance_s: f64,
    limit: usize,
) -> Vec<Candidate> {
    let mut scored: Vec<(Candidate, f64)> = candidates
        .iter()
        .filter_map(|c| {
            let s = text_score(want_title, want_artist, want_duration_ms, c, tolerance_s);
            (s > 0.0).then(|| (c.clone(), s))
        })
        .collect();
    scored.sort_by(|a, b| b.1.total_cmp(&a.1));
    scored.truncate(limit);
    scored.into_iter().map(|(c, _)| c).collect()
}

/// Ranks candidates that pass the strict words-only rules (`>= 0.55`), best first.
pub fn rank_candidates(
    want_title: &str,
    want_artist: &str,
    want_duration_ms: u64,
    candidates: &[Candidate],
    tolerance_s: f64,
) -> Vec<Candidate> {
    let mut scored: Vec<(Candidate, f64)> = candidates
        .iter()
        .filter_map(|c| {
            let s = strict_text_score(want_title, want_artist, want_duration_ms, c, tolerance_s);
            (s >= DEFAULT_MIN_STRICT_SCORE).then(|| (c.clone(), s))
        })
        .collect();
    scored.sort_by(|a, b| b.1.total_cmp(&a.1));
    scored.into_iter().map(|(c, _)| c).collect()
}

/// Finds candidates corroborated by another uploader holding the exact same audio file.
///
/// When two candidates from different uploaders have nearly identical waveforms (`corr >= 0.97`,
/// `mad <= 0.025`, shift `<= 500 ms`), any member of the pair within `±1 s` of `want_duration_ms`
/// that passes [`strict_text_score`] is accepted.
///
/// Unlike the TypeScript helper that also checks `fit.corr >= 0.6` against the original track's
/// waveform, this signature does not take the original waveform; callers that have one should
/// filter candidates by correlation first.
pub fn consensus_matches(
    want_title: &str,
    want_artist: &str,
    want_duration_ms: u64,
    candidates: &[(Candidate, Vec<f64>)],
    tolerance_s: f64,
) -> Vec<Candidate> {
    let ok_flags: Vec<bool> = candidates
        .iter()
        .map(|(c, _)| {
            want_duration_ms.abs_diff(c.duration_ms) <= 1000
                && strict_text_score(want_title, want_artist, want_duration_ms, c, tolerance_s)
                    > 0.0
        })
        .collect();
    let uploaders: Vec<String> = candidates
        .iter()
        .map(|(c, _)| normalize(&c.uploader))
        .collect();

    let mut picked: HashMap<u64, (Candidate, f64)> = HashMap::new();
    for i in 0..candidates.len() {
        for j in (i + 1)..candidates.len() {
            let (Some((a, a_wave)), Some((b, b_wave))) = (candidates.get(i), candidates.get(j))
            else {
                continue;
            };
            let (Some(ua), Some(ub)) = (uploaders.get(i), uploaders.get(j)) else {
                continue;
            };
            if ua == ub {
                continue;
            }
            let a_ok = ok_flags.get(i).copied().unwrap_or(false);
            let b_ok = ok_flags.get(j).copied().unwrap_or(false);
            if !a_ok && !b_ok {
                continue;
            }
            let same = wave_fit(
                a_wave,
                a.duration_ms,
                b_wave,
                b.duration_ms,
                DEFAULT_MAX_SHIFT_MS,
            );
            if same.corr < 0.97 || same.mad > 0.025 || same.shift_ms.abs() > 500 {
                continue;
            }
            for (cand, is_ok) in [(a, a_ok), (b, b_ok)] {
                if !is_ok {
                    continue;
                }
                picked
                    .entry(cand.id)
                    .and_modify(|(_, best_corr)| {
                        if same.corr > *best_corr {
                            *best_corr = same.corr;
                        }
                    })
                    .or_insert_with(|| (cand.clone(), same.corr));
            }
        }
    }

    let mut out: Vec<(Candidate, f64)> = picked.into_values().collect();
    out.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.id.cmp(&b.0.id)));
    out.into_iter().map(|(c, _)| c).collect()
}

/// Ranks candidates that pass [`sound_score`] against the original waveform, best first.
pub fn rank_by_sound(
    want_title: &str,
    want_artist: &str,
    want_duration_ms: u64,
    want_wave: &[f64],
    candidates: &[(Candidate, Vec<f64>)],
    tolerance_s: f64,
) -> Vec<Candidate> {
    let mut scored: Vec<(Candidate, f64)> = candidates
        .iter()
        .filter_map(|(c, wave)| {
            let s = sound_score(
                want_title,
                want_artist,
                want_duration_ms,
                want_wave,
                c,
                wave,
                tolerance_s,
            );
            (s > 0.0).then(|| (c.clone(), s))
        })
        .collect();
    scored.sort_by(|a, b| b.1.total_cmp(&a.1));
    scored.into_iter().map(|(c, _)| c).collect()
}
