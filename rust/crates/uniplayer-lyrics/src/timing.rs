//! Pure timing extraction (median filter, DTW cross-attention alignment, log-softmax)
//! and forced-alignment helpers ported from `src/main/lyrics-sync/{timing,align,worker}.ts`.

use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use uniplayer_types::{LyricWord, SyncedLine};

/// Audio sample rate expected by Whisper alignment (Hz).
pub const SAMPLE_RATE: usize = 16_000;

/// One decoder layer's cross-attention tensor `[1, heads, tokens, frames]` in row-major order.
#[derive(Debug, Clone, PartialEq)]
pub struct Attention {
    /// Flat row-major attention weights.
    pub data: Vec<f32>,
    /// Tensor dimensions `[batch, heads, tokens, frames]`.
    pub dims: [usize; 4],
}

/// One aligned lyric line produced by forced alignment or gap filling.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AlignedLine {
    /// Line start time in seconds.
    pub t: f64,
    /// Line end time in seconds.
    pub end: f64,
    /// Joined line text.
    pub text: String,
    /// Word-level timings belonging to this line.
    pub words: Vec<LyricWord>,
}

impl From<AlignedLine> for SyncedLine {
    fn from(value: AlignedLine) -> Self {
        Self {
            t: value.t,
            text: value.text,
            words: if value.words.is_empty() {
                None
            } else {
                Some(value.words)
            },
        }
    }
}

/// Result of forced-aligning a song's lyrics against its audio.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Alignment {
    /// Aligned lines covering the full input text.
    pub lines: Vec<AlignedLine>,
    /// Mean certainty of placed words (`0.0..=1.0`).
    pub confidence: f64,
    /// Fraction of lyric lines that were placed (`0.0..=1.0`).
    pub coverage: f64,
}

/// Per-line certainty probe passed to [`unsung_lines`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LineProbe {
    /// Zero-based lyric line index.
    pub line: usize,
    /// Mean certainty of this line in the current window (`0.0..=1.0`).
    pub p: f64,
    /// Start offset in seconds within the current window.
    pub start: f64,
    /// Whether this line appears only once in the song (not a chorus repeat).
    pub unique: bool,
}

/// Computes a neighborhood median filter along `row` using mirrored boundary indices.
///
/// Matches `medianFilter` in `src/main/lyrics-sync/timing.ts`. Expects an odd `width`.
#[must_use]
pub fn median_filter(row: &[f32], width: usize) -> Vec<f32> {
    if row.is_empty() || width == 0 {
        return Vec::new();
    }
    let half = (width >> 1) as isize;
    let last = (row.len() - 1) as isize;
    let mut out = vec![0.0_f32; row.len()];
    let mut buf = vec![0.0_f32; width];

    for (i, slot) in out.iter_mut().enumerate() {
        let idx = i as isize;
        let mut count = 0usize;
        for j in -half..=half {
            if count >= width {
                break;
            }
            let mut k = idx + j;
            if k < 0 {
                k = -k;
            } else if k > last {
                k = 2 * last - k;
            }
            // Clamp in case `width` exceeds `row.len()` after mirroring.
            let safe_k = k.clamp(0, last) as usize;
            let Some(&v) = row.get(safe_k) else {
                continue;
            };
            let mut at = count;
            while at > 0 {
                let prev = buf.get(at - 1).copied().unwrap_or(f32::NEG_INFINITY);
                if prev <= v {
                    break;
                }
                if let Some(dst) = buf.get_mut(at) {
                    *dst = prev;
                }
                at -= 1;
            }
            if let Some(dst) = buf.get_mut(at) {
                *dst = v;
            }
            count += 1;
        }
        let mid = (half as usize).min(count.saturating_sub(1));
        *slot = buf.get(mid).copied().unwrap_or(0.0);
    }
    out
}

