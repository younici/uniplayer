//! Raw SoundCloud `api-v2` response shapes and their mapping onto `uniplayer-types`.
//!
//! 1:1 port of `src/main/soundcloud/mappers.ts`. Missing required fields return
//! [`CoreError::ApiChanged`] instead of panicking so the UI can show a retryable notice.

use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use uniplayer_core::CoreError;
use uniplayer_types::{
    Playability, Playlist, PlaylistRelation, Track, TrackDetails, User, UserRef,
};

static TAG_RE: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r#""([^"]+)"|(\S+)"#).ok());

/// Numeric or string identifier returned by SoundCloud playlists and system playlists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RawId {
    /// Numeric identifier.
    Num(u64),
    /// String identifier or URN.
    Str(String),
}

impl RawId {
    /// Formats this identifier as a string.
    #[must_use]
    pub fn to_id_string(&self) -> String {
        match self {
            Self::Num(n) => n.to_string(),
            Self::Str(s) => s.clone(),
        }
    }
}

/// Raw `api-v2` user object.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RawUser {
    /// Numeric user identifier.
    pub id: Option<u64>,
    /// Display name.
    pub username: Option<String>,
    /// Profile slug.
    pub permalink: Option<String>,
    /// Full profile URL.
    pub permalink_url: Option<String>,
    /// Avatar URL.
    pub avatar_url: Option<String>,
    /// City label.
    pub city: Option<String>,
    /// Follower count.
    pub followers_count: Option<u64>,
    /// Uploaded track count.
    pub track_count: Option<u64>,
    /// Liked track count.
    pub likes_count: Option<u64>,
    /// Playlist count.
    pub playlist_count: Option<u64>,
    /// Following count.
    pub followings_count: Option<u64>,
}

/// Format descriptor nested inside a [`RawTranscoding`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RawFormat {
    /// Streaming protocol (`"hls"`, `"progressive"`, etc.).
    pub protocol: Option<String>,
    /// Stream MIME type.
    pub mime_type: Option<String>,
}

/// Media container holding the available transcodings on a [`RawTrack`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RawMedia {
    /// Available transcoding entries.
    pub transcodings: Option<Vec<RawTranscoding>>,
}

/// Single transcoding option returned by SoundCloud.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RawTranscoding {
    /// Endpoint URL that resolves a signed stream URL.
    #[serde(default)]
    pub url: String,
    /// Quality/codec preset name (e.g. `"aac_160k"`).
    pub preset: Option<String>,
    /// `true` when this transcoding serves only a 30-second snippet.
    pub snipped: Option<bool>,
    /// Coarse quality tier (`"hq"`, `"sq"`, `"lq"`).
    pub quality: Option<String>,
    /// Transport protocol and MIME type.
    pub format: Option<RawFormat>,
}

/// Optional publisher credits on a [`RawTrack`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RawPublisherMetadata {
    /// Credited artist name.
    pub artist: Option<String>,
    /// Credited release title.
    pub release_title: Option<String>,
}

/// Raw `api-v2` track object.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RawTrack {
    /// Numeric track identifier.
    pub id: Option<u64>,
    /// Entity kind (`"track"`).
    pub kind: Option<String>,
    /// Track title.
    pub title: Option<String>,
    /// Uploader object.
    pub user: Option<RawUser>,
    /// Preview or full duration in milliseconds.
    pub duration: Option<u64>,
    /// Full recording duration in milliseconds (preferred over `duration`).
    pub full_duration: Option<u64>,
    /// Cover artwork URL.
    pub artwork_url: Option<String>,
    /// Waveform JSON or PNG URL.
    pub waveform_url: Option<String>,
    /// Canonical track URL.
    pub permalink_url: Option<String>,
    /// Stream policy (`"ALLOW"`, `"SNIP"`, `"BLOCK"`).
    pub policy: Option<String>,
    /// Available transcodings.
    pub media: Option<RawMedia>,
    /// Authorization token passed when resolving transcoding URLs.
    pub track_authorization: Option<String>,
    /// Publisher credits.
    pub publisher_metadata: Option<RawPublisherMetadata>,
    /// Total play count.
    pub playback_count: Option<u64>,
    /// Total like count.
    pub likes_count: Option<u64>,
    /// Total repost count.
    pub reposts_count: Option<u64>,
    /// Total comment count.
    pub comment_count: Option<u64>,
    /// Genre string.
    pub genre: Option<String>,
    /// Upload timestamp.
    pub created_at: Option<String>,
    /// Release date timestamp.
    pub release_date: Option<String>,
    /// Display date fallback.
    pub display_date: Option<String>,
    /// Record label name.
    pub label_name: Option<String>,
    /// Track description.
    pub description: Option<String>,
    /// Space-delimited or quoted tag string.
    pub tag_list: Option<String>,
}

