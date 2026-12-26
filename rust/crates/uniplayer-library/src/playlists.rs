//! Locally stored playlists for offline use and SoundCloud playlist copies.
//!
//! Mirrors `src/main/local-playlists.ts`.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uniplayer_core::{CoreError, MusicProvider};
use uniplayer_store::JsonFile;
use uniplayer_types::{Page, Playlist, PlaylistRelation, Track, UserRef};

use crate::playlist_parts::split_playlist_parts;
use crate::{
    ChangeCallback, LibraryError, epoch_ms_to_iso, is_sc_artwork_url, lock_unpoison, notify_change,
    now_ms, random_hex_id, truncate_chars,
};

/// Prefix distinguishing local playlist IDs from SoundCloud IDs and URNs.
pub const LOCAL_PLAYLIST_PREFIX: &str = "local-";
/// SoundCloud's own maximum number of tracks per playlist.
pub const MAX_PLAYLIST_TRACKS: usize = 500;
/// Page size returned by [`LocalPlaylistsStore::get_tracks_page`].
pub const PLAYLIST_PAGE_SIZE: usize = 50;

/// Returns `true` when `id` refers to a locally stored playlist.
pub fn is_local_playlist_id(id: &str) -> bool {
    id.starts_with(LOCAL_PLAYLIST_PREFIX)
}

/// Minimal track summary stored inside a local playlist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalPlaylistItem {
    /// Numeric track identifier.
    pub id: u64,
    /// Cached track duration in milliseconds.
    pub duration_ms: u64,
    /// Cached artwork URL, if available.
    pub artwork_url: Option<String>,
}

/// Stored representation of a local playlist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalPlaylist {
    /// Local identifier starting with [`LOCAL_PLAYLIST_PREFIX`].
    pub id: String,
    /// Display title.
    pub title: String,
    /// Ordered track summaries.
    pub items: Vec<LocalPlaylistItem>,
    /// Creation timestamp (ms since epoch).
    pub created: u64,
    /// Originating SoundCloud playlist ID when copied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PlaylistsFile {
    #[serde(default)]
    lists: Vec<LocalPlaylist>,
}

/// Persistent store for user-owned local playlists.
#[derive(Clone)]
pub struct LocalPlaylistsStore {
    file: JsonFile<PlaylistsFile>,
    on_change: Arc<Mutex<Option<ChangeCallback>>>,
}

