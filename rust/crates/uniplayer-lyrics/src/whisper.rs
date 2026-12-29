//! Optional desktop-only local lyrics auto-sync manager.
//!
//! When the `desktop-whisper` feature is enabled, this module provides the pinned Whisper ONNX
//! model catalog (`base` and `small`), SHA-256 verified downloads, cached alignment results, and
//! a pluggable [`WhisperRunner`] trait for executing forced alignment without coupling this crate
//! directly to any ONNX runtime. When disabled (default / Android), `status()` cleanly reports
//! unavailability.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};
#[cfg(feature = "desktop-whisper")]
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use uniplayer_types::{SyncRequest, SyncResult};

/// Bumped when the alignment logic or cache key layout changes so older cached entries are invalidated.
pub const ALIGN_VERSION: u32 = 8;

#[cfg(feature = "desktop-whisper")]
const MAX_SAVED_SONGS: usize = 500;
#[cfg(feature = "desktop-whisper")]
const WINDOW_S: usize = 30;
#[cfg(feature = "desktop-whisper")]
const MAX_TOKENS: usize = 220;
#[cfg(feature = "desktop-whisper")]
const LOOK_AHEAD: [f64; 4] = [4.0, 8.0, 12.0, 16.0];
#[cfg(feature = "desktop-whisper")]
const MIN_CHECK_P: f64 = 0.08;

/// Errors returned by [`LyricsSyncManager`] operations.
#[derive(Debug, Error)]
pub enum LyricsSyncError {
    /// Auto-sync is not compiled into this build or unsupported on this platform.
    #[error("{0}")]
    Unavailable(String),
    /// The selected Whisper model files have not been downloaded yet.
    #[error("the model isn't downloaded")]
    ModelMissing,
    /// No inference runner has been attached.
    #[error("no whisper runner configured")]
    NoRunner,
    /// Alignment was cancelled before completion.
    #[error("lyrics auto-sync cancelled")]
    Cancelled,
    /// Download, verification, or filesystem error.
    #[error("{0}")]
    Io(String),
    /// Inference runner reported an error.
    #[error("{0}")]
    Inference(String),
}

/// Specific reason local lyrics auto-sync cannot run for a track.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LyricsSyncUnavailableReason {
    /// Auto-sync is turned off in user preferences.
    Disabled,
    /// Selected Whisper model files are not downloaded yet.
    MissingModel,
    /// Feature is not compiled in, platform is unsupported, or no alignment runner is attached.
    Unsupported,
}

