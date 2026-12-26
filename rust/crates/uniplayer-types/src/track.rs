//! Core music domain types: users, tracks, playlists, streams, queues, and history.

use std::fmt;

use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Music stored on this computer uses IDs from here upward so lists handle them like any track
/// while SoundCloud, social, and room features can filter them out.
pub const LOCAL_TRACK_BASE: u64 = 9_000_000_000_000_000;

/// Returns `true` when `id` belongs to a local file track rather than a SoundCloud track.
pub fn is_local_track(id: u64) -> bool {
    id >= LOCAL_TRACK_BASE
}

/// Minimal user reference embedded in tracks and playlists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserRef {
    /// Numeric provider user identifier.
    pub id: u64,
    /// Display name.
    pub username: String,
    /// Canonical profile URL.
    pub permalink_url: String,
}

/// Full user profile returned by profile and followings endpoints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct User {
    /// Numeric provider user identifier.
    pub id: u64,
    /// Display name.
    pub username: String,
    /// Canonical profile URL.
    pub permalink_url: String,
    /// Profile URL slug.
    pub permalink: String,
    /// Avatar image URL, or `null` when absent.
    pub avatar_url: Option<String>,
    /// User's city, if listed.
    pub city: Option<String>,
    /// Number of followers.
    pub followers: Option<u64>,
    /// Number of uploaded tracks.
    pub track_count: Option<u64>,
    /// Number of liked tracks.
    pub likes_count: Option<u64>,
    /// Number of playlists.
    pub playlist_count: Option<u64>,
    /// Number of accounts this user follows.
    pub followings_count: Option<u64>,
}

impl User {
    /// Extracts the lightweight [`UserRef`] portion of this profile.
    pub fn to_ref(&self) -> UserRef {
        UserRef {
            id: self.id,
            username: self.username.clone(),
            permalink_url: self.permalink_url.clone(),
        }
    }
}

/// Playback availability reported by the provider for a track.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Playability {
    /// Full stream is available.
    Ok,
    /// Only a 30-second snippet is available (e.g., SoundCloud Go+).
    Preview,
    /// Unavailable in the user's region.
    Blocked,
    /// Only DRM-encrypted streams exist, which the player cannot decode.
    Drm,
}

/// How Autopilot selects the next tracks when a queue ends.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AutopilotMode {
    /// Balanced recommendations around what was just playing.
    #[default]
    Similar,
    /// Prefers unliked and unfamiliar tracks.
    Discovery,
    /// Blends in related tracks from liked and history artists.
    Familiar,
}

/// Track row shared across lists, queues, search results, and history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Track {
    /// Numeric track identifier (`>= LOCAL_TRACK_BASE` for local files).
    pub id: u64,
    /// Track title.
    pub title: String,
    /// Artist display string.
    pub artist: String,
    /// Uploader reference.
    pub user: UserRef,
    /// Duration in milliseconds.
    pub duration_ms: u64,
    /// `"-large"` (100×100) artwork URL; see [`artwork`] for other sizes.
    pub artwork_url: Option<String>,
    /// Waveform JSON/PNG URL.
    pub waveform_url: Option<String>,
    /// Canonical track URL.
    pub permalink_url: String,
    /// Stream availability status.
    pub playability: Playability,
    /// Optional genre metadata for ranking Autopilot candidates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub genre: Option<String>,
    /// Optional tag list for ranking Autopilot candidates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    /// Optional play count for ranking Autopilot candidates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plays: Option<u64>,
    /// Optional like count for ranking Autopilot candidates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub likes: Option<u64>,
}

/// Relationship between the signed-in user and a playlist.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PlaylistRelation {
    /// Created by the signed-in user.
    Own,
    /// Liked/saved by the signed-in user.
    Liked,
}

/// Playlist or album summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Playlist {
    /// Numeric id as a string, `"local-..."`, or a system playlist URN.
    pub id: String,
    /// Playlist or album title.
    pub title: String,
    /// Creator reference.
    pub user: UserRef,
    /// Artwork URL, or `null` when absent.
    pub artwork_url: Option<String>,
    /// Number of tracks in the playlist.
    pub track_count: u64,
    /// Total duration in milliseconds.
    pub duration_ms: u64,
    /// Canonical playlist URL.
    pub permalink_url: String,
    /// `true` when the collection is an album.
    pub is_album: bool,
    /// Ownership relation to the current user, if known.
    pub relation: Option<PlaylistRelation>,
    /// Release or creation timestamp in ISO format.
    pub release_date: Option<String>,
    /// Primary genre, if set.
    pub genre: Option<String>,
}

