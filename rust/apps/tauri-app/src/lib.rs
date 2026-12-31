//! Thin Tauri v2 desktop and Android shell over `uniplayer-core` and `uniplayer-runtime`.

mod android_bridge;
mod diagnostics;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod discord;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod keyring_cipher;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod migration;
mod platform;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod sc_auth;
mod updater;

use std::sync::atomic::AtomicBool;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard};

use tauri::{Emitter, Manager, Runtime};
use tokio::sync::broadcast::error::RecvError;
use uniplayer_core::{AudioBackend, AudioEvent, PlatformHost};
use uniplayer_net::{BuiltinProxyConfig, HttpClientFactory};
use uniplayer_runtime::events::channels;
use uniplayer_runtime::{RuntimeConfig, RuntimeDeps, UniPlayerRuntime};
use uniplayer_sc::{
    AlternativesCache, AuthManager, ClientId, ScHttp, WebSessionProvider, matches_active_nonce,
    parse_friend_from_args, parse_nonce_from_args, parse_token_from_args,
};
#[cfg(not(any(target_os = "android", target_os = "ios")))]
use uniplayer_store::FileVault;
use uniplayer_store::SecretVault;
use uniplayer_types::{AppErrorInfo, ErrorCode, IpcResult};

#[cfg(target_os = "android")]
use uniplayer_audio::{ExternalAudioBackend, ExternalAudioHandle};

#[cfg(not(any(target_os = "android", target_os = "ios")))]
use tauri::{
    menu::{MenuBuilder, MenuItemBuilder},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
};
use tauri_plugin_deep_link::DeepLinkExt;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};
#[cfg(not(any(target_os = "android", target_os = "ios")))]
use uniplayer_audio::DesktopAudioBackend;

use crate::platform::TauriPlatformHost;
use crate::updater::TauriUpdaterHost;

/// Shared shell state managed by Tauri for IPC command dispatch and mobile audio callbacks.
struct AppState {
    runtime: Arc<UniPlayerRuntime>,
    diagnostics: Arc<diagnostics::SessionLogger>,
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    discord: discord::Presence,
    /// Tracks whether the main window is currently visible for background sync throttling.
    #[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
    window_visible: Arc<AtomicBool>,
    /// Active CSRF nonce expected on the next `uniplayer://signin` OAuth deep-link callback.
    #[cfg_attr(not(any(target_os = "android", target_os = "ios")), allow(dead_code))]
    active_oauth_nonce: Arc<Mutex<Option<String>>>,
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    browser_signin: Arc<sc_auth::BrowserSignInManager>,
    #[cfg(target_os = "android")]
    android_bridge: Option<Arc<android_bridge::AndroidMediaBridge<tauri::Wry>>>,
    #[cfg(target_os = "android")]
    android_audio: Option<Arc<ExternalAudioHandle>>,
}

/// Acquires a [`Mutex`] guard without panicking if an earlier holder poisoned the lock.
fn lock_unpoison<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Resolves the compile-time built-in proxy embedded from `proxy.local.json` during CI builds.
fn load_builtin_proxy() -> Option<BuiltinProxyConfig> {
    let raw = option_env!("UNIPLAYER_BUILTIN_PROXY_JSON")?;
    let val: serde_json::Value = serde_json::from_str(raw).ok()?;
    let url = val.get("url")?.as_str()?.trim().to_string();
    let username = val.get("username")?.as_str()?.to_string();
    let password = val.get("password")?.as_str()?.to_string();
    if url.is_empty() || username.is_empty() || password.is_empty() {
        return None;
    }
    Some(BuiltinProxyConfig {
        url,
        username,
        password,
    })
}

/// Resolves the UniPlayer API server origin from `SC_API` (dev override) or `server.local.json`.
fn load_server_base() -> Option<String> {
    if cfg!(debug_assertions) {
        if let Ok(raw) = std::env::var("SC_API") {
            let trimmed = raw.trim().trim_end_matches('/');
            if trimmed.starts_with("http://127.0.0.1")
                || trimmed.starts_with("http://localhost")
                || trimmed.starts_with("https://")
            {
                return Some(trimmed.to_string());
            }
        }
    }
    option_env!("UNIPLAYER_SERVER_API")
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
}

