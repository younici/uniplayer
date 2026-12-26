//! Social messenger, listening rooms, theme workshop, moderation, and subscription types.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::prefs::{BackgroundKind, Design};

/// Compact track representation exchanged between friends and listening rooms.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SocialTrack {
    /// SoundCloud track ID.
    pub id: u64,
    /// Track title.
    pub title: String,
    /// Artist display string.
    pub artist: String,
    /// Artwork URL, or `null` when absent.
    pub artwork_url: Option<String>,
    /// Canonical track URL.
    pub permalink_url: String,
    /// Duration in milliseconds.
    pub duration_ms: u64,
}

/// Current user's messenger profile on the UniPlayer server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SocialProfile {
    /// Friend code others enter to add this user (`SKY-XXXXX`).
    pub code: String,
    /// Display name.
    pub name: String,
    /// Whether friends may see the currently playing track.
    pub share_now: bool,
}

/// Availability and profile status for the social messenger.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SocialStatus {
    /// `true` when this build knows a server URL.
    pub available: bool,
    /// User's social profile, or `null` before joining.
    pub profile: Option<SocialProfile>,
}

/// Accepted friend entry with optional live playback info.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Friend {
    /// Friend code.
    pub code: String,
    /// Display name.
    pub name: String,
    /// Timestamp (ms since epoch) when the friendship started.
    pub since: u64,
    /// Currently playing track when shared.
    pub now: Option<SocialTrack>,
    /// Whether the friend's client supports listening rooms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rooms: Option<bool>,
}

/// Pending incoming or outgoing friend request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FriendRequest {
    /// Friend code of the other party.
    pub code: String,
    /// Display name of the other party.
    pub name: String,
    /// Timestamp (ms since epoch) when the request was sent.
    pub at: u64,
}

/// Friend list and pending requests snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Friends {
    /// List version counter.
    pub v: u64,
    /// Accepted friends.
    pub friends: Vec<Friend>,
    /// Incoming friend requests.
    pub incoming: Vec<FriendRequest>,
    /// Outgoing friend requests.
    pub outgoing: Vec<FriendRequest>,
}

/// Reaction/progress state recorded for a shared track message.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MessageState {
    /// No reaction yet (`""`).
    #[default]
    #[serde(rename = "")]
    None,
    /// Recipient listened to the track.
    Heard,
    /// Recipient liked the track.
    Liked,
    /// Recipient added the track to the queue.
    Queued,
    /// Recipient saved the track or playlist.
    Saved,
}

/// Playlist payload carried by a shared message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedPlaylist {
    /// Playlist title.
    pub title: String,
    /// Ordered SoundCloud track IDs.
    pub ids: Vec<u64>,
}

/// One track or playlist message in a friend conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    /// Message identifier.
    pub id: u64,
    /// Sender's friend code (populated in poll updates).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// `true` when sent by the current user.
    pub mine: bool,
    /// Shared track (or first track when `playlist` is present).
    pub track: SocialTrack,
    /// Optional shared playlist payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playlist: Option<SharedPlaylist>,
    /// Timestamp (ms since epoch) when sent.
    pub sent: u64,
    /// `true` when marked seen.
    pub seen: bool,
    /// Reaction state from the recipient.
    pub state: MessageState,
}

/// Incremental payload delivered by a social poll.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SocialUpdate {
    /// Newly received messages.
    pub messages: Vec<Message>,
    /// Unread message counts keyed by friend code.
    pub unread: BTreeMap<String, u64>,
    /// Updated message states keyed by message ID string.
    pub states: BTreeMap<String, MessageState>,
    /// Currently playing tracks keyed by friend code.
    pub now: BTreeMap<String, SocialTrack>,
    /// Updated friends list when changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub friends: Option<Friends>,
    /// Pending listening room invitations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invites: Option<Vec<RoomInvite>>,
}

/// Invitation to join a friend's listening room.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomInvite {
    /// Room identifier.
    pub room: String,
    /// Friend code of the inviter.
    pub by: String,
    /// Display name of the inviter.
    pub name: String,
    /// Timestamp (ms since epoch) when the invite was created.
    pub at: u64,
    /// Friend code of the current room host.
    pub host: String,
    /// Currently playing track in the room.
    pub track: Option<SocialTrack>,
    /// Number of members currently in the room.
    pub members: u64,
}

