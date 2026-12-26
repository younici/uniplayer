//! Application preferences, renderer state, player snapshots, and system status types.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::track::{AutopilotMode, QueueSource, SavedProfile, Track, User};

/// Ten-band equalizer center frequencies in Hertz.
pub const EQ_BANDS: [u32; 10] = [32, 64, 125, 250, 500, 1000, 2000, 4000, 8000, 16000];

/// Authentication mode for SoundCloud requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AuthMode {
    /// Signed in with an OAuth session cookie/token.
    Session,
    /// Unauthenticated public browsing mode.
    Public,
}

/// Current SoundCloud authentication state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthStatus {
    /// Active auth mode.
    pub mode: AuthMode,
    /// Signed-in user profile, or `null` in public mode.
    pub user: Option<User>,
    /// `true` when SoundCloud rejected the session token just now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended: Option<bool>,
}

/// Visibility and focus state of the main window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WindowActivity {
    /// Visible and focused.
    Active,
    /// Visible, but another application has focus.
    Blurred,
    /// Minimized, hidden, or in the tray.
    Hidden,
}

/// Stream quality selector exposed in the player.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum QualityPref {
    /// Choose automatically.
    #[default]
    #[serde(rename = "auto")]
    Auto,
    /// Quality index `0`.
    #[serde(rename = "0")]
    Q0,
    /// Quality index `1`.
    #[serde(rename = "1")]
    Q1,
    /// Quality index `2`.
    #[serde(rename = "2")]
    Q2,
}

/// Playback repeat mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RepeatMode {
    /// Stop at the end of the queue.
    #[default]
    Off,
    /// Loop the entire queue.
    All,
    /// Loop the current track.
    One,
}

/// Persisted snapshot of the player queue and transport state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlayerSnapshot {
    /// Active playback queue.
    pub queue: Vec<Track>,
    /// Unshuffled queue order, or `null` when shuffle is off.
    pub original: Option<Vec<Track>>,
    /// Index of the current track in `queue` (may be `-1` when empty).
    pub index: i64,
    /// Source used to paginate additional tracks.
    pub source: QueueSource,
    /// Playback position in seconds.
    pub position: f64,
    /// Output volume in `0.0..=1.0`.
    pub volume: f64,
    /// `true` when output is muted.
    pub muted: bool,
    /// Active repeat mode.
    pub repeat: RepeatMode,
}

/// Global hotkey action identifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HotkeyAction {
    /// Toggle play/pause.
    PlayPause,
    /// Skip to next track.
    Next,
    /// Return to previous track.
    Previous,
    /// Show or focus the main window.
    ShowWindow,
}

/// Playback command emitted by the tray menu or global hotkeys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PlayerCommand {
    /// Toggle play/pause.
    PlayPause,
    /// Skip to next track.
    Next,
    /// Return to previous track.
    Previous,
}

/// Minimal track info reported to tray tooltips, notifications, and Discord Rich Presence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayerTrackInfo {
    /// Track identifier.
    pub id: u64,
    /// Track title.
    pub title: String,
    /// Artist display string.
    pub artist: String,
    /// Artwork URL, or `null` when absent.
    pub artwork_url: Option<String>,
    /// Optional canonical track URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permalink_url: Option<String>,
}

/// Current playback state sent from the renderer to the host shell.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayerInfo {
    /// Currently loaded track, or `null`.
    pub track: Option<PlayerTrackInfo>,
    /// `true` when playing.
    pub playing: bool,
    /// Estimated start timestamp (ms since epoch) for progress bars.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<u64>,
    /// Track duration in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
}

/// Auto-updater lifecycle status.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "lowercase")]
pub enum UpdateStatus {
    /// No update check active.
    Idle,
    /// Checking for a newer release.
    Checking,
    /// Already on the latest version.
    None,
    /// A newer version is available.
    Available {
        /// Version string.
        version: String,
        /// `true` when running as a portable build.
        portable: bool,
    },
    /// Downloading an update archive.
    Downloading {
        /// Version string.
        version: String,
        /// Progress percentage (`0..=100`).
        percent: f64,
    },
    /// Update downloaded and ready to install.
    Ready {
        /// Version string.
        version: String,
    },
    /// Update check or download failed.
    Error {
        /// Error message.
        message: String,
    },
}

