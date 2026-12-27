//! Local user library persistence and [`uniplayer_core::MusicProvider`] decorators.
//!
//! Mirrors `src/main/local-*.ts` and `src/main/playlist-parts.ts`: local audio files with
//! embedded tag and artwork extraction, local likes/saved playlists, local playlists (split at
//! SoundCloud's 500-track limit), listening history, appearance theme presets, and cached follows.

pub mod follows;
pub mod history;
pub mod likes;
pub mod offline;
pub mod playlist_parts;
pub mod playlists;
pub mod themes;
pub mod tracks;

pub use follows::{FollowShape, FollowUser, LocalFollowsStore};
pub use history::{
    HistoryClearKind, LocalHistoryStore, MAX_HISTORY_PLAYLISTS, MAX_HISTORY_STATIONS,
    MAX_HISTORY_TRACKS,
};
pub use likes::{LikedTrackEntry, LikesData, LocalLikesStore, SavedPlaylistEntry, WithLocalLikes};
pub use offline::{OfflineIndex, OfflineStore, StoredOfflinePlaylist, StoredOfflineTrack};
pub use playlist_parts::{MAX_PLAYLIST_PART, PlaylistPart, split_playlist_parts};
pub use playlists::{
    LOCAL_PLAYLIST_PREFIX, LocalPlaylist, LocalPlaylistItem, LocalPlaylistsStore,
    MAX_PLAYLIST_TRACKS, PLAYLIST_PAGE_SIZE, is_local_playlist_id,
};
pub use themes::{
    BackgroundStorage, LocalThemesStore, MAX_LOCAL_THEMES, NoopBackgroundStorage, SaveThemeInput,
};
pub use tracks::{
    ImportedAudioFile, LOCAL_SCHEME, LocalTrackEntry, LocalTracksStore, MAX_COVER_BYTES,
    MAX_LOCAL_FILES, MAX_WALK_DEPTH, WithLocalTracks, audio_mime_for_path,
};

use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use thiserror::Error;
use uniplayer_core::CoreError;
use uniplayer_store::StoreError;

/// Errors returned by local library stores.
#[derive(Debug, Error)]
pub enum LibraryError {
    /// The requested local playlist, track, or theme does not exist.
    #[error("{0}")]
    NotFound(String),
    /// Caller-supplied input failed validation.
    #[error("{0}")]
    InvalidInput(String),
    /// A configured item limit (e.g., max tracks per playlist or max themes) was reached.
    #[error("{0}")]
    LimitReached(String),
    /// Underlying JSON persistence failed.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// Filesystem I/O failed.
    #[error("{0}")]
    Io(#[from] std::io::Error),
    /// JSON parsing or serialization failed.
    #[error("{0}")]
    Json(#[from] serde_json::Error),
    /// Background task join failure or other uncategorized error.
    #[error("{0}")]
    Other(String),
}

impl From<LibraryError> for CoreError {
    fn from(err: LibraryError) -> Self {
        match err {
            LibraryError::NotFound(msg) => Self::NotFound(msg),
            LibraryError::Store(store) => Self::Store(store),
            LibraryError::InvalidInput(msg) | LibraryError::LimitReached(msg) => Self::Other(msg),
            LibraryError::Io(io) => Self::Other(io.to_string()),
            LibraryError::Json(json) => Self::Other(json.to_string()),
            LibraryError::Other(msg) => Self::Other(msg),
        }
    }
}

/// Optional callback invoked after local mutations so sync can schedule an upload.
pub type ChangeCallback = Arc<dyn Fn() + Send + Sync>;

pub(crate) fn lock_unpoison<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

pub(crate) fn notify_change(slot: &Mutex<Option<ChangeCallback>>) {
    let cb = lock_unpoison(slot).clone();
    if let Some(f) = cb {
        f();
    }
}

/// Returns the current Unix epoch timestamp in milliseconds.
pub(crate) fn now_ms() -> u64 {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    u64::try_from(dur.as_millis()).unwrap_or(u64::MAX)
}

static ID_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Generates a 16-character lowercase hex identifier without external RNG dependencies.
pub(crate) fn random_hex_id() -> String {
    let seq = ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    let ts = now_ms();
    let mixed = RandomState::new().hash_one((ts, seq));
    let val = mixed ^ ts.rotate_left(17) ^ seq.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    format!("{val:016x}")
}

/// Truncates `input` to at most `max_chars` Unicode scalar values.
pub(crate) fn truncate_chars(input: &str, max_chars: usize) -> String {
    input.chars().take(max_chars).collect()
}

/// Checks whether `url` matches `^https://[\w.-]+\.sndcdn\.com/`.
pub(crate) fn is_sc_artwork_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let Some(host_end) = rest.find('/') else {
        return false;
    };
    let host = &rest[..host_end];
    if host.is_empty() || !host.ends_with(".sndcdn.com") {
        return false;
    }
    let prefix = &host[..host.len() - ".sndcdn.com".len()];
    !prefix.is_empty()
        && prefix
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.' || b == b'-')
}

/// Formats a Unix epoch millisecond timestamp as an ISO-8601 UTC string (`YYYY-MM-DDTHH:MM:SS.mmmZ`).
pub(crate) fn epoch_ms_to_iso(ms: u64) -> String {
    let secs = i64::try_from(ms / 1000).unwrap_or(i64::MAX);
    let millis = ms % 1000;
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let hour = sod / 3_600;
    let minute = (sod % 3_600) / 60;
    let second = sod % 60;

    // Howard Hinnant's civil-from-days algorithm.
    let z = days.saturating_add(719_468);
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };

    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}
