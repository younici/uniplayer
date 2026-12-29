//! Persistent reference-counted offline playlist & track cache (`<data_dir>/offline/`).

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use uniplayer_store::JsonFile;
use uniplayer_types::{
    OfflineOverview, OfflinePlaylistState, OfflinePlaylistStatus, Playlist, StreamInfo,
    StreamProtocol, Track, is_local_track,
};
use url::Url;

use crate::now_ms;

/// Persisted snapshot of a downloaded (or in-progress) offline playlist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredOfflinePlaylist {
    /// Playlist metadata snapshot.
    pub playlist: Playlist,
    /// Ordered track metadata snapshot for offline browsing and playback.
    pub tracks: Vec<Track>,
    /// Current download lifecycle state.
    pub status: OfflinePlaylistState,
    /// Count of completed tracks (including local tracks).
    pub completed: usize,
    /// Total number of tracks in this playlist snapshot.
    pub total: usize,
    /// Count of tracks that failed to download.
    pub failed: usize,
    /// Timestamp (ms since epoch) when the download was initiated.
    pub downloaded_at: u64,
}

/// Persisted metadata for a single cached audio file inside `<data_dir>/offline/tracks/`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredOfflineTrack {
    /// Numeric track identifier.
    pub track_id: u64,
    /// Relative filename inside `tracks/` (e.g., `12345.mp3` or `12345.m4a`).
    pub filename: String,
    /// MIME type of the cached file.
    pub mime: String,
    /// File size in bytes.
    pub bytes: u64,
    /// Timestamp (ms since epoch) when the track finished downloading.
    pub downloaded_at: u64,
}

/// Root JSON structure persisted at `<data_dir>/offline/index.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OfflineIndex {
    /// Stored offline playlists keyed by playlist ID.
    #[serde(default)]
    pub playlists: HashMap<String, StoredOfflinePlaylist>,
    /// Stored cached track files keyed by track ID.
    #[serde(default)]
    pub tracks: HashMap<u64, StoredOfflineTrack>,
}

/// Persistent, reference-counted store for offline playlist snapshots and downloaded audio files.
#[derive(Clone)]
pub struct OfflineStore {
    tracks_dir: PathBuf,
    covers_dir: PathBuf,
    index: JsonFile<OfflineIndex>,
}

fn is_safe_track_filename(name: &str) -> bool {
    if name.is_empty()
        || name.contains('/')
        || name.contains('\\')
        || name.contains("..")
        || name.contains(':')
        || name.contains('\0')
    {
        return false;
    }
    let mut components = Path::new(name).components();
    matches!(
        (components.next(), components.next()),
        (Some(Component::Normal(_)), None)
    )
}

fn cleanup_stale_part_files(tracks_dir: &Path) {
    let Ok(entries) = fs::read_dir(tracks_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let is_part = entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.contains(".part-"));
        if is_part && path.is_file() {
            let _ = fs::remove_file(&path);
        }
    }
}

fn is_track_present_on_disk(
    tracks_dir: &Path,
    tracks: &HashMap<u64, StoredOfflineTrack>,
    track_id: u64,
) -> bool {
    let Some(entry) = tracks.get(&track_id) else {
        return false;
    };
    is_safe_track_filename(&entry.filename) && tracks_dir.join(&entry.filename).is_file()
}

