//! Adapter connecting local library stores, lyrics, social, and auth state to [`SyncEngine`].

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use serde_json::{Map, Value};
use tokio::sync::broadcast;
use uniplayer_library::{
    FollowShape as LibFollowShape, FollowUser as LibFollowUser, LikedTrackEntry, LikesData,
    LocalFollowsStore, LocalHistoryStore, LocalLikesStore, LocalPlaylist, LocalPlaylistItem,
    LocalPlaylistsStore, SavedPlaylistEntry,
};
use uniplayer_lyrics::{LyricsService, OwnEntry};
use uniplayer_sc::AuthManager;
use uniplayer_social::SocialClient;
use uniplayer_store::JsonFile;
use uniplayer_sync::{
    FollowShape as SyncFollowShape, FollowUser as SyncFollowUser, LikedPlaylist, LikedTrack,
    LikesShape, ListItemShape, ListShape, LyricEntry, SyncStore,
};
use uniplayer_types::{ListeningHistory, Playlist, RendererState};

use crate::events::{RuntimeEvent, channels};

/// Concrete [`SyncStore`] wired to the runtime's local stores and credential holders.
pub(crate) struct RuntimeSyncStore {
    pub(crate) likes: LocalLikesStore,
    pub(crate) playlists: LocalPlaylistsStore,
    pub(crate) history: LocalHistoryStore,
    pub(crate) follows: LocalFollowsStore,
    pub(crate) lyrics: Arc<LyricsService>,
    pub(crate) social: Arc<SocialClient>,
    pub(crate) cached_social_secret: Arc<RwLock<Option<String>>>,
    pub(crate) auth: Arc<AuthManager>,
    pub(crate) settings: JsonFile<RendererState>,
    pub(crate) events_tx: broadcast::Sender<RuntimeEvent>,
}

fn likes_to_sync(data: LikesData) -> LikesShape {
    let liked = data
        .liked
        .into_iter()
        .map(|entry| LikedTrack {
            id: entry.id,
            at: entry.at,
        })
        .collect();
    let playlists = data
        .playlists
        .into_iter()
        .filter_map(|entry| {
            let value = serde_json::to_value(entry.playlist).ok()?;
            match value {
                Value::Object(map) => Some(LikedPlaylist {
                    playlist: map,
                    at: entry.at,
                }),
                _ => None,
            }
        })
        .collect();
    LikesShape {
        liked,
        hidden: data.hidden,
        playlists,
        hidden_playlists: data.hidden_playlists,
    }
}

fn likes_from_sync(shape: LikesShape) -> LikesData {
    let liked = shape
        .liked
        .into_iter()
        .map(|entry| LikedTrackEntry {
            id: entry.id,
            at: entry.at,
        })
        .collect();
    let playlists = shape
        .playlists
        .into_iter()
        .filter_map(|entry| {
            match serde_json::from_value::<Playlist>(Value::Object(entry.playlist)) {
                Ok(playlist) => Some(SavedPlaylistEntry {
                    playlist,
                    at: entry.at,
                }),
                Err(err) => {
                    tracing::warn!("sync: skipping invalid saved playlist entry: {err}");
                    None
                }
            }
        })
        .collect();
    LikesData {
        liked,
        hidden: shape.hidden,
        playlists,
        hidden_playlists: shape.hidden_playlists,
    }
}

fn playlists_to_sync(lists: Vec<LocalPlaylist>) -> Vec<ListShape> {
    lists
        .into_iter()
        .map(|list| ListShape {
            id: list.id,
            title: list.title,
            items: list
                .items
                .into_iter()
                .map(|item| ListItemShape {
                    id: item.id,
                    duration_ms: item.duration_ms,
                    artwork_url: item.artwork_url,
                })
                .collect(),
            created: list.created,
            from: list.from,
        })
        .collect()
}

fn playlists_from_sync(lists: Vec<ListShape>) -> Vec<LocalPlaylist> {
    lists
        .into_iter()
        .map(|list| LocalPlaylist {
            id: list.id,
            title: list.title,
            items: list
                .items
                .into_iter()
                .map(|item| LocalPlaylistItem {
                    id: item.id,
                    duration_ms: item.duration_ms,
                    artwork_url: item.artwork_url,
                })
                .collect(),
            created: list.created,
            from: list.from,
        })
        .collect()
}

fn lyrics_to_sync(map: HashMap<String, OwnEntry>) -> BTreeMap<String, LyricEntry> {
    map.into_iter()
        .map(|(k, v)| {
            (
                k,
                LyricEntry {
                    text: v.text,
                    at: v.at,
                },
            )
        })
        .collect()
}