/// Track item queued inside a listening room.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomItem {
    /// Unique queue entry identifier.
    pub uid: String,
    /// Queued track.
    pub track: SocialTrack,
    /// Friend code of the member who added it.
    pub by: String,
    /// `true` when chosen by the host's autopilot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto: Option<bool>,
}

/// Participant listed inside a listening room.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomMember {
    /// Friend code.
    pub code: String,
    /// Display name.
    pub name: String,
    /// `true` when currently connected.
    pub here: bool,
}

/// "Start together" synchronization barrier in a listening room.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomWaiting {
    /// Server deadline timestamp (ms since epoch).
    pub until: u64,
    /// Friend codes of members who finished loading.
    pub ready: Vec<String>,
}

/// Summary of the host's background playlist/list after the explicit room queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomListSummary {
    /// List title.
    pub title: String,
    /// Number of tracks remaining.
    pub left: u64,
    /// Next few upcoming items.
    pub next: Vec<RoomItem>,
}

/// Metadata when a room suggestion represents a whole playlist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomSuggestionList {
    /// Suggested playlist title.
    pub title: String,
    /// Number of tracks in the suggested playlist.
    pub count: u64,
}

/// Suggested track or playlist waiting for the room host's decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomSuggestion {
    /// Unique suggestion identifier.
    pub uid: String,
    /// Suggested track (or first track of a suggested playlist).
    pub track: SocialTrack,
    /// Friend code of the member who suggested it.
    pub by: String,
    /// `true` when chosen by autopilot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto: Option<bool>,
    /// Timestamp (ms since epoch) when suggested.
    pub at: u64,
    /// Playlist summary when an entire playlist was suggested.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub list: Option<RoomSuggestionList>,
}

/// Recently played track entry in a listening room.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomHistoryEntry {
    /// Track that played.
    pub track: SocialTrack,
    /// Timestamp (ms since epoch) when it started or was recorded.
    pub at: u64,
}

/// Complete state of a listening room as broadcast by the server.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Room {
    /// Room identifier.
    pub id: String,
    /// Monotonic state version.
    pub version: u64,
    /// Server timestamp (ms since epoch) when this snapshot was sent.
    pub now: u64,
    /// Friend code of the current host.
    pub host: String,
    /// Whether playback waits for all members to buffer before starting.
    pub start_together: bool,
    /// Members currently in the room.
    pub members: Vec<RoomMember>,
    /// Currently active track, if any.
    pub track: Option<SocialTrack>,
    /// Playback position in seconds at timestamp `at`.
    pub position: f64,
    /// Server timestamp (ms since epoch) when `position` was recorded.
    pub at: u64,
    /// `true` when playback is advancing.
    pub playing: bool,
    /// Friend code of the user who last paused or resumed.
    pub by: String,
    /// Active "start together" barrier, if waiting.
    pub waiting: Option<RoomWaiting>,
    /// Explicit host queue.
    pub queue: Vec<RoomItem>,
    /// Background list playing after the explicit queue.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub list: Option<RoomListSummary>,
    /// Pending track/playlist suggestions.
    pub suggestions: Vec<RoomSuggestion>,
    /// Recently played tracks.
    pub history: Vec<RoomHistoryEntry>,
}

