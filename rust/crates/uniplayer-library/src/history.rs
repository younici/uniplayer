//! Local listening history across tracks, playlists/albums, and radio stations.
//!
//! Mirrors `src/main/local-history.ts`.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use uniplayer_store::JsonFile;
use uniplayer_types::{
    HistoryPlaylistEntry, HistoryStationEntry, HistoryTrackEntry, ListeningHistory, Track,
    is_local_track,
};

use crate::{ChangeCallback, lock_unpoison, notify_change};

/// Maximum number of track entries retained in listening history.
pub const MAX_HISTORY_TRACKS: usize = 300;
/// Maximum number of playlist/album entries retained in listening history.
pub const MAX_HISTORY_PLAYLISTS: usize = 100;
/// Maximum number of station seed entries retained in listening history.
pub const MAX_HISTORY_STATIONS: usize = 100;

/// Scope accepted by [`LocalHistoryStore::clear`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryClearKind {
    /// Clears tracks, playlists, and stations.
    All,
    /// Clears only played tracks.
    Tracks,
    /// Clears only played playlists and albums.
    Playlists,
    /// Clears only started radio stations.
    Stations,
}

/// Persistent store for recently played tracks, playlists, and radio stations (newest first).
#[derive(Clone)]
pub struct LocalHistoryStore {
    file: JsonFile<ListeningHistory>,
    on_change: Arc<Mutex<Option<ChangeCallback>>>,
}

impl LocalHistoryStore {
    /// Opens or creates the history store at `path` (500ms write debounce matching TS).
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            file: JsonFile::with_options(
                path,
                ListeningHistory::default(),
                Duration::from_millis(500),
                |msg| tracing::warn!("{msg}"),
            ),
            on_change: Arc::new(Mutex::new(None)),
        }
    }

    /// Registers a callback invoked after local history mutations.
    pub fn on_change<F>(&self, cb: F)
    where
        F: Fn() + Send + Sync + 'static,
    {
        *lock_unpoison(&self.on_change) = Some(Arc::new(cb));
    }

    /// Returns a cloned snapshot of the current listening history.
    pub fn get(&self) -> ListeningHistory {
        self.file.get()
    }

    /// Records a played track at the front of history, deduplicating by track ID and capping length.
    pub fn record_track(&self, track: Track, at: u64) {
        self.file.update(|state| {
            state.tracks.retain(|entry| entry.track.id != track.id);
            state.tracks.insert(0, HistoryTrackEntry { track, at });
            state.tracks.truncate(MAX_HISTORY_TRACKS);
        });
        notify_change(&self.on_change);
    }

    /// Records a played playlist or album at the front of history, deduplicating by playlist ID.
    pub fn record_playlist(&self, mut entry: HistoryPlaylistEntry, at: u64) {
        entry.at = at;
        self.file.update(|state| {
            state.playlists.retain(|p| p.id != entry.id);
            state.playlists.insert(0, entry);
            state.playlists.truncate(MAX_HISTORY_PLAYLISTS);
        });
        notify_change(&self.on_change);
    }

    /// Records a radio station seed track at the front of history, deduplicating by seed ID.
    pub fn record_station(&self, seed: Track, at: u64) {
        self.file.update(|state| {
            state.stations.retain(|entry| entry.seed.id != seed.id);
            state.stations.insert(0, HistoryStationEntry { seed, at });
            state.stations.truncate(MAX_HISTORY_STATIONS);
        });
        notify_change(&self.on_change);
    }

    /// Clears the selected slice of listening history.
    pub fn clear(&self, kind: HistoryClearKind) {
        self.file.update(|state| match kind {
            HistoryClearKind::All => {
                state.tracks.clear();
                state.playlists.clear();
                state.stations.clear();
            }
            HistoryClearKind::Tracks => state.tracks.clear(),
            HistoryClearKind::Playlists => state.playlists.clear(),
            HistoryClearKind::Stations => state.stations.clear(),
        });
        notify_change(&self.on_change);
    }

    /// Merges a synced remote history snapshot while preserving local-only tracks and stations.
    ///
    /// Does not invoke the change callback.
    pub fn apply(&self, incoming: ListeningHistory) {
        self.file.update(|state| {
            let prev_tracks: HashMap<u64, Track> = state
                .tracks
                .iter()
                .map(|entry| (entry.track.id, entry.track.clone()))
                .collect();
            let mut merged_tracks: Vec<HistoryTrackEntry> = state
                .tracks
                .iter()
                .filter(|entry| is_local_track(entry.track.id))
                .cloned()
                .collect();
            let mut track_ids: HashSet<u64> =
                merged_tracks.iter().map(|entry| entry.track.id).collect();
            for entry in incoming.tracks {
                if is_local_track(entry.track.id) || !track_ids.insert(entry.track.id) {
                    continue;
                }
                let track_id = entry.track.id;
                let merged = merge_track_meta(entry.track, prev_tracks.get(&track_id));
                merged_tracks.push(HistoryTrackEntry {
                    track: merged,
                    at: entry.at,
                });
            }
            merged_tracks.sort_by_key(|a| std::cmp::Reverse(a.at));
            merged_tracks.truncate(MAX_HISTORY_TRACKS);

            let prev_stations: HashMap<u64, Track> = state
                .stations
                .iter()
                .map(|entry| (entry.seed.id, entry.seed.clone()))
                .collect();
            let mut merged_stations: Vec<HistoryStationEntry> = state
                .stations
                .iter()
                .filter(|entry| is_local_track(entry.seed.id))
                .cloned()
                .collect();
            let mut station_ids: HashSet<u64> =
                merged_stations.iter().map(|entry| entry.seed.id).collect();
            for entry in incoming.stations {
                if is_local_track(entry.seed.id) || !station_ids.insert(entry.seed.id) {
                    continue;
                }
                let seed_id = entry.seed.id;
                let merged = merge_track_meta(entry.seed, prev_stations.get(&seed_id));
                merged_stations.push(HistoryStationEntry {
                    seed: merged,
                    at: entry.at,
                });
            }
            merged_stations.sort_by_key(|a| std::cmp::Reverse(a.at));
            merged_stations.truncate(MAX_HISTORY_STATIONS);

            let mut playlists = incoming.playlists;
            playlists.sort_by_key(|a| std::cmp::Reverse(a.at));
            playlists.truncate(MAX_HISTORY_PLAYLISTS);

            state.tracks = merged_tracks;
            state.playlists = playlists;
            state.stations = merged_stations;
        });
    }

    /// Seeds track history from a legacy flat track list if no tracks are stored yet.
    ///
    /// Returns `true` when legacy entries were written.
    pub fn seed_from_legacy(&self, tracks: &[Track], base_at: u64) -> bool {
        if tracks.is_empty() {
            return false;
        }
        let mut seeded = false;
        self.file.update(|state| {
            if !state.tracks.is_empty() {
                return;
            }
            state.tracks = tracks
                .iter()
                .take(MAX_HISTORY_TRACKS)
                .enumerate()
                .map(|(idx, track)| {
                    let offset = u64::try_from(idx).unwrap_or(u64::MAX).saturating_mul(1_000);
                    HistoryTrackEntry {
                        track: track.clone(),
                        at: base_at.saturating_sub(offset),
                    }
                })
                .collect();
            seeded = true;
        });
        seeded
    }

    /// Flushes pending writes to disk immediately.
    pub fn flush(&self) {
        self.file.flush();
    }
}

