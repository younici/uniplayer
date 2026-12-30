//! `PlatformHost` adapter backed by Tauri v2 shell, clipboard, path, and Android Custom Tabs APIs.

#[cfg(target_os = "android")]
use std::sync::Arc;

use async_trait::async_trait;
use tauri::{AppHandle, Manager, Runtime};
use tauri_plugin_clipboard_manager::ClipboardExt;
use tauri_plugin_shell::ShellExt;
use uniplayer_core::{
    CoreError, PlatformCapabilities, PlatformHost, PlatformKind, PlatformPaths, WebViewEngine,
};
use url::Url;

#[cfg(target_os = "android")]
use crate::android_bridge::AndroidMediaBridge;

/// Returns `true` only when the parsed URL targets the local loopback interface.
fn is_loopback_host(url: &Url) -> bool {
    matches!(url.host_str(), Some("127.0.0.1" | "localhost"))
}

/// Validates and normalizes an external URL before handing it to the OS handler.
fn validate_external_url(url: &str) -> Result<String, CoreError> {
    let trimmed = url.trim();
    let parsed = Url::parse(trimmed).map_err(|err| {
        CoreError::Unavailable(format!("refused to open invalid external URL: {err}"))
    })?;
    match parsed.scheme() {
        "https" | "http" | "uniplayer" => Ok(parsed.to_string()),
        scheme => Err(CoreError::Unavailable(format!(
            "refused to open URL with unsupported scheme: {scheme}"
        ))),
    }
}

/// Validates and normalizes an OAuth authorization URL before opening a browser or Custom Tab.
///
/// Requires HTTPS, except for loopback callbacks on `127.0.0.1` or `localhost`.
fn validate_oauth_url(url: &str) -> Result<String, CoreError> {
    let trimmed = url.trim();
    let parsed = Url::parse(trimmed).map_err(|err| {
        CoreError::Unavailable(format!("refused to open invalid OAuth URL: {err}"))
    })?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(CoreError::Unavailable(
            "refused to open OAuth URL containing embedded credentials".to_string(),
        ));
    }
    match parsed.scheme() {
        "https" => Ok(parsed.to_string()),
        "http" if is_loopback_host(&parsed) => Ok(parsed.to_string()),
        "http" => Err(CoreError::Unavailable(
            "refused to open non-loopback OAuth URL over plain HTTP".to_string(),
        )),
        scheme => Err(CoreError::Unavailable(format!(
            "refused to open OAuth URL with unsupported scheme: {scheme}"
        ))),
    }
}

/// Resolves the compile-time OS family and default WebView engine for this shell build.
#[must_use]
pub fn current_platform_and_webview() -> (PlatformKind, WebViewEngine) {
    #[cfg(target_os = "windows")]
    {
        (PlatformKind::Windows, WebViewEngine::WebView2)
    }
    #[cfg(target_os = "macos")]
    {
        (PlatformKind::MacOs, WebViewEngine::WkWebView)
    }
    #[cfg(target_os = "linux")]
    {
        (PlatformKind::Linux, WebViewEngine::WebKitGtk)
    }
    #[cfg(target_os = "android")]
    {
        (PlatformKind::Android, WebViewEngine::AndroidWebView)
    }
    #[cfg(target_os = "ios")]
    {
        (PlatformKind::Ios, WebViewEngine::WkWebView)
    }
}

/// Thin [`PlatformHost`] implementation bridging `uniplayer-core` to Tauri v2 APIs.
pub struct TauriPlatformHost<R: Runtime> {
    app: AppHandle<R>,
    platform: PlatformKind,
    capabilities: PlatformCapabilities,
    paths: PlatformPaths,
    #[cfg(target_os = "android")]
    android_bridge: Option<Arc<AndroidMediaBridge<R>>>,
}

impl<R: Runtime> TauriPlatformHost<R> {
    /// Creates a new platform host using OS-standard data, cache, and log directories from Tauri.
    pub fn new(
        app: AppHandle<R>,
        #[cfg(target_os = "android")] android_bridge: Option<Arc<AndroidMediaBridge<R>>>,
    ) -> Result<Self, CoreError> {
        let (platform, webview) = current_platform_and_webview();
        let capabilities = PlatformCapabilities::for_target(platform, webview);

        let resolver = app.path();
        let data_dir = resolver
            .app_data_dir()
            .map_err(|err| CoreError::Other(format!("failed to resolve app data dir: {err}")))?;
        let cache_dir = resolver
            .app_cache_dir()
            .map_err(|err| CoreError::Other(format!("failed to resolve app cache dir: {err}")))?;
        let logs_dir = resolver
            .app_log_dir()
            .map_err(|err| CoreError::Other(format!("failed to resolve app log dir: {err}")))?;

        let _ = std::fs::create_dir_all(&data_dir);
        let _ = std::fs::create_dir_all(&cache_dir);
        let _ = std::fs::create_dir_all(&logs_dir);

        Ok(Self {
            app,
            platform,
            capabilities,
            paths: PlatformPaths {
                data_dir,
                cache_dir,
                logs_dir,
            },
            #[cfg(target_os = "android")]
            android_bridge,
        })
    }
}

#[async_trait]
impl<R: Runtime + 'static> PlatformHost for TauriPlatformHost<R> {
    fn platform(&self) -> PlatformKind {
        self.platform
    }

    fn capabilities(&self) -> PlatformCapabilities {
        self.capabilities
    }

    fn paths(&self) -> &PlatformPaths {
        &self.paths
    }

    async fn open_external_url(&self, url: &str) -> Result<(), CoreError> {
        let normalized = validate_external_url(url)?;
        #[allow(deprecated)]
        self.app
            .shell()
            .open(&normalized, None)
            .map_err(|err| CoreError::Other(format!("failed to open external URL: {err}")))
    }

    async fn open_oauth_url(&self, url: &str) -> Result<(), CoreError> {
        let normalized = validate_oauth_url(url)?;

        #[cfg(target_os = "android")]
        if let Some(bridge) = &self.android_bridge {
            return bridge.open_custom_tab(&normalized);
        }

        #[allow(deprecated)]
        self.app
            .shell()
            .open(&normalized, None)
            .map_err(|err| CoreError::Other(format!("failed to open OAuth URL: {err}")))
    }

    async fn clipboard_read(&self) -> Result<String, CoreError> {
        self.app
            .clipboard()
            .read_text()
            .map_err(|err| CoreError::Other(format!("failed to read clipboard: {err}")))
    }

    async fn clipboard_write(&self, text: &str) -> Result<(), CoreError> {
        self.app
            .clipboard()
            .write_text(text)
            .map_err(|err| CoreError::Other(format!("failed to write clipboard: {err}")))
    }

    async fn open_path(&self, path: &std::path::Path) -> Result<(), CoreError> {
        #[cfg(any(target_os = "android", target_os = "ios"))]
        {
            let _ = path;
            Err(CoreError::Unavailable(
                "opening local paths is not supported on mobile".into(),
            ))
        }
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        {
            if !path.exists() {
                return Err(CoreError::NotFound(format!(
                    "path does not exist: {}",
                    path.display()
                )));
            }
            let program = if cfg!(target_os = "windows") {
                "explorer"
            } else if cfg!(target_os = "macos") {
                "open"
            } else {
                "xdg-open"
            };
            std::process::Command::new(program)
                .arg(path)
                .spawn()
                .map_err(|err| {
                    CoreError::Other(format!("failed to open path with {program}: {err}"))
                })?;
            Ok(())
        }
    }
}