/// Extended metadata displayed on the track detail page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackDetails {
    /// Base track information.
    pub track: Track,
    /// Total play count.
    pub plays: Option<u64>,
    /// Total like count.
    pub likes: Option<u64>,
    /// Total repost count.
    pub reposts: Option<u64>,
    /// Total comment count.
    pub comments: Option<u64>,
    /// Track genre.
    pub genre: Option<String>,
    /// Upload timestamp.
    pub created_at: Option<String>,
    /// Release date, if distinct from upload time.
    pub release_date: Option<String>,
    /// Record label name.
    pub label: Option<String>,
    /// Track description text.
    pub description: Option<String>,
    /// Track tags.
    pub tags: Vec<String>,
}

/// Paginated list response with an opaque continuation cursor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Page<T> {
    /// Items on the current page.
    pub items: Vec<T>,
    /// Cursor for the next page, or `null` on the last page.
    pub next: Option<String>,
}

/// Streaming transport protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StreamProtocol {
    /// HTTP Live Streaming playlist.
    Hls,
    /// Direct progressive HTTP audio stream.
    Progressive,
}

/// Resolved audio stream URL and metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamInfo {
    /// Playable stream URL.
    pub url: String,
    /// Transport protocol.
    pub protocol: StreamProtocol,
    /// MIME type of the stream.
    pub mime: String,
    /// `true` when the stream is only a preview snippet.
    pub snipped: bool,
}

/// Entity returned when resolving a provider URL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Resolved {
    /// URL resolved to a user profile.
    User {
        /// Resolved user profile.
        user: User,
    },
    /// URL resolved to a track.
    Track {
        /// Resolved track.
        track: Track,
    },
    /// URL resolved to a playlist or album.
    Playlist {
        /// Resolved playlist.
        playlist: Playlist,
    },
}

/// User identifier that serializes either as an integer ID or the literal string `"me"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UserIdOrMe {
    /// Explicit numeric user ID.
    Id(u64),
    /// The currently signed-in user (`"me"`).
    Me,
}

impl Serialize for UserIdOrMe {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Id(id) => serializer.serialize_u64(*id),
            Self::Me => serializer.serialize_str("me"),
        }
    }
}

impl<'de> Deserialize<'de> for UserIdOrMe {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct UserIdOrMeVisitor;

        impl Visitor<'_> for UserIdOrMeVisitor {
            type Value = UserIdOrMe;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a non-negative integer user ID or \"me\"")
            }

            fn visit_u64<E: de::Error>(self, value: u64) -> Result<Self::Value, E> {
                Ok(UserIdOrMe::Id(value))
            }

            fn visit_i64<E: de::Error>(self, value: i64) -> Result<Self::Value, E> {
                u64::try_from(value)
                    .map(UserIdOrMe::Id)
                    .map_err(|_| E::custom("user ID must be non-negative"))
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                if value == "me" {
                    Ok(UserIdOrMe::Me)
                } else {
                    Err(E::custom("expected \"me\" or integer user ID"))
                }
            }
        }

        deserializer.deserialize_any(UserIdOrMeVisitor)
    }
}

/// Origin of the active playback queue so subsequent pages can be loaded automatically.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum QueueSource {
    /// A user's liked tracks.
    Likes {
        /// Target user ID or `"me"`.
        #[serde(rename = "userId")]
        user_id: UserIdOrMe,
        /// Pagination cursor for the next page.
        cursor: Option<String>,
    },
    /// Tracks uploaded by a user.
    UserTracks {
        /// Target user ID.
        #[serde(rename = "userId")]
        user_id: u64,
        /// Pagination cursor for the next page.
        cursor: Option<String>,
    },
    /// Tracks inside a playlist or album.
    Playlist {
        /// Playlist identifier.
        #[serde(rename = "playlistId")]
        playlist_id: String,
        /// Pagination cursor for the next page.
        cursor: Option<String>,
    },
    /// Track search results.
    Search {
        /// Search query string.
        query: String,
        /// Pagination cursor for the next page.
        cursor: Option<String>,
    },
    /// The signed-in user's activity feed.
    Feed {
        /// Pagination cursor for the next page.
        cursor: Option<String>,
    },
    /// Infinite radio station seeded from a track.
    Station {
        /// Seed track identifier.
        #[serde(rename = "seedId")]
        seed_id: u64,
    },
    /// A fixed list with no further pages to fetch.
    Static,
}

/// Saved public profile shortcut stored locally.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedProfile {
    /// Numeric user identifier.
    pub id: u64,
    /// Display name.
    pub username: String,
    /// Canonical profile URL.
    pub permalink_url: String,
    /// Avatar image URL, or `null` when absent.
    pub avatar_url: Option<String>,
}

