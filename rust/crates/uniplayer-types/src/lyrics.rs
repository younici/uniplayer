//! Lyrics, auto-sync, moderation, playlist import, and Steam wallpaper types.

use std::fmt;

use serde::de::{self, MapAccess, Visitor};
use serde::ser::SerializeStruct;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::track::Track;

/// One timed word or syllable within a synced lyric line.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LyricWord {
    /// Start time in seconds.
    pub t: f64,
    /// End time in seconds.
    pub end: f64,
    /// Word text, preserving a trailing space when another word follows.
    pub text: String,
    /// `true` for a background vocal (echo or ad-lib).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bg: Option<bool>,
}

/// Origin of a track's lyrics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LyricsSource {
    /// LRCLIB database.
    Lrclib,
    /// BetterLyrics service.
    Betterlyrics,
    /// Unison lyrics source.
    Unison,
    /// User-entered lyrics stored locally.
    Own,
    /// Community-submitted lyrics approved by a moderator.
    Community,
}

/// One time-synced line of lyrics.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SyncedLine {
    /// Line start time in seconds.
    pub t: f64,
    /// Full line text.
    pub text: String,
    /// Per-word timing metadata when available from the source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub words: Option<Vec<LyricWord>>,
}

/// Linear transform (`scale * time + shift`) fitting source lyrics to another upload.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LyricsFitted {
    /// Time stretch factor.
    pub scale: f64,
    /// Time offset in seconds.
    pub shift: f64,
}

/// Lyrics payload returned for a track.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Lyrics {
    /// Record ID at the source (`0` when the source does not assign one).
    pub id: u64,
    /// Credited artist name.
    pub artist: String,
    /// Track title.
    pub title: String,
    /// Time-synced lines in order, or `null` when unavailable.
    pub synced: Option<Vec<SyncedLine>>,
    /// Plain-text lyrics, or `null` when unavailable.
    pub plain: Option<String>,
    /// `true` when the track is marked instrumental.
    pub instrumental: bool,
    /// Source that provided these lyrics.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<LyricsSource>,
    /// Author name for `"community"` lyrics.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    /// `true` when plain words were aligned to audio on this computer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aligned: Option<bool>,
    /// Transform applied when fitting synced lines to a different upload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fitted: Option<LyricsFitted>,
}

/// Request to align plain or timed lyrics against a streamed track's audio.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncRequest {
    /// Streamed track identifier (may be a replacement upload).
    pub track_id: u64,
    /// Source of the lyrics text.
    pub source: LyricsSource,
    /// Record identifier at the source.
    pub lyrics_id: u64,
    /// Lyrics text with one line per newline.
    pub plain: String,
    /// Optional source line start times to verify against audio.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub times: Option<Vec<f64>>,
}

/// Result produced by local lyrics auto-sync.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SyncResult {
    /// Aligned lines produced from plain lyrics.
    Lines {
        /// Newly timed lines.
        lines: Vec<SyncedLine>,
    },
    /// Linear fit mapping existing synced times onto this upload.
    Fitted {
        /// Time stretch factor.
        scale: f64,
        /// Time offset in seconds.
        shift: f64,
    },
}

/// Whisper model size used for local lyrics auto-sync.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LyricsSyncModelName {
    /// Faster base model.
    Base,
    /// Higher-accuracy small model.
    Small,
}

/// On-disk state of the local Whisper model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LyricsSyncModelState {
    /// Model has not been downloaded yet.
    Missing,
    /// Download is in progress.
    Downloading,
    /// Model is ready on disk.
    Ready,
    /// Download or initialization failed.
    Error,
}

/// Status snapshot for local lyrics auto-sync.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LyricsSyncStatus {
    /// Selected model variant.
    pub name: LyricsSyncModelName,
    /// Availability state of the model.
    pub model: LyricsSyncModelState,
    /// Download progress in `0.0..=1.0`.
    pub progress: f64,
    /// Error message when `model` is `Error` (empty otherwise).
    pub error: String,
    /// Model download size in megabytes.
    pub size_mb: f64,
    /// `true` while an alignment job is running.
    pub busy: bool,
}