/// One diagnostic connectivity check result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NetCheck {
    /// Human-readable check name.
    pub name: String,
    /// `true` when the check succeeded.
    pub ok: bool,
    /// Round-trip latency in milliseconds, or `null` on failure.
    pub ms: Option<f64>,
    /// Additional status detail.
    pub detail: String,
}

/// Route chosen when proxy mode is `"auto"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProxyRoute {
    /// Connected directly over the user's network.
    Own,
    /// Routed through UniPlayer's built-in proxy.
    Ours,
}

/// Static and runtime application information reported to the UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppInfo {
    /// Application version string.
    pub version: String,
    /// `true` for portable Windows builds.
    pub portable: bool,
    /// `true` for packaged release builds.
    pub packaged: bool,
    /// Path to the logs directory.
    pub logs_dir: String,
    /// `true` when this build bundles UniPlayer's proxy.
    pub builtin_proxy: bool,
    /// Active route when in `"auto"` proxy mode.
    pub proxy_route: Option<ProxyRoute>,
    /// `true` when this launch started in memory-saver mode.
    pub memory_saver: bool,
}

/// Preferred stream quality tier in settings.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StreamQuality {
    /// High-bitrate stream.
    #[default]
    High,
    /// Low-bitrate stream.
    Low,
}

/// Top-level visual design preset.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Design {
    /// Modern dark glass design.
    #[default]
    Studio,
    /// Legacy night-sky design.
    Og,
}

/// Background fill style behind the studio design.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BackgroundKind {
    /// Animated liquid background.
    #[default]
    Liquid,
    /// Blurred track cover artwork.
    Cover,
    /// User-selected image, GIF, or video file.
    File,
    /// Solid dark background.
    None,
}

/// Media type for a custom background file.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BgFileType {
    /// Static or animated image.
    #[serde(rename = "image")]
    Image,
    /// Video file.
    #[serde(rename = "video")]
    Video,
    /// No file selected (`""`).
    #[default]
    #[serde(rename = "")]
    None,
}

/// Origin of the active custom background file.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BgSource {
    /// Picked from the local filesystem.
    #[serde(rename = "local")]
    Local,
    /// Imported from Steam Wallpaper Engine.
    #[serde(rename = "steam")]
    Steam,
    /// Installed from the UniPlayer theme workshop.
    #[serde(rename = "workshop")]
    Workshop,
    /// No custom source (`""`).
    #[default]
    #[serde(rename = "")]
    None,
}

/// Complete studio appearance configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Look {
    /// Visual design preset.
    pub design: Design,
    /// Background fill kind.
    pub bg: BackgroundKind,
    /// File name inside `userData/backgrounds` (empty when unused).
    pub bg_file: String,
    /// File media type.
    pub bg_file_type: BgFileType,
    /// Background blur radius in pixels (`0..=40`).
    pub bg_blur: f64,
    /// Background darkening percentage (`0..=100`).
    pub bg_dim: f64,
    /// Background music reactivity (`0..=100`).
    pub bg_react: f64,
    /// Glass panel opacity (`10..=100`).
    pub panel_opacity: f64,
    /// Glass panel blur radius in pixels (`0..=60`).
    pub panel_blur: f64,
    /// Disables panel backdrop blur when `true`.
    pub lite: bool,
    /// Fixed accent hex color (`"#rrggbb"`), or empty for cover-derived.
    pub accent: String,
    /// Interface surface hex color (`"#rrggbb"`), or empty for graphite.
    pub surface: String,
    /// Origin of the custom background file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bg_source: Option<BgSource>,
    /// Steam Workshop item ID when using a Steam or Workshop video background.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steam_workshop_id: Option<String>,
}