/// Explicit IPC response for `lyricsSync:before`.
///
/// Separates a fresh cache miss from a saved timed match, a saved non-match (`noMatch`), and
/// unavailability (`disabled`, `missingModel`, `unsupported`), so the frontend never confuses a
/// cache miss with a failed run or triggers infinite auto-retries.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum LyricsSyncBefore {
    /// No cached entry exists for this key; caller may start alignment once if engine is ready.
    Miss,
    /// A cached alignment or timing-fit result exists for this key.
    Ready {
        /// Cached aligned lines or timing transform.
        result: SyncResult,
    },
    /// A completed run for this exact key produced no reliable match.
    NoMatch,
    /// Local auto-sync cannot run right now.
    Unavailable {
        /// Specific unavailability reason.
        reason: LyricsSyncUnavailableReason,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SavedEntry {
    result: Option<SyncResult>,
    at: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SavedDoc {
    #[serde(default)]
    by_key: HashMap<String, SavedEntry>,
}

/// Splits plain lyrics into trimmed non-empty lines matching the renderer display.
#[must_use]
pub fn plain_lines(plain: &str) -> Vec<String> {
    plain
        .split('\n')
        .map(|l| l.trim_end_matches('\r').trim().to_owned())
        .filter(|l| !l.is_empty())
        .collect()
}

fn lock_unpoison<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    match m.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

#[cfg(feature = "desktop-whisper")]
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn source_tag(source: uniplayer_types::LyricsSource) -> &'static str {
    match source {
        uniplayer_types::LyricsSource::Lrclib => "lrclib",
        uniplayer_types::LyricsSource::Betterlyrics => "betterlyrics",
        uniplayer_types::LyricsSource::Unison => "unison",
        uniplayer_types::LyricsSource::Own => "own",
        uniplayer_types::LyricsSource::Community => "community",
    }
}

#[cfg(feature = "desktop-whisper")]
fn is_manual_timed_request(req: &SyncRequest) -> bool {
    matches!(
        req.source,
        uniplayer_types::LyricsSource::Own | uniplayer_types::LyricsSource::Community
    ) && req.times.as_ref().is_some_and(|t| !t.is_empty())
}

fn cache_key_for_engine(engine_id: &str, accurate: bool, q: &SyncRequest) -> String {
    let model = if accurate { "small" } else { "base" };
    let lines = plain_lines(&q.plain);
    let lang = crate::timing::language_of(&lines).unwrap_or("auto");
    let canonical_plain = lines.join("\n");
    let text_hash = sha256_hex(canonical_plain.as_bytes());
    let short_text = text_hash.get(..16).unwrap_or(&text_hash);
    let times_tag = match q
        .times
        .as_ref()
        .filter(|t| !t.is_empty() && t.len() == lines.len())
    {
        Some(times) => {
            let mut hasher = Sha256::new();
            for &t in times {
                hasher.update(t.to_bits().to_le_bytes());
            }
            let digest = hasher.finalize();
            let mut hex = String::with_capacity(16);
            for b in digest.iter().take(8) {
                hex.push_str(&format!("{b:02x}"));
            }
            format!(":check:{hex}")
        }
        None => String::new(),
    };
    format!(
        "v{ALIGN_VERSION}:{engine_id}:{model}:{lang}:track:{}:{}:{}:{short_text}{times_tag}",
        q.track_id,
        source_tag(q.source),
        q.lyrics_id
    )
}

/// Computes the persistent cache key for an alignment request using the default `"whisper"` engine tag.
///
/// The key encodes engine version, model variant, inferred lyrics language, streamed track identity,
/// lyrics source/ID, canonical plain-text revision hash, and (when fitting timings) source timestamps.
#[must_use]
pub fn cache_key(accurate: bool, q: &SyncRequest) -> String {
    cache_key_for_engine("whisper", accurate, q)
}

#[cfg(feature = "desktop-whisper")]
mod desktop {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use async_trait::async_trait;
    use sha2::{Digest, Sha256};
    use tokio::io::AsyncWriteExt;
    use uniplayer_net::HttpClientFactory;
    use uniplayer_store::JsonFile;
    use uniplayer_types::{
        LyricWord, LyricsSyncModelName, LyricsSyncModelState, LyricsSyncStatus, SyncRequest,
        SyncResult, SyncedLine,
    };

    use crate::fit_timing::fit_timing;
    use crate::timing::{
        AlignedLine, Alignment, LineProbe, SAMPLE_RATE, fill_gaps, longest_word, sung_once,
        trustworthy, unsung_lines,
    };

    use super::{
        LOOK_AHEAD, LyricsSyncBefore, LyricsSyncError, LyricsSyncUnavailableReason,
        MAX_SAVED_SONGS, MAX_TOKENS, MIN_CHECK_P, SavedDoc, SavedEntry, WINDOW_S,
        cache_key_for_engine, is_manual_timed_request, lock_unpoison, now_ms, plain_lines,
    };

    /// Metadata for a single pinned HuggingFace model file.
    #[derive(Debug, Clone, Copy)]
    pub struct ModelFile {
        /// Relative file path inside the model directory.
        pub path: &'static str,
        /// Expected byte length.
        pub size: u64,
        /// Expected lowercase hex SHA-256 checksum.
        pub sha256: &'static str,
    }

    /// Pinned Whisper ONNX model specification.
    #[derive(Debug, Clone, Copy)]
    pub struct ModelSpec {
        /// HuggingFace repository ID.
        pub id: &'static str,
        /// Pinned git commit revision.
        pub revision: &'static str,
        /// Files belonging to this model.
        pub files: &'static [ModelFile],
    }

    const BASE_FILES: &[ModelFile] = &[
        ModelFile {
            path: "config.json",
            size: 2243,
            sha256: "f4d0608f7d918166da7edb3e188de5ef1bfe70d9802e785d271fd88111e9cf4b",
        },
        ModelFile {
            path: "generation_config.json",
            size: 3832,
            sha256: "61070cf8de25b1e9256e8e102ded49d8d24a8369ed36ef84fdf21549e68125a0",
        },
        ModelFile {
            path: "preprocessor_config.json",
            size: 339,
            sha256: "a6a76d28c93edb273669eb9e0b0636a2bddbb1272c3261e47b7ca6dfdbac1b8d",
        },
        ModelFile {
            path: "tokenizer.json",
            size: 2_480_466,
            sha256: "27fc476bfe7f17299480be2273fc0608e4d5a99aba2ab5dec5374b4482d1a566",
        },
        ModelFile {
            path: "tokenizer_config.json",
            size: 282_682,
            sha256: "2e036e4dbacfdeb7242c7d4ec4149f4a16e86026048f94d1637e3a8ee9c6a573",
        },
        ModelFile {
            path: "onnx/encoder_model_quantized.onnx",
            size: 23_159_167,
            sha256: "2714484ebe1bae7c1646e8eadb768bb9d415cf11763466d21f23039a29c62e6f",
        },
        ModelFile {
            path: "onnx/decoder_model_merged_quantized.onnx",
            size: 53_712_708,
            sha256: "cf9a8d5bcddc0917a0078135b484cedcaf44f28909cd91910abd29dced9171db",
        },
    ];

    const SMALL_FILES: &[ModelFile] = &[
        ModelFile {
            path: "config.json",
            size: 2227,
            sha256: "457854d452f17661e197d74aee12b8e74fb75ba30ebfaa7426d0d61ea1e08a18",
        },
        ModelFile {
            path: "generation_config.json",
            size: 3893,
            sha256: "f538b28220c6a6d6f1af1458d4141cacb4ef4963df3de98a19490440c412ddf0",
        },
        ModelFile {
            path: "preprocessor_config.json",
            size: 339,
            sha256: "a6a76d28c93edb273669eb9e0b0636a2bddbb1272c3261e47b7ca6dfdbac1b8d",
        },
        ModelFile {
            path: "tokenizer.json",
            size: 2_480_466,
            sha256: "27fc476bfe7f17299480be2273fc0608e4d5a99aba2ab5dec5374b4482d1a566",
        },
        ModelFile {
            path: "tokenizer_config.json",
            size: 282_683,
            sha256: "2a4c4281cf9f51ac6ccc406fdc711a087afe6530f671fa7b80953edc498275ce",
        },
        ModelFile {
            path: "onnx/encoder_model_quantized.onnx",
            size: 92_240_498,
            sha256: "9f5635b596e6084045c7426ca6f6f99db8ce606ea895397c3b4a3c0aa3f9b070",
        },
        ModelFile {
            path: "onnx/decoder_model_merged_quantized.onnx",
            size: 156_795_750,
            sha256: "c831996a6d5a535cf17447b0d7ecc36da6b72696e6fb906852ba6136b9199abb",
        },
    ];

    /// Pinned Whisper models mirroring `src/main/lyrics-sync/model-files.ts`.
    pub const MODELS: [ModelSpec; 2] = [
        ModelSpec {
            id: "onnx-community/whisper-base_timestamped",
            revision: "608c49e61301901684bc36cac8f74b95ff6b5a8e",
            files: BASE_FILES,
        },
        ModelSpec {
            id: "onnx-community/whisper-small_timestamped",
            revision: "65caa70f294b46e1c33ff820aae6b16d048ab818",
            files: SMALL_FILES,
        },
    ];

    fn spec_for(name: LyricsSyncModelName) -> &'static ModelSpec {
        match name {
            LyricsSyncModelName::Base => &MODELS[0],
            LyricsSyncModelName::Small => &MODELS[1],
        }
    }

    /// Total download size in bytes for the requested model variant.
    #[must_use]
    pub fn model_bytes(name: LyricsSyncModelName) -> u64 {
        spec_for(name).files.iter().map(|f| f.size).sum()
    }

    /// Download URL for one file in the requested pinned model revision.
    #[must_use]
    pub fn model_url(name: LyricsSyncModelName, path: &str) -> String {
        let spec = spec_for(name);
        format!(
            "https://huggingface.co/{}/resolve/{}/{path}",
            spec.id, spec.revision
        )
    }

    /// Output of one forced-alignment window pass from a [`WhisperRunner`].
    #[derive(Debug, Clone)]
    pub struct WindowResult {
        /// Per-token start time in seconds from the window start.
        pub starts: Vec<f64>,
        /// End time in seconds of the final token relative to the window start.
        pub end: f64,
        /// Per-token probability (`0.0..=1.0`).
        pub p: Vec<f64>,
    }

    /// Pluggable desktop inference backend for forced lyric alignment.
    #[async_trait]
    pub trait WhisperRunner: Send + Sync {
        /// Identifier/version tag of this runner implementation included in cache keys.
        fn engine_id(&self) -> &str {
            "whisper"
        }

        /// Encodes a word (with leading space) into Whisper token IDs.
        fn encode(&self, word: &str) -> Vec<u32>;

        /// Aligns `ids` inside a mono 16 kHz PCM window (up to 30 s).
        async fn forward(
            &self,
            window: &[f32],
            ids: &[u32],
        ) -> Result<WindowResult, LyricsSyncError>;
    }

    struct SyncState {
        accurate: bool,
        downloading: Option<(LyricsSyncModelName, f64)>,
        failed: Option<String>,
        busy: bool,
        runner: Option<Arc<dyn WhisperRunner>>,
        cancel_epoch: u64,
        active_cancel: Option<Arc<AtomicBool>>,
    }

    struct JobCleanupGuard<'a> {
        state: &'a Mutex<SyncState>,
        flag: Arc<AtomicBool>,
    }

    impl<'a> JobCleanupGuard<'a> {
        fn enter(state: &'a Mutex<SyncState>, flag: Arc<AtomicBool>) -> Self {
            let mut guard = lock_unpoison(state);
            guard.busy = true;
            guard.active_cancel = Some(Arc::clone(&flag));
            drop(guard);
            Self { state, flag }
        }
    }

    impl Drop for JobCleanupGuard<'_> {
        fn drop(&mut self) {
            let mut guard = lock_unpoison(self.state);
            guard.busy = false;
            if guard
                .active_cancel
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(active, &self.flag))
            {
                guard.active_cancel = None;
            }
        }
    }

    fn file_of(root: &Path, name: LyricsSyncModelName, rel: &str) -> PathBuf {
        root.join(spec_for(name).id).join(rel)
    }

    fn file_present(root: &Path, name: LyricsSyncModelName, f: &ModelFile) -> bool {
        let path = file_of(root, name, f.path);
        std::fs::metadata(path).is_ok_and(|meta| meta.len() == f.size)
    }

    fn have_model(root: &Path, name: LyricsSyncModelName) -> bool {
        spec_for(name)
            .files
            .iter()
            .all(|f| file_present(root, name, f))
    }

    #[derive(Clone)]
    struct Word {
        text: String,
        line: usize,
        ids: Vec<u32>,
        t: Option<f64>,
        end: Option<f64>,
        p: Option<f64>,
    }

    fn line_key(line: &str) -> String {
        line.to_lowercase()
            .chars()
            .filter(|c| c.is_alphanumeric())
            .collect()
    }

    async fn run_align(
        audio: &[f32],
        lines: &[String],
        runner: &dyn WhisperRunner,
        cancel: &AtomicBool,
    ) -> Result<Alignment, LyricsSyncError> {
        let mut words = Vec::new();
        for (line_idx, text) in lines.iter().enumerate() {
            for w in text.split_whitespace() {
                let ids = runner.encode(&format!(" {w}"));
                if !ids.is_empty() {
                    words.push(Word {
                        text: w.to_owned(),
                        line: line_idx,
                        ids,
                        t: None,
                        end: None,
                        p: None,
                    });
                }
            }
        }
        let unique = sung_once(lines);
        let duration = audio.len() as f64 / SAMPLE_RATE as f64;
        let mut seek = 0.0_f64;
        let mut next = 0usize;
        let mut looked_for: Option<usize> = None;
        let max_rounds = 40 + words.len();

        for _ in 0..max_rounds {
            if cancel.load(Ordering::Acquire) {
                return Err(LyricsSyncError::Cancelled);
            }
            if next >= words.len() || seek >= duration - 1.0 {
                break;
            }
            let from = (seek * SAMPLE_RATE as f64).floor().max(0.0) as usize;
            let win_samples = WINDOW_S * SAMPLE_RATE;
            let end_sample = audio.len().min(from.saturating_add(win_samples));
            let length = end_sample.saturating_sub(from) as f64 / SAMPLE_RATE as f64;
            let last = end_sample >= audio.len();

            let mut take_indices = Vec::new();
            let mut tokens = 0usize;
            for (k, w) in words.iter().enumerate().skip(next) {
                if tokens + w.ids.len() > MAX_TOKENS {
                    break;
                }
                take_indices.push(k);
                tokens += w.ids.len();
            }
            if take_indices.is_empty() {
                break;
            }
            let flat_ids: Vec<u32> = take_indices
                .iter()
                .filter_map(|&k| words.get(k))
                .flat_map(|w| w.ids.iter().copied())
                .collect();

            let place = |at: f64| {
                let flat_ids = flat_ids.clone();
                let words_ref = &words;
                let take_ref = &take_indices;
                let unique_ref = &unique;
                async move {
                    if cancel.load(Ordering::Acquire) {
                        return Err(LyricsSyncError::Cancelled);
                    }
                    let start = (at * SAMPLE_RATE as f64).floor().max(0.0) as usize;
                    let slice_end = audio.len().min(start.saturating_add(win_samples));
                    let slice = audio.get(start..slice_end).unwrap_or(&[]);
                    let r = runner.forward(slice, &flat_ids).await?;
                    if cancel.load(Ordering::Acquire) {
                        return Err(LyricsSyncError::Cancelled);
                    }
                    let mut k = 0usize;
                    let mut starts = Vec::with_capacity(take_ref.len());
                    let mut probs = Vec::with_capacity(take_ref.len());
                    for &wi in take_ref {
                        let Some(w) = words_ref.get(wi) else {
                            continue;
                        };
                        starts.push(r.starts.get(k).copied().unwrap_or(0.0));
                        let mut log_sum = 0.0_f64;
                        for j in 0..w.ids.len() {
                            let pj = r.p.get(k + j).copied().unwrap_or(0.0).max(1e-9);
                            log_sum += pj.ln();
                        }
                        probs.push((log_sum / w.ids.len() as f64).exp());
                        k += w.ids.len();
                    }
                    let mut line_order = Vec::new();
                    for &wi in take_ref {
                        if let Some(w) = words_ref.get(wi) {
                            if !line_order.contains(&w.line) {
                                line_order.push(w.line);
                            }
                        }
                    }
                    let here: Vec<LineProbe> = line_order
                        .into_iter()
                        .map(|line_idx| {
                            let idxs: Vec<usize> = take_ref
                                .iter()
                                .enumerate()
                                .filter_map(|(pos, &wi)| {
                                    words_ref
                                        .get(wi)
                                        .filter(|w| w.line == line_idx)
                                        .map(|_| pos)
                                })
                                .collect();
                            let p_mean = if idxs.is_empty() {
                                0.0
                            } else {
                                idxs.iter().filter_map(|&pos| probs.get(pos)).sum::<f64>()
                                    / idxs.len() as f64
                            };
                            let line_start = idxs
                                .first()
                                .and_then(|&pos| starts.get(pos))
                                .copied()
                                .unwrap_or(0.0);
                            LineProbe {
                                line: line_idx,
                                p: p_mean,
                                start: line_start,
                                unique: unique_ref.get(line_idx).copied().unwrap_or(false),
                            }
                        })
                        .collect();
                    Ok::<_, LyricsSyncError>((r, starts, probs, here))
                }
            };

            let (r, starts, probs, here) = place(seek).await?;
            let first_p = here.first().map_or(0.0, |h| h.p);
            if !last && first_p < 0.15 && looked_for != Some(next) {
                looked_for = Some(next);
                let mut best_shift = 0.0_f64;
                let mut best_p = first_p;
                for shift in LOOK_AHEAD {
                    if seek + shift > duration - 2.0 {
                        break;
                    }
                    let (_, _, _, probe_here) = place(seek + shift).await?;
                    let p = probe_here.first().map_or(0.0, |h| h.p);
                    if p > best_p {
                        best_shift = shift;
                        best_p = p;
                    }
                }
                if best_shift > 0.0 && best_p >= 0.25 && best_p > first_p + 0.1 {
                    seek += best_shift;
                    continue;
                }
            }

            for (pos, &wi) in take_indices.iter().enumerate() {
                if let (Some(w), Some(&p)) = (words.get_mut(wi), probs.get(pos)) {
                    w.p = Some(p);
                }
            }

            let unsung = unsung_lines(&here, length, last);
            if !unsung.is_empty() {
                words.retain(|w| !unsung.contains(&w.line));
                if let Some(idx) = words.iter().position(|w| w.t.is_none()) {
                    next = idx;
                    continue;
                }
                break;
            }

            let mut kept = 0usize;
            for (pos, &wi) in take_indices.iter().enumerate() {
                let st = starts.get(pos).copied().unwrap_or(0.0);
                let end = if pos + 1 < take_indices.len() {
                    starts.get(pos + 1).copied().unwrap_or(r.end)
                } else {
                    r.end
                };
                if !last && (st > length - 4.0 || end > length - 0.3) {
                    break;
                }
                if let Some(w) = words.get_mut(wi) {
                    let clamped_start = st.max(end - longest_word(w.ids.len()));
                    w.t = Some(seek + clamped_start);
                    w.end = Some(seek + end);
                }
                kept += 1;
            }
            if kept == 0 {
                seek += 10.0;
                continue;
            }
            next += kept;
            let last_end = words
                .get(next.saturating_sub(1))
                .and_then(|w| w.end)
                .unwrap_or(seek);
            seek = (seek + 1.0).max(last_end);
        }

        let placed: Vec<&Word> = words.iter().filter(|w| w.t.is_some()).collect();
        let mut found = Vec::with_capacity(lines.len());
        let mut placed_lines = 0usize;
        for line_idx in 0..lines.len() {
            let ws: Vec<&Word> = words.iter().filter(|w| w.line == line_idx).collect();
            if ws.is_empty() || ws.iter().any(|w| w.t.is_none()) {
                found.push(None);
                continue;
            }
            placed_lines += 1;
            let t = ws.first().and_then(|w| w.t).unwrap_or(0.0);
            let end = ws.last().and_then(|w| w.end).unwrap_or(t);
            let text = ws
                .iter()
                .map(|w| w.text.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            let line_words: Vec<LyricWord> = ws
                .iter()
                .enumerate()
                .map(|(i, w)| LyricWord {
                    t: w.t.unwrap_or(t),
                    end: w.end.unwrap_or(end),
                    text: if i + 1 < ws.len() {
                        format!("{} ", w.text)
                    } else {
                        w.text.clone()
                    },
                    bg: None,
                })
                .collect();
            found.push(Some(AlignedLine {
                t,
                end,
                text,
                words: line_words,
            }));
        }
        let confidence = if placed.is_empty() {
            0.0
        } else {
            placed.iter().filter_map(|w| w.p).sum::<f64>() / placed.len() as f64
        };
        let coverage = if lines.is_empty() {
            0.0
        } else {
            placed_lines as f64 / lines.len() as f64
        };
        Ok(Alignment {
            lines: fill_gaps(lines, &found, duration),
            confidence,
            coverage,
        })
    }

    async fn run_heard_times(
        audio: &[f32],
        lines: &[String],
        times: &[f64],
        runner: &dyn WhisperRunner,
        cancel: &AtomicBool,
    ) -> Result<Vec<(f64, f64)>, LyricsSyncError> {
        let duration = audio.len() as f64 / SAMPLE_RATE as f64;
        let keys: Vec<String> = lines.iter().map(|l| line_key(l)).collect();
        let room: Vec<f64> = (0..lines.len())
            .map(|i| {
                let mut best = f64::INFINITY;
                for j in 0..lines.len() {
                    if j != i && keys.get(j) == keys.get(i) {
                        if let (Some(&tj), Some(&ti)) = (times.get(j), times.get(i)) {
                            best = best.min((tj - ti).abs() / 2.0);
                        }
                    }
                }
                best
            })
            .collect();

        let fractions: &[f64] = if lines.len() >= 12 {
            &[0.1, 0.3, 0.5, 0.7, 0.9]
        } else if lines.len() >= 6 {
            &[0.2, 0.6]
        } else {
            &[0.0]
        };
        let mut anchors = Vec::new();
        for f in fractions {
            let idx = (f * lines.len() as f64).floor() as usize;
            if !anchors.contains(&idx) {
                anchors.push(idx);
            }
        }

        let win_samples = WINDOW_S * SAMPLE_RATE;
        let mut out = Vec::new();
        for first in anchors {
            if cancel.load(Ordering::Acquire) {
                return Err(LyricsSyncError::Cancelled);
            }
            let block_lines = lines.get(first..lines.len().min(first + 4)).unwrap_or(&[]);
            let block: Vec<(usize, Vec<Vec<u32>>)> = block_lines
                .iter()
                .enumerate()
                .map(|(offset, text)| {
                    let word_ids = text
                        .split_whitespace()
                        .map(|w| runner.encode(&format!(" {w}")))
                        .collect();
                    (first + offset, word_ids)
                })
                .collect();
            let first_time = times.get(first).copied().unwrap_or(0.0);
            let from = 0.0_f64.max((first_time - 12.0).min(duration - WINDOW_S as f64));
            let start = (from * SAMPLE_RATE as f64).floor().max(0.0) as usize;
            let flat_ids: Vec<u32> = block
                .iter()
                .flat_map(|(_, ws)| ws.iter().flat_map(|ids| ids.iter().copied()))
                .collect();
            if flat_ids.is_empty() || flat_ids.len() > MAX_TOKENS {
                continue;
            }
            let slice_end = audio.len().min(start.saturating_add(win_samples));
            let r = runner
                .forward(audio.get(start..slice_end).unwrap_or(&[]), &flat_ids)
                .await?;
            if cancel.load(Ordering::Acquire) {
                return Err(LyricsSyncError::Cancelled);
            }
            let mut k = 0usize;
            for (line_idx, ws) in block {
                let mut log_p_sum = 0.0_f64;
                let mut line_start = f64::NAN;
                for (wi, ids) in ws.iter().enumerate() {
                    if wi == 0 {
                        let st = r.starts.get(k).copied().unwrap_or(0.0);
                        let end = r.starts.get(k + ids.len()).copied().unwrap_or(r.end);
                        line_start = st.max(end - longest_word(ids.len()));
                    }
                    let mut w_log = 0.0_f64;
                    for j in 0..ids.len() {
                        w_log += r.p.get(k + j).copied().unwrap_or(0.0).max(1e-9).ln();
                    }
                    if !ids.is_empty() {
                        log_p_sum += w_log / ids.len() as f64;
                    }
                    k += ids.len();
                }
                if !ws.is_empty() && line_start.is_finite() {
                    let at = from + line_start;
                    let src_t = times.get(line_idx).copied().unwrap_or(0.0);
                    let max_room = room.get(line_idx).copied().unwrap_or(f64::INFINITY);
                    if (log_p_sum / ws.len() as f64).exp() >= MIN_CHECK_P
                        && (at - src_t).abs() < max_room
                    {
                        out.push((src_t, at));
                    }
                }
            }
        }
        Ok(out)
    }

    fn is_intel_mac() -> bool {
        cfg!(all(target_os = "macos", target_arch = "x86_64"))
    }

    /// Manages Whisper model downloads, cached alignment results, and forced alignment jobs.
    pub struct LyricsSyncManager {
        models_root: PathBuf,
        http: Arc<HttpClientFactory>,
        saved: JsonFile<SavedDoc>,
        state: Arc<Mutex<SyncState>>,
        job_lock: tokio::sync::Mutex<()>,
    }

    impl LyricsSyncManager {
        /// Creates a new manager storing models under `<data_dir>/models` and results in `lyrics-sync.json`.
        pub fn new(data_dir: PathBuf, http: Arc<HttpClientFactory>) -> Self {
            let models_root = data_dir.join("models");
            let saved = JsonFile::new(data_dir.join("lyrics-sync.json"), SavedDoc::default());
            Self {
                models_root,
                http,
                saved,
                state: Arc::new(Mutex::new(SyncState {
                    accurate: false,
                    downloading: None,
                    failed: None,
                    busy: false,
                    runner: None,
                    cancel_epoch: 0,
                    active_cancel: None,
                })),
                job_lock: tokio::sync::Mutex::new(()),
            }
        }

        /// Switches between the default `base` model and the higher-accuracy `small` model.
        pub fn set_accurate(&self, accurate: bool) {
            lock_unpoison(&self.state).accurate = accurate;
        }

        /// Attaches a desktop [`WhisperRunner`] implementation used by [`Self::sync_words`].
        pub fn set_runner(&self, runner: Option<Arc<dyn WhisperRunner>>) {
            lock_unpoison(&self.state).runner = runner;
        }

        /// Cancels any active or queued alignment job so it will not write a negative cache entry.
        pub fn cancel(&self) {
            let mut state = lock_unpoison(&self.state);
            state.cancel_epoch = state.cancel_epoch.wrapping_add(1);
            if let Some(flag) = &state.active_cancel {
                flag.store(true, Ordering::Release);
            }
        }

        /// Returns an explicit error status snapshot when the current platform cannot run Whisper.
        #[must_use]
        pub fn unavailable_status(&self, reason: &str) -> LyricsSyncStatus {
            let state = lock_unpoison(&self.state);
            let name = if state.accurate {
                LyricsSyncModelName::Small
            } else {
                LyricsSyncModelName::Base
            };
            let size_mb = (model_bytes(name) as f64 / 1_000_000.0).round();
            LyricsSyncStatus {
                name,
                model: LyricsSyncModelState::Error,
                progress: 0.0,
                error: reason.to_owned(),
                size_mb,
                busy: false,
            }
        }

        /// Returns the current model availability and job status snapshot.
        ///
        /// Reports `Ready` only when the platform is supported, a [`WhisperRunner`] handler is
        /// attached, and all pinned model files exist on disk.
        #[must_use]
        pub fn status(&self) -> LyricsSyncStatus {
            let state = lock_unpoison(&self.state);
            let name = if state.accurate {
                LyricsSyncModelName::Small
            } else {
                LyricsSyncModelName::Base
            };
            let size_mb = (model_bytes(name) as f64 / 1_000_000.0).round();
            if is_intel_mac() {
                return LyricsSyncStatus {
                    name,
                    model: LyricsSyncModelState::Error,
                    progress: 0.0,
                    error: "Local lyrics auto-sync is not supported on Intel Macs".to_owned(),
                    size_mb,
                    busy: false,
                };
            }
            if state.runner.is_none() {
                return LyricsSyncStatus {
                    name,
                    model: LyricsSyncModelState::Error,
                    progress: 0.0,
                    error: LyricsSyncError::NoRunner.to_string(),
                    size_mb,
                    busy: false,
                };
            }
            let (model, progress, error) = match state.downloading {
                Some((dl_name, prog)) if dl_name == name => {
                    (LyricsSyncModelState::Downloading, prog, String::new())
                }
                _ if have_model(&self.models_root, name) => {
                    (LyricsSyncModelState::Ready, 0.0, String::new())
                }
                _ => match &state.failed {
                    Some(err) => (LyricsSyncModelState::Error, 0.0, err.clone()),
                    None => (LyricsSyncModelState::Missing, 0.0, String::new()),
                },
            };
            LyricsSyncStatus {
                name,
                model,
                progress,
                error,
                size_mb,
                busy: state.busy,
            }
        }

        /// Starts downloading missing files for the selected model, verifying each SHA-256.
        pub fn download_model(&self) -> LyricsSyncStatus {
            let name = {
                let mut state = lock_unpoison(&self.state);
                let name = if state.accurate {
                    LyricsSyncModelName::Small
                } else {
                    LyricsSyncModelName::Base
                };
                if is_intel_mac()
                    || state.runner.is_none()
                    || state.downloading.is_some()
                    || have_model(&self.models_root, name)
                {
                    drop(state);
                    return self.status();
                }
                state.downloading = Some((name, 0.0));
                state.failed = None;
                name
            };

            let models_root = self.models_root.clone();
            let http = Arc::clone(&self.http);
            let state = Arc::clone(&self.state);
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    let result = download_files(&models_root, name, &http, &state).await;
                    let mut guard = lock_unpoison(&state);
                    if let Err(err) = result {
                        tracing::warn!(error = %err, "lyrics sync: model download failed");
                        guard.failed = Some(err.to_string());
                    }
                    guard.downloading = None;
                });
            } else {
                let mut guard = lock_unpoison(&self.state);
                guard.failed = Some("no async runtime available for model download".to_owned());
                guard.downloading = None;
            }
            self.status()
        }

        /// Deletes both downloaded Whisper model directories when no download is active.
        pub fn delete_model(&self) -> LyricsSyncStatus {
            if lock_unpoison(&self.state).downloading.is_none() {
                for spec in MODELS {
                    let _ = std::fs::remove_dir_all(self.models_root.join(spec.id));
                }
            }
            self.status()
        }

        /// Evaluates the explicit `lyricsSync:before` contract for `req`.
        #[must_use]
        pub fn before(
            &self,
            req: &SyncRequest,
            enabled: bool,
            platform_supported: bool,
        ) -> LyricsSyncBefore {
            if !enabled {
                return LyricsSyncBefore::Unavailable {
                    reason: LyricsSyncUnavailableReason::Disabled,
                };
            }
            if !platform_supported || is_intel_mac() {
                return LyricsSyncBefore::Unavailable {
                    reason: LyricsSyncUnavailableReason::Unsupported,
                };
            }
            let (accurate, model_name, engine_id) = {
                let state = lock_unpoison(&self.state);
                let Some(runner) = state.runner.as_ref() else {
                    return LyricsSyncBefore::Unavailable {
                        reason: LyricsSyncUnavailableReason::Unsupported,
                    };
                };
                let model_name = if state.accurate {
                    LyricsSyncModelName::Small
                } else {
                    LyricsSyncModelName::Base
                };
                (state.accurate, model_name, runner.engine_id().to_owned())
            };
            if is_manual_timed_request(req) {
                return LyricsSyncBefore::Unavailable {
                    reason: LyricsSyncUnavailableReason::Unsupported,
                };
            }
            if !have_model(&self.models_root, model_name) {
                return LyricsSyncBefore::Unavailable {
                    reason: LyricsSyncUnavailableReason::MissingModel,
                };
            }
            let key = cache_key_for_engine(&engine_id, accurate, req);
            match self.saved.get().by_key.get(&key) {
                Some(entry) => match &entry.result {
                    Some(res) => LyricsSyncBefore::Ready {
                        result: res.clone(),
                    },
                    None => LyricsSyncBefore::NoMatch,
                },
                None => LyricsSyncBefore::Miss,
            }
        }

        /// Returns a previously saved alignment result: `Some(res)` when cached, `None` when not run yet.
        #[must_use]
        pub fn synced_before(&self, req: &SyncRequest) -> Option<Option<SyncResult>> {
            let (accurate, engine_id) = {
                let state = lock_unpoison(&self.state);
                let engine_id = state
                    .runner
                    .as_ref()
                    .map_or_else(|| "whisper".to_owned(), |r| r.engine_id().to_owned());
                (state.accurate, engine_id)
            };
            let key = cache_key_for_engine(&engine_id, accurate, req);
            self.saved.get().by_key.get(&key).map(|e| e.result.clone())
        }

        /// Runs forced alignment (or timing check when `req.times` is set) and caches the result.
        pub async fn sync_words(
            &self,
            req: &SyncRequest,
            pcm: &[f32],
        ) -> Result<Option<SyncResult>, LyricsSyncError> {
            self.sync_words_with_force(req, pcm, false).await
        }

        /// Runs forced alignment, optionally bypassing a cached `noMatch` when `force` is `true`
        /// for an explicit manual retry. Cancelled runs never cache a negative result.
        pub async fn sync_words_with_force(
            &self,
            req: &SyncRequest,
            pcm: &[f32],
            force: bool,
        ) -> Result<Option<SyncResult>, LyricsSyncError> {
            let start_epoch = lock_unpoison(&self.state).cancel_epoch;
            let _job_guard = self.job_lock.lock().await;
            let (accurate, runner, current_epoch) = {
                let state = lock_unpoison(&self.state);
                (state.accurate, state.runner.clone(), state.cancel_epoch)
            };
            if current_epoch != start_epoch {
                return Err(LyricsSyncError::Cancelled);
            }
            if is_intel_mac() {
                return Err(LyricsSyncError::Unavailable(
                    "Local lyrics auto-sync is not supported on Intel Macs".to_owned(),
                ));
            }
            if is_manual_timed_request(req) {
                return Err(LyricsSyncError::Unavailable(
                    "manual lyrics timings are preserved".to_owned(),
                ));
            }
            let runner = runner.ok_or(LyricsSyncError::NoRunner)?;
            let model_name = if accurate {
                LyricsSyncModelName::Small
            } else {
                LyricsSyncModelName::Base
            };
            if !have_model(&self.models_root, model_name) {
                return Err(LyricsSyncError::ModelMissing);
            }
            if pcm.is_empty() {
                return Err(LyricsSyncError::Inference(
                    "empty audio buffer cannot be aligned".to_owned(),
                ));
            }
            let key = cache_key_for_engine(runner.engine_id(), accurate, req);
            if !force {
                if let Some(existing) = self.saved.get().by_key.get(&key) {
                    return Ok(existing.result.clone());
                }
            }

            let cancel_flag = Arc::new(AtomicBool::new(false));
            let _cleanup = JobCleanupGuard::enter(&self.state, Arc::clone(&cancel_flag));

            let run_res = async {
                let lines = plain_lines(&req.plain);
                if lines.is_empty() {
                    return Err(LyricsSyncError::Inference(
                        "no lyric lines to align".to_owned(),
                    ));
                }
                let times = req.times.as_ref().filter(|t| t.len() == lines.len());
                if let Some(src_times) = times {
                    let heard =
                        run_heard_times(pcm, &lines, src_times, runner.as_ref(), &cancel_flag)
                            .await?;
                    let src_vals: Vec<f64> = heard.iter().map(|(s, _)| *s).collect();
                    let heard_vals: Vec<f64> = heard.iter().map(|(_, h)| *h).collect();
                    let mut fit = fit_timing(&src_vals, &heard_vals);
                    if fit.is_none() || heard.len() < 5 {
                        let all = run_align(pcm, &lines, runner.as_ref(), &cancel_flag).await?;
                        if all.lines.len() == src_times.len() {
                            let placed_t: Vec<f64> = all.lines.iter().map(|l| l.t).collect();
                            fit = fit_timing(src_times, &placed_t);
                        }
                    }
                    let t = fit.unwrap_or(crate::fit_timing::Timing {
                        scale: 1.0,
                        shift: 0.0,
                    });
                    Ok(Some(SyncResult::Fitted {
                        scale: t.scale,
                        shift: t.shift,
                    }))
                } else {
                    let a = run_align(pcm, &lines, runner.as_ref(), &cancel_flag).await?;
                    if trustworthy(&a) {
                        let synced: Vec<SyncedLine> = a.lines.into_iter().map(Into::into).collect();
                        Ok(Some(SyncResult::Lines { lines: synced }))
                    } else {
                        Ok(None)
                    }
                }
            }
            .await;

            drop(_cleanup);

            let result = run_res?;
            if cancel_flag.load(Ordering::Acquire)
                || lock_unpoison(&self.state).cancel_epoch != start_epoch
            {
                return Err(LyricsSyncError::Cancelled);
            }
            let result_clone = result.clone();
            self.saved.update(|doc| {
                doc.by_key.insert(
                    key,
                    SavedEntry {
                        result: result_clone,
                        at: now_ms(),
                    },
                );
                if doc.by_key.len() > MAX_SAVED_SONGS {
                    let mut entries: Vec<(String, u64)> =
                        doc.by_key.iter().map(|(k, v)| (k.clone(), v.at)).collect();
                    entries.sort_by_key(|(_, at)| *at);
                    let drop_count = doc.by_key.len() - MAX_SAVED_SONGS;
                    for (old_key, _) in entries.into_iter().take(drop_count) {
                        doc.by_key.remove(&old_key);
                    }
                }
            });
            Ok(result)
        }

        /// Flushes cached alignment results synchronously to disk.
        pub fn flush(&self) {
            self.saved.flush();
        }
    }

    async fn download_files(
        root: &Path,
        name: LyricsSyncModelName,
        http: &HttpClientFactory,
        state: &Mutex<SyncState>,
    ) -> Result<(), LyricsSyncError> {
        let total = model_bytes(name);
        let mut done: u64 = spec_for(name)
            .files
            .iter()
            .filter(|f| file_present(root, name, f))
            .map(|f| f.size)
            .sum();
        let client = http
            .client()
            .map_err(|e| LyricsSyncError::Io(e.to_string()))?;
        let mut last_update = Instant::now();

        for f in spec_for(name).files {
            if file_present(root, name, f) {
                continue;
            }
            let target = file_of(root, name, f.path);
            if let Some(parent) = target.parent() {
                tokio::fs::create_dir_all(parent)
                    .await
                    .map_err(|e| LyricsSyncError::Io(e.to_string()))?;
            }
            let tmp = PathBuf::from(format!("{}.part", target.display()));
            let mut res = client
                .get(model_url(name, f.path))
                .timeout(Duration::from_secs(600))
                .send()
                .await
                .map_err(|e| LyricsSyncError::Io(format!("{}: {e}", f.path)))?;
            if !res.status().is_success() {
                return Err(LyricsSyncError::Io(format!(
                    "{}: the server answered {}",
                    f.path,
                    res.status().as_u16()
                )));
            }
            let mut out = tokio::fs::File::create(&tmp)
                .await
                .map_err(|e| LyricsSyncError::Io(e.to_string()))?;
            let mut hasher = Sha256::new();
            while let Some(chunk) = res
                .chunk()
                .await
                .map_err(|e| LyricsSyncError::Io(e.to_string()))?
            {
                hasher.update(&chunk);
                out.write_all(&chunk)
                    .await
                    .map_err(|e| LyricsSyncError::Io(e.to_string()))?;
                done = done.saturating_add(chunk.len() as u64);
                if last_update.elapsed() >= Duration::from_millis(250) {
                    last_update = Instant::now();
                    if total > 0 {
                        lock_unpoison(state).downloading =
                            Some((name, (done as f64 / total as f64).min(1.0)));
                    }
                }
            }
            out.flush()
                .await
                .map_err(|e| LyricsSyncError::Io(e.to_string()))?;
            drop(out);

            let digest = hasher.finalize();
            let mut hex = String::with_capacity(64);
            for b in digest {
                hex.push_str(&format!("{b:02x}"));
            }
            if hex != f.sha256 {
                let _ = tokio::fs::remove_file(&tmp).await;
                return Err(LyricsSyncError::Io(format!(
                    "{}: the file is damaged (checksum)",
                    f.path
                )));
            }
            tokio::fs::rename(&tmp, &target)
                .await
                .map_err(|e| LyricsSyncError::Io(e.to_string()))?;
        }
        Ok(())
    }
}