impl LocalPlaylistsStore {
    /// Opens or creates the local playlists store at `path`.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            file: JsonFile::new(path, PlaylistsFile::default()),
            on_change: Arc::new(Mutex::new(None)),
        }
    }

    /// Registers a callback invoked after local mutations.
    pub fn on_change<F>(&self, cb: F)
    where
        F: Fn() + Send + Sync + 'static,
    {
        *lock_unpoison(&self.on_change) = Some(Arc::new(cb));
    }

    /// Returns all raw local playlists as persisted (for sync).
    pub fn data(&self) -> Vec<LocalPlaylist> {
        self.file.get().lists
    }

    /// Replaces stored playlists with a synced snapshot without firing the change callback.
    pub fn apply(&self, next: Vec<LocalPlaylist>) {
        self.file.update(|state| state.lists = next);
    }

    /// Renames a local playlist's ID (used when deduplicating against a synced vault).
    pub fn rename_id(&self, from: &str, to: &str) {
        self.file.update(|state| {
            for list in &mut state.lists {
                if list.id == from {
                    list.id = to.to_string();
                }
            }
        });
    }

    /// Returns all local playlists as UI [`Playlist`] summaries, newest first.
    pub fn list(&self) -> Vec<Playlist> {
        let mut lists = self.file.get().lists;
        lists.sort_by_key(|a| std::cmp::Reverse(a.created));
        lists.iter().map(to_playlist).collect()
    }

    /// Returns metadata for a single local playlist.
    pub fn get(&self, id: &str) -> Result<Playlist, LibraryError> {
        let lists = self.file.get().lists;
        lists
            .iter()
            .find(|l| l.id == id)
            .map(to_playlist)
            .ok_or_else(|| LibraryError::NotFound("this playlist is gone".to_string()))
    }

    /// Returns ordered track IDs for a local playlist.
    pub fn track_ids(&self, id: &str) -> Result<Vec<u64>, LibraryError> {
        let lists = self.file.get().lists;
        lists
            .iter()
            .find(|l| l.id == id)
            .map(|l| l.items.iter().map(|i| i.id).collect())
            .ok_or_else(|| LibraryError::NotFound("this playlist is gone".to_string()))
    }

    /// Fetches one page of tracks inside a local playlist through `provider`.
    pub async fn get_tracks_page<P: MusicProvider>(
        &self,
        id: &str,
        cursor: Option<&str>,
        provider: &P,
    ) -> Result<Page<Track>, CoreError> {
        let offset = match cursor {
            Some(raw) if !raw.is_empty() => raw
                .parse::<usize>()
                .map_err(|_| CoreError::Other("bad cursor".to_string()))?,
            _ => 0,
        };
        let ids = self.track_ids(id)?;
        let start = offset.min(ids.len());
        let end = start.saturating_add(PLAYLIST_PAGE_SIZE).min(ids.len());
        let slice = &ids[start..end];
        let items = if slice.is_empty() {
            Vec::new()
        } else {
            provider.get_tracks(slice).await?
        };
        let next = if end < ids.len() {
            Some(end.to_string())
        } else {
            None
        };
        Ok(Page { items, next })
    }

    /// Creates a new local playlist from `tracks`, deduplicating and capping at [`MAX_PLAYLIST_TRACKS`].
    pub fn create(&self, title: &str, tracks: &[Track]) -> Playlist {
        let mut seen = HashSet::new();
        let items: Vec<LocalPlaylistItem> = tracks
            .iter()
            .filter(|t| seen.insert(t.id))
            .take(MAX_PLAYLIST_TRACKS)
            .map(item_from_track)
            .collect();
        let created = LocalPlaylist {
            id: format!("{LOCAL_PLAYLIST_PREFIX}{}", random_hex_id()),
            title: title.to_string(),
            items,
            created: now_ms(),
            from: None,
        };
        let summary = to_playlist(&created);
        self.file.update(|state| state.lists.push(created));
        notify_change(&self.on_change);
        summary
    }

    /// Returns existing local copies of a SoundCloud playlist ID, newest first.
    pub fn copies_of(&self, from: &str) -> Vec<Playlist> {
        let mut matched: Vec<LocalPlaylist> = self
            .file
            .get()
            .lists
            .into_iter()
            .filter(|l| l.from.as_deref() == Some(from))
            .collect();
        matched.sort_by_key(|a| std::cmp::Reverse(a.created));
        matched.iter().map(to_playlist).collect()
    }

    /// Copies a SoundCloud playlist into one or more local playlists split at [`MAX_PLAYLIST_TRACKS`].
    pub fn copy_soundcloud_playlist(
        &self,
        from: &str,
        title: &str,
        tracks: Vec<Track>,
        now: u64,
    ) -> Vec<Playlist> {
        let items: Vec<LocalPlaylistItem> = tracks.iter().map(item_from_track).collect();
        let parts = split_playlist_parts(title, items, MAX_PLAYLIST_TRACKS, |i| i.id);
        let part_count = u64::try_from(parts.len()).unwrap_or(1);
        let made: Vec<LocalPlaylist> = parts
            .into_iter()
            .enumerate()
            .map(|(idx, part)| LocalPlaylist {
                id: format!("{LOCAL_PLAYLIST_PREFIX}{}", random_hex_id()),
                title: part.title,
                items: part.items,
                // First part gets the newest timestamp so newest-first lists display parts in order.
                created: now
                    .saturating_add(part_count.saturating_sub(u64::try_from(idx).unwrap_or(0))),
                from: Some(from.to_string()),
            })
            .collect();
        let summaries: Vec<Playlist> = made.iter().map(to_playlist).collect();
        self.file.update(|state| state.lists.extend(made));
        notify_change(&self.on_change);
        summaries
    }

    /// Reorders or removes tracks in a local playlist according to `ids`.
    ///
    /// Unknown IDs are ignored and duplicates keep their first position.
    pub fn set_tracks(&self, id: &str, ids: &[u64]) -> Result<(), LibraryError> {
        let mut found = false;
        self.file.update(|state| {
            if let Some(list) = state.lists.iter_mut().find(|l| l.id == id) {
                found = true;
                let have: HashMap<u64, LocalPlaylistItem> =
                    list.items.drain(..).map(|item| (item.id, item)).collect();
                let mut seen = HashSet::new();
                list.items = ids
                    .iter()
                    .copied()
                    .filter(|tid| seen.insert(*tid))
                    .filter_map(|tid| have.get(&tid).cloned())
                    .collect();
            }
        });
        if !found {
            return Err(LibraryError::NotFound("this playlist is gone".to_string()));
        }
        notify_change(&self.on_change);
        Ok(())
    }

    /// Appends `track` to a local playlist (no-op if already present).
    pub fn add_track(&self, id: &str, track: &Track) -> Result<(), LibraryError> {
        let mut outcome: Result<bool, LibraryError> =
            Err(LibraryError::NotFound("this playlist is gone".to_string()));
        self.file.update(|state| {
            if let Some(list) = state.lists.iter_mut().find(|l| l.id == id) {
                if list.items.iter().any(|item| item.id == track.id) {
                    outcome = Ok(false);
                } else if list.items.len() >= MAX_PLAYLIST_TRACKS {
                    outcome = Err(LibraryError::LimitReached(format!(
                        "a playlist holds up to {MAX_PLAYLIST_TRACKS} tracks"
                    )));
                } else {
                    list.items.push(item_from_track(track));
                    outcome = Ok(true);
                }
            }
        });
        if outcome? {
            notify_change(&self.on_change);
        }
        Ok(())
    }

    /// Renames a local playlist.
    pub fn rename(&self, id: &str, title: &str) -> Result<(), LibraryError> {
        let mut found = false;
        self.file.update(|state| {
            if let Some(list) = state.lists.iter_mut().find(|l| l.id == id) {
                list.title = title.to_string();
                found = true;
            }
        });
        if !found {
            return Err(LibraryError::NotFound("this playlist is gone".to_string()));
        }
        notify_change(&self.on_change);
        Ok(())
    }

    /// Deletes a local playlist.
    pub fn delete(&self, id: &str) -> Result<(), LibraryError> {
        let mut found = false;
        self.file.update(|state| {
            let before = state.lists.len();
            state.lists.retain(|l| l.id != id);
            found = state.lists.len() != before;
        });
        if !found {
            return Err(LibraryError::NotFound("this playlist is gone".to_string()));
        }
        notify_change(&self.on_change);
        Ok(())
    }

    /// Serializes all local playlists into UniPlayer's portable JSON export format.
    pub fn export_json(&self) -> Result<(String, usize), LibraryError> {
        let lists = self.file.get().lists;
        let count = lists.len();
        let exported: Vec<Value> = lists
            .into_iter()
            .map(|l| {
                json!({
                    "title": l.title,
                    "created": l.created,
                    "from": l.from,
                    "items": l.items,
                })
            })
            .collect();
        let payload = json!({
            "app": "UniPlayer",
            "kind": "playlists",
            "version": 1,
            "playlists": exported,
        });
        let text = serde_json::to_string_pretty(&payload)?;
        Ok((text, count))
    }

    /// Imports playlists from a UniPlayer export JSON string, skipping exact title+track duplicates.
    ///
    /// Returns how many playlists were added.
    pub fn import_json(&self, text: &str) -> Result<usize, LibraryError> {
        let invalid =
            || LibraryError::InvalidInput("This isn't a playlists file from UniPlayer".to_string());
        let root: Value = serde_json::from_str(text).map_err(|_| invalid())?;
        let app = root.get("app").and_then(Value::as_str);
        let kind = root.get("kind").and_then(Value::as_str);
        let raw_lists = root.get("playlists").and_then(Value::as_array);
        if !matches!(app, Some("UniPlayer" | "uni player")) || kind != Some("playlists") {
            return Err(invalid());
        }
        let raw_lists = raw_lists.ok_or_else(invalid)?;

        let mut added = Vec::new();
        let mut have: HashSet<String> = self
            .file
            .get()
            .lists
            .iter()
            .map(|l| playlist_key(&l.title, &l.items))
            .collect();

        for raw in raw_lists.iter().take(1_000) {
            let title = raw
                .get("title")
                .and_then(Value::as_str)
                .map(|s| truncate_chars(s, 100).trim().to_string())
                .unwrap_or_default();
            if title.is_empty() {
                continue;
            }
            let items: Vec<LocalPlaylistItem> = raw
                .get("items")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(parse_import_item)
                .take(MAX_PLAYLIST_TRACKS)
                .collect();
            let k = playlist_key(&title, &items);
            if !have.insert(k) {
                continue;
            }
            let from = raw
                .get("from")
                .and_then(Value::as_str)
                .filter(|s| is_valid_from_id(s))
                .map(str::to_string);
            let created = raw
                .get("created")
                .and_then(Value::as_u64)
                .unwrap_or_else(now_ms);
            added.push(LocalPlaylist {
                id: format!("{LOCAL_PLAYLIST_PREFIX}{}", random_hex_id()),
                title,
                items,
                created,
                from,
            });
        }

        let count = added.len();
        if count > 0 {
            self.file.update(|state| state.lists.extend(added));
            notify_change(&self.on_change);
        }
        Ok(count)
    }

    /// Flushes pending writes to disk immediately.
    pub fn flush(&self) {
        self.file.flush();
    }
}