impl Default for Look {
    fn default() -> Self {
        Self {
            design: Design::Studio,
            bg: BackgroundKind::Liquid,
            bg_file: String::new(),
            bg_file_type: BgFileType::None,
            bg_blur: 14.0,
            bg_dim: 72.0,
            bg_react: 40.0,
            panel_opacity: 58.0,
            panel_blur: 30.0,
            lite: false,
            accent: String::new(),
            surface: String::new(),
            bg_source: Some(BgSource::None),
            steam_workshop_id: Some(String::new()),
        }
    }
}

/// Locally saved theme preset.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalTheme {
    /// Local theme identifier.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Saved look configuration.
    pub look: Look,
    /// Creation timestamp (ms since epoch).
    pub created: u64,
    /// Last updated timestamp (ms since epoch).
    pub updated: u64,
    /// Optional originating workshop theme ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workshop_id: Option<String>,
}

/// Screen corner where the track-change popup card appears.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PopupCorner {
    /// Bottom-right corner.
    #[default]
    BottomRight,
    /// Top-right corner.
    TopRight,
    /// Bottom-left corner.
    BottomLeft,
    /// Top-left corner.
    TopLeft,
}

/// Global keyboard shortcut bindings (empty string disables a binding).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Hotkeys {
    /// Shortcut for play/pause toggle.
    pub play_pause: String,
    /// Shortcut for next track.
    pub next: String,
    /// Shortcut for previous track.
    pub previous: String,
    /// Shortcut to show or focus the window.
    pub show_window: String,
}

impl Default for Hotkeys {
    fn default() -> Self {
        Self {
            play_pause: "Control+Alt+Space".to_string(),
            next: "Control+Alt+Right".to_string(),
            previous: "Control+Alt+Left".to_string(),
            show_window: "Control+Alt+S".to_string(),
        }
    }
}

/// Equalizer settings with ten frequency bands matching [`EQ_BANDS`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EqSettings {
    /// `true` when the equalizer filter chain is active.
    pub enabled: bool,
    /// Selected preset name.
    pub preset: String,
    /// Gain adjustments in decibels per band.
    pub gains: Vec<f64>,
}

impl Default for EqSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            preset: "flat".to_string(),
            gains: vec![0.0; EQ_BANDS.len()],
        }
    }
}

/// Entry in the user's blocked artists list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockedArtist {
    /// Provider user ID.
    pub id: u64,
    /// Display name at the time the artist was blocked.
    pub username: String,
}

/// Network proxy selection mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProxyMode {
    /// Try direct connection first, falling back to the built-in proxy.
    #[default]
    Auto,
    /// Follow OS proxy settings.
    System,
    /// Always connect directly.
    Direct,
    /// Use a user-supplied proxy URL.
    Custom,
    /// Always use UniPlayer's built-in proxy.
    Builtin,
}

/// Proxy configuration saved in preferences.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxySettings {
    /// Selected proxy mode.
    pub mode: ProxyMode,
    /// Custom proxy URL when `mode` is `Custom`.
    pub url: String,
    /// Optional custom proxy username.
    pub username: String,
    /// Schema migration version (`2` indicates `"system" -> "auto"` migration ran).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub v: Option<u32>,
}

impl Default for ProxySettings {
    fn default() -> Self {
        Self {
            mode: ProxyMode::Auto,
            url: String::new(),
            username: String::new(),
            v: Some(2),
        }
    }
}

/// Placement of the full-screen player audio spectrum visualizer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SpectrumPlace {
    /// Drawn around the cover art.
    #[default]
    Cover,
    /// Drawn along the bottom edge of the window.
    Bottom,
    /// Drawn in both positions.
    Both,
    /// Visualizer disabled.
    Off,
}

/// Visual rendering style of the spectrum visualizer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SpectrumStyle {
    /// Vertical bars.
    #[default]
    Bars,
    /// Continuous lines.
    Lines,
    /// Dotted points.
    Dots,
}