#[cfg(feature = "desktop-whisper")]
pub use desktop::{
    LyricsSyncManager, MODELS, ModelFile, ModelSpec, WhisperRunner, WindowResult, model_bytes,
    model_url,
};

#[cfg(not(feature = "desktop-whisper"))]
mod stub {
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    use uniplayer_net::HttpClientFactory;
    use uniplayer_store::JsonFile;
    use uniplayer_types::{
        LyricsSyncModelName, LyricsSyncModelState, LyricsSyncStatus, SyncRequest, SyncResult,
    };

    use super::{
        LyricsSyncBefore, LyricsSyncError, LyricsSyncUnavailableReason, SavedDoc, cache_key,
        lock_unpoison,
    };

    const UNAVAILABLE_MSG: &str = "Local lyrics auto-sync is not available in this build";

    /// Stubbed lyrics auto-sync manager used when `desktop-whisper` is not compiled in.
    pub struct LyricsSyncManager {
        saved: JsonFile<SavedDoc>,
        accurate: Mutex<bool>,
    }

    impl LyricsSyncManager {
        /// Creates a stub manager that reports unavailability cleanly without any ONNX runtime.
        pub fn new(data_dir: PathBuf, _http: Arc<HttpClientFactory>) -> Self {
            let saved = JsonFile::new(data_dir.join("lyrics-sync.json"), SavedDoc::default());
            Self {
                saved,
                accurate: Mutex::new(false),
            }
        }

