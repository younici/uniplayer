//! Local likes and saved playlists kept on disk instead of sent to SoundCloud.
//!
//! Mirrors `src/main/local-likes.ts`.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use uniplayer_core::{CoreError, MusicProvider, SearchPage};
use uniplayer_store::JsonFile;
use uniplayer_types::{
    Page, Playlist, PlaylistRelation, QueueSource, Resolved, SearchKind, StreamInfo, Track,
    TrackDetails, User, UserIdOrMe, is_local_track,
};

use crate::{ChangeCallback, lock_unpoison, notify_change, now_ms};

/// One locally liked track entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LikedTrackEntry {
    /// Track identifier (SoundCloud or local track ID).
    pub id: u64,
    /// Timestamp (ms since epoch) when liked.
    pub at: u64,
}

/// One locally saved album or playlist entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedPlaylistEntry {
    /// Cached playlist summary at the time it was saved.
    pub playlist: Playlist,
    /// Timestamp (ms since epoch) when saved.
    pub at: u64,
}

/// Persisted contents of `local-likes.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LikesData {
    /// Locally liked tracks, newest last.
    #[serde(default)]
    pub liked: Vec<LikedTrackEntry>,
    /// SoundCloud liked track IDs hidden (un-liked) locally.
    #[serde(default)]
    pub hidden: Vec<u64>,
    /// Albums and playlists saved locally, newest last.
    #[serde(default)]
    pub playlists: Vec<SavedPlaylistEntry>,
    /// SoundCloud liked playlist IDs hidden (un-liked) locally.
    #[serde(default)]
    pub hidden_playlists: Vec<String>,
}

/// Persistent store for locally managed likes and saved playlists.
#[derive(Clone)]
pub struct LocalLikesStore {
    file: JsonFile<LikesData>,
    on_change: Arc<Mutex<Option<ChangeCallback>>>,
}

impl LocalLikesStore {
    /// Opens or creates the local likes store at `path` (500ms write debounce matching TS).
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            file: JsonFile::with_options(
                path,
                LikesData::default(),
                Duration::from_millis(500),
                |msg| tracing::warn!("{msg}"),
            ),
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

    /// Returns a cloned snapshot of all local likes data (for backups and sync).
    pub fn data(&self) -> LikesData {
        self.file.get()
    }

    /// Merges likes imported from a backup without dropping existing entries.
    ///
    /// Returns how many new tracks and playlists were added.
    pub fn merge(&self, from: LikesData) -> usize {
        let mut added_count = 0usize;
        self.file.update(|state| {
            let have_ids: HashSet<u64> = state.liked.iter().map(|l| l.id).collect();
            let now = now_ms();
            let mut added_tracks: Vec<LikedTrackEntry> = from
                .liked
                .into_iter()
                .filter(|l| l.id > 0 && !have_ids.contains(&l.id))
                .map(|mut l| {
                    if l.at == 0 {
                        l.at = now;
                    }
                    l
                })
                .collect();
            let track_added = added_tracks.len();
            if track_added > 0 {
                added_tracks.append(&mut state.liked);
                added_tracks.sort_by_key(|l| l.at);
                state.liked = added_tracks;
            }

            let mut hidden_set: HashSet<u64> = state.hidden.iter().copied().collect();
            for id in from.hidden {
                if id > 0 && hidden_set.insert(id) {
                    state.hidden.push(id);
                }
            }

            let have_pl_ids: HashSet<String> = state
                .playlists
                .iter()
                .map(|p| p.playlist.id.clone())
                .collect();
            let mut added_lists: Vec<SavedPlaylistEntry> = from
                .playlists
                .into_iter()
                .filter(|p| !have_pl_ids.contains(&p.playlist.id))
                .map(|mut p| {
                    p.playlist.relation = Some(PlaylistRelation::Liked);
                    if p.at == 0 {
                        p.at = now;
                    }
                    p
                })
                .collect();
            let list_added = added_lists.len();
            if list_added > 0 {
                added_lists.append(&mut state.playlists);
                added_lists.sort_by_key(|p| p.at);
                state.playlists = added_lists;
            }

            let mut hidden_pl_set: HashSet<String> =
                state.hidden_playlists.iter().cloned().collect();
            for id in from.hidden_playlists {
                if hidden_pl_set.insert(id.clone()) {
                    state.hidden_playlists.push(id);
                }
            }

            added_count = track_added + list_added;
        });

        if added_count > 0 {
            notify_change(&self.on_change);
        }
        added_count
    }

    /// Returns locally saved albums and playlists, newest first.
    pub fn saved_playlists(&self) -> Vec<Playlist> {
        self.file
            .get()
            .playlists
            .into_iter()
            .rev()
            .map(|entry| entry.playlist)
            .collect()
    }