/// Color mode of the spectrum visualizer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SpectrumColor {
    /// Matches the active accent color.
    #[default]
    Accent,
    /// Pure white.
    White,
}

/// Appearance settings for the full-screen player spectrum visualizer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpectrumLook {
    /// Placement on screen.
    pub place: SpectrumPlace,
    /// Drawing style.
    pub style: SpectrumStyle,
    /// Height of the bottom visualizer in pixels.
    pub height: f64,
    /// Foreground color mode.
    pub color: SpectrumColor,
    /// Mirror low frequencies from the center when `true`.
    pub mirror: bool,
}

impl Default for SpectrumLook {
    fn default() -> Self {
        Self {
            place: SpectrumPlace::Cover,
            style: SpectrumStyle::Bars,
            height: 120.0,
            color: SpectrumColor::Accent,
            mirror: true,
        }
    }
}

/// Target loudness level for Spotify-style volume normalization.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NormalizeLevel {
    /// Quiet target (`-19 LUFS`).
    Quiet,
    /// Balanced default target (`-14 LUFS`).
    #[default]
    Normal,
    /// Loud target (`-11 LUFS`).
    Loud,
}

/// Interface language preference.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    /// Follow the operating system locale.
    #[default]
    Auto,
    /// English.
    En,
    /// Russian.
    Ru,
    /// Ukrainian.
    Uk,
}

/// User preferences persisted in `settings.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Prefs {
    /// Keep playing similar tracks when the queue ends.
    pub autopilot: bool,
    /// Autopilot recommendation strategy.
    pub autopilot_mode: AutopilotMode,
    /// Hide to system tray instead of quitting on window close.
    pub close_to_tray: bool,
    /// Launch automatically at login.
    pub start_with_windows: bool,
    /// Start hidden in the tray when launched at login.
    pub start_minimized: bool,
    /// Show OS toast notifications on track change when unfocused.
    pub notifications: bool,
    /// Show a floating track-change popup card.
    pub track_popup: bool,
    /// Broadcast playback state to Discord Rich Presence.
    pub discord_presence: bool,
    /// Animate drifting clouds in the legacy night design.
    pub sky_clouds: bool,
    /// React to audio peaks in the legacy night design.
    pub reactive_sky: bool,
    /// Tint clouds and glow using cover artwork colors.
    pub cover_tint: bool,
    /// Screen corner for the track popup card.
    pub popup_corner: PopupCorner,
    /// Global keyboard shortcuts.
    pub hotkeys: Hotkeys,
    /// Preferred stream bitrate tier.
    pub stream_quality: StreamQuality,
    /// Crossfade overlap duration in seconds (`0` disables).
    pub crossfade: f64,
    /// Equalizer configuration.
    pub eq: EqSettings,
    /// Selected audio output device ID (empty for system default).
    pub output_device: String,
    /// Artists hidden from playback and recommendations.
    pub blocked_artists: Vec<BlockedArtist>,
    /// Case-insensitive title/artist keywords to hide and skip.
    pub hidden_keywords: Vec<String>,
    /// Periodically check GitHub for updates.
    pub check_updates: bool,
    /// Substitute DRM/preview tracks with full alternate uploads.
    pub substitute: bool,
    /// Maximum duration difference (seconds) for alternate uploads.
    pub substitute_tolerance: f64,
    /// Track IDs excluded from automatic substitution.
    pub no_substitute: Vec<u64>,
    /// Network proxy settings.
    pub proxy: ProxySettings,
    /// Studio design visual settings.
    pub look: Look,
    /// Full-screen player spectrum settings.
    pub spectrum: SpectrumLook,
    /// Show popups when a friend sends a track while unfocused.
    pub social_popups: bool,
    /// Send anonymous daily version heartbeat.
    pub count_me: bool,
    /// Share anonymous track IDs for "Listening on UniPlayer".
    pub share_listening: bool,
    /// Enable local Whisper alignment for plain lyrics.
    pub auto_sync_lyrics: bool,
    /// Use the larger `small` Whisper model instead of `base`.
    pub accurate_sync: bool,
    /// Fade controls back when the full-screen player is idle.
    pub resting_player: bool,
    /// Store likes locally instead of writing to SoundCloud.
    pub local_likes: bool,
    /// Interface language selection.
    pub language: Language,
    /// Reduce GPU and visual effects usage after restart.
    pub memory_saver: bool,
    /// Sync listening history separately to the encrypted vault.
    pub sync_history: bool,
    /// Apply loudness normalization across tracks.
    #[serde(default)]
    pub normalize_volume: bool,
    /// Target loudness level used when volume normalization is enabled.
    #[serde(default)]
    pub normalize_level: NormalizeLevel,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            autopilot: true,
            autopilot_mode: AutopilotMode::Similar,
            close_to_tray: true,
            start_with_windows: false,
            start_minimized: true,
            notifications: false,
            track_popup: false,
            discord_presence: true,
            sky_clouds: true,
            reactive_sky: true,
            cover_tint: true,
            popup_corner: PopupCorner::BottomRight,
            hotkeys: Hotkeys::default(),
            stream_quality: StreamQuality::High,
            crossfade: 0.0,
            eq: EqSettings::default(),
            output_device: String::new(),
            blocked_artists: Vec::new(),
            hidden_keywords: Vec::new(),
            check_updates: true,
            substitute: true,
            substitute_tolerance: 3.0,
            no_substitute: Vec::new(),
            proxy: ProxySettings::default(),
            look: Look::default(),
            spectrum: SpectrumLook::default(),
            social_popups: true,
            count_me: true,
            share_listening: true,
            auto_sync_lyrics: false,
            accurate_sync: false,
            resting_player: false,
            local_likes: true,
            language: Language::Auto,
            memory_saver: false,
            sync_history: true,
            normalize_volume: false,
            normalize_level: NormalizeLevel::Normal,
        }
    }
}