        /// Records the preferred model variant for status reporting and cache keys.
        pub fn set_accurate(&self, accurate: bool) {
            *lock_unpoison(&self.accurate) = accurate;
        }

        /// Cancels any active alignment job (no-op in stub builds).
        pub fn cancel(&self) {}

        /// Returns an explicit error status snapshot when the current platform cannot run Whisper.
        #[must_use]
        pub fn unavailable_status(&self, reason: &str) -> LyricsSyncStatus {
            let accurate = *lock_unpoison(&self.accurate);
            let name = if accurate {
                LyricsSyncModelName::Small
            } else {
                LyricsSyncModelName::Base
            };
            LyricsSyncStatus {
                name,
                model: LyricsSyncModelState::Error,
                progress: 0.0,
                error: reason.to_owned(),
                size_mb: 0.0,
                busy: false,
            }
        }

        /// Reports local auto-sync as unavailable in this build.
        #[must_use]
        pub fn status(&self) -> LyricsSyncStatus {
            self.unavailable_status(UNAVAILABLE_MSG)
        }

        /// No-op when `desktop-whisper` is disabled; returns [`Self::status`].
        #[must_use]
        pub fn download_model(&self) -> LyricsSyncStatus {
            self.status()
        }

        /// No-op when `desktop-whisper` is disabled; returns [`Self::status`].
        #[must_use]
        pub fn delete_model(&self) -> LyricsSyncStatus {
            self.status()
        }