impl OfflineStore {
    /// Opens (or initializes) an [`OfflineStore`] rooted at `dir` (typically `<data_dir>/offline`).
    ///
    /// Creates `dir` and `dir/tracks/`, cleans up stale `*.part-*` temporary files, and recovers
    /// any interrupted `Queued` or `Downloading` playlists to `Partial` or `Failed` based on
    /// tracks actually present on disk.
    #[must_use]
    pub fn open(dir: impl Into<PathBuf>) -> Self {
        let raw_dir = dir.into();
        let dir = if raw_dir.is_relative() {
            std::env::current_dir()
                .map(|cwd| cwd.join(&raw_dir))
                .unwrap_or(raw_dir)
        } else {
            raw_dir
        };
        let tracks_dir = dir.join("tracks");
        let _ = fs::create_dir_all(&tracks_dir);
        cleanup_stale_part_files(&tracks_dir);

        let index = JsonFile::new(dir.join("index.json"), OfflineIndex::default());
        let mut recovered = false;
        index.update(|idx| {
            let tracks_snapshot = idx.tracks.clone();
            for playlist in idx.playlists.values_mut() {
                if matches!(
                    playlist.status,
                    OfflinePlaylistState::Queued | OfflinePlaylistState::Downloading
                ) {
                    let completed = playlist
                        .tracks
                        .iter()
                        .filter(|t| {
                            is_local_track(t.id)
                                || is_track_present_on_disk(&tracks_dir, &tracks_snapshot, t.id)
                        })
                        .count();
                    playlist.completed = completed;
                    playlist.status = if completed > 0 {
                        OfflinePlaylistState::Partial
                    } else {
                        OfflinePlaylistState::Failed
                    };
                    recovered = true;
                }
            }
        });
        if recovered {
            index.flush();
        }

        Self {
            tracks_dir,
            covers_dir: dir.join("covers"),
            index,
        }
    }

    /// Returns the directory where downloaded track files are stored.
    #[must_use]
    pub fn tracks_dir(&self) -> &Path {
        &self.tracks_dir
    }

    /// Returns the cached JPEG, PNG or WebP file associated with a downloaded track.
    #[must_use]
    pub fn cover_path(&self, id: u64) -> Option<PathBuf> {
        ["jpg", "png", "webp"]
            .into_iter()
            .map(|ext| self.covers_dir.join(format!("{id}.{ext}")))
            .find(|path| path.is_file())
    }