/// Fills missing fields in a stored preferences JSON value and applies legacy migrations.
///
/// Mirrors `withPrefDefaults()` in TypeScript:
/// - Invalid or missing `autopilotMode` falls back to [`AutopilotMode::Similar`].
/// - If `proxy` is present without a truthy `v`, sets `v = 2` and migrates `mode = "system"` to `"auto"`.
/// - Always forces `look.design = Design::Studio`.
pub fn with_pref_defaults(stored: Option<Value>) -> Prefs {
    let Some(Value::Object(stored_map)) = stored else {
        return Prefs::default();
    };

    let Ok(Value::Object(mut merged)) = serde_json::to_value(Prefs::default()) else {
        return Prefs::default();
    };

    merge_object(
        &mut merged,
        &stored_map,
        &["hotkeys", "eq", "proxy", "look", "spectrum"],
    );

    // Validate autopilotMode strictly like TS.
    if let Some(mode) = merged.get("autopilotMode").and_then(Value::as_str) {
        if !matches!(mode, "similar" | "discovery" | "familiar") {
            merged.insert(
                "autopilotMode".to_string(),
                Value::String("similar".to_string()),
            );
        }
    } else {
        merged.insert(
            "autopilotMode".to_string(),
            Value::String("similar".to_string()),
        );
    }

    // Legacy proxy migration: "system" was the old default before "auto" existed.
    if let Some(Value::Object(stored_proxy)) = stored_map.get("proxy") {
        let has_truthy_v = match stored_proxy.get("v") {
            None | Some(Value::Null) | Some(Value::Bool(false)) => false,
            Some(Value::Number(n)) => n.as_f64().is_some_and(|v| v != 0.0),
            Some(Value::String(s)) => !s.is_empty(),
            Some(_) => true,
        };
        if !has_truthy_v {
            if let Some(Value::Object(proxy_obj)) = merged.get_mut("proxy") {
                proxy_obj.insert("v".to_string(), Value::from(2_u32));
                if proxy_obj.get("mode").and_then(Value::as_str) == Some("system") {
                    proxy_obj.insert("mode".to_string(), Value::String("auto".to_string()));
                }
            }
        }
    }

    // Force Studio design as in TS `withPrefDefaults`.
    if let Some(Value::Object(look_obj)) = merged.get_mut("look") {
        look_obj.insert("design".to_string(), Value::String("studio".to_string()));
    }

    serde_json::from_value(Value::Object(merged)).unwrap_or_else(|_| Prefs::default())
}