/// Returns a platform-accurate default device name for subscriptions and multi-device Connect.
fn default_device_name() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "Windows"
    }
    #[cfg(target_os = "macos")]
    {
        "macOS"
    }
    #[cfg(target_os = "android")]
    {
        "Android"
    }
    #[cfg(target_os = "ios")]
    {
        "iOS"
    }
    #[cfg(not(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "android",
        target_os = "ios"
    )))]
    {
        "Linux"
    }
}

/// Forwards a renderer IPC invocation to [`UniPlayerRuntime`] using the shared `IpcResult` envelope.
#[tauri::command]
async fn sky_invoke(
    channel: String,
    args: Vec<serde_json::Value>,
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    state: tauri::State<'_, AppState>,
) -> Result<IpcResult<serde_json::Value>, ()> {
    match channel.as_str() {
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        "player:state" => return Ok(state.discord.update(args)),
        #[cfg(target_os = "android")]
        "audio:position" => {
            let Some(bridge) = state.android_bridge.as_ref() else {
                return Ok(IpcResult::Ok(serde_json::Value::Null));
            };
            return Ok(match bridge.playback_position().await {
                Ok(position) => IpcResult::Ok(position),
                Err(err) => {
                    IpcResult::Err(AppErrorInfo::new(ErrorCode::Unavailable, err.to_string()))
                }
            });
        }
        "win:minimize" => {
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            if let Err(err) = window.minimize() {
                return Ok(IpcResult::Err(AppErrorInfo::new(
                    ErrorCode::Unknown,
                    format!("failed to minimize window: {err}"),
                )));
            }
            #[cfg(any(target_os = "android", target_os = "ios"))]
            let _ = &window;
            return Ok(IpcResult::Ok(serde_json::Value::Null));
        }
        "win:toggleMaximize" => {
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            {
                let is_max = window.is_maximized().unwrap_or(false);
                let res = if is_max {
                    window.unmaximize()
                } else {
                    window.maximize()
                };
                if let Err(err) = res {
                    return Ok(IpcResult::Err(AppErrorInfo::new(
                        ErrorCode::Unknown,
                        format!("failed to toggle maximize: {err}"),
                    )));
                }
            }
            #[cfg(any(target_os = "android", target_os = "ios"))]
            let _ = &window;
            return Ok(IpcResult::Ok(serde_json::Value::Null));
        }
        "win:close" => {
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            {
                if state.runtime.settings.get().prefs.close_to_tray {
                    state.diagnostics.log_session(
                        "window_close_requested",
                        &format!("label={} action=hide_to_tray source=ipc", window.label()),
                    );
                    state.window_visible.store(false, Ordering::Relaxed);
                    let _ = window.hide();
                } else {
                    state.diagnostics.log_session(
                        "window_close_requested",
                        &format!("label={} action=exit source=ipc", window.label()),
                    );
                    state.runtime.flush_all();
                    let _ = window.close();
                }
            }
            #[cfg(any(target_os = "android", target_os = "ios"))]
            {
                state.diagnostics.log_session(
                    "window_close_requested",
                    &format!("label={} action=exit source=ipc", window.label()),
                );
                let _ = &window;
                state.runtime.flush_all();
            }
            return Ok(IpcResult::Ok(serde_json::Value::Null));
        }
        "app:relaunch" => {
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            {
                state
                    .diagnostics
                    .log_session("app_relaunch", "flushing state and restarting app");
                state.runtime.flush_all();
                app.restart();
            }
            #[cfg(any(target_os = "android", target_os = "ios"))]
            {
                let _ = &app;
                return Ok(IpcResult::Err(AppErrorInfo::new(
                    ErrorCode::Unavailable,
                    "relaunch is not supported on mobile",
                )));
            }
        }
        "auth:window" => {
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            {
                let res = sc_auth::sign_in_window(
                    app.clone(),
                    Arc::clone(&state.runtime),
                    Arc::clone(&state.browser_signin),
                )
                .await;
                return Ok(match res {
                    Ok(status) => match serde_json::to_value(status) {
                        Ok(val) => IpcResult::Ok(val),
                        Err(err) => IpcResult::Err(AppErrorInfo::new(
                            ErrorCode::Unknown,
                            format!("failed to serialize auth status: {err}"),
                        )),
                    },
                    Err(err) => IpcResult::Err(err),
                });
            }
            #[cfg(target_os = "android")]
            {
                let Some(bridge) = state.android_bridge.clone() else {
                    return Ok(IpcResult::Err(AppErrorInfo::new(
                        ErrorCode::Unavailable,
                        "Android sign-in bridge is not initialized",
                    )));
                };
                let prev_token = state.runtime.auth.current_token();
                let picked = tokio::task::spawn_blocking(move || {
                    bridge.open_soundcloud_sign_in(prev_token.as_deref(), true)
                })
                .await;
                let token = match picked {
                    Ok(Ok(Some(raw))) => uniplayer_sc::parse_flexible_token(&raw).or_else(|| {
                        let trimmed = raw.trim();
                        uniplayer_sc::is_valid_token(trimmed).then(|| trimmed.to_string())
                    }),
                    Ok(Ok(None)) => None,
                    Ok(Err(err)) => {
                        return Ok(IpcResult::Err(AppErrorInfo::new(
                            err.code(),
                            err.to_string(),
                        )));
                    }
                    Err(err) => {
                        return Ok(IpcResult::Err(AppErrorInfo::new(
                            ErrorCode::Unavailable,
                            format!("Android sign-in task failed: {err}"),
                        )));
                    }
                };

                let status_res = if let Some(tok) = token {
                    match state.runtime.auth.set_token(&tok).await {
                        Ok(status) => {
                            state.runtime.emit_typed(channels::AUTH_CHANGED, &status);
                            Ok(status)
                        }
                        Err(err) => Err(err),
                    }
                } else {
                    state.runtime.auth.status().await
                };

                return Ok(match status_res {
                    Ok(status) => match serde_json::to_value(status) {
                        Ok(val) => IpcResult::Ok(val),
                        Err(err) => IpcResult::Err(AppErrorInfo::new(
                            ErrorCode::Unknown,
                            format!("failed to serialize auth status: {err}"),
                        )),
                    },
                    Err(err) => IpcResult::Err(AppErrorInfo::new(err.code(), err.to_string())),
                });
            }
            #[cfg(target_os = "ios")]
            {
                return Ok(IpcResult::Err(AppErrorInfo::new(
                    ErrorCode::Unavailable,
                    "interactive sign-in is not yet implemented on iOS",
                )));
            }
        }
        "auth:browser" => {
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            {
                return Ok(
                    match state
                        .browser_signin
                        .start(app.clone(), Arc::clone(&state.runtime))
                        .await
                    {
                        Ok(()) => IpcResult::Ok(serde_json::Value::Null),
                        Err(err) => IpcResult::Err(err),
                    },
                );
            }
            #[cfg(target_os = "android")]
            {
                if let Some(bridge) = state.android_bridge.clone() {
                    let rt = Arc::clone(&state.runtime);
                    let prev_token = rt.auth.current_token();
                    tauri::async_runtime::spawn(async move {
                        let picked = tokio::task::spawn_blocking(move || {
                            bridge.open_soundcloud_sign_in(prev_token.as_deref(), true)
                        })
                        .await;
                        if let Ok(Ok(Some(raw))) = picked {
                            let token = uniplayer_sc::parse_flexible_token(&raw).or_else(|| {
                                let trimmed = raw.trim();
                                uniplayer_sc::is_valid_token(trimmed).then(|| trimmed.to_string())
                            });
                            if let Some(tok) = token {
                                match rt.auth.set_token(&tok).await {
                                    Ok(status) => rt.emit_typed(channels::AUTH_CHANGED, &status),
                                    Err(err) => {
                                        tracing::warn!(error = %err, "rejected Android sign-in token");
                                        rt.emit(
                                            channels::AUTH_BROWSER_REFUSED,
                                            serde_json::Value::Null,
                                        );
                                    }
                                }
                            }
                        }
                    });
                    return Ok(IpcResult::Ok(serde_json::Value::Null));
                }
                return Ok(IpcResult::Err(AppErrorInfo::new(
                    ErrorCode::Unavailable,
                    "Android sign-in bridge is not initialized",
                )));
            }
            #[cfg(target_os = "ios")]
            {
                return Ok(IpcResult::Err(AppErrorInfo::new(
                    ErrorCode::Unavailable,
                    "browser sign-in is not yet implemented on iOS",
                )));
            }
        }
        "auth:browserCancel" => {
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            state.browser_signin.stop();
            #[cfg(any(target_os = "android", target_os = "ios"))]
            {
                *lock_unpoison(&state.active_oauth_nonce) = None;
            }
            return Ok(IpcResult::Ok(serde_json::Value::Null));
        }
        _ => {}
    }

    let _ = (&app, &window);
    let result = state.runtime.invoke(&channel, args).await;
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    if channel == "store:set" && matches!(result, IpcResult::Ok(_)) {
        // Apply the saved preference even when playback is paused or the current song never changes.
        state
            .runtime
            .settings
            .read(|s| state.discord.set_enabled(s.prefs.discord_presence));
    }
    Ok(result)
}