/// Search hit returned when looking up lyrics manually.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LyricsHit {
    /// Source lyrics identifier.
    pub id: u64,
    /// Credited artist.
    pub artist: String,
    /// Track title.
    pub title: String,
    /// Album title.
    pub album: String,
    /// Track duration in milliseconds.
    pub duration_ms: u64,
    /// `true` when time-synced lyrics are included.
    pub synced: bool,
}

/// Moderation state of a user's submitted lyrics.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LyricsSuggestionState {
    /// Nothing has been submitted (`""`).
    #[default]
    #[serde(rename = "")]
    None,
    /// Awaiting moderator review.
    #[serde(rename = "pending")]
    Pending,
    /// Approved and live for all users.
    #[serde(rename = "approved")]
    Approved,
    /// Rejected by a moderator.
    #[serde(rename = "rejected")]
    Rejected,
    /// Previously approved, then superseded by a newer submission.
    #[serde(rename = "replaced")]
    Replaced,
}

/// Community lyrics submission waiting for moderator review.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LyricsForReview {
    /// Submission identifier.
    pub id: u64,
    /// SoundCloud track identifier.
    pub track: u64,
    /// Track title.
    pub title: String,
    /// Track artist.
    pub artist: String,
    /// Track duration in milliseconds.
    pub duration_ms: u64,
    /// Submission timestamp (ms since epoch).
    pub created: u64,
    /// Sender's messenger name.
    pub by: String,
    /// Sender's friend code.
    pub by_code: String,
    /// `true` when approving replaces existing approved lyrics.
    pub replaces: bool,
    /// Submitted lyrics payload.
    pub lyrics: Lyrics,
}

/// Final outcome recorded for a moderated lyrics submission.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LyricsDecidedStatus {
    /// Submission was approved.
    Approved,
    /// Submission was rejected.
    Rejected,
    /// Submission was approved, then later replaced.
    Replaced,
}

/// Recently moderated lyrics submission shown in moderation history.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LyricsDecided {
    /// Submission identifier.
    pub id: u64,
    /// SoundCloud track identifier.
    pub track: u64,
    /// Track title.
    pub title: String,
    /// Track artist.
    pub artist: String,
    /// Track duration in milliseconds.
    pub duration_ms: u64,
    /// Submission timestamp (ms since epoch).
    pub created: u64,
    /// Sender's messenger name.
    pub by: String,
    /// Sender's friend code.
    pub by_code: String,
    /// Submitted lyrics payload.
    pub lyrics: Lyrics,
    /// Moderation outcome.
    pub status: LyricsDecidedStatus,
    /// Decision timestamp (ms since epoch).
    pub decided: u64,
    /// Moderator's messenger name (empty when unreported).
    pub moderator: String,
    /// Moderator's friend code (empty when unreported).
    pub moderator_code: String,
    /// Kind of moderator key used (`"full"`, `"lyrics"`).
    pub key: String,
}

/// One track entry parsed from another music service or pasted text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportItem {
    /// Track title.
    pub title: String,
    /// Credited artists formatted as `"A, B"`.
    pub artist: String,
    /// Alternate transliterated artist string used as a fallback query.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artist_alt: Option<String>,
    /// Track duration in milliseconds, or `null` when unknown.
    pub duration_ms: Option<u64>,
    /// Deferred track link reference (`"spotify:<id>"`, `"yandex:<id>"`, `"youtube:<id>"`).
    #[serde(rename = "ref", default, skip_serializing_if = "Option::is_none")]
    pub ref_id: Option<String>,
}

/// Supported source service for playlist/track import.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImportService {
    /// Yandex Music.
    Yandex,
    /// Spotify.
    Spotify,
    /// YouTube / YouTube Music.
    Youtube,
    /// VK Music.
    Vk,
    /// Plain-text track list.
    Text,
}