/// Raw `api-v2` playlist or system playlist object.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RawPlaylist {
    /// Numeric ID or string ID.
    pub id: Option<RawId>,
    /// System playlist URN (used as the canonical ID when `kind == "system-playlist"`).
    pub urn: Option<String>,
    /// Entity kind (`"playlist"`, `"system-playlist"`).
    pub kind: Option<String>,
    /// Playlist title.
    pub title: Option<String>,
    /// Creator profile.
    pub user: Option<RawUser>,
    /// Explicit playlist artwork URL.
    pub artwork_url: Option<String>,
    /// Computed artwork URL returned by SoundCloud.
    pub calculated_artwork_url: Option<String>,
    /// Total track count.
    pub track_count: Option<u64>,
    /// Total duration in milliseconds.
    pub duration: Option<u64>,
    /// Canonical playlist URL.
    pub permalink_url: Option<String>,
    /// `true` when this collection is an album.
    pub is_album: Option<bool>,
    /// Set type string (`"album"`, `"ep"`, etc.).
    pub set_type: Option<String>,
    /// Track list (may include ID-only stubs).
    pub tracks: Option<Vec<RawTrack>>,
    /// Release date timestamp.
    pub release_date: Option<String>,
    /// Published timestamp.
    pub published_at: Option<String>,
    /// Created timestamp.
    pub created_at: Option<String>,
    /// Primary genre.
    pub genre: Option<String>,
}

/// Generic paginated `api-v2` collection wrapper.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RawCollection<T> {
    /// Page items.
    pub collection: Option<Vec<T>>,
    /// Continuation URL for the next page, if any.
    pub next_href: Option<String>,
}

fn api_changed(what: impl std::fmt::Display) -> CoreError {
    CoreError::ApiChanged(format!("unexpected SoundCloud response: {what}"))
}

/// Extracts the `collection` array from a paginated response or returns [`CoreError::ApiChanged`].
pub fn collection<T>(res: RawCollection<T>, what: &str) -> Result<Vec<T>, CoreError> {
    res.collection
        .ok_or_else(|| api_changed(format!("{what}: no collection")))
}

/// Returns `true` when UniPlayer can decode the transcoding (HLS AAC/MP3 or progressive MP3).
///
/// Encrypted HLS (DRM) and Ogg-container HLS Opus streams are excluded.
#[must_use]
pub fn is_playable(t: &RawTranscoding) -> bool {
    let protocol = t
        .format
        .as_ref()
        .and_then(|f| f.protocol.as_deref())
        .unwrap_or("");
    let mime = t
        .format
        .as_ref()
        .and_then(|f| f.mime_type.as_deref())
        .unwrap_or("");
    (protocol == "hls" || protocol == "progressive") && !mime.contains("ogg")
}

fn compute_playability(raw: &RawTrack) -> Playability {
    if raw.policy.as_deref() == Some("BLOCK") {
        return Playability::Blocked;
    }
    let all = raw
        .media
        .as_ref()
        .and_then(|m| m.transcodings.as_deref())
        .unwrap_or(&[]);
    let usable: Vec<&RawTranscoding> = all.iter().filter(|t| is_playable(t)).collect();
    if usable.is_empty() {
        return if all.is_empty() {
            Playability::Blocked
        } else {
            Playability::Drm
        };
    }
    if raw.policy.as_deref() == Some("SNIP") || usable.iter().all(|t| t.snipped == Some(true)) {
        return Playability::Preview;
    }
    Playability::Ok
}

/// Parses a SoundCloud `tag_list` (`tag1 "two words" tag3`) into up to 12 tags.
#[must_use]
pub fn parse_tag_list(list: Option<&str>) -> Vec<String> {
    let Some(s) = list else {
        return Vec::new();
    };
    let Some(re) = TAG_RE.as_ref() else {
        return Vec::new();
    };
    re.captures_iter(s)
        .filter_map(|caps| caps.get(1).or_else(|| caps.get(2)))
        .map(|m| m.as_str().trim().to_string())
        .filter(|t| !t.is_empty())
        .take(12)
        .collect()
}