/// Receives playback and remote-control events emitted by the Android Media3 / ExoPlayer plugin.
#[tauri::command]
fn android_audio_event(event: AudioEvent, state: tauri::State<'_, AppState>) -> IpcResult<()> {
    #[cfg(target_os = "android")]
    {
        if let Some(handle) = &state.android_audio {
            handle.emit_event(event);
            return IpcResult::Ok(());
        }
        IpcResult::Err(AppErrorInfo::new(
            ErrorCode::Unavailable,
            "Android Media3 audio handle is not initialized",
        ))
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = (event, state);
        IpcResult::Err(AppErrorInfo::new(
            ErrorCode::Unavailable,
            "android_audio_event is only supported on Android",
        ))
    }
}

/// Brings the main application window back to the foreground on desktop platforms.
fn show_main_window<R: Runtime>(app: &tauri::AppHandle<R>) {
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        if let Some(state) = app.try_state::<AppState>() {
            state.window_visible.store(true, Ordering::Relaxed);
        }
        if let Some(window) = app.get_webview_window("main") {
            let _ = window.show();
            let _ = window.unminimize();
            let _ = window.set_focus();
        }
    }
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        let _ = app;
    }
}

/// Installs the desktop tray icon and transport context menu.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn setup_tray<R: Runtime + 'static>(
    app: &tauri::AppHandle<R>,
    runtime: Arc<UniPlayerRuntime>,
) -> Result<(), Box<dyn std::error::Error>> {
    let show_item = MenuItemBuilder::with_id("show", "Show UniPlayer").build(app)?;
    let play_pause_item = MenuItemBuilder::with_id("playPause", "Play / Pause").build(app)?;
    let next_item = MenuItemBuilder::with_id("next", "Next Track").build(app)?;
    let prev_item = MenuItemBuilder::with_id("previous", "Previous Track").build(app)?;
    let quit_item = MenuItemBuilder::with_id("quit", "Quit").build(app)?;

    let menu = MenuBuilder::new(app)
        .item(&show_item)
        .separator()
        .item(&play_pause_item)
        .item(&next_item)
        .item(&prev_item)
        .separator()
        .item(&quit_item)
        .build()?;

    let mut tray_builder = TrayIconBuilder::new()
        .menu(&menu)
        .tooltip("UniPlayer")
        .show_menu_on_left_click(false)
        .on_menu_event(move |app_handle, event| {
            let rt = Arc::clone(&runtime);
            match event.id().as_ref() {
                "show" => show_main_window(app_handle),
                "playPause" => {
                    rt.emit_typed(channels::PLAYER_COMMAND, &"playPause");
                }
                "next" => {
                    rt.emit_typed(channels::PLAYER_COMMAND, &"next");
                }
                "previous" => {
                    rt.emit_typed(channels::PLAYER_COMMAND, &"previous");
                }
                "quit" => {
                    let app_clone = app_handle.clone();
                    tauri::async_runtime::spawn(async move {
                        rt.shutdown().await;
                        app_clone.exit(0);
                    });
                }
                _ => {}
            }
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main_window(tray.app_handle());
            }
        });

    if let Some(icon) = app.default_window_icon() {
        tray_builder = tray_builder.icon(icon.clone());
    }

    let _ = tray_builder.build(app)?;
    Ok(())
}