fn item_from_track(track: &Track) -> LocalPlaylistItem {
    LocalPlaylistItem {
        id: track.id,
        duration_ms: track.duration_ms,
        artwork_url: track.artwork_url.clone(),
    }
}

fn to_playlist(list: &LocalPlaylist) -> Playlist {
    Playlist {
        id: list.id.clone(),
        title: list.title.clone(),
        user: UserRef {
            id: 0,
            username: String::new(),
            permalink_url: String::new(),
        },
        artwork_url: list.items.iter().find_map(|i| i.artwork_url.clone()),
        track_count: u64::try_from(list.items.len()).unwrap_or(u64::MAX),
        duration_ms: list
            .items
            .iter()
            .fold(0_u64, |acc, i| acc.saturating_add(i.duration_ms)),
        permalink_url: String::new(),
        is_album: false,
        relation: Some(PlaylistRelation::Own),
        release_date: Some(epoch_ms_to_iso(list.created)),
        genre: None,
    }
}

fn playlist_key(title: &str, items: &[LocalPlaylistItem]) -> String {
    let mut key = String::with_capacity(title.len() + 1 + items.len() * 10);
    key.push_str(title);
    key.push('\0');
    for (idx, item) in items.iter().enumerate() {
        if idx > 0 {
            key.push(',');
        }
        key.push_str(&item.id.to_string());
    }
    key
}

