//! Music data-layer trait mirroring `src/shared/provider.ts`.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use uniplayer_types::{
    Page, Playlist, QueueSource, Resolved, SearchKind, StreamInfo, Track, TrackDetails, User,
    UserIdOrMe,
};

use crate::error::CoreError;

/// Maximum number of track IDs collected by [`MusicProvider::get_source_ids`] for a full shuffle.
pub const MAX_SOURCE_IDS: usize = 10_000;

/// Typed result page returned by [`MusicProvider::search`] for the requested [`SearchKind`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SearchPage {
    /// Matching tracks.
    Tracks(Page<Track>),
    /// Matching playlists or albums.
    Playlists(Page<Playlist>),
    /// Matching user profiles.
    Users(Page<User>),
}

/// Data layer consumed by core logic and UI shells.
///
/// Mirrors every method in `src/shared/provider.ts`. Implementations include the SoundCloud web-session
/// provider (`api-v2`) and the official SoundCloud API provider (`api.soundcloud.com`). Cursors are
/// opaque strings owned by the provider. Playlist mutations are intentionally absent because
/// SoundCloud's bot protection blocks them; user-owned playlists are kept locally.
#[async_trait]
pub trait MusicProvider: Send + Sync {
    /// Returns the signed-in user profile, or `None` when browsing anonymously.
    async fn get_me(&self) -> Result<Option<User>, CoreError>;

    /// Returns a page of tracks liked by the signed-in user.
    async fn get_likes(&self, cursor: Option<&str>) -> Result<Page<Track>, CoreError>;

    /// Returns a page of the signed-in user's own and liked playlists and albums.
    async fn get_playlists(&self, cursor: Option<&str>) -> Result<Page<Playlist>, CoreError>;

    /// Fetches metadata for a single playlist or album by numeric ID or system playlist URN.
    async fn get_playlist(&self, id: &str) -> Result<Playlist, CoreError>;

    /// Returns a page of tracks inside the given playlist or album.
    async fn get_playlist_tracks(
        &self,
        id: &str,
        cursor: Option<&str>,
    ) -> Result<Page<Track>, CoreError>;

    /// Fetches a user profile by numeric SoundCloud ID.
    async fn get_user(&self, id: u64) -> Result<User, CoreError>;

    /// Returns a page of tracks liked by the given user.
    async fn get_user_likes(
        &self,
        user_id: u64,
        cursor: Option<&str>,
    ) -> Result<Page<Track>, CoreError>;

    /// Returns a page of tracks uploaded by the given user, newest first.
    async fn get_user_tracks(
        &self,
        user_id: u64,
        cursor: Option<&str>,
    ) -> Result<Page<Track>, CoreError>;

    /// Returns a page of new tracks and reposts from accounts followed by the signed-in user.
    async fn get_feed(&self, cursor: Option<&str>) -> Result<Page<Track>, CoreError>;

    /// Returns a page of playlists and albums created by the given user.
    async fn get_user_playlists(
        &self,
        user_id: u64,
        cursor: Option<&str>,
    ) -> Result<Page<Playlist>, CoreError>;

    /// Returns a page of accounts followed by `user_id` (`UserIdOrMe::Me` for the signed-in account).
    async fn get_followings(
        &self,
        user_id: UserIdOrMe,
        cursor: Option<&str>,
    ) -> Result<Page<User>, CoreError>;

    /// Resolves a SoundCloud permalink URL into a user, track, or playlist.
    async fn resolve(&self, url: &str) -> Result<Resolved, CoreError>;

    /// Fetches full track objects by ID in the requested order (omitting unavailable ones), up to 200 IDs.
    async fn get_tracks(&self, ids: &[u64]) -> Result<Vec<Track>, CoreError>;

    /// Collects every track ID belonging to `source` for true shuffling, capped at [`MAX_SOURCE_IDS`].
    async fn get_source_ids(&self, source: &QueueSource) -> Result<Vec<u64>, CoreError>;

    /// Fetches extended metadata shown on the track detail page.
    async fn get_track_details(&self, track_id: u64) -> Result<TrackDetails, CoreError>;

    /// Finds other full-length uploads of the same recording, ordered best first.
    ///
    /// Used when the original track is restricted to DRM or preview-only streams. Setting `deep`
    /// allows a broader, slower search.
    async fn get_alternatives(&self, track_id: u64, deep: bool) -> Result<Vec<Track>, CoreError>;

    /// Returns tracks similar to `track_id` for queue autopilot.
    async fn get_related(&self, track_id: u64) -> Result<Vec<Track>, CoreError>;

    /// Returns tracks from SoundCloud's track-station system playlist for `track_id`,
    /// or an empty list when no station is available.
    async fn get_track_station(&self, track_id: u64) -> Result<Vec<Track>, CoreError> {
        let _ = track_id;
        Ok(Vec::new())
    }

    /// Searches SoundCloud for items of the requested [`SearchKind`].
    async fn search(
        &self,
        query: &str,
        kind: SearchKind,
        cursor: Option<&str>,
    ) -> Result<SearchPage, CoreError>;

    /// Returns autocomplete suggestions for a partial search query.
    async fn search_suggestions(&self, query: &str) -> Result<Vec<String>, CoreError>;

    /// Resolves a playable stream URL and protocol for `track_id`.
    async fn get_stream_url(&self, track_id: u64) -> Result<StreamInfo, CoreError>;

    /// Fetches waveform peaks normalized to `0.0..=1.0` from a SoundCloud CDN waveform URL.
    async fn get_waveform(&self, url: &str) -> Result<Vec<f32>, CoreError>;

    /// Returns every track ID liked by the signed-in user; set `refresh` to bypass cached IDs.
    async fn get_liked_ids(&self, refresh: bool) -> Result<Vec<u64>, CoreError>;

    /// Likes the given track on the signed-in account.
    async fn like(&self, track_id: u64) -> Result<(), CoreError>;

    /// Removes the like from the given track on the signed-in account.
    async fn unlike(&self, track_id: u64) -> Result<(), CoreError>;
}