/// Registers default desktop global shortcuts for media transport and window focus.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn setup_global_shortcuts<R: Runtime + 'static>(
    app: &tauri::AppHandle<R>,
    runtime: Arc<UniPlayerRuntime>,
) {
    let shortcuts = [
        ("MediaPlayPause", "playPause"),
        ("MediaTrackNext", "next"),
        ("MediaTrackPrevious", "previous"),
    ];

    for (accelerator, command) in shortcuts {
        let cmd_name = command.to_owned();
        let rt = Arc::clone(&runtime);
        if let Err(err) = app
            .global_shortcut()
            .on_shortcut(accelerator, move |_, _, ev| {
                if ev.state() == ShortcutState::Pressed {
                    rt.emit_typed(channels::PLAYER_COMMAND, &cmd_name);
                }
            })
        {
            tracing::warn!(shortcut = accelerator, error = %err, "failed to register global shortcut");
        }
    }
}

/// Registers the `uniplayer://` deep-link handler for OAuth callbacks and friend invite links.
fn setup_deep_links<R: Runtime + 'static>(
    app: &tauri::AppHandle<R>,
    runtime: Arc<UniPlayerRuntime>,
    active_oauth_nonce: Arc<Mutex<Option<String>>>,
) {
    let app_handle = app.clone();
    app.deep_link().on_open_url(move |event| {
        let args: Vec<String> = event.urls().into_iter().map(|u| u.to_string()).collect();
        if let Some(friend_code) = parse_friend_from_args(&args) {
            runtime.emit_typed(channels::SOCIAL_FRIEND_LINK, &friend_code);
            show_main_window(&app_handle);
        } else if let Some(token) = parse_token_from_args(&args) {
            let received_nonce = parse_nonce_from_args(&args);
            let nonce_valid = {
                let mut guard = lock_unpoison(&active_oauth_nonce);
                match guard.as_deref() {
                    Some(expected) if matches_active_nonce(received_nonce.as_deref(), expected) => {
                        *guard = None;
                        true
                    }
                    _ => false,
                }
            };
            if !nonce_valid {
                tracing::warn!("rejected OAuth deep link with missing or mismatched CSRF nonce");
                runtime.emit(channels::AUTH_BROWSER_REFUSED, serde_json::Value::Null);
                show_main_window(&app_handle);
                return;
            }
            let rt = Arc::clone(&runtime);
            let handle = app_handle.clone();
            tauri::async_runtime::spawn(async move {
                match rt.auth.set_token(&token).await {
                    Ok(status) => rt.emit_typed(channels::AUTH_CHANGED, &status),
                    Err(err) => {
                        tracing::warn!(error = %err, "rejected OAuth deep-link token");
                        rt.emit(channels::AUTH_BROWSER_REFUSED, serde_json::Value::Null);
                    }
                }
                show_main_window(&handle);
            });
        }
    });
}