fn parse_import_item(value: &Value) -> Option<LocalPlaylistItem> {
    let id = value
        .get("id")
        .and_then(Value::as_u64)
        .filter(|&id| id > 0)?;
    let duration_ms = match value.get("durationMs").and_then(Value::as_f64) {
        Some(n) if n.is_finite() && n > 0.0 => n.min(u64::MAX as f64) as u64,
        _ => 0,
    };
    let artwork_url = value
        .get("artworkUrl")
        .and_then(Value::as_str)
        .filter(|url| is_sc_artwork_url(url))
        .map(str::to_string);
    Some(LocalPlaylistItem {
        id,
        duration_ms,
        artwork_url,
    })
}

fn is_valid_from_id(value: &str) -> bool {
    (1..=80).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b':' || b == b'-')
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use tempfile::tempdir;
    use uniplayer_types::Playability;

    use super::*;

    fn sample_track(id: u64) -> Track {
        Track {
            id,
            title: format!("Track {id}"),
            artist: "Artist".to_string(),
            user: UserRef {
                id: 1,
                username: "Artist".to_string(),
                permalink_url: String::new(),
            },
            duration_ms: 1_000,
            artwork_url: Some("https://i1.sndcdn.com/artworks-abc-large.jpg".to_string()),
            waveform_url: None,
            permalink_url: String::new(),
            playability: Playability::Ok,
            genre: None,
            tags: None,
            plays: None,
            likes: None,
        }
    }

    #[test]
    fn creates_copies_edits_exports_and_imports_playlists() {
        let dir = tempdir().unwrap();
        let store = LocalPlaylistsStore::new(dir.path().join("local-playlists.json"));

        let created = store.create("Chill", &[sample_track(1), sample_track(2)]);
        assert!(is_local_playlist_id(&created.id));
        assert_eq!(created.track_count, 2);
        assert_eq!(created.duration_ms, 2_000);

        store.add_track(&created.id, &sample_track(3)).unwrap();
        store.add_track(&created.id, &sample_track(2)).unwrap(); // duplicate ignored
        assert_eq!(store.track_ids(&created.id).unwrap(), vec![1, 2, 3]);

        store.set_tracks(&created.id, &[3, 999, 1, 1]).unwrap();
        assert_eq!(store.track_ids(&created.id).unwrap(), vec![3, 1]);

        store.rename(&created.id, "Late Night").unwrap();
        assert_eq!(store.get(&created.id).unwrap().title, "Late Night");

        let big: Vec<Track> = (1..=505).map(sample_track).collect();
        let parts = store.copy_soundcloud_playlist("12345", "Huge", big, 1_000);
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].title, "Huge (1/2)");
        assert_eq!(parts[1].title, "Huge (2/2)");
        assert_eq!(store.copies_of("12345").len(), 2);

        let (exported, count) = store.export_json().unwrap();
        assert_eq!(count, 3);
        assert_eq!(store.import_json(&exported).unwrap(), 0); // duplicates skipped

        let other = LocalPlaylistsStore::new(dir.path().join("other.json"));
        assert_eq!(other.import_json(&exported).unwrap(), 3);

        store.delete(&created.id).unwrap();
        assert!(matches!(
            store.get(&created.id),
            Err(LibraryError::NotFound(_))
        ));
    }
}