    /// Filters a SoundCloud playlist list, removing hidden playlists and ones already saved locally.
    pub fn visible_playlists(&self, items: Vec<Playlist>) -> Vec<Playlist> {
        let data = self.file.get();
        let mut skip: HashSet<String> = data.hidden_playlists.into_iter().collect();
        for entry in data.playlists {
            skip.insert(entry.playlist.id);
        }
        items
            .into_iter()
            .filter(|p| !skip.contains(&p.id))
            .collect()
    }

    /// Saves a playlist locally (`Some`) or un-saves and hides it (`None`).
    pub fn set_playlist_saved(&self, id: &str, playlist: Option<Playlist>) {
        let now = now_ms();
        self.file.update(|state| {
            state.playlists.retain(|entry| entry.playlist.id != id);
            state.hidden_playlists.retain(|hidden_id| hidden_id != id);
            match playlist {
                Some(mut pl) => {
                    pl.relation = Some(PlaylistRelation::Liked);
                    state.playlists.push(SavedPlaylistEntry {
                        playlist: pl,
                        at: now,
                    });
                }
                None => {
                    state.hidden_playlists.push(id.to_string());
                }
            }
        });
        notify_change(&self.on_change);
    }

    /// Adds likes imported from SoundCloud (newest first in `ids`), preserving their order.
    pub fn add_imported_likes(&self, ids: &[u64], now: u64) -> usize {
        let mut added_count = 0usize;
        self.file.update(|state| {
            let mut have: HashSet<u64> = state.liked.iter().map(|l| l.id).collect();
            let mut added = Vec::new();
            for (idx, &id) in ids.iter().enumerate() {
                if have.insert(id) {
                    let offset = u64::try_from(idx).unwrap_or(u64::MAX);
                    added.push(LikedTrackEntry {
                        id,
                        at: now.saturating_sub(offset),
                    });
                }
            }
            added_count = added.len();
            if added_count > 0 {
                state.liked.extend(added);
                state.liked.sort_by_key(|l| l.at);
            }
        });
        if added_count > 0 {
            notify_change(&self.on_change);
        }
        added_count
    }

    /// Replaces likes with a synced snapshot while keeping local-file likes untouched.
    ///
    /// Does not invoke the change callback.
    pub fn apply(&self, incoming: LikesData) {
        self.file.update(|state| {
            let mut merged: Vec<LikedTrackEntry> = state
                .liked
                .iter()
                .filter(|l| is_local_track(l.id))
                .cloned()
                .collect();
            merged.extend(incoming.liked);
            merged.sort_by_key(|l| l.at);

            state.liked = merged;
            state.hidden = incoming.hidden;
            state.playlists = incoming
                .playlists
                .into_iter()
                .map(|mut entry| {
                    entry.playlist.relation = Some(PlaylistRelation::Liked);
                    entry
                })
                .collect();
            state.hidden_playlists = incoming.hidden_playlists;
        });
    }

    /// Returns locally liked track IDs, newest first.
    pub fn local_ids(&self) -> Vec<u64> {
        self.file
            .get()
            .liked
            .into_iter()
            .rev()
            .map(|l| l.id)
            .collect()
    }

    /// Marks `id` as liked locally and removes it from the hidden list.
    pub fn like_local(&self, id: u64) {
        let now = now_ms();
        self.file.update(|state| {
            if !state.liked.iter().any(|l| l.id == id) {
                state.liked.push(LikedTrackEntry { id, at: now });
            }
            state.hidden.retain(|&x| x != id);
        });
        notify_change(&self.on_change);
    }

    /// Removes `id` from local likes and optionally records it as hidden (when also liked on SoundCloud).
    ///
    /// Returns `true` when `id` was previously liked locally.
    pub fn unlike_local(&self, id: u64, hide_remote: bool) -> bool {
        let mut was_here = false;
        self.file.update(|state| {
            let before = state.liked.len();
            state.liked.retain(|l| l.id != id);
            was_here = state.liked.len() != before;
            if (!was_here || hide_remote) && !state.hidden.contains(&id) {
                state.hidden.push(id);
            }
        });
        notify_change(&self.on_change);
        was_here
    }

    /// Filters a list of SoundCloud track IDs to omit hidden and locally liked ones.
    pub fn filter_visible_ids(&self, ids: Vec<u64>) -> Vec<u64> {
        let skip = self.skip_set();
        ids.into_iter().filter(|id| !skip.contains(id)).collect()
    }

    /// Flushes pending writes to disk immediately.
    pub fn flush(&self) {
        self.file.flush();
    }

    fn skip_set(&self) -> HashSet<u64> {
        let data = self.file.get();
        let mut skip: HashSet<u64> = data.hidden.into_iter().collect();
        for entry in data.liked {
            skip.insert(entry.id);
        }
        skip
    }
}