/// Spawns a background task forwarding `UniPlayerRuntime` events to the WebView as `sky_event`
/// (and mirroring `audio:event` directly for playback listeners).
fn spawn_event_forwarder<R: Runtime + 'static>(
    app: tauri::AppHandle<R>,
    runtime: Arc<UniPlayerRuntime>,
) {
    let mut rx = runtime.subscribe();
    tauri::async_runtime::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(event) => {
                    if event.channel == channels::AUDIO_EVENT {
                        if let Err(err) = app.emit(channels::AUDIO_EVENT, &event.payload) {
                            tracing::warn!(error = %err, "failed to emit audio:event to webview");
                        }
                    }
                    if let Err(err) = app.emit("sky_event", &event) {
                        tracing::warn!(error = %err, "failed to emit sky_event to webview");
                    }
                }
                Err(RecvError::Lagged(skipped)) => {
                    tracing::debug!(skipped, "event forwarder lagged behind runtime broadcast");
                    continue;
                }
                Err(RecvError::Closed) => break,
            }
        }
    });
}

/// Forwards live `UpdateStatus` transitions from [`TauriUpdaterHost`] to [`UniPlayerRuntime`].
fn spawn_updater_forwarder<R: Runtime + 'static>(
    runtime: Arc<UniPlayerRuntime>,
    updater: Arc<TauriUpdaterHost<R>>,
) {
    let mut rx = updater.subscribe();
    tauri::async_runtime::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(status) => runtime.emit_typed(channels::UPDATE_STATUS, &status),
                Err(RecvError::Lagged(skipped)) => {
                    tracing::debug!(skipped, "updater forwarder lagged behind status broadcast");
                    continue;
                }
                Err(RecvError::Closed) => break,
            }
        }
    });
}