/// Resource kind for provider search requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SearchKind {
    /// Search tracks.
    Tracks,
    /// Search playlists and albums.
    Playlists,
    /// Search users.
    Users,
}

/// One track entry in the listening history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryTrackEntry {
    /// Played track.
    pub track: Track,
    /// Timestamp (ms since epoch) when the track was last played.
    pub at: u64,
}

/// One playlist or album entry in the listening history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryPlaylistEntry {
    /// Playlist identifier.
    pub id: String,
    /// Playlist or album title.
    pub title: String,
    /// Artwork URL, or `null` when absent.
    pub artwork_url: Option<String>,
    /// Creator display name.
    pub user_name: String,
    /// Number of tracks in the playlist.
    pub track_count: u64,
    /// `true` when the entry is an album.
    pub is_album: bool,
    /// Canonical playlist URL.
    pub permalink_url: String,
    /// Timestamp (ms since epoch) when the playlist was last played.
    pub at: u64,
}

/// One station (radio seed track) entry in the listening history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryStationEntry {
    /// Seed track for the station.
    pub seed: Track,
    /// Timestamp (ms since epoch) when the station was last started.
    pub at: u64,
}

/// Listening history across tracks, playlists/albums, and stations, newest first.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListeningHistory {
    /// Recently played tracks.
    pub tracks: Vec<HistoryTrackEntry>,
    /// Recently played playlists and albums.
    pub playlists: Vec<HistoryPlaylistEntry>,
    /// Recently started radio stations.
    pub stations: Vec<HistoryStationEntry>,
}

/// Supported SoundCloud artwork sizes for [`artwork`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ArtworkSize {
    /// 500×500 pixels.
    #[serde(rename = "t500x500")]
    T500x500,
    /// 300×300 pixels.
    #[serde(rename = "t300x300")]
    T300x300,
    /// 100×100 pixels.
    #[serde(rename = "large")]
    Large,
    /// 67×67 pixels.
    #[serde(rename = "t67x67")]
    T67x67,
}

impl ArtworkSize {
    /// Returns the SoundCloud filename token for this size.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::T500x500 => "t500x500",
            Self::T300x300 => "t300x300",
            Self::Large => "large",
            Self::T67x67 => "t67x67",
        }
    }
}

/// Rewrites a SoundCloud artwork URL to request another size, matching the TS regex
/// `/-(large|t\d+x\d+|crop|original|small|badge|tiny|mini)\.(jpg|png|webp)/`.
///
/// Only the first matching segment is replaced, matching JavaScript's `String.prototype.replace`.
pub fn artwork(url: Option<&str>, size: ArtworkSize) -> Option<String> {
    let url = url?;
    if url.is_empty() {
        return None;
    }

    let bytes = url.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'-' {
            let token_start = i + 1;
            if let Some(dot_offset) = match_artwork_token(&url[token_start..]) {
                let dot_pos = token_start + dot_offset;
                if let Some(ext_len) = match_artwork_ext(&url[dot_pos..]) {
                    let mut out = String::with_capacity(url.len() + size.as_str().len());
                    out.push_str(&url[..token_start]);
                    out.push_str(size.as_str());
                    out.push_str(&url[dot_pos..dot_pos + ext_len]);
                    out.push_str(&url[dot_pos + ext_len..]);
                    return Some(out);
                }
            }
        }
        i += 1;
    }

    Some(url.to_string())
}

fn match_artwork_token(rest: &str) -> Option<usize> {
    const FIXED: &[&str] = &[
        "large", "crop", "original", "small", "badge", "tiny", "mini",
    ];
    for token in FIXED {
        if rest.starts_with(token) {
            return Some(token.len());
        }
    }
    let bytes = rest.as_bytes();
    if bytes.first() == Some(&b't') {
        let mut pos = 1;
        let d1_start = pos;
        while pos < bytes.len() && bytes[pos].is_ascii_digit() {
            pos += 1;
        }
        if pos == d1_start || bytes.get(pos) != Some(&b'x') {
            return None;
        }
        pos += 1;
        let d2_start = pos;
        while pos < bytes.len() && bytes[pos].is_ascii_digit() {
            pos += 1;
        }
        if pos > d2_start {
            return Some(pos);
        }
    }
    None
}

fn match_artwork_ext(rest: &str) -> Option<usize> {
    for ext in [".jpg", ".png", ".webp"] {
        if rest.starts_with(ext) {
            return Some(ext.len());
        }
    }
    None
}