        /// Evaluates the explicit `lyricsSync:before` contract when `desktop-whisper` is not built.
        #[must_use]
        pub fn before(
            &self,
            _req: &SyncRequest,
            enabled: bool,
            _platform_supported: bool,
        ) -> LyricsSyncBefore {
            if !enabled {
                return LyricsSyncBefore::Unavailable {
                    reason: LyricsSyncUnavailableReason::Disabled,
                };
            }
            LyricsSyncBefore::Unavailable {
                reason: LyricsSyncUnavailableReason::Unsupported,
            }
        }

        /// Returns any previously cached result for `req` if present.
        #[must_use]
        pub fn synced_before(&self, req: &SyncRequest) -> Option<Option<SyncResult>> {
            let accurate = *lock_unpoison(&self.accurate);
            let key = cache_key(accurate, req);
            self.saved.get().by_key.get(&key).map(|e| e.result.clone())
        }

        /// Returns [`LyricsSyncError::Unavailable`] when `desktop-whisper` is disabled.
        pub async fn sync_words(
            &self,
            _req: &SyncRequest,
            _pcm: &[f32],
        ) -> Result<Option<SyncResult>, LyricsSyncError> {
            Err(LyricsSyncError::Unavailable(UNAVAILABLE_MSG.to_owned()))
        }

