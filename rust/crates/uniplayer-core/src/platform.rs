//! Platform identification, capability flags, filesystem paths, and host integration trait.

use std::path::PathBuf;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::error::CoreError;

/// Operating system family running UniPlayer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PlatformKind {
    /// Windows desktop.
    Windows,
    /// macOS desktop.
    MacOs,
    /// Linux desktop.
    Linux,
    /// Android mobile.
    Android,
    /// iOS mobile.
    Ios,
}

/// UI rendering host paired with `uniplayer-core`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WebViewEngine {
    /// Microsoft Edge WebView2 on Windows.
    WebView2,
    /// Apple WKWebView on macOS and iOS.
    WkWebView,
    /// WebKitGTK on Linux.
    WebKitGtk,
    /// Android System WebView.
    AndroidWebView,
    /// Native UI host (for example Jetpack Compose or SwiftUI via UniFFI).
    Native,
}

/// Runtime feature matrix derived from the target platform, WebView engine, and Cargo features.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlatformCapabilities {
    /// Defaults `look.lite` to `true` on Android and Linux WebKitGTK to avoid expensive compositing effects.
    pub auto_lite_ui: bool,
    /// Whether a desktop system tray icon is available.
    pub supports_tray: bool,
    /// Whether system-wide keyboard shortcuts are supported.
    pub supports_global_hotkeys: bool,
    /// Whether launching automatically at user login is supported.
    pub supports_autostart: bool,
    /// Whether Discord Rich Presence integration is supported.
    pub supports_discord_rpc: bool,
    /// Whether Windows taskbar thumbnail toolbar buttons are supported.
    pub supports_windows_thumbar: bool,
    /// Whether the detached desktop track popup window is supported.
    pub supports_track_popup: bool,
    /// Whether Steam Wallpaper Engine video import is supported.
    pub supports_steam_wallpaper: bool,
    /// Whether OAuth can use a local loopback HTTP server (mobile uses deep links instead).
    pub supports_loopback_oauth: bool,
    /// Whether desktop Whisper ONNX auto-sync is compiled in and permitted on this platform.
    pub supports_whisper_desktop: bool,
    /// Whether playback is delegated to AndroidX Media3/ExoPlayer.
    pub uses_media3_audio: bool,
}

impl PlatformCapabilities {
    /// Computes the capability flags for a given operating system and UI engine.
    ///
    /// Android and Linux WebKitGTK automatically enable `auto_lite_ui` so heavy visual effects stay
    /// off by default. Desktop-only integrations are disabled on mobile targets, and
    /// `supports_whisper_desktop` is always `false` on mobile even if `desktop-whisper` is enabled.
    #[must_use]
    pub fn for_target(platform: PlatformKind, webview: WebViewEngine) -> Self {
        let is_desktop = matches!(
            platform,
            PlatformKind::Windows | PlatformKind::MacOs | PlatformKind::Linux
        );
        let is_mobile = matches!(platform, PlatformKind::Android | PlatformKind::Ios);
        let is_windows = matches!(platform, PlatformKind::Windows);
        let is_android = matches!(platform, PlatformKind::Android);

        Self {
            auto_lite_ui: is_android || matches!(webview, WebViewEngine::WebKitGtk),
            supports_tray: is_desktop,
            supports_global_hotkeys: is_desktop,
            supports_autostart: is_desktop,
            supports_discord_rpc: is_desktop,
            supports_windows_thumbar: is_windows,
            supports_track_popup: is_desktop,
            supports_steam_wallpaper: is_desktop,
            supports_loopback_oauth: is_desktop,
            supports_whisper_desktop: cfg!(feature = "desktop-whisper") && !is_mobile,
            uses_media3_audio: is_android,
        }
    }
}

/// Platform-managed directories where `uniplayer-core` stores user data, caches, and logs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlatformPaths {
    /// Persistent application data directory (settings, playlists, encrypted sync state).
    pub data_dir: PathBuf,
    /// Disposable cache directory (artwork, waveform peaks, temporary media files).
    pub cache_dir: PathBuf,
    /// Directory for rotating diagnostic log files.
    pub logs_dir: PathBuf,
}

/// Thin OS integration boundary supplied by the desktop or mobile shell around `uniplayer-core`.
#[async_trait]
pub trait PlatformHost: Send + Sync {
    /// Returns the operating system kind this host runs on.
    fn platform(&self) -> PlatformKind;

    /// Returns the capability matrix for the current runtime environment.
    fn capabilities(&self) -> PlatformCapabilities;

    /// Returns the resolved application data, cache, and log directories.
    fn paths(&self) -> &PlatformPaths;

    /// Opens a general web URL in the user's default external browser or handler.
    async fn open_external_url(&self, url: &str) -> Result<(), CoreError>;

    /// Opens an OAuth authorization URL using the platform-appropriate flow (system browser or Custom Tabs).
    async fn open_oauth_url(&self, url: &str) -> Result<(), CoreError>;

    /// Reads plain text from the system clipboard.
    async fn clipboard_read(&self) -> Result<String, CoreError>;

    /// Writes plain text to the system clipboard.
    async fn clipboard_write(&self, text: &str) -> Result<(), CoreError>;

    /// Opens a local directory or file in the OS file manager (for example the logs folder).
    async fn open_path(&self, _path: &std::path::Path) -> Result<(), CoreError> {
        Err(CoreError::Unavailable(
            "opening local paths is not supported on this host".into(),
        ))
    }
}