    /// Writes a supported cover atomically. Removing a playlist during a download must
    /// not bring its files back, including when another playlist shares the same track.
    pub fn save_cover(&self, id: u64, bytes: &[u8]) -> bool {
        let ext = if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
            "jpg"
        } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            "png"
        } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
            "webp"
        } else {
            return false;
        };
        if !self.has_valid_track(id) {
            return false;
        }
        let path = self.covers_dir.join(format!("{id}.{ext}"));
        if uniplayer_store::write_file_atomic(
            &path,
            bytes,
            &uniplayer_store::AtomicWriteOptions::default(),
        )
        .is_err()
        {
            return false;
        }
        if !self.has_valid_track(id) {
            let _ = fs::remove_file(path);
            return false;
        }
        true
    }

    /// Flushes `index.json` synchronously to disk.
    pub fn flush(&self) {
        self.index.flush();
    }

    /// Returns `true` when `track_id` is indexed and its audio file exists on disk.
    #[must_use]
    pub fn has_valid_track(&self, track_id: u64) -> bool {
        self.index
            .read(|idx| is_track_present_on_disk(&self.tracks_dir, &idx.tracks, track_id))
    }

    /// Returns `true` when `playlist_id` is currently stored in the offline index.
    #[must_use]
    pub fn is_playlist_present(&self, playlist_id: &str) -> bool {
        self.index
            .read(|idx| idx.playlists.contains_key(playlist_id))
    }

    /// Resolves a `file://` progressive [`StreamInfo`] for `track_id` if present on disk.
    ///
    /// If the index references a file that was deleted externally, the stale index entry is
    /// pruned and `None` is returned.
    #[must_use]
    pub fn track_stream_info(&self, track_id: u64) -> Option<StreamInfo> {
        let entry = self.index.get().tracks.get(&track_id).cloned()?;
        if !is_safe_track_filename(&entry.filename) {
            self.index.update(|idx| {
                idx.tracks.remove(&track_id);
            });
            self.index.flush();
            return None;
        }
        let full_path = self.tracks_dir.join(&entry.filename);
        if !full_path.is_file() {
            self.index.update(|idx| {
                idx.tracks.remove(&track_id);
            });
            self.index.flush();
            return None;
        }
        let url = Url::from_file_path(&full_path).ok()?;
        Some(StreamInfo {
            url: url.to_string(),
            protocol: StreamProtocol::Progressive,
            mime: entry.mime,
            snipped: false,
        })
    }

    /// Returns the cached [`Playlist`] snapshot for `playlist_id`, if stored offline.
    #[must_use]
    pub fn get_playlist(&self, playlist_id: &str) -> Option<Playlist> {
        self.index
            .get()
            .playlists
            .get(playlist_id)
            .map(|p| p.playlist.clone())
    }

    /// Returns the cached track list snapshot for `playlist_id`, if stored offline.
    #[must_use]
    pub fn get_playlist_tracks(&self, playlist_id: &str) -> Option<Vec<Track>> {
        self.index
            .get()
            .playlists
            .get(playlist_id)
            .map(|p| p.tracks.clone())
    }

    /// Returns the cached ordered track IDs for `playlist_id`, if stored offline.
    #[must_use]
    pub fn get_playlist_track_ids(&self, playlist_id: &str) -> Option<Vec<u64>> {
        self.index
            .get()
            .playlists
            .get(playlist_id)
            .map(|p| p.tracks.iter().map(|t| t.id).collect())
    }

    /// Looks up cached [`Track`] metadata for `ids` across all stored offline playlists.
    #[must_use]
    pub fn get_cached_tracks(&self, ids: &[u64]) -> Vec<Track> {
        let idx = self.index.get();
        let wanted: HashSet<u64> = ids.iter().copied().collect();
        let mut by_id: HashMap<u64, Track> = HashMap::with_capacity(wanted.len());
        for pl in idx.playlists.values() {
            for track in &pl.tracks {
                if wanted.contains(&track.id) && !by_id.contains_key(&track.id) {
                    by_id.insert(track.id, track.clone());
                }
            }
        }
        ids.iter().filter_map(|id| by_id.get(id).cloned()).collect()
    }

    /// Returns deduplicated metadata for every track that currently has a valid audio file on disk.
    ///
    /// Used by Autopilot's offline fallback so non-stop playback continues using guaranteed-playable
    /// downloaded tracks when SoundCloud is unreachable.
    #[must_use]
    pub fn all_downloaded_tracks(&self) -> Vec<Track> {
        let idx = self.index.get();
        let mut seen: HashSet<u64> = HashSet::new();
        let mut out = Vec::new();
        for pl in idx.playlists.values() {
            for track in &pl.tracks {
                if !seen.insert(track.id) {
                    continue;
                }
                if is_track_present_on_disk(&self.tracks_dir, &idx.tracks, track.id) {
                    out.push(track.clone());
                }
            }
        }
        out
    }

    /// Stores a playlist snapshot at download start, counting already-cached and local tracks as
    /// completed, and returns the updated [`OfflineOverview`].
    #[must_use]
    pub fn upsert_playlist_start(&self, playlist: Playlist, tracks: Vec<Track>) -> OfflineOverview {
        let total = tracks.len();
        let downloaded_at = now_ms();
        let tracks_dir = &self.tracks_dir;
        self.index.update(|idx| {
            let completed = tracks
                .iter()
                .filter(|t| {
                    is_local_track(t.id) || is_track_present_on_disk(tracks_dir, &idx.tracks, t.id)
                })
                .count();
            let status = if completed >= total {
                OfflinePlaylistState::Downloaded
            } else {
                OfflinePlaylistState::Downloading
            };
            idx.playlists.insert(
                playlist.id.clone(),
                StoredOfflinePlaylist {
                    playlist,
                    tracks,
                    status,
                    completed,
                    total,
                    failed: 0,
                    downloaded_at,
                },
            );
        });
        self.index.flush();
        self.overview(&HashMap::new(), &[])
    }

    /// Records a newly downloaded track file in `index.json`.
    pub fn record_track_downloaded(
        &self,
        track_id: u64,
        filename: String,
        mime: String,
        bytes: u64,
    ) {
        self.index.update(|idx| {
            idx.tracks.insert(
                track_id,
                StoredOfflineTrack {
                    track_id,
                    filename,
                    mime,
                    bytes,
                    downloaded_at: now_ms(),
                },
            );
        });
    }

    /// Updates status and progress counters for `playlist_id` if it is still stored.
    pub fn update_playlist_progress(
        &self,
        playlist_id: &str,
        status: OfflinePlaylistState,
        completed: usize,
        failed: usize,
    ) {
        self.index.update(|idx| {
            if let Some(entry) = idx.playlists.get_mut(playlist_id) {
                entry.status = status;
                entry.completed = completed;
                entry.failed = failed;
            }
        });
        if !matches!(status, OfflinePlaylistState::Downloading) {
            self.index.flush();
        }
    }

    /// Removes `playlist_id` from the offline index and deletes any cached track files that are
    /// no longer referenced by any remaining offline playlist.
    #[must_use]
    pub fn remove_playlist(&self, playlist_id: &str) -> OfflineOverview {
        let mut unreferenced_files = Vec::new();
        self.index.update(|idx| {
            idx.playlists.remove(playlist_id);
            let referenced: HashSet<u64> = idx
                .playlists
                .values()
                .flat_map(|pl| pl.tracks.iter().map(|t| t.id))
                .collect();
            let orphan_ids: Vec<u64> = idx
                .tracks
                .keys()
                .copied()
                .filter(|id| !referenced.contains(id))
                .collect();
            for id in orphan_ids {
                if let Some(removed) = idx.tracks.remove(&id) {
                    if is_safe_track_filename(&removed.filename) {
                        unreferenced_files.push((id, removed.filename));
                    }
                }
            }
        });
        self.index.flush();

        for (id, filename) in unreferenced_files {
            let _ = fs::remove_file(self.tracks_dir.join(filename));
            if let Some(path) = self.cover_path(id) {
                let _ = fs::remove_file(path);
            }
        }

        self.overview(&HashMap::new(), &[])
    }

    /// Removes every offline playlist, clears the track index, and deletes all cached track files.
    #[must_use]
    pub fn clear_all(&self) -> OfflineOverview {
        self.index.update(|idx| {
            idx.playlists.clear();
            idx.tracks.clear();
        });
        self.index.flush();

        let _ = fs::remove_dir_all(&self.covers_dir);
        if let Ok(entries) = fs::read_dir(&self.tracks_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file() {
                    let _ = fs::remove_file(path);
                }
            }
        }

        OfflineOverview::default()
    }

    /// Computes the current [`OfflineOverview`] merged with live active-download state.
    #[must_use]
    pub fn overview(
        &self,
        active_by_playlist: &HashMap<String, Option<u64>>,
        active_tracks: &[u64],
    ) -> OfflineOverview {
        let idx = self.index.get();

        let mut on_disk_bytes: HashMap<u64, u64> = HashMap::with_capacity(idx.tracks.len());
        for (&track_id, st) in &idx.tracks {
            if is_safe_track_filename(&st.filename) && self.tracks_dir.join(&st.filename).is_file()
            {
                on_disk_bytes.insert(track_id, st.bytes);
            }
        }

        let mut playlists: Vec<OfflinePlaylistStatus> = idx
            .playlists
            .iter()
            .map(|(playlist_id, pl)| {
                let mut seen = HashSet::new();
                let bytes: u64 = pl
                    .tracks
                    .iter()
                    .filter(|t| seen.insert(t.id))
                    .filter_map(|t| on_disk_bytes.get(&t.id).copied())
                    .sum();
                let active_track_id = active_by_playlist.get(playlist_id).copied().flatten();
                OfflinePlaylistStatus {
                    playlist_id: playlist_id.clone(),
                    playlist: pl.playlist.clone(),
                    status: pl.status,
                    completed: pl.completed,
                    total: pl.total,
                    failed: pl.failed,
                    bytes,
                    downloaded_at: pl.downloaded_at,
                    active_track_id,
                }
            })
            .collect();

        playlists.sort_by(|a, b| {
            b.downloaded_at
                .cmp(&a.downloaded_at)
                .then_with(|| a.playlist_id.cmp(&b.playlist_id))
        });

        let mut track_ids: Vec<u64> = on_disk_bytes.keys().copied().collect();
        track_ids.sort_unstable();

        let mut active_track_ids = active_tracks.to_vec();
        active_track_ids.sort_unstable();
        active_track_ids.dedup();

        let total_bytes: u64 = on_disk_bytes.values().copied().sum();
        let track_count = track_ids.len();

        OfflineOverview {
            playlists,
            track_ids,
            active_track_ids,
            total_bytes,
            track_count,
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use tempfile::tempdir;
    use uniplayer_types::{Playability, PlaylistRelation, UserRef};

    use super::*;

    fn sample_user() -> UserRef {
        UserRef {
            id: 1,
            username: "Artist".to_string(),
            permalink_url: "https://soundcloud.com/artist".to_string(),
        }
    }

    fn sample_track(id: u64, title: &str) -> Track {
        Track {
            id,
            title: title.to_string(),
            artist: "Artist".to_string(),
            user: sample_user(),
            duration_ms: 180_000,
            artwork_url: None,
            waveform_url: None,
            permalink_url: format!("https://soundcloud.com/artist/track-{id}"),
            playability: Playability::Ok,
            genre: None,
            tags: None,
            plays: None,
            likes: None,
        }
    }

    fn sample_playlist(id: &str, title: &str, track_count: u64) -> Playlist {
        Playlist {
            id: id.to_string(),
            title: title.to_string(),
            user: sample_user(),
            artwork_url: None,
            track_count,
            duration_ms: track_count * 180_000,
            permalink_url: format!("https://soundcloud.com/artist/sets/{id}"),
            is_album: false,
            relation: Some(PlaylistRelation::Liked),
            release_date: None,
            genre: None,
        }
    }

    fn write_track_file(store: &OfflineStore, track_id: u64, ext: &str, data: &[u8]) -> String {
        let filename = format!("{track_id}.{ext}");
        fs::write(store.tracks_dir().join(&filename), data).unwrap();
        store.record_track_downloaded(
            track_id,
            filename.clone(),
            "audio/mpeg".to_string(),
            data.len() as u64,
        );
        filename
    }

    #[test]
    fn covers_survive_restart_and_clear_with_the_audio() {
        let dir = tempdir().unwrap();
        let store = OfflineStore::open(dir.path());
        let _ = store
            .upsert_playlist_start(sample_playlist("a", "A", 1), vec![sample_track(7, "test")]);
        write_track_file(&store, 7, "mp3", b"audio");
        assert!(store.save_cover(7, b"RIFF1234WEBPimage"));
        store.flush();
        drop(store);
        let reopened = OfflineStore::open(dir.path());
        assert!(reopened.cover_path(7).unwrap().ends_with("7.webp"));
        let _ = reopened.clear_all();
        assert!(reopened.cover_path(7).is_none());
    }

    #[test]
    fn reference_counting_keeps_shared_tracks_until_last_playlist_removed() {
        let dir = tempdir().unwrap();
        let store = OfflineStore::open(dir.path().join("offline"));

        let shared = sample_track(100, "Shared");
        let only_a = sample_track(101, "Only A");
        let only_b = sample_track(102, "Only B");

        let pl_a = sample_playlist("pl-a", "Playlist A", 2);
        let pl_b = sample_playlist("pl-b", "Playlist B", 2);

        let _ = store.upsert_playlist_start(pl_a, vec![shared.clone(), only_a.clone()]);
        write_track_file(&store, shared.id, "mp3", b"shared-bytes");
        write_track_file(&store, only_a.id, "mp3", b"only-a-bytes");
        assert!(!store.save_cover(shared.id, b"<html>unavailable</html>"));
        assert!(store.save_cover(shared.id, b"\xff\xd8\xff\xe0jpeg"));
        assert!(store.save_cover(only_a.id, b"\x89PNG\r\n\x1a\nimage"));
        store.update_playlist_progress("pl-a", OfflinePlaylistState::Downloaded, 2, 0);

        let _ = store.upsert_playlist_start(pl_b, vec![shared.clone(), only_b.clone()]);
        write_track_file(&store, only_b.id, "mp3", b"only-b-bytes");
        store.update_playlist_progress("pl-b", OfflinePlaylistState::Downloaded, 2, 0);

        let ov = store.overview(&HashMap::new(), &[]);
        assert_eq!(ov.track_count, 3);
        assert_eq!(ov.track_ids, vec![100, 101, 102]);

        // Removing playlist A deletes track 101 but keeps shared track 100 and track 102.
        let after_a = store.remove_playlist("pl-a");
        assert_eq!(after_a.playlists.len(), 1);
        assert_eq!(after_a.track_ids, vec![100, 102]);
        assert!(!store.tracks_dir().join("101.mp3").exists());
        assert!(store.cover_path(only_a.id).is_none());
        assert!(store.cover_path(shared.id).is_some());
        assert!(store.tracks_dir().join("100.mp3").is_file());
        assert!(store.tracks_dir().join("102.mp3").is_file());

        // Removing playlist B deletes both remaining tracks (100 and 102).
        let after_b = store.remove_playlist("pl-b");
        assert!(after_b.playlists.is_empty());
        assert!(store.cover_path(shared.id).is_none());
        assert!(!store.save_cover(shared.id, b"\xff\xd8\xff\xe0late"));
        assert!(after_b.track_ids.is_empty());
        assert_eq!(after_b.total_bytes, 0);
        assert!(!store.tracks_dir().join("100.mp3").exists());
        assert!(!store.tracks_dir().join("102.mp3").exists());
    }

    #[test]
    fn startup_recovers_interrupted_downloads_and_cleans_part_files() {
        let root = tempdir().unwrap();
        let offline_dir = root.path().join("offline");

        {
            let store = OfflineStore::open(&offline_dir);
            let t1 = sample_track(1, "Done");
            let t2 = sample_track(2, "Interrupted");
            let t3 = sample_track(3, "Queued");

            let _ = store.upsert_playlist_start(
                sample_playlist("partial-pl", "Partial", 2),
                vec![t1.clone(), t2.clone()],
            );
            write_track_file(&store, t1.id, "mp3", b"audio-data");
            fs::write(store.tracks_dir().join("2.mp3.part-999-1"), b"partial").unwrap();

            let _ = store.upsert_playlist_start(
                sample_playlist("failed-pl", "All Missing", 1),
                vec![t3.clone()],
            );
            store.update_playlist_progress("failed-pl", OfflinePlaylistState::Queued, 0, 0);
            store.flush();
        }

        let reopened = OfflineStore::open(&offline_dir);
        assert!(!reopened.tracks_dir().join("2.mp3.part-999-1").exists());
        assert!(reopened.has_valid_track(1));
        assert!(!reopened.has_valid_track(2));

        let ov = reopened.overview(&HashMap::new(), &[]);
        let partial = ov
            .playlists
            .iter()
            .find(|p| p.playlist_id == "partial-pl")
            .unwrap();
        assert_eq!(partial.status, OfflinePlaylistState::Partial);
        assert_eq!(partial.completed, 1);

        let failed = ov
            .playlists
            .iter()
            .find(|p| p.playlist_id == "failed-pl")
            .unwrap();
        assert_eq!(failed.status, OfflinePlaylistState::Failed);
        assert_eq!(failed.completed, 0);
    }

    #[test]
    fn track_stream_info_returns_file_url_and_prunes_externally_deleted_file() {
        let dir = tempdir().unwrap();
        let store = OfflineStore::open(dir.path().join("offline"));

        let filename = write_track_file(&store, 555, "m4a", b"m4a-bytes");
        let info = store.track_stream_info(555).unwrap();
        assert_eq!(info.protocol, StreamProtocol::Progressive);
        assert!(!info.snipped);
        assert!(info.url.starts_with("file://"));
        let parsed = Url::parse(&info.url).unwrap();
        assert_eq!(
            parsed.to_file_path().unwrap(),
            store.tracks_dir().join(&filename)
        );

        // Delete file externally and verify stale index entry is pruned.
        fs::remove_file(store.tracks_dir().join(&filename)).unwrap();
        assert!(store.track_stream_info(555).is_none());
        assert!(!store.has_valid_track(555));
    }

    #[test]
    fn offline_snapshot_queries_and_clear_all() {
        let dir = tempdir().unwrap();
        let store = OfflineStore::open(dir.path().join("offline"));

        let t1 = sample_track(10, "First");
        let t2 = sample_track(20, "Second");
        let pl = sample_playlist("sc-123", "Road Trip", 2);

        let _ = store.upsert_playlist_start(pl.clone(), vec![t1.clone(), t2.clone()]);
        write_track_file(&store, t1.id, "mp3", b"111");
        write_track_file(&store, t2.id, "mp3", b"2222");

        assert_eq!(store.get_playlist("sc-123"), Some(pl));
        assert_eq!(
            store.get_playlist_tracks("sc-123"),
            Some(vec![t1.clone(), t2.clone()])
        );
        assert_eq!(store.get_playlist_track_ids("sc-123"), Some(vec![10, 20]));
        assert_eq!(
            store.get_cached_tracks(&[20, 999, 10]),
            vec![t2.clone(), t1.clone()]
        );

        let cleared = store.clear_all();
        assert_eq!(cleared, OfflineOverview::default());
        assert!(store.get_playlist("sc-123").is_none());
        assert!(store.get_cached_tracks(&[10, 20]).is_empty());
        assert!(!store.tracks_dir().join("10.mp3").exists());
        assert!(!store.tracks_dir().join("20.mp3").exists());
    }

    #[test]
    fn removing_playlist_while_second_downloads_preserves_shared_track_and_cover_across_reopen() {
        let dir = tempdir().unwrap();
        let offline_dir = dir.path().join("offline");

        let shared = sample_track(300, "Shared Anthem");
        let only_first = sample_track(301, "Only First");
        let only_second = sample_track(302, "Only Second");

        {
            let store = OfflineStore::open(&offline_dir);
            let _ = store.upsert_playlist_start(
                sample_playlist("first", "First", 2),
                vec![shared.clone(), only_first.clone()],
            );
            write_track_file(&store, shared.id, "mp3", b"shared-audio");
            write_track_file(&store, only_first.id, "mp3", b"first-audio");
            assert!(store.save_cover(shared.id, b"\xff\xd8\xff\xe0shared-art"));
            assert!(store.save_cover(only_first.id, b"\xff\xd8\xff\xe0first-art"));
            store.update_playlist_progress("first", OfflinePlaylistState::Downloaded, 2, 0);

            // Second playlist starts downloading while referencing the same shared track.
            let second_ov = store.upsert_playlist_start(
                sample_playlist("second", "Second", 2),
                vec![shared.clone(), only_second.clone()],
            );
            assert_eq!(
                second_ov.playlists[0].status,
                OfflinePlaylistState::Downloading
            );
            assert_eq!(second_ov.playlists[0].completed, 1);

            let after_remove = store.remove_playlist("first");
            assert_eq!(after_remove.playlists.len(), 1);
            assert_eq!(after_remove.playlists[0].playlist_id, "second");
            assert!(!store.has_valid_track(only_first.id));
            assert!(store.cover_path(only_first.id).is_none());
            assert!(store.has_valid_track(shared.id));
            assert!(store.cover_path(shared.id).is_some());
            assert!(store.track_stream_info(shared.id).is_some());
            store.flush();
        }

        // Cold-start reopen preserves the shared track, cover, and offline playback metadata.
        let reopened = OfflineStore::open(&offline_dir);
        assert!(reopened.has_valid_track(shared.id));
        assert!(reopened.cover_path(shared.id).is_some());
        let stream = reopened.track_stream_info(shared.id).unwrap();
        assert!(stream.url.starts_with("file://"));
        assert_eq!(reopened.all_downloaded_tracks(), vec![shared]);
        assert_eq!(
            reopened.get_playlist_track_ids("second"),
            Some(vec![300, 302])
        );
    }
}