/// Maps a raw user object onto a lightweight [`UserRef`].
pub fn map_user_ref(raw: Option<&RawUser>) -> Result<UserRef, CoreError> {
    let user = raw.ok_or_else(|| api_changed("user without id"))?;
    let id = user.id.ok_or_else(|| api_changed("user without id"))?;
    let username = user
        .username
        .clone()
        .unwrap_or_else(|| "unknown".to_string());
    let permalink_url = user.permalink_url.clone().unwrap_or_else(|| {
        format!(
            "https://soundcloud.com/{}",
            user.permalink.as_deref().unwrap_or("")
        )
    });
    Ok(UserRef {
        id,
        username,
        permalink_url,
    })
}

/// Maps a raw user object onto a full [`User`] profile.
pub fn map_user(raw: Option<&RawUser>) -> Result<User, CoreError> {
    let ref_user = map_user_ref(raw)?;
    let u = raw.ok_or_else(|| api_changed("user without id"))?;
    Ok(User {
        id: ref_user.id,
        username: ref_user.username,
        permalink_url: ref_user.permalink_url,
        permalink: u.permalink.clone().unwrap_or_default(),
        avatar_url: u.avatar_url.clone(),
        city: u.city.clone(),
        followers: u.followers_count,
        track_count: u.track_count,
        likes_count: u.likes_count,
        playlist_count: u.playlist_count,
        followings_count: u.followings_count,
    })
}