fn merge_track_meta(mut incoming: Track, existing: Option<&Track>) -> Track {
    let Some(existing) = existing else {
        return incoming;
    };
    if incoming.waveform_url.is_none() {
        incoming.waveform_url = existing.waveform_url.clone();
    }
    if incoming.user.id == 0 {
        incoming.user.id = existing.user.id;
    }
    if !existing.user.username.is_empty() {
        incoming.user.username = existing.user.username.clone();
    }
    if !existing.user.permalink_url.is_empty() {
        incoming.user.permalink_url = existing.user.permalink_url.clone();
    }
    incoming
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use tempfile::tempdir;
    use uniplayer_types::{Playability, UserRef};

    use super::*;

    fn sample_track(id: u64) -> Track {
        Track {
            id,
            title: format!("Track {id}"),
            artist: "Artist".to_string(),
            user: UserRef {
                id: 1,
                username: "Artist".to_string(),
                permalink_url: "https://soundcloud.com/artist".to_string(),
            },
            duration_ms: 120_000,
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

    #[test]
    fn records_deduplicates_and_caps_entries() {
        let dir = tempdir().unwrap();
        let store = LocalHistoryStore::new(dir.path().join("local-history.json"));

        store.record_track(sample_track(1), 100);
        store.record_track(sample_track(2), 200);
        store.record_track(sample_track(1), 300);
        let tracks = store.get().tracks;
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[0].track.id, 1);
        assert_eq!(tracks[0].at, 300);
        assert_eq!(tracks[1].track.id, 2);

        for i in 0..320_u64 {
            store.record_track(sample_track(i + 10), 1_000 + i);
        }
        assert_eq!(store.get().tracks.len(), MAX_HISTORY_TRACKS);
        assert_eq!(store.get().tracks[0].track.id, 329);

        store.record_playlist(
            HistoryPlaylistEntry {
                id: "pl-1".to_string(),
                title: "Mix".to_string(),
                artwork_url: None,
                user_name: "DJ".to_string(),
                track_count: 5,
                is_album: false,
                permalink_url: String::new(),
                at: 0,
            },
            500,
        );
        store.record_station(sample_track(7), 600);
        store.clear(HistoryClearKind::Tracks);
        let h = store.get();
        assert!(h.tracks.is_empty());
        assert_eq!(h.playlists.len(), 1);
        assert_eq!(h.stations.len(), 1);

        assert!(store.seed_from_legacy(&[sample_track(50), sample_track(51)], 5_000));
        assert!(!store.seed_from_legacy(&[sample_track(99)], 9_000));
        let seeded = store.get().tracks;
        assert_eq!(seeded.len(), 2);
        assert_eq!(seeded[0].at, 5_000);
        assert_eq!(seeded[1].at, 4_000);
    }
}
