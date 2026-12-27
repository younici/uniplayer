//! Shared domain types, IPC wire contracts, and preference defaults for UniPlayer.
//!
//! Every public type mirrors the JSON shapes in `src/shared/` so Rust and TypeScript
//! communicate over an identical wire format.

pub mod connect;
pub mod error;
pub mod lyrics;
pub mod offline;
pub mod prefs;
pub mod social;
pub mod sync;
pub mod track;

pub use connect::{ConnectCommand, ConnectDevice, ConnectPlayback, ConnectState};
pub use error::{AppErrorInfo, ErrorCode, IpcResult};
pub use lyrics::{
    ImportItem, ImportList, ImportMatch, ImportService, LyricWord, Lyrics, LyricsDecided,
    LyricsDecidedStatus, LyricsFitted, LyricsForReview, LyricsHit, LyricsSource,
    LyricsSuggestionState, LyricsSyncModelName, LyricsSyncModelState, LyricsSyncStatus,
    SteamWallpaper, SteamWallpaperReason, SyncRequest, SyncResult, SyncedLine,
};
pub use offline::{OfflineOverview, OfflinePlaylistState, OfflinePlaylistStatus};
pub use prefs::{
    AppInfo, AuthMode, AuthStatus, AutopilotRejected, BackgroundKind, BgFileType, BgSource,
    BlockedArtist, Design, EQ_BANDS, EqSettings, HotkeyAction, Hotkeys, Language, LocalTheme, Look,
    NetCheck, NormalizeLevel, PinnedPlaylist, PlayerCommand, PlayerInfo, PlayerSnapshot,
    PlayerTrackInfo, PopupCorner, Prefs, ProxyMode, ProxyRoute, ProxySettings, QualityPref,
    RendererState, RepeatMode, SpectrumColor, SpectrumLook, SpectrumPlace, SpectrumStyle,
    StreamQuality, UpdateStatus, WindowActivity, with_pref_defaults,
};
pub use social::{
    Friend, FriendRequest, Friends, Message, MessageState, ModRoles, Room, RoomHistoryEntry,
    RoomInvite, RoomItem, RoomListSummary, RoomMember, RoomOp, RoomState, RoomSuggestion,
    RoomSuggestionList, RoomWaiting, SharedPlaylist, SocialProfile, SocialStatus, SocialTrack,
    SocialUpdate, SubscriptionPlan, SubscriptionStatus, ThemeLook, WsPage, WsReported, WsReporter,
    WsSort, WsTheme, WsThemeFull,
};
pub use sync::{
    AccountDevice, ScImportState, ScImportStatus, ScImportTotals, SyncBrought, SyncMode, SyncState,
    SyncStatus,
};
pub use track::{
    ArtworkSize, AutopilotMode, HistoryPlaylistEntry, HistoryStationEntry, HistoryTrackEntry,
    LOCAL_TRACK_BASE, ListeningHistory, Page, Playability, Playlist, PlaylistRelation, QueueSource,
    Resolved, SavedProfile, SearchKind, StreamInfo, StreamProtocol, Track, TrackDetails, User,
    UserIdOrMe, UserRef, artwork, is_local_track,
};