        /// Returns [`LyricsSyncError::Unavailable`] when `desktop-whisper` is disabled.
        pub async fn sync_words_with_force(
            &self,
            req: &SyncRequest,
            pcm: &[f32],
            _force: bool,
        ) -> Result<Option<SyncResult>, LyricsSyncError> {
            self.sync_words(req, pcm).await
        }

        /// Flushes any cached data synchronously to disk.
        pub fn flush(&self) {
            self.saved.flush();
        }
    }
}

#[cfg(not(feature = "desktop-whisper"))]
pub use stub::LyricsSyncManager;

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::sync::Arc;

    use tempfile::tempdir;
    use uniplayer_net::HttpClientFactory;
    use uniplayer_types::{LyricsSource, LyricsSyncModelState, SyncedLine};

    use super::*;

    fn sample_req() -> SyncRequest {
        SyncRequest {
            track_id: 1001,
            source: LyricsSource::Lrclib,
            lyrics_id: 55,
            plain: "first line\nsecond line".to_owned(),
            times: None,
        }
    }

    #[test]
    fn plain_lines_trims_and_skips_blanks() {
        assert_eq!(plain_lines("  one \r\n\n  two\n"), vec!["one", "two"]);
    }

    #[test]
    fn lyrics_sync_before_serializes_all_four_states_and_reasons() {
        let miss_val = serde_json::to_value(LyricsSyncBefore::Miss).unwrap();
        assert_eq!(miss_val, serde_json::json!({ "state": "miss" }));
        assert_eq!(
            serde_json::from_value::<LyricsSyncBefore>(miss_val).unwrap(),
            LyricsSyncBefore::Miss
        );

        let ready_lines = LyricsSyncBefore::Ready {
            result: SyncResult::Lines {
                lines: vec![SyncedLine {
                    t: 1.5,
                    text: "first line".to_owned(),
                    words: None,
                }],
            },
        };
        let ready_val = serde_json::to_value(&ready_lines).unwrap();
        assert_eq!(ready_val["state"], "ready");
        assert_eq!(ready_val["result"]["lines"][0]["t"], 1.5);
        assert_eq!(
            serde_json::from_value::<LyricsSyncBefore>(ready_val).unwrap(),
            ready_lines
        );

        let ready_fit = LyricsSyncBefore::Ready {
            result: SyncResult::Fitted {
                scale: 1.0,
                shift: 2.5,
            },
        };
        let fit_val = serde_json::to_value(&ready_fit).unwrap();
        assert_eq!(fit_val["state"], "ready");
        assert_eq!(fit_val["result"]["shift"], 2.5);
        assert_eq!(
            serde_json::from_value::<LyricsSyncBefore>(fit_val).unwrap(),
            ready_fit
        );

        let no_match_val = serde_json::to_value(LyricsSyncBefore::NoMatch).unwrap();
        assert_eq!(no_match_val, serde_json::json!({ "state": "noMatch" }));
        assert_eq!(
            serde_json::from_value::<LyricsSyncBefore>(no_match_val).unwrap(),
            LyricsSyncBefore::NoMatch
        );

        for (reason, expected) in [
            (LyricsSyncUnavailableReason::Disabled, "disabled"),
            (LyricsSyncUnavailableReason::MissingModel, "missingModel"),
            (LyricsSyncUnavailableReason::Unsupported, "unsupported"),
        ] {
            let unavail = LyricsSyncBefore::Unavailable { reason };
            let val = serde_json::to_value(&unavail).unwrap();
            assert_eq!(
                val,
                serde_json::json!({ "state": "unavailable", "reason": expected })
            );
            assert_eq!(
                serde_json::from_value::<LyricsSyncBefore>(val).unwrap(),
                unavail
            );
        }
    }

    #[test]
    fn cache_key_encodes_engine_language_audio_source_and_lyrics_revision() {
        let base_req = sample_req();
        let k_base = cache_key(false, &base_req);
        assert!(k_base.contains(&format!("v{ALIGN_VERSION}:")));
        assert!(k_base.contains(":auto:"));
        assert!(k_base.contains(":track:1001:"));

        // Whitespace / CRLF differences normalize to the same canonical lines hash.
        let same_lines = SyncRequest {
            plain: "  first line \r\n\n  second line  \n".to_owned(),
            ..base_req.clone()
        };
        assert_eq!(k_base, cache_key(false, &same_lines));

        // Model/engine change invalidates cache.
        assert_ne!(k_base, cache_key(true, &base_req));
        assert_ne!(k_base, cache_key_for_engine("whisper-v2", false, &base_req));

        // Audio source (e.g., substitute track id) change invalidates cache.
        let alt_audio = SyncRequest {
            track_id: 2002,
            ..base_req.clone()
        };
        assert_ne!(k_base, cache_key(false, &alt_audio));

        // Lyrics text revision change invalidates cache.
        let edited_text = SyncRequest {
            plain: "first line\nchanged second line".to_owned(),
            ..base_req.clone()
        };
        assert_ne!(k_base, cache_key(false, &edited_text));

        // Detected language change is encoded in the cache key.
        let ru_req = SyncRequest {
            plain: "Привет мир\nВторая строка".to_owned(),
            ..base_req.clone()
        };
        let uk_req = SyncRequest {
            plain: "Привіт світ\nДруга лінія ї є ґ".to_owned(),
            ..base_req.clone()
        };
        assert!(cache_key(false, &ru_req).contains(":ru:"));
        assert!(cache_key(false, &uk_req).contains(":uk:"));

        // Timing-check revisions hash the source timestamps as well.
        let timed_a = SyncRequest {
            times: Some(vec![1.0, 4.0]),
            ..base_req.clone()
        };
        let timed_b = SyncRequest {
            times: Some(vec![1.5, 4.0]),
            ..base_req
        };
        assert_ne!(k_base, cache_key(false, &timed_a));
        assert_ne!(cache_key(false, &timed_a), cache_key(false, &timed_b));
    }

    #[cfg(not(feature = "desktop-whisper"))]
    #[tokio::test]
    async fn stub_manager_reports_unavailable_without_ort() {
        let dir = tempdir().unwrap();
        let mgr = LyricsSyncManager::new(
            dir.path().to_path_buf(),
            Arc::new(HttpClientFactory::new(None)),
        );
        let status = mgr.status();
        assert_eq!(status.model, LyricsSyncModelState::Error);
        assert!(!status.busy);
        assert!(!status.error.is_empty());

        let req = sample_req();
        assert_eq!(
            mgr.before(&req, false, true),
            LyricsSyncBefore::Unavailable {
                reason: LyricsSyncUnavailableReason::Disabled
            }
        );
        assert_eq!(
            mgr.before(&req, true, true),
            LyricsSyncBefore::Unavailable {
                reason: LyricsSyncUnavailableReason::Unsupported
            }
        );
        assert!(matches!(
            mgr.sync_words(&req, &[0.0_f32; 16_000]).await,
            Err(LyricsSyncError::Unavailable(_))
        ));
    }

    #[cfg(feature = "desktop-whisper")]
    mod desktop_tests {
        use std::path::Path;
        use std::sync::Mutex as StdMutex;
        use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

        use async_trait::async_trait;
        use uniplayer_types::LyricsSyncModelName;

        use super::*;

        fn install_dummy_model_files(models_root: &Path, name: LyricsSyncModelName) {
            let spec = match name {
                LyricsSyncModelName::Base => &MODELS[0],
                LyricsSyncModelName::Small => &MODELS[1],
            };
            let dir = models_root.join(spec.id);
            for file in spec.files {
                let target = dir.join(file.path);
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent).unwrap();
                }
                let f = std::fs::File::create(&target).unwrap();
                f.set_len(file.size).unwrap();
            }
        }

        struct MockRunner {
            prob: StdMutex<f64>,
            calls: AtomicUsize,
            on_forward: Option<Arc<dyn Fn() + Send + Sync>>,
        }

        impl MockRunner {
            fn new(prob: f64) -> Self {
                Self {
                    prob: StdMutex::new(prob),
                    calls: AtomicUsize::new(0),
                    on_forward: None,
                }
            }

            fn with_hook(prob: f64, hook: Arc<dyn Fn() + Send + Sync>) -> Self {
                Self {
                    prob: StdMutex::new(prob),
                    calls: AtomicUsize::new(0),
                    on_forward: Some(hook),
                }
            }

            fn set_prob(&self, prob: f64) {
                *self.prob.lock().unwrap() = prob;
            }

            fn call_count(&self) -> usize {
                self.calls.load(AtomicOrdering::SeqCst)
            }
        }

        #[async_trait]
        impl WhisperRunner for MockRunner {
            fn encode(&self, _word: &str) -> Vec<u32> {
                vec![1]
            }

            async fn forward(
                &self,
                _window: &[f32],
                ids: &[u32],
            ) -> Result<WindowResult, LyricsSyncError> {
                self.calls.fetch_add(1, AtomicOrdering::SeqCst);
                if let Some(hook) = &self.on_forward {
                    hook();
                }
                let prob = *self.prob.lock().unwrap();
                let starts: Vec<f64> = (0..ids.len()).map(|i| 0.5 + (i as f64) * 0.4).collect();
                let end = starts.last().copied().unwrap_or(0.5) + 0.4;
                Ok(WindowResult {
                    starts,
                    end,
                    p: vec![prob; ids.len()],
                })
            }
        }

        #[test]
        fn desktop_readiness_requires_both_runner_and_model_files() {
            let dir = tempdir().unwrap();
            let mgr = LyricsSyncManager::new(
                dir.path().to_path_buf(),
                Arc::new(HttpClientFactory::new(None)),
            );
            let req = sample_req();

            // Disabled preference takes precedence.
            assert_eq!(
                mgr.before(&req, false, true),
                LyricsSyncBefore::Unavailable {
                    reason: LyricsSyncUnavailableReason::Disabled
                }
            );

            // Even with model files on disk, no attached runner means NOT ready.
            install_dummy_model_files(&dir.path().join("models"), LyricsSyncModelName::Base);
            assert_eq!(mgr.status().model, LyricsSyncModelState::Error);
            assert_eq!(
                mgr.before(&req, true, true),
                LyricsSyncBefore::Unavailable {
                    reason: LyricsSyncUnavailableReason::Unsupported
                }
            );

            // Attach runner with missing small model -> MissingModel.
            let runner = Arc::new(MockRunner::new(0.9));
            mgr.set_runner(Some(runner));
            assert_eq!(mgr.status().model, LyricsSyncModelState::Ready);
            assert_eq!(mgr.before(&req, true, true), LyricsSyncBefore::Miss);
            assert_eq!(
                mgr.before(&req, true, false),
                LyricsSyncBefore::Unavailable {
                    reason: LyricsSyncUnavailableReason::Unsupported
                }
            );

            mgr.set_accurate(true);
            assert_eq!(mgr.status().model, LyricsSyncModelState::Missing);
            assert_eq!(
                mgr.before(&req, true, true),
                LyricsSyncBefore::Unavailable {
                    reason: LyricsSyncUnavailableReason::MissingModel
                }
            );
        }

        #[tokio::test]
        async fn desktop_sync_caches_ready_and_no_match_and_supports_force_retry() {
            let dir = tempdir().unwrap();
            let mgr = LyricsSyncManager::new(
                dir.path().to_path_buf(),
                Arc::new(HttpClientFactory::new(None)),
            );
            install_dummy_model_files(&dir.path().join("models"), LyricsSyncModelName::Base);
            let runner = Arc::new(MockRunner::new(0.10));
            mgr.set_runner(Some(runner.clone()));

            let req = sample_req();
            let pcm = vec![0.0_f32; 5 * 16_000];

            // Low-confidence run returns None and caches NoMatch.
            assert_eq!(mgr.sync_words(&req, &pcm).await.unwrap(), None);
            assert_eq!(runner.call_count(), 1);
            assert_eq!(mgr.before(&req, true, true), LyricsSyncBefore::NoMatch);

            // Normal sync_words uses the cached NoMatch without re-invoking Whisper.
            assert_eq!(mgr.sync_words(&req, &pcm).await.unwrap(), None);
            assert_eq!(runner.call_count(), 1);

            // Manual retry with force=true re-runs Whisper and promotes cache to Ready on match.
            runner.set_prob(0.92);
            let retried = mgr.sync_words_with_force(&req, &pcm, true).await.unwrap();
            assert!(matches!(retried, Some(SyncResult::Lines { .. })));
            assert_eq!(runner.call_count(), 2);
            assert!(matches!(
                mgr.before(&req, true, true),
                LyricsSyncBefore::Ready {
                    result: SyncResult::Lines { .. }
                }
            ));
        }

        #[tokio::test]
        async fn cancelled_run_does_not_cache_no_match_and_resets_busy() {
            let dir = tempdir().unwrap();
            let mgr = Arc::new(LyricsSyncManager::new(
                dir.path().to_path_buf(),
                Arc::new(HttpClientFactory::new(None)),
            ));
            install_dummy_model_files(&dir.path().join("models"), LyricsSyncModelName::Base);

            let mgr_for_hook = Arc::clone(&mgr);
            let runner = Arc::new(MockRunner::with_hook(
                0.10,
                Arc::new(move || mgr_for_hook.cancel()),
            ));
            mgr.set_runner(Some(runner));

            let req = sample_req();
            let pcm = vec![0.0_f32; 5 * 16_000];
            let res = mgr.sync_words(&req, &pcm).await;
            assert!(matches!(res, Err(LyricsSyncError::Cancelled)));
            assert!(!mgr.status().busy);
            // Critical: a cancelled run must leave the key as Miss, never NoMatch.
            assert_eq!(mgr.before(&req, true, true), LyricsSyncBefore::Miss);
        }

        #[tokio::test]
        async fn manual_timed_requests_are_rejected_without_overwriting() {
            let dir = tempdir().unwrap();
            let mgr = LyricsSyncManager::new(
                dir.path().to_path_buf(),
                Arc::new(HttpClientFactory::new(None)),
            );
            install_dummy_model_files(&dir.path().join("models"), LyricsSyncModelName::Base);
            mgr.set_runner(Some(Arc::new(MockRunner::new(0.9))));

            let manual_req = SyncRequest {
                track_id: 1001,
                source: LyricsSource::Own,
                lyrics_id: 0,
                plain: "first line\nsecond line".to_owned(),
                times: Some(vec![1.0, 3.0]),
            };
            assert_eq!(
                mgr.before(&manual_req, true, true),
                LyricsSyncBefore::Unavailable {
                    reason: LyricsSyncUnavailableReason::Unsupported
                }
            );
            assert!(matches!(
                mgr.sync_words(&manual_req, &[0.0_f32; 5 * 16_000]).await,
                Err(LyricsSyncError::Unavailable(_))
            ));
        }
    }
}