/// [`MusicProvider`] decorator placing local likes ahead of SoundCloud's likes when enabled.
pub struct WithLocalLikes<P: MusicProvider> {
    inner: P,
    store: LocalLikesStore,
    enabled: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl<P: MusicProvider> WithLocalLikes<P> {
    /// Wraps `inner`, intercepting like operations whenever `enabled()` returns `true`.
    pub fn new<F>(inner: P, store: LocalLikesStore, enabled: F) -> Self
    where
        F: Fn() -> bool + Send + Sync + 'static,
    {
        Self {
            inner,
            store,
            enabled: Arc::new(enabled),
        }
    }

    /// Wraps `inner` with local likes unconditionally enabled.
    pub fn always_on(inner: P, store: LocalLikesStore) -> Self {
        Self::new(inner, store, || true)
    }

    /// Returns a reference to the wrapped provider.
    pub fn inner(&self) -> &P {
        &self.inner
    }

    /// Returns a reference to the backing [`LocalLikesStore`].
    pub fn store(&self) -> &LocalLikesStore {
        &self.store
    }

    async fn sc_liked_ids(&self) -> Vec<u64> {
        self.inner.get_liked_ids(false).await.unwrap_or_default()
    }

    fn filter_page(&self, page: Page<Track>) -> Page<Track> {
        let skip = self.store.skip_set();
        Page {
            items: page
                .items
                .into_iter()
                .filter(|t| !skip.contains(&t.id))
                .collect(),
            next: page.next,
        }
    }
}

#[async_trait]
impl<P: MusicProvider> MusicProvider for WithLocalLikes<P> {
    async fn get_me(&self) -> Result<Option<User>, CoreError> {
        self.inner.get_me().await
    }

    async fn get_likes(&self, cursor: Option<&str>) -> Result<Page<Track>, CoreError> {
        if !(self.enabled)() {
            return self.inner.get_likes(cursor).await;
        }
        if cursor.is_some() {
            return Ok(self.filter_page(self.inner.get_likes(cursor).await?));
        }

        let ids = self.store.local_ids();
        let mut items = Vec::with_capacity(ids.len());
        for chunk in ids.chunks(200) {
            items.extend(self.inner.get_tracks(chunk).await?);
        }
        let sc = match self.inner.get_likes(None).await {
            Ok(page) => self.filter_page(page),
            Err(_) => Page {
                items: Vec::new(),
                next: None,
            },
        };
        items.extend(sc.items);
        Ok(Page {
            items,
            next: sc.next,
        })
    }

    async fn get_playlists(&self, cursor: Option<&str>) -> Result<Page<Playlist>, CoreError> {
        self.inner.get_playlists(cursor).await
    }

    async fn get_playlist(&self, id: &str) -> Result<Playlist, CoreError> {
        self.inner.get_playlist(id).await
    }

    async fn get_playlist_tracks(
        &self,
        id: &str,
        cursor: Option<&str>,
    ) -> Result<Page<Track>, CoreError> {
        self.inner.get_playlist_tracks(id, cursor).await
    }

    async fn get_user(&self, id: u64) -> Result<User, CoreError> {
        self.inner.get_user(id).await
    }

    async fn get_user_likes(
        &self,
        user_id: u64,
        cursor: Option<&str>,
    ) -> Result<Page<Track>, CoreError> {
        self.inner.get_user_likes(user_id, cursor).await
    }

    async fn get_user_tracks(
        &self,
        user_id: u64,
        cursor: Option<&str>,
    ) -> Result<Page<Track>, CoreError> {
        self.inner.get_user_tracks(user_id, cursor).await
    }

    async fn get_feed(&self, cursor: Option<&str>) -> Result<Page<Track>, CoreError> {
        self.inner.get_feed(cursor).await
    }

    async fn get_user_playlists(
        &self,
        user_id: u64,
        cursor: Option<&str>,
    ) -> Result<Page<Playlist>, CoreError> {
        self.inner.get_user_playlists(user_id, cursor).await
    }

    async fn get_followings(
        &self,
        user_id: UserIdOrMe,
        cursor: Option<&str>,
    ) -> Result<Page<User>, CoreError> {
        self.inner.get_followings(user_id, cursor).await
    }

    async fn resolve(&self, url: &str) -> Result<Resolved, CoreError> {
        self.inner.resolve(url).await
    }

    async fn get_tracks(&self, ids: &[u64]) -> Result<Vec<Track>, CoreError> {
        self.inner.get_tracks(ids).await
    }

