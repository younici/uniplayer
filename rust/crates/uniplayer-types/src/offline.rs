//! Wire types for Spotify-style offline playlist downloads and cache overview.

use serde::{Deserialize, Serialize};

use crate::Playlist;

/// Lifecycle state of an offline playlist download.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OfflinePlaylistState {
    /// Queued and waiting for download slots.
    Queued,
    /// Actively downloading tracks.
    Downloading,
    /// All tracks in the playlist are available offline.
    Downloaded,
    /// Some tracks downloaded, while one or more failed.
    Partial,
    /// Download failed before any track succeeded.
    Failed,
}

/// Offline download status and cached byte usage for a single playlist.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OfflinePlaylistStatus {
    /// Playlist identifier (`local-...`, numeric ID, or system playlist URN).
    pub playlist_id: String,
    /// Cached playlist summary snapshot.
    pub playlist: Playlist,
    /// Current download state.
    pub status: OfflinePlaylistState,
    /// Number of tracks completed or already available locally.
    pub completed: usize,
    /// Total number of tracks in the playlist snapshot.
    pub total: usize,
    /// Number of tracks that failed to download.
    pub failed: usize,
    /// Total disk bytes used by cached tracks belonging to this playlist.
    pub bytes: u64,
    /// Timestamp (ms since epoch) when the playlist download was started or completed.
    pub downloaded_at: u64,
    /// Track ID currently being downloaded for this playlist, if any.
    #[serde(default)]
    pub active_track_id: Option<u64>,
}

/// Aggregate snapshot of all offline playlists, active downloads, and disk usage.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OfflineOverview {
    /// Offline playlists ordered newest first.
    pub playlists: Vec<OfflinePlaylistStatus>,
    /// Sorted list of all cached track IDs present on disk.
    pub track_ids: Vec<u64>,
    /// Sorted list of track IDs currently being downloaded.
    pub active_track_ids: Vec<u64>,
    /// Total unique bytes stored on disk across all cached tracks.
    pub total_bytes: u64,
    /// Number of unique cached tracks on disk.
    pub track_count: usize,
}