/// Action sent to mutate or participate in a listening room.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum RoomOp {
    /// Start playing a track immediately.
    Play {
        /// Track to play.
        track: SocialTrack,
        /// Optional starting position in seconds.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        position: Option<f64>,
    },
    /// Pause or resume playback.
    Playing {
        /// Desired playing state.
        playing: bool,
    },
    /// Seek to a position in seconds.
    Seek {
        /// Target position in seconds.
        position: f64,
    },
    /// Advance to the next item.
    Next,
    /// Append or insert a track into the room queue.
    QueueAdd {
        /// Track to add.
        track: SocialTrack,
        /// Insert immediately after the current track when `true`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        next: Option<bool>,
        /// Mark as selected by autopilot when `true`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        auto: Option<bool>,
    },
    /// Remove an item from the room queue.
    QueueRemove {
        /// Queue item UID.
        item: String,
    },
    /// Reorder a queue item to a new zero-based index.
    QueueMove {
        /// Queue item UID.
        item: String,
        /// Destination index.
        to: u64,
    },
    /// Suggest a single track to the host.
    Suggest {
        /// Suggested track.
        track: SocialTrack,
    },
    /// Suggest an entire playlist to the host.
    SuggestList {
        /// Tracks in the suggested playlist.
        tracks: Vec<SocialTrack>,
        /// Playlist title.
        title: String,
    },
    /// Accept or reject a pending suggestion.
    Decide {
        /// Suggestion UID.
        item: String,
        /// `true` to accept, `false` to dismiss.
        take: bool,
    },
    /// Notify the room that this client buffered a track.
    Ready {
        /// Loaded track ID.
        #[serde(rename = "trackId")]
        track_id: u64,
    },
    /// Replace the room's background list.
    PlayList {
        /// Ordered tracks in the list.
        tracks: Vec<SocialTrack>,
        /// List title.
        title: String,
    },
    /// Append tracks to the room's background list.
    ListAppend {
        /// Tracks to append.
        tracks: Vec<SocialTrack>,
    },
    /// Remove an item from the background list.
    ListRemove {
        /// List item UID.
        item: String,
    },
    /// Clear the background list.
    ListClear,
    /// Transfer host role to another member.
    HandOver {
        /// Recipient friend code.
        to: String,
    },
}

/// Client-side state wrapper for the active listening room.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoomState {
    /// Active room snapshot, or `null` when not in a room.
    pub room: Option<Room>,
    /// Current user's friend code.
    pub me: String,
    /// Estimated clock difference (`server time - local time`) in milliseconds.
    pub offset: i64,
    /// `true` when the live room stream is connected.
    pub connected: bool,
    /// `true` when the last room ended remotely rather than via local leave.
    pub closed: bool,
}

/// Appearance settings bundled with a workshop theme.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThemeLook {
    /// Design preset (`"studio"` or `"og"`).
    #[serde(default)]
    pub design: Design,
    /// Background mode.
    #[serde(default)]
    pub bg: BackgroundKind,
    /// Background blur radius in pixels.
    #[serde(default)]
    pub bg_blur: f64,
    /// Background dimming percentage (`0..=100`).
    #[serde(default)]
    pub bg_dim: f64,
    /// Background audio reactivity (`0..=100`).
    #[serde(default)]
    pub bg_react: f64,
    /// Glass panel opacity (`10..=100`).
    #[serde(default)]
    pub panel_opacity: f64,
    /// Glass panel blur radius in pixels (`0..=60`).
    #[serde(default)]
    pub panel_blur: f64,
    /// Fixed accent hex color (`"#rrggbb"`), or empty for cover-derived.
    #[serde(default)]
    pub accent: String,
    /// Optional interface surface hex color (`"#rrggbb"`), or empty for graphite.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surface: Option<String>,
    /// Optional Steam Workshop item ID for video backgrounds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steam_workshop_id: Option<String>,
}

/// Workshop theme summary shown in browse listings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WsTheme {
    /// Theme identifier.
    pub id: String,
    /// Theme display name.
    pub name: String,
    /// Theme description.
    #[serde(default)]
    pub description: String,
    /// Author display name.
    #[serde(default)]
    pub author: String,
    /// Total likes.
    #[serde(default)]
    pub likes: u64,
    /// Total installs.
    #[serde(default)]
    pub installs: u64,
    /// Publication timestamp (ms since epoch).
    #[serde(default)]
    pub created: u64,
    /// Preview image data URL (populated client-side after `/v1/themes` listing).
    #[serde(default)]
    pub preview_url: String,
    /// Background MIME type (e.g. `"image/png"`, `"video/mp4"`), or empty string.
    #[serde(default)]
    pub background: String,
    /// Whether this device liked the theme.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub liked: Option<bool>,
    /// Whether the theme is published (own themes listing).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published: Option<bool>,
    /// Whether the theme is hidden (own themes listing).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden: Option<bool>,
}

/// One user report attached to a workshop theme.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WsReporter {
    /// Reporter's messenger name.
    pub name: String,
    /// Reporter's friend code.
    pub code: String,
    /// Report reason text.
    pub reason: String,
    /// Timestamp (ms since epoch) when the report was submitted.
    pub created: u64,
}