    async fn get_source_ids(&self, source: &QueueSource) -> Result<Vec<u64>, CoreError> {
        let is_my_likes = matches!(
            source,
            QueueSource::Likes {
                user_id: UserIdOrMe::Me,
                ..
            }
        );
        if !(self.enabled)() || !is_my_likes {
            return self.inner.get_source_ids(source).await;
        }
        let sc = self.inner.get_source_ids(source).await.unwrap_or_default();
        let mut out = self.store.local_ids();
        out.extend(self.store.filter_visible_ids(sc));
        Ok(out)
    }

    async fn get_track_details(&self, track_id: u64) -> Result<TrackDetails, CoreError> {
        self.inner.get_track_details(track_id).await
    }

    async fn get_alternatives(&self, track_id: u64, deep: bool) -> Result<Vec<Track>, CoreError> {
        self.inner.get_alternatives(track_id, deep).await
    }

    async fn get_related(&self, track_id: u64) -> Result<Vec<Track>, CoreError> {
        self.inner.get_related(track_id).await
    }

    async fn get_track_station(&self, track_id: u64) -> Result<Vec<Track>, CoreError> {
        self.inner.get_track_station(track_id).await
    }

    async fn search(
        &self,
        query: &str,
        kind: SearchKind,
        cursor: Option<&str>,
    ) -> Result<SearchPage, CoreError> {
        self.inner.search(query, kind, cursor).await
    }

    async fn search_suggestions(&self, query: &str) -> Result<Vec<String>, CoreError> {
        self.inner.search_suggestions(query).await
    }

    async fn get_stream_url(&self, track_id: u64) -> Result<StreamInfo, CoreError> {
        self.inner.get_stream_url(track_id).await
    }

    async fn get_waveform(&self, url: &str) -> Result<Vec<f32>, CoreError> {
        self.inner.get_waveform(url).await
    }

    async fn get_liked_ids(&self, refresh: bool) -> Result<Vec<u64>, CoreError> {
        if !(self.enabled)() {
            return self.inner.get_liked_ids(refresh).await;
        }
        if refresh {
            let _ = self.inner.get_liked_ids(true).await;
        }
        let sc = self.sc_liked_ids().await;
        let mut out = self.store.local_ids();
        out.extend(self.store.filter_visible_ids(sc));
        Ok(out)
    }

    async fn like(&self, track_id: u64) -> Result<(), CoreError> {
        if !(self.enabled)() {
            return self.inner.like(track_id).await;
        }
        self.store.like_local(track_id);
        Ok(())
    }

    async fn unlike(&self, track_id: u64) -> Result<(), CoreError> {
        if !(self.enabled)() {
            return self.inner.unlike(track_id).await;
        }
        let was_here = self.store.data().liked.iter().any(|l| l.id == track_id);
        let hide_remote = !was_here || self.sc_liked_ids().await.contains(&track_id);
        self.store.unlike_local(track_id, hide_remote);
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use tempfile::tempdir;
    use uniplayer_types::UserRef;

    use super::*;

    fn sample_playlist(id: &str) -> Playlist {
        Playlist {
            id: id.to_string(),
            title: format!("Playlist {id}"),
            user: UserRef {
                id: 1,
                username: "Creator".to_string(),
                permalink_url: String::new(),
            },
            artwork_url: None,
            track_count: 3,
            duration_ms: 90_000,
            permalink_url: String::new(),
            is_album: false,
            relation: None,
            release_date: None,
            genre: None,
        }
    }

    #[test]
    fn manages_local_likes_hidden_items_and_saved_playlists() {
        let dir = tempdir().unwrap();
        let store = LocalLikesStore::new(dir.path().join("local-likes.json"));

        store.like_local(10);
        store.like_local(20);
        assert_eq!(store.local_ids(), vec![20, 10]);

        store.unlike_local(10, true);
        assert_eq!(store.local_ids(), vec![20]);
        assert_eq!(store.filter_visible_ids(vec![10, 20, 30]), vec![30]);

        store.set_playlist_saved("pl-1", Some(sample_playlist("pl-1")));
        store.set_playlist_saved("pl-2", None);
        let saved = store.saved_playlists();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].id, "pl-1");
        assert_eq!(saved[0].relation, Some(PlaylistRelation::Liked));

        let visible = store.visible_playlists(vec![
            sample_playlist("pl-1"),
            sample_playlist("pl-2"),
            sample_playlist("pl-3"),
        ]);
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].id, "pl-3");

        let added = store.merge(LikesData {
            liked: vec![
                LikedTrackEntry { id: 20, at: 1 },
                LikedTrackEntry { id: 40, at: 5 },
            ],
            hidden: vec![50],
            playlists: vec![SavedPlaylistEntry {
                playlist: sample_playlist("pl-4"),
                at: 10,
            }],
            hidden_playlists: vec!["pl-5".to_string()],
        });
        assert_eq!(added, 2);
        assert!(store.local_ids().contains(&40));
        assert_eq!(store.saved_playlists().len(), 2);
    }
}