/// Extracts token start times (in seconds) from Whisper cross-attention tensors via DTW.
///
/// Mirrors `tokenTimes` in `src/main/lyrics-sync/timing.ts`: `skip` leading zeros for the prefix
/// tokens, one timestamp per row after them, and a trailing copy of the last time.
#[must_use]
pub fn token_times(
    layers: &[Attention],
    heads: &[[usize; 2]],
    frames: usize,
    skip: usize,
    filter_width: usize,
    precision: f64,
) -> Vec<f32> {
    let Some(first) = layers.first() else {
        return Vec::new();
    };
    let tokens = first.dims[2];
    let stride = first.dims[3];
    if tokens <= skip || heads.is_empty() {
        return vec![0.0_f32; tokens.saturating_add(1)];
    }
    let width = frames.min(stride);
    if width == 0 {
        return vec![0.0_f32; tokens.saturating_add(1)];
    }
    let rows = tokens - skip;
    let mut matrix = vec![0.0_f32; rows * width];
    let mut mean = vec![0.0_f64; width];
    let mut spread = vec![0.0_f64; width];
    let mut row = vec![0.0_f32; width];

    for &[layer_idx, head_idx] in heads {
        let Some(layer) = layers.get(layer_idx) else {
            continue;
        };
        let l_tokens = layer.dims[2];
        let l_stride = layer.dims[3];
        let base = head_idx.saturating_mul(l_tokens).saturating_mul(l_stride);
        mean.fill(0.0);
        spread.fill(0.0);

        for r in 0..tokens {
            let row_off = base.saturating_add(r.saturating_mul(l_stride));
            for c in 0..width {
                let v = layer.data.get(row_off + c).copied().unwrap_or(0.0) as f64;
                if let Some(m) = mean.get_mut(c) {
                    *m += v;
                }
            }
        }
        let tokens_f = tokens as f64;
        for m in &mut mean {
            *m /= tokens_f;
        }
        for r in 0..tokens {
            let row_off = base.saturating_add(r.saturating_mul(l_stride));
            for c in 0..width {
                let v = layer.data.get(row_off + c).copied().unwrap_or(0.0) as f64;
                let m = mean.get(c).copied().unwrap_or(0.0);
                let d = v - m;
                if let Some(s) = spread.get_mut(c) {
                    *s += d * d;
                }
            }
        }
        for s in &mut spread {
            *s = (*s / tokens_f).sqrt();
        }
        for r in skip..tokens {
            let row_off = base.saturating_add(r.saturating_mul(l_stride));
            for c in 0..width {
                let v = layer.data.get(row_off + c).copied().unwrap_or(0.0) as f64;
                let m = mean.get(c).copied().unwrap_or(0.0);
                let s = spread.get(c).copied().unwrap_or(0.0);
                if let Some(dst) = row.get_mut(c) {
                    *dst = if s > 0.0 { ((v - m) / s) as f32 } else { 0.0 };
                }
            }
            let filtered = median_filter(&row, filter_width);
            let off = (r - skip) * width;
            for c in 0..width {
                if let (Some(dst), Some(&val)) = (matrix.get_mut(off + c), filtered.get(c)) {
                    *dst += val;
                }
            }
        }
    }

    let head_count = heads.len() as f32;
    for val in &mut matrix {
        *val /= head_count;
    }

    // Dynamic time warping over negated weights: cheapest path from (0, 0) to (rows, width).
    let w = width + 1;
    let mut cost = vec![f64::INFINITY; (rows + 1) * w];
    let mut trace = vec![0_u8; (rows + 1) * w];
    if let Some(c0) = cost.first_mut() {
        *c0 = 0.0;
    }
    for j in 1..=width {
        for i in 1..=rows {
            let c0 = cost
                .get((i - 1) * w + j - 1)
                .copied()
                .unwrap_or(f64::INFINITY);
            let c1 = cost.get((i - 1) * w + j).copied().unwrap_or(f64::INFINITY);
            let c2 = cost.get(i * w + j - 1).copied().unwrap_or(f64::INFINITY);
            let (c, t) = if c0 < c1 && c0 < c2 {
                (c0, 0_u8)
            } else if c1 < c0 && c1 < c2 {
                (c1, 1_u8)
            } else {
                (c2, 2_u8)
            };
            let mat = matrix.get((i - 1) * width + j - 1).copied().unwrap_or(0.0) as f64;
            if let Some(dst) = cost.get_mut(i * w + j) {
                *dst = -mat + c;
            }
            if let Some(dst) = trace.get_mut(i * w + j) {
                *dst = t;
            }
        }
    }
    for j in 0..=width {
        if let Some(dst) = trace.get_mut(j) {
            *dst = 2;
        }
    }
    for i in 0..=rows {
        if let Some(dst) = trace.get_mut(i * w) {
            *dst = 1;
        }
    }

    let mut text = Vec::with_capacity(rows + width);
    let mut time = Vec::with_capacity(rows + width);
    let mut i = rows;
    let mut j = width;
    while i > 0 || j > 0 {
        text.push(i as isize - 1);
        time.push(j as isize - 1);
        let t = trace.get(i * w + j).copied().unwrap_or(0);
        if t == 0 {
            i = i.saturating_sub(1);
            j = j.saturating_sub(1);
        } else if t == 1 {
            i = i.saturating_sub(1);
        } else {
            j = j.saturating_sub(1);
        }
    }
    text.reverse();
    time.reverse();

    let mut out = vec![0.0_f32; tokens + 1];
    let mut k = skip;
    for idx in 0..text.len() {
        let same_as_prev = idx > 0 && text.get(idx) == text.get(idx - 1);
        if !same_as_prev {
            let t_val = time.get(idx).copied().unwrap_or(0) as f64;
            if let Some(dst) = out.get_mut(k) {
                *dst = (t_val * precision) as f32;
            }
            k += 1;
        }
    }
    if k > skip {
        let last_time = out.get(k - 1).copied().unwrap_or(0.0);
        if let Some(dst) = out.get_mut(k) {
            *dst = last_time;
        }
    }
    out
}