/// Reported or hidden theme entry returned to moderators.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WsReported {
    /// Theme identifier.
    pub id: String,
    /// Theme display name.
    pub name: String,
    /// Theme description.
    #[serde(default)]
    pub description: String,
    /// Author display name.
    #[serde(default)]
    pub author: String,
    /// Total likes.
    #[serde(default)]
    pub likes: u64,
    /// Total installs.
    #[serde(default)]
    pub installs: u64,
    /// Publication timestamp (ms since epoch).
    #[serde(default)]
    pub created: u64,
    /// Preview image data URL (populated client-side).
    #[serde(default)]
    pub preview_url: String,
    /// Background MIME type, or empty string.
    #[serde(default)]
    pub background: String,
    /// Whether this device liked the theme.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub liked: Option<bool>,
    /// Whether the theme is published.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published: Option<bool>,
    /// Whether the theme is hidden.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden: Option<bool>,
    /// Total report count.
    #[serde(default)]
    pub reports: u64,
    /// Aggregated report reasons joined by `" | "`.
    #[serde(default)]
    pub reasons: String,
    /// Author's friend code.
    #[serde(default)]
    pub author_code: String,
    /// Detailed reporter entries, newest first (absent on older servers).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reporters: Option<Vec<WsReporter>>,
}

/// Permissions granted by the active moderator key.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModRoles {
    /// May review community lyrics submissions.
    pub lyrics: bool,
    /// May moderate workshop themes.
    pub workshop: bool,
}

/// Full workshop theme payload including look settings and custom CSS.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WsThemeFull {
    /// Theme identifier.
    pub id: String,
    /// Theme display name.
    pub name: String,
    /// Theme description.
    #[serde(default)]
    pub description: String,
    /// Author display name.
    #[serde(default)]
    pub author: String,
    /// Total likes.
    #[serde(default)]
    pub likes: u64,
    /// Total installs.
    #[serde(default)]
    pub installs: u64,
    /// Publication timestamp (ms since epoch).
    #[serde(default)]
    pub created: u64,
    /// Preview image data URL (populated client-side).
    #[serde(default)]
    pub preview_url: String,
    /// Background MIME type, or empty string.
    #[serde(default)]
    pub background: String,
    /// Whether this device liked the theme.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub liked: Option<bool>,
    /// Whether the theme is published.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published: Option<bool>,
    /// Whether the theme is hidden.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden: Option<bool>,
    /// Packaged appearance knobs.
    pub look: ThemeLook,
    /// Custom CSS payload.
    #[serde(default)]
    pub css: String,
    /// `true` when published by this device.
    #[serde(default)]
    pub mine: bool,
    /// `true` when already installed on this device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed: Option<bool>,
}

/// Paginated workshop listing response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WsPage {
    /// Themes on this page.
    #[serde(default)]
    pub themes: Vec<WsTheme>,
    /// `true` when another page is available.
    #[serde(default)]
    pub more: bool,
    /// Number of themes owned by this user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mine_count: Option<u64>,
    /// Maximum allowed online themes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_online: Option<u64>,
    /// Number of currently installed workshop themes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_count: Option<u64>,
    /// Maximum allowed installs (`None` / `null` means unlimited).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_installs: Option<u64>,
}

/// Sort order for workshop theme browsing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WsSort {
    /// Newest first.
    #[default]
    New,
    /// Most liked/popular first.
    Top,
}

/// Available subscription tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SubscriptionPlan {
    /// Basic tier.
    Basic,
    /// Pro tier.
    Pro,
    /// Max tier.
    Max,
}

/// Current subscription token status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionStatus {
    /// `true` when this build knows a server URL.
    pub available: bool,
    /// `true` when a valid subscription is active.
    pub active: bool,
    /// Active plan tier, or `null` when inactive.
    pub plan: Option<SubscriptionPlan>,
    /// Maximum devices allowed under the plan.
    pub max_devices: u64,
    /// Currently registered devices.
    pub used_devices: u64,
    /// Expiration timestamp (ms since epoch), or `null` if none.
    pub expires_at: Option<u64>,
}