/// Parsed playlist, album, or loose track list from an external import source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportList {
    /// Source service that produced the list.
    pub service: ImportService,
    /// Playlist or album name, or `null` for loose tracks.
    pub title: Option<String>,
    /// Parsed items to match against SoundCloud.
    pub items: Vec<ImportItem>,
    /// `true` when only the first portion of the list could be read.
    pub partial: bool,
}

/// Result of matching one [`ImportItem`] against SoundCloud.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportMatch {
    /// Item with any deferred link metadata filled in.
    pub item: ImportItem,
    /// Best matching SoundCloud track, or `null` when unmatched.
    pub found: Option<Track>,
    /// Alternative uploads or possible matches.
    pub options: Vec<Track>,
}

/// Failure reason when a Steam Wallpaper Engine item cannot be imported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SteamWallpaperReason {
    /// The supplied input was not a valid Workshop link or id.
    Link,
    /// The item is not downloaded locally by Steam.
    Missing,
    /// The downloaded item is not a video wallpaper.
    NotVideo,
}

/// Lookup result for a Wallpaper Engine item on this computer.
#[derive(Debug, Clone, PartialEq)]
pub enum SteamWallpaper {
    /// Found a local video wallpaper ready to import via `scbg://import/...`.
    Found {
        /// Workshop item ID.
        id: String,
        /// Wallpaper title.
        title: String,
        /// File size in megabytes.
        size_mb: f64,
        /// Internal `scbg://import/...` URL.
        url: String,
    },
    /// Lookup failed.
    NotFound {
        /// Workshop item ID (empty if link parsing failed).
        id: String,
        /// Reason the wallpaper could not be used.
        reason: SteamWallpaperReason,
    },
}

impl Serialize for SteamWallpaper {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Found {
                id,
                title,
                size_mb,
                url,
            } => {
                let mut s = serializer.serialize_struct("SteamWallpaper", 5)?;
                s.serialize_field("found", &true)?;
                s.serialize_field("id", id)?;
                s.serialize_field("title", title)?;
                s.serialize_field("sizeMb", size_mb)?;
                s.serialize_field("url", url)?;
                s.end()
            }
            Self::NotFound { id, reason } => {
                let mut s = serializer.serialize_struct("SteamWallpaper", 3)?;
                s.serialize_field("found", &false)?;
                s.serialize_field("id", id)?;
                s.serialize_field("reason", reason)?;
                s.end()
            }
        }
    }
}

impl<'de> Deserialize<'de> for SteamWallpaper {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct SteamWallpaperVisitor;

        impl<'de> Visitor<'de> for SteamWallpaperVisitor {
            type Value = SteamWallpaper;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a SteamWallpaper object with boolean `found`")
            }

            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                let mut found: Option<bool> = None;
                let mut id: Option<String> = None;
                let mut title: Option<String> = None;
                let mut size_mb: Option<f64> = None;
                let mut url: Option<String> = None;
                let mut reason: Option<SteamWallpaperReason> = None;

                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "found" => found = Some(map.next_value()?),
                        "id" => id = Some(map.next_value()?),
                        "title" => title = Some(map.next_value()?),
                        "sizeMb" => size_mb = Some(map.next_value()?),
                        "url" => url = Some(map.next_value()?),
                        "reason" => reason = Some(map.next_value()?),
                        _ => {
                            let _ = map.next_value::<de::IgnoredAny>()?;
                        }
                    }
                }

                let found = found.ok_or_else(|| de::Error::missing_field("found"))?;
                let id = id.ok_or_else(|| de::Error::missing_field("id"))?;
                if found {
                    Ok(SteamWallpaper::Found {
                        id,
                        title: title.ok_or_else(|| de::Error::missing_field("title"))?,
                        size_mb: size_mb.ok_or_else(|| de::Error::missing_field("sizeMb"))?,
                        url: url.ok_or_else(|| de::Error::missing_field("url"))?,
                    })
                } else {
                    Ok(SteamWallpaper::NotFound {
                        id,
                        reason: reason.ok_or_else(|| de::Error::missing_field("reason"))?,
                    })
                }
            }
        }

        deserializer.deserialize_map(SteamWallpaperVisitor)
    }
}