/// Computes the numerically stable log-softmax probability of `token` in `logits[row]`.
///
/// Mirrors `logProb` in `src/main/lyrics-sync/worker.ts`.
#[must_use]
pub fn log_prob(logits: &[f32], row: usize, vocab: usize, token: usize) -> f64 {
    if vocab == 0 || token >= vocab {
        return f64::NEG_INFINITY;
    }
    let off = row.saturating_mul(vocab);
    let Some(slice) = logits.get(off..off.saturating_add(vocab)) else {
        return f64::NEG_INFINITY;
    };
    let mut max = f64::NEG_INFINITY;
    for &v in slice {
        let vf = v as f64;
        if vf > max {
            max = vf;
        }
    }
    let mut sum = 0.0_f64;
    for &v in slice {
        sum += ((v as f64) - max).exp();
    }
    let target = slice.get(token).copied().unwrap_or(0.0) as f64;
    target - max - sum.ln()
}

/// Identifies lines barely heard (`< 0.08`) while a later unique line in the window is heard (`>= 0.35`).
#[must_use]
pub fn unsung_lines(line_p: &[LineProbe], window_length: f64, last: bool) -> Vec<usize> {
    line_p
        .iter()
        .enumerate()
        .filter_map(|(i, l)| {
            if l.p >= 0.08 {
                return None;
            }
            let later_heard = line_p.get(i + 1..).is_some_and(|rest| {
                rest.iter().any(|after| {
                    after.unique && after.p >= 0.35 && (last || after.start < window_length - 4.0)
                })
            });
            later_heard.then_some(l.line)
        })
        .collect()
}

static LINE_KEY_RE: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"[^\p{L}\p{N}]+").ok());

fn line_key(line: &str) -> String {
    let lower = line.to_lowercase();
    if let Some(re) = LINE_KEY_RE.as_ref() {
        re.replace_all(&lower, "").into_owned()
    } else {
        lower.chars().filter(|c| c.is_alphanumeric()).collect()
    }
}