fn merge_object(target: &mut Map<String, Value>, patch: &Map<String, Value>, nested_keys: &[&str]) {
    for (key, value) in patch {
        if nested_keys.contains(&key.as_str()) {
            if let (Some(Value::Object(target_sub)), Value::Object(patch_sub)) =
                (target.get_mut(key), value)
            {
                for (sub_k, sub_v) in patch_sub {
                    target_sub.insert(sub_k.clone(), sub_v.clone());
                }
            }
        } else {
            target.insert(key.clone(), value.clone());
        }
    }
}

/// Playlist shortcut pinned to the sidebar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PinnedPlaylist {
    /// Playlist identifier.
    pub id: String,
    /// Playlist title.
    pub title: String,
    /// Artwork URL, or `null` when absent.
    pub artwork_url: Option<String>,
    /// Track count shown in the sidebar.
    pub track_count: u64,
}

/// Track dismissed or skipped early from Autopilot, with its rejection timestamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutopilotRejected {
    /// Track identifier.
    pub id: u64,
    /// Timestamp (ms since epoch) when rejected.
    pub at: u64,
}

/// Renderer state persisted inside `settings.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RendererState {
    /// Player output volume in `0.0..=1.0`.
    pub volume: f64,
    /// `true` when output is muted.
    pub muted: bool,
    /// Selected quality preference.
    pub quality: QualityPref,
    /// Saved public profile shortcuts.
    pub saved_profiles: Vec<SavedProfile>,
    /// Playlists pinned to the sidebar.
    pub pinned_playlists: Vec<PinnedPlaylist>,
    /// Recently played tracks.
    pub history: Vec<Track>,
    /// Tracks rejected from Autopilot for time-decayed avoidance.
    pub autopilot_rejected: Vec<AutopilotRejected>,
    /// Recent search queries.
    pub search_history: Vec<String>,
    /// User preferences.
    pub prefs: Prefs,
    /// Last saved playback queue snapshot, or `null`.
    pub player: Option<PlayerSnapshot>,
}

impl Default for RendererState {
    fn default() -> Self {
        Self {
            volume: 0.8,
            muted: false,
            quality: QualityPref::Auto,
            saved_profiles: Vec::new(),
            pinned_playlists: Vec::new(),
            history: Vec::new(),
            autopilot_rejected: Vec::new(),
            search_history: Vec::new(),
            prefs: Prefs::default(),
            player: None,
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn prefs_deserializes_legacy_json_without_normalization_fields() {
        let mut raw = serde_json::to_value(Prefs::default()).unwrap();
        let obj = raw.as_object_mut().unwrap();
        obj.remove("normalizeVolume");
        obj.remove("normalizeLevel");

        let parsed: Prefs = serde_json::from_value(raw.clone()).unwrap();
        assert!(!parsed.normalize_volume);
        assert_eq!(parsed.normalize_level, NormalizeLevel::Normal);

        let merged = with_pref_defaults(Some(raw));
        assert!(!merged.normalize_volume);
        assert_eq!(merged.normalize_level, NormalizeLevel::Normal);
    }

    #[test]
    fn normalize_level_uses_camel_case_serde() {
        assert_eq!(
            serde_json::to_string(&NormalizeLevel::Quiet).unwrap(),
            "\"quiet\""
        );
        assert_eq!(
            serde_json::to_string(&NormalizeLevel::Normal).unwrap(),
            "\"normal\""
        );
        assert_eq!(
            serde_json::to_string(&NormalizeLevel::Loud).unwrap(),
            "\"loud\""
        );
    }
}