/// Maps a raw track object onto [`Track`].
///
/// Playlists include stub entries containing only an `id`; those return `Ok(None)` so callers can
/// fetch full metadata by ID later.
pub fn map_track(raw: Option<&RawTrack>) -> Result<Option<Track>, CoreError> {
    let r = raw.ok_or_else(|| api_changed("track without id"))?;
    let id = r.id.ok_or_else(|| api_changed("track without id"))?;
    let (Some(title), Some(raw_user)) = (r.title.as_ref(), r.user.as_ref()) else {
        return Ok(None);
    };
    let user = map_user_ref(Some(raw_user))?;
    let credited = r
        .publisher_metadata
        .as_ref()
        .and_then(|pm| pm.artist.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let artist = credited
        .map(str::to_string)
        .unwrap_or_else(|| user.username.clone());
    let genre = r
        .genre
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let parsed_tags = parse_tag_list(r.tag_list.as_deref());
    let tags = (!parsed_tags.is_empty()).then_some(parsed_tags);
    let artwork_url = r
        .artwork_url
        .clone()
        .or_else(|| raw_user.avatar_url.clone());

    Ok(Some(Track {
        id,
        title: title.clone(),
        artist,
        user,
        duration_ms: r.full_duration.or(r.duration).unwrap_or(0),
        artwork_url,
        waveform_url: r.waveform_url.clone(),
        permalink_url: r.permalink_url.clone().unwrap_or_default(),
        playability: compute_playability(r),
        genre,
        tags,
        plays: r.playback_count,
        likes: r.likes_count,
    }))
}

/// Maps extended track metadata onto [`TrackDetails`].
#[must_use]
pub fn map_track_details(raw: Option<&RawTrack>, track: Track) -> TrackDetails {
    let Some(r) = raw else {
        return TrackDetails {
            track,
            plays: None,
            likes: None,
            reposts: None,
            comments: None,
            genre: None,
            created_at: None,
            release_date: None,
            label: None,
            description: None,
            tags: Vec::new(),
        };
    };
    let release_date = r
        .release_date
        .as_deref()
        .filter(|s| !s.is_empty())
        .or_else(|| r.display_date.as_deref().filter(|s| !s.is_empty()))
        .map(str::to_string);
    TrackDetails {
        track,
        plays: r.playback_count,
        likes: r.likes_count,
        reposts: r.reposts_count,
        comments: r.comment_count,
        genre: r
            .genre
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        created_at: r.created_at.clone(),
        release_date,
        label: r
            .label_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        description: r
            .description
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        tags: parse_tag_list(r.tag_list.as_deref()),
    }
}

/// Maps a raw playlist or system playlist onto [`Playlist`].
pub fn map_playlist(
    raw: Option<&RawPlaylist>,
    relation: Option<PlaylistRelation>,
) -> Result<Playlist, CoreError> {
    let r = raw.ok_or_else(|| api_changed("playlist without id"))?;
    let raw_id =
        r.id.as_ref()
            .ok_or_else(|| api_changed("playlist without id"))?;
    let system = r.kind.as_deref() == Some("system-playlist");
    let id = if system {
        r.urn.clone().unwrap_or_else(|| raw_id.to_id_string())
    } else {
        raw_id.to_id_string()
    };
    let user = match r.user.as_ref() {
        Some(u) => map_user_ref(Some(u))?,
        None => UserRef {
            id: 0,
            username: "SoundCloud".to_string(),
            permalink_url: "https://soundcloud.com".to_string(),
        },
    };
    let artwork_url = r
        .artwork_url
        .clone()
        .or_else(|| r.calculated_artwork_url.clone())
        .or_else(|| {
            r.tracks
                .as_deref()
                .and_then(|ts| ts.iter().find_map(|t| t.artwork_url.clone()))
        })
        .or_else(|| {
            r.tracks.as_deref().and_then(|ts| {
                ts.iter()
                    .find_map(|t| t.user.as_ref().and_then(|u| u.avatar_url.clone()))
            })
        });
    let track_count = r
        .track_count
        .or_else(|| {
            r.tracks
                .as_ref()
                .and_then(|ts| u64::try_from(ts.len()).ok())
        })
        .unwrap_or(0);
    let release_date = r
        .release_date
        .as_deref()
        .filter(|s| !s.is_empty())
        .or_else(|| r.published_at.as_deref().filter(|s| !s.is_empty()))
        .or_else(|| r.created_at.as_deref().filter(|s| !s.is_empty()))
        .map(str::to_string);

    Ok(Playlist {
        id,
        title: r.title.clone().unwrap_or_default(),
        user,
        artwork_url,
        track_count,
        duration_ms: r.duration.unwrap_or(0),
        permalink_url: r.permalink_url.clone().unwrap_or_default(),
        is_album: r
            .is_album
            .unwrap_or_else(|| r.set_type.as_deref() == Some("album")),
        relation,
        release_date,
        genre: r
            .genre
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn parse_tag_list_handles_quotes_and_limit() {
        let tags = parse_tag_list(Some(r#"tag1 "two words" tag3  "four words""#));
        assert_eq!(tags, vec!["tag1", "two words", "tag3", "four words"]);

        let many = "a b c d e f g h i j k l m n o";
        assert_eq!(parse_tag_list(Some(many)).len(), 12);
    }

    #[test]
    fn map_track_handles_stub_and_playability() {
        let stub = RawTrack {
            id: Some(123),
            ..Default::default()
        };
        assert_eq!(map_track(Some(&stub)).unwrap(), None);

        let drm_track = RawTrack {
            id: Some(456),
            title: Some("Protected".to_string()),
            user: Some(RawUser {
                id: Some(7),
                username: Some("Artist".to_string()),
                ..Default::default()
            }),
            media: Some(RawMedia {
                transcodings: Some(vec![RawTranscoding {
                    url: "https://api-v2.soundcloud.com/media/drm".to_string(),
                    format: Some(RawFormat {
                        protocol: Some("ctr-encrypted-hls".to_string()),
                        mime_type: Some("audio/mp4".to_string()),
                    }),
                    ..Default::default()
                }]),
            }),
            ..Default::default()
        };
        let mapped = map_track(Some(&drm_track)).unwrap().unwrap();
        assert_eq!(mapped.playability, Playability::Drm);
    }

    #[test]
    fn map_playlist_uses_urn_for_system_playlists() {
        let raw = RawPlaylist {
            id: Some(RawId::Num(99)),
            urn: Some("soundcloud:system-playlists:test".to_string()),
            kind: Some("system-playlist".to_string()),
            title: Some("Mix".to_string()),
            ..Default::default()
        };
        let mapped = map_playlist(Some(&raw), Some(PlaylistRelation::Liked)).unwrap();
        assert_eq!(mapped.id, "soundcloud:system-playlists:test");
        assert_eq!(mapped.relation, Some(PlaylistRelation::Liked));
    }
}
