//! Social messenger, listening rooms, theme workshop, moderation, subscriptions,
//! and multi-device Connect playback sync for UniPlayer.
//!
//! All server endpoints target the caller-configured UniPlayer API base URL (never a hardcoded
//! live host). Secrets are persisted exclusively through [`uniplayer_store::SecretVault`] and
//! non-secret state through [`uniplayer_store::JsonFile`].

pub mod connect;
pub mod room_sync;
pub mod rooms;
pub mod social;
pub mod sse;

pub use connect::{ConnectManager, sanitize_command, sanitize_playback, sanitize_state};
pub use room_sync::{
    Correction, FAR, MAX_RATE, NEAR, RoomClock, SEEK_LEAD, SETTLING_FAR, clock_offset_median,
    correction, correction_with_far, room_position,
};
pub use rooms::{CreateRoomRequest, RoomManager, RoomOpResult};
pub use social::{
    ApprovedLyrics, DecidedLyrics, DownloadedBackground, FriendAction, ListeningTrack,
    LyricsForReviewItem, LyricsSuggestionRequest, MAX_WORKSHOP_BACKGROUND_BYTES, ProfilePatch,
    PublishThemeRequest, SECRET_ACCOUNT_SESSION, SECRET_MODERATOR_ROLES, SECRET_MODERATOR_TOKEN,
    SECRET_SOCIAL, SECRET_SUBSCRIPTION_TOKEN, SocialClient, SocialConfig, SocialLocalState,
    WsInstallResult, WsLikeResult,
};
pub use sse::{SseEvent, SseParser};
