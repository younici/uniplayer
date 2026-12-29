//! Lyrics parsing, multi-source lookup, timing fit, and optional desktop Whisper alignment.
//!
//! Android and default builds compile with zero ONNX runtime dependencies; desktop builds may opt
//! into `desktop-whisper` to enable the model downloader and pluggable alignment runner.

pub mod client;
pub mod fit_timing;
pub mod timing;
pub mod ttml;
pub mod whisper;

pub use client::{
    LyricsError, LyricsQuery, LyricsService, LyricsServiceConfig, OwnEntry, clean_title, parse_lrc,
};
pub use fit_timing::{Timing, fit_timing, largest_move};
pub use timing::{
    AlignedLine, Alignment, Attention, LineProbe, SAMPLE_RATE, fill_gaps, language_of, log_prob,
    longest_word, median_filter, sung_once, token_times, trustworthy, unsung_lines,
};
pub use ttml::{TtmlLine, decode_entities, parse_time, parse_ttml, word_timed};
pub use whisper::{
    ALIGN_VERSION, LyricsSyncBefore, LyricsSyncError, LyricsSyncManager,
    LyricsSyncUnavailableReason, cache_key, plain_lines,
};

#[cfg(feature = "desktop-whisper")]
pub use whisper::{
    MODELS, ModelFile, ModelSpec, WhisperRunner, WindowResult, model_bytes, model_url,
};