/// For each lyric line, reports whether it appears only once in `lines`.
#[must_use]
pub fn sung_once<S: AsRef<str>>(lines: &[S]) -> Vec<bool> {
    let keys: Vec<String> = lines.iter().map(|l| line_key(l.as_ref())).collect();
    keys.iter()
        .map(|k| keys.iter().filter(|other| *other == k).count() == 1)
        .collect()
}

/// Maximum plausible word duration in seconds for a word containing `tokens` subword tokens.
#[must_use]
pub fn longest_word(tokens: usize) -> f64 {
    0.45 * (tokens as f64) + 0.6
}

/// Inserts unplaced lines evenly by word count between the surrounding placed lines.
#[must_use]
pub fn fill_gaps<S: AsRef<str>>(
    lines: &[S],
    found: &[Option<AlignedLine>],
    duration: f64,
) -> Vec<AlignedLine> {
    let mut out: Vec<AlignedLine> = Vec::new();
    let mut i = 0usize;
    while i < lines.len() {
        if let Some(Some(existing)) = found.get(i) {
            out.push(existing.clone());
            i += 1;
            continue;
        }
        let mut j = i;
        while j < lines.len() && found.get(j).and_then(Option::as_ref).is_none() {
            j += 1;
        }
        let gap: Vec<Vec<&str>> = lines
            .get(i..j)
            .unwrap_or(&[])
            .iter()
            .map(|l| l.as_ref().split_whitespace().collect())
            .collect();
        let n: usize = gap.iter().map(Vec::len).sum();
        let before = out.last();
        let after = found.get(j).and_then(Option::as_ref);
        // Roughly 0.4 s per word where nothing bounds the gap.
        let to = if let Some(a) = after {
            a.t
        } else {
            duration.min(before.map_or(0.0, |b| b.end) + (n as f64) * 0.4)
        };
        let from = if let Some(b) = before {
            b.end
        } else {
            0.0_f64.max(to - (n as f64) * 0.4)
        };
        let step = if n > 0 {
            0.0_f64.max(to - from) / (n as f64)
        } else {
            0.0
        };
        let mut at = from;
        for ws in gap {
            let mut words = Vec::with_capacity(ws.len());
            for (k, w) in ws.iter().enumerate() {
                let text = if k + 1 < ws.len() {
                    format!("{w} ")
                } else {
                    (*w).to_owned()
                };
                words.push(LyricWord {
                    t: at,
                    end: at + step,
                    text,
                    bg: None,
                });
                at += step;
            }
            let line_t = words.first().map_or(at, |w| w.t);
            out.push(AlignedLine {
                t: line_t,
                end: at,
                text: ws.join(" "),
                words,
            });
        }
        i = j;
    }
    out
}

static LETTER_RE: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"\p{L}").ok());
static SCRIPT_JA: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"[\u3040-\u30FF]").ok());
static SCRIPT_KO: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"[\uAC00-\uD7AF\u1100-\u11FF]").ok());
static SCRIPT_ZH: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"\p{Script=Han}").ok());
static SCRIPT_CYRILLIC: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"\p{Script=Cyrillic}").ok());
static SCRIPT_UK_EXTRA: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"[іїєґІЇЄҐ]").ok());
static SCRIPT_EL: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"\p{Script=Greek}").ok());
static SCRIPT_AR: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"\p{Script=Arabic}").ok());
static SCRIPT_HE: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"\p{Script=Hebrew}").ok());
static SCRIPT_TH: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"\p{Script=Thai}").ok());
static SCRIPT_HI: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"\p{Script=Devanagari}").ok());

fn count_matches(re: &Option<Regex>, text: &str) -> usize {
    re.as_ref().map_or(0, |r| r.find_iter(text).count())
}