/// Starts the Tauri v2 desktop or mobile application.
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let session_logger = Arc::new(diagnostics::SessionLogger::new());

    let mut builder = tauri::Builder::default()
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_deep_link::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(uniplayer_plugin_android_media::init());

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        builder = builder
            .plugin(tauri_plugin_updater::Builder::new().build())
            .plugin(tauri_plugin_global_shortcut::Builder::new().build())
            .plugin(tauri_plugin_autostart::init(
                tauri_plugin_autostart::MacosLauncher::LaunchAgent,
                None,
            ));
    }

    let setup_logger = Arc::clone(&session_logger);
    let page_logger = Arc::clone(&session_logger);
    let window_logger = Arc::clone(&session_logger);
    let run_logger = Arc::clone(&session_logger);

    builder = builder
        .on_page_load(move |webview, payload| {
            let state = match payload.event() {
                tauri::webview::PageLoadEvent::Started => "started",
                tauri::webview::PageLoadEvent::Finished => "finished",
            };
            let origin = diagnostics::sanitize_page_load_url(payload.url());
            page_logger.log_session(
                "webview_page_load",
                &format!("label={} state={} origin={}", webview.label(), state, origin),
            );
        })
        .invoke_handler(tauri::generate_handler![sky_invoke, android_audio_event])
        .setup(move |app| {
            // Enter Tauri's Tokio runtime so synchronous setup calls (such as DesktopAudioBackend
            // spawning its coordinator task) always have an active Tokio reactor context.
            let rt_handle = tauri::async_runtime::handle();
            let _tokio_guard = rt_handle.inner().enter();

            let app_handle = app.handle().clone();

            #[cfg(target_os = "android")]
            let android_bridge: Option<
                Arc<android_bridge::AndroidMediaBridge<tauri::Wry>>,
            > = app
                .try_state::<uniplayer_plugin_android_media::AndroidMediaPluginHandle<tauri::Wry>>()
                .map(|s| Arc::new(android_bridge::AndroidMediaBridge::new(s.inner().0.clone())));

            let platform_host = Arc::new(TauriPlatformHost::new(
                app_handle.clone(),
                #[cfg(target_os = "android")]
                android_bridge.clone(),
            )?);

            let crash_logs_dir = platform_host.paths().logs_dir.clone();
            setup_logger.set_logs_dir(crash_logs_dir);
            setup_logger.log_session("startup", "initializing Tauri shell");

            let panic_logger = Arc::clone(&setup_logger);
            let prev_hook = std::panic::take_hook();
            std::panic::set_hook(Box::new(move |info| {
                panic_logger.log_panic(info);
                prev_hook(info);
            }));

            let updater_host = Arc::new(TauriUpdaterHost::new(
                app_handle.clone(),
                #[cfg(target_os = "android")]
                android_bridge.clone(),
            ));

            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            let (audio_backend, audio_init_error): (Arc<dyn AudioBackend>, Option<String>) =
                match DesktopAudioBackend::new() {
                    Ok(backend) => (Arc::new(backend), None),
                    Err(err) => {
                        let msg = err.to_string();
                        setup_logger.log_crash_and_session(
                            "audio_init_failed",
                            &format!("desktop audio init failed: {msg}"),
                        );
                        tracing::error!(
                            error = %msg,
                            "desktop audio init failed; falling back to unavailable noop backend"
                        );
                        (
                            Arc::new(uniplayer_core::NoopAudioBackend::unavailable(msg.clone())),
                            Some(msg),
                        )
                    }
                };

            #[cfg(target_os = "android")]
            let (audio_backend, android_audio_handle, audio_init_error): (
                Arc<dyn AudioBackend>,
                Option<Arc<ExternalAudioHandle>>,
                Option<String>,
            ) = {
                let (backend, handle) = ExternalAudioBackend::new("android-media3");
                let handle = Arc::new(handle);
                if let Some(bridge) = &android_bridge {
                    if let Err(err) = bridge.register_audio_event_channel(Arc::clone(&handle)) {
                        tracing::warn!(error = %err, "failed to subscribe to Android audioEvent channel");
                    }
                    Arc::clone(bridge).spawn_command_pump(Arc::clone(&handle));
                }
                (Arc::new(backend), Some(handle), None)
            };

            #[cfg(target_os = "ios")]
            let (audio_backend, audio_init_error): (Arc<dyn AudioBackend>, Option<String>) =
                (Arc::new(uniplayer_core::NoopAudioBackend::new()), None);

            let data_dir = platform_host.paths().data_dir.clone();

            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            let legacy_v3_dir = migration::legacy_v3_data_dir();
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            if let Some(ref legacy_dir) = legacy_v3_dir {
                migration::migrate_v3_files(legacy_dir, &data_dir);
            }

            #[cfg(target_os = "android")]
            let vault: Arc<dyn SecretVault> = match &android_bridge {
                Some(bridge) => Arc::new(android_bridge::AndroidKeystoreVault::new(Arc::clone(
                    bridge,
                ))),
                None => {
                    return Err(std::io::Error::other(
                        "Android Media3/Keystore plugin bridge failed to initialize",
                    )
                    .into());
                }
            };

            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            let vault: Arc<dyn SecretVault> = {
                let cipher = keyring_cipher::KeyringCipher::load_or_create_with_fallback(&data_dir)?;
                Arc::new(FileVault::new(data_dir.join("secrets.json"), cipher))
            };

            #[cfg(target_os = "ios")]
            let vault: Arc<dyn SecretVault> = {
                return Err(std::io::Error::other(
                    "iOS Keychain SecretVault is not implemented yet",
                )
                .into());
            };

            let http = Arc::new(HttpClientFactory::new(load_builtin_proxy()));
            let client_id = Arc::new(ClientId::new(Arc::clone(&http)));
            let auth = Arc::new(AuthManager::new(Arc::clone(&vault)));
            let sc_http = Arc::new(ScHttp::new(
                Arc::clone(&http),
                client_id,
                auth.token_getter(),
                None,
            ));
            let alternatives = AlternativesCache::new(data_dir.join("alternatives.json"));
            let web_provider = Arc::new(WebSessionProvider::new(
                sc_http,
                auth.signed_in_flag(),
                Some(alternatives.clone()),
            ));
            auth.attach_provider(Arc::clone(&web_provider));

            let runtime = UniPlayerRuntime::new(RuntimeDeps {
                host: platform_host,
                audio: audio_backend,
                vault,
                updater: Arc::clone(&updater_host) as Arc<dyn uniplayer_runtime::UpdaterHost>,
                http,
                auth,
                base_provider: Arc::clone(&web_provider) as Arc<dyn uniplayer_core::MusicProvider>,
                web_provider: Some(web_provider),
                alternatives: Some(Arc::new(alternatives)),
                config: RuntimeConfig {
                    app_version: env!("CARGO_PKG_VERSION").to_string(),
                    server_base: load_server_base(),
                    packaged: !cfg!(debug_assertions),
                    device_name: default_device_name().to_string(),
                    ..RuntimeConfig::default()
                },
            });

            let rt_weak = Arc::downgrade(&runtime);
            let restart_logger = Arc::clone(&setup_logger);
            updater_host.set_before_restart(Arc::new(move || {
                restart_logger.log_session("updater_restart", "flushing state before restart");
                if let Some(rt) = rt_weak.upgrade() {
                    rt.flush_all();
                }
            }));

            let window_visible = Arc::new(AtomicBool::new(true));
            let active_oauth_nonce = Arc::new(Mutex::new(None));
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            let browser_signin = Arc::new(sc_auth::BrowserSignInManager::new(Arc::clone(
                &active_oauth_nonce,
            )));

            let rt_startup = Arc::clone(&runtime);
            let visible_startup = Arc::clone(&window_visible);
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            let migration_data_dir = data_dir.clone();
            tauri::async_runtime::spawn(async move {
                rt_startup.start_event_bridges().await;
                if let Some(err_msg) = audio_init_error {
                    rt_startup.emit_typed(
                        channels::AUDIO_EVENT,
                        &AudioEvent::Error {
                            code: ErrorCode::AudioDevice,
                            message: format!("audio engine unavailable: {err_msg}"),
                        },
                    );
                }
                #[cfg(not(any(target_os = "android", target_os = "ios")))]
                if let Some(ref legacy_dir) = legacy_v3_dir {
                    migration::migrate_v3_secrets(
                        legacy_dir,
                        &migration_data_dir,
                        rt_startup.vault.as_ref(),
                    )
                    .await;
                }
                rt_startup.sync.refresh_status().await;
                if let Err(err) = rt_startup.auth.restore().await {
                    tracing::warn!(error = %err, "failed to restore saved SoundCloud auth token");
                }
                if let Ok(restored_status) = rt_startup.auth.status().await {
                    if restored_status.mode == uniplayer_types::AuthMode::Session {
                        rt_startup.emit_typed(channels::AUTH_CHANGED, &restored_status);
                    }
                }
                rt_startup.refresh_social_credentials().await;

                let _sync_task = rt_startup.sync.start_background_loop(visible_startup);
                rt_startup.connect.start().await;

                // Automatic periodic update checks (Desktop + Android) for packaged builds when enabled.
                if !cfg!(debug_assertions) {
                    let rt_updates = Arc::clone(&rt_startup);
                    tauri::async_runtime::spawn(async move {
                        tokio::time::sleep(std::time::Duration::from_secs(8)).await;
                        loop {
                            if rt_updates.settings.get().prefs.check_updates {
                                let _ = rt_updates.updater.check().await;
                            }
                            tokio::time::sleep(std::time::Duration::from_secs(6 * 60 * 60)).await;
                        }
                    });
                }
            });

            spawn_event_forwarder(app_handle.clone(), Arc::clone(&runtime));
            spawn_updater_forwarder(Arc::clone(&runtime), updater_host);

            setup_deep_links(
                &app_handle,
                Arc::clone(&runtime),
                Arc::clone(&active_oauth_nonce),
            );

            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            {
                if let Err(err) = setup_tray(&app_handle, Arc::clone(&runtime)) {
                    tracing::warn!(error = %err, "failed to initialize system tray");
                }
                setup_global_shortcuts(&app_handle, Arc::clone(&runtime));
            }

            app.manage(AppState {
                #[cfg(not(any(target_os = "android", target_os = "ios")))]
                discord: discord::Presence::new(runtime.settings.read(|s| s.prefs.discord_presence)),
                runtime,
                diagnostics: Arc::clone(&setup_logger),
                window_visible,
                active_oauth_nonce,
                #[cfg(not(any(target_os = "android", target_os = "ios")))]
                browser_signin,
                #[cfg(target_os = "android")]
                android_bridge,
                #[cfg(target_os = "android")]
                android_audio: android_audio_handle,
            });

            Ok(())
        })
        .on_window_event(move |window, event| match event {
            tauri::WindowEvent::CloseRequested { api, .. } => {
                // Closing the sign-in window must destroy it so its waiting command can finish.
                if window.label() != "main" {
                    window_logger.log_session(
                        "window_close_requested",
                        &format!("label={} action=close_auxiliary", window.label()),
                    );
                    return;
                }
                if let Some(state) = window.try_state::<AppState>() {
                    #[cfg(not(any(target_os = "android", target_os = "ios")))]
                    if state.runtime.settings.get().prefs.close_to_tray {
                        window_logger.log_session(
                            "window_close_requested",
                            &format!("label={} action=hide_to_tray", window.label()),
                        );
                        api.prevent_close();
                        state.window_visible.store(false, Ordering::Relaxed);
                        let _ = window.hide();
                        return;
                    }
                    #[cfg(any(target_os = "android", target_os = "ios"))]
                    let _ = api;
                    window_logger.log_session(
                        "window_close_requested",
                        &format!("label={} action=exit", window.label()),
                    );
                    state.runtime.flush_all();
                }
            }
            tauri::WindowEvent::Destroyed => {
                window_logger.log_session("window_destroyed", &format!("label={}", window.label()));
            }
            _ => {}
        });

    match builder.build(tauri::generate_context!()) {
        Ok(app) => {
            app.run(move |app_handle, event| {
                match &event {
                    tauri::RunEvent::Ready => {
                        run_logger.log_session("run_event_ready", "event loop ready");
                    }
                    tauri::RunEvent::ExitRequested { code, .. } => {
                        run_logger
                            .log_session("run_event_exit_requested", &format!("code={code:?}"));
                    }
                    tauri::RunEvent::Exit => {
                        #[cfg(not(any(target_os = "android", target_os = "ios")))]
                        if let Some(state) = app_handle.try_state::<AppState>() {
                            state.discord.set_enabled(false);
                        }
                        run_logger.log_session("run_event_exit", "event loop exiting");
                    }
                    #[cfg(target_os = "macos")]
                    tauri::RunEvent::Reopen {
                        has_visible_windows: false,
                        ..
                    } => {
                        show_main_window(app_handle);
                    }
                    _ => {}
                }
                #[cfg(not(target_os = "macos"))]
                let _ = app_handle;
            });
        }
        Err(err) => {
            tracing::error!(error = %err, "Tauri application exited with an error");
            session_logger.log_crash_and_session("tauri_startup_error", &format!("{err}"));
        }
    }
}