fn lyrics_from_sync(map: BTreeMap<String, LyricEntry>) -> HashMap<String, OwnEntry> {
    map.into_iter()
        .map(|(k, v)| {
            (
                k,
                OwnEntry {
                    text: v.text,
                    at: v.at,
                },
            )
        })
        .collect()
}

fn follows_to_sync(map: HashMap<String, LibFollowShape>) -> BTreeMap<String, SyncFollowShape> {
    map.into_iter()
        .map(|(k, v)| {
            (
                k,
                SyncFollowShape {
                    user: SyncFollowUser {
                        id: v.user.id,
                        username: v.user.username,
                        permalink_url: v.user.permalink_url,
                        avatar_url: v.user.avatar_url,
                    },
                    at: v.at,
                },
            )
        })
        .collect()
}

fn follows_from_sync(map: BTreeMap<String, SyncFollowShape>) -> HashMap<String, LibFollowShape> {
    map.into_iter()
        .map(|(k, v)| {
            (
                k,
                LibFollowShape {
                    user: LibFollowUser {
                        id: v.user.id,
                        username: v.user.username,
                        permalink_url: v.user.permalink_url,
                        avatar_url: v.user.avatar_url,
                    },
                    at: v.at,
                },
            )
        })
        .collect()
}

#[async_trait]
impl SyncStore for RuntimeSyncStore {
    fn likes_data(&self) -> LikesShape {
        likes_to_sync(self.likes.data())
    }

    fn apply_likes(&self, likes: LikesShape) {
        self.likes.apply(likes_from_sync(likes));
    }

    fn merge_likes(&self, likes: LikesShape) {
        let _ = self.likes.merge(likes_from_sync(likes));
    }

    fn playlists_data(&self) -> Vec<ListShape> {
        playlists_to_sync(self.playlists.data())
    }

    fn apply_playlists(&self, lists: Vec<ListShape>) {
        self.playlists.apply(playlists_from_sync(lists));
    }

    fn rename_playlist_id(&self, old_id: &str, new_id: &str) {
        self.playlists.rename_id(old_id, new_id);
    }

    fn import_local_playlists_json(&self, json: &str) {
        if let Err(err) = self.playlists.import_json(json) {
            tracing::warn!("sync: failed to import legacy playlists JSON: {err}");
        }
    }

    fn own_lyrics_data(&self) -> BTreeMap<String, LyricEntry> {
        lyrics_to_sync(self.lyrics.own_lyrics_data())
    }

    fn apply_own_lyrics(&self, lyrics: BTreeMap<String, LyricEntry>) {
        self.lyrics.apply_own_lyrics(lyrics_from_sync(lyrics));
    }

    fn merge_own_lyrics(&self, lyrics: BTreeMap<String, LyricEntry>) {
        let _ = self.lyrics.merge_own_lyrics(&lyrics_from_sync(lyrics));
    }

    fn follows_data(&self) -> BTreeMap<String, SyncFollowShape> {
        follows_to_sync(self.follows.data())
    }

    fn apply_follows(&self, follows: BTreeMap<String, SyncFollowShape>) {
        self.follows.apply(follows_from_sync(follows));
    }

    fn history_data(&self) -> ListeningHistory {
        self.history.get()
    }

    fn apply_history(&self, history: ListeningHistory) {
        self.history.apply(history);
    }

    fn sync_history_enabled(&self) -> bool {
        self.settings.get().prefs.sync_history
    }

    fn friend_secret(&self) -> Option<String> {
        match self.cached_social_secret.read() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    async fn adopt_friend_secret(&self, secret: String) {
        match self.social.adopt_friend_secret(&secret).await {
            Ok(status) => {
                let accepted = status.profile.is_some().then_some(secret);
                match self.cached_social_secret.write() {
                    Ok(mut guard) => *guard = accepted,
                    Err(poisoned) => *poisoned.into_inner() = accepted,
                }
                let _ = self.events_tx.send(RuntimeEvent::from_serializable(
                    channels::SOCIAL_STATUS,
                    &status,
                ));
            }
            Err(err) => {
                tracing::warn!("sync: failed to adopt friend secret: {err}");
            }
        }
    }

    fn sc_token(&self) -> Option<String> {
        self.auth.current_token()
    }

    async fn adopt_sc_token(&self, token: String) {
        match self.auth.set_token(&token).await {
            Ok(status) => {
                let _ = self.events_tx.send(RuntimeEvent::from_serializable(
                    channels::AUTH_CHANGED,
                    &status,
                ));
            }
            Err(err) => {
                tracing::warn!("sync: failed to adopt SoundCloud token: {err}");
            }
        }
    }
}

/// Ensures a JSON object exists when returning playlist entries for tests or legacy migration.
#[allow(dead_code)]
pub(crate) fn _empty_map() -> Map<String, Value> {
    Map::new()
}