/// Infers a Whisper language code from the script of the lyrics, or `None` for Latin scripts.
#[must_use]
pub fn language_of<S: AsRef<str>>(lines: &[S]) -> Option<&'static str> {
    let text: String = lines
        .iter()
        .map(AsRef::as_ref)
        .collect::<Vec<_>>()
        .join(" ");
    let letters = count_matches(&LETTER_RE, &text);
    if letters == 0 {
        return None;
    }
    let letters_f = letters as f64;
    let checks: [(&Option<Regex>, &'static str, f64); 9] = [
        (&SCRIPT_JA, "ja", 0.1),
        (&SCRIPT_KO, "ko", 0.4),
        (&SCRIPT_ZH, "zh", 0.4),
        (&SCRIPT_CYRILLIC, "ru", 0.4),
        (&SCRIPT_EL, "el", 0.4),
        (&SCRIPT_AR, "ar", 0.4),
        (&SCRIPT_HE, "he", 0.4),
        (&SCRIPT_TH, "th", 0.4),
        (&SCRIPT_HI, "hi", 0.4),
    ];
    for (re, lang, threshold) in checks {
        let n = count_matches(re, &text);
        if (n as f64) / letters_f > threshold {
            if lang == "ru" && count_matches(&SCRIPT_UK_EXTRA, &text) > 2 {
                return Some("uk");
            }
            return Some(lang);
        }
    }
    None
}

/// Returns `true` when an alignment placed at least half the lines with sufficient certainty.
#[must_use]
pub fn trustworthy(a: &Alignment) -> bool {
    a.coverage >= 0.5 && a.confidence >= 0.25
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn median_filter_mirrors_edges_and_removes_spike() {
        let filtered = median_filter(&[1.0, 1.0, 10.0, 1.0, 1.0], 3);
        assert_eq!(filtered, vec![1.0, 1.0, 1.0, 1.0, 1.0]);
    }

    #[test]
    fn token_times_returns_monotonic_starts() {
        let mut data = vec![0.0_f32; 4 * 6];
        // Token 0..4 attend strongly to frames 0, 1, 3, 5.
        for r in 0..4 {
            let peak = [0, 1, 3, 5][r];
            data[r * 6 + peak] = 10.0;
        }
        let layer = Attention {
            data,
            dims: [1, 1, 4, 6],
        };
        let times = token_times(&[layer], &[[0, 0]], 6, 1, 3, 0.02);
        assert_eq!(times.len(), 5);
        assert_eq!(times[0], 0.0);
        for w in times[1..4].windows(2) {
            assert!(w[1] >= w[0]);
        }
    }

    #[test]
    fn log_prob_matches_softmax() {
        let logits = [0.0_f32, 0.0, 0.0, 0.0];
        let lp = log_prob(&logits, 0, 4, 2);
        assert!((lp - (0.25_f64).ln()).abs() < 1e-6);
    }

    #[test]
    fn align_helpers_match_ts_behavior() {
        assert_eq!(
            sung_once(&["Hello!", "World", "hello"]),
            vec![false, true, false]
        );
        assert!((longest_word(2) - 1.5).abs() < 1e-9);
        assert_eq!(language_of(&["Привет мир"]), Some("ru"));
        assert_eq!(language_of(&["Привіт світ і ї є ґ"]), Some("uk"));
        assert_eq!(language_of(&["Hello world"]), None);
        assert_eq!(language_of(&["こんにちは世界"]), Some("ja"));

        let unsung = unsung_lines(
            &[
                LineProbe {
                    line: 0,
                    p: 0.02,
                    start: 1.0,
                    unique: true,
                },
                LineProbe {
                    line: 1,
                    p: 0.5,
                    start: 5.0,
                    unique: true,
                },
            ],
            30.0,
            false,
        );
        assert_eq!(unsung, vec![0]);

        let filled = fill_gaps(&["one two", "three four"], &[None, None], 10.0);
        assert_eq!(filled.len(), 2);
        assert_eq!(filled[0].text, "one two");
        assert_eq!(filled[1].text, "three four");
        assert!(trustworthy(&Alignment {
            lines: filled,
            confidence: 0.3,
            coverage: 0.6,
        }));
    }
}
