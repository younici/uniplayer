//! Thin Tauri v2 desktop and Android shell over `uniplayer-core` and `uniplayer-runtime`.

mod android_bridge;
mod platform;
mod updater;

use std::sync::Arc;

use tauri::{Emitter, Manager, Runtime};
use uniplayer_core::{AudioBackend, AudioEvent, PlatformHost};
use uniplayer_net::HttpClientFactory;
use uniplayer_runtime::events::channels;
use uniplayer_runtime::{RuntimeConfig, RuntimeDeps, UniPlayerRuntime};
use uniplayer_sc::{
    AlternativesCache, AuthManager, ClientId, ScHttp, WebSessionProvider, parse_friend_from_args,
    parse_token_from_args,
};
use uniplayer_store::{FileVault, PlaintextCipher, SecretVault};
use uniplayer_types::{AppErrorInfo, ErrorCode, IpcResult};

#[cfg(target_os = "android")]
use uniplayer_audio::{ExternalAudioBackend, ExternalAudioHandle};

#[cfg(not(any(target_os = "android", target_os = "ios")))]
use tauri::{
    menu::{MenuBuilder, MenuItemBuilder},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
};
#[cfg(not(any(target_os = "android", target_os = "ios")))]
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
    #[cfg(target_os = "android")]
    android_audio: Option<Arc<ExternalAudioHandle>>,
}

/// Forwards a renderer IPC invocation to [`UniPlayerRuntime`] using the shared `IpcResult` envelope.
#[tauri::command]
async fn sky_invoke(
    channel: String,
    args: Vec<serde_json::Value>,
    state: tauri::State<'_, AppState>,
) -> Result<IpcResult<serde_json::Value>, ()> {
    Ok(state.runtime.invoke(&channel, args).await)
}

/// Receives playback and remote-control events emitted by the Android Media3 / ExoPlayer plugin.
#[tauri::command]
fn android_audio_event(
    event: AudioEvent,
    state: tauri::State<'_, AppState>,
) -> IpcResult<()> {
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

/// Brings the main application window back to the foreground.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn show_main_window<R: Runtime>(app: &tauri::AppHandle<R>) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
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
        if let Err(err) = app.global_shortcut().on_shortcut(accelerator, move |_, _, ev| {
            if ev.state() == ShortcutState::Pressed {
                rt.emit_typed(channels::PLAYER_COMMAND, &cmd_name);
            }
        }) {
            tracing::warn!(shortcut = accelerator, error = %err, "failed to register global shortcut");
        }
    }
}

/// Registers the `uniplayer://` deep-link handler for OAuth callbacks and friend invite links.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn setup_deep_links<R: Runtime + 'static>(
    app: &tauri::AppHandle<R>,
    runtime: Arc<UniPlayerRuntime>,
) {
    let app_handle = app.clone();
    app.deep_link().on_open_url(move |event| {
        let args: Vec<String> = event.urls().into_iter().map(|u| u.to_string()).collect();
        if let Some(friend_code) = parse_friend_from_args(&args) {
            runtime.emit_typed(channels::SOCIAL_FRIEND_LINK, &friend_code);
            show_main_window(&app_handle);
        } else if let Some(token) = parse_token_from_args(&args) {
            let rt = Arc::clone(&runtime);
            let handle = app_handle.clone();
            tauri::async_runtime::spawn(async move {
                let _ = rt.auth.set_token(&token).await;
                show_main_window(&handle);
            });
        }
    });
}

/// Spawns a background task forwarding `UniPlayerRuntime` events to the WebView as `sky_event`.
fn spawn_event_forwarder<R: Runtime + 'static>(
    app: tauri::AppHandle<R>,
    runtime: Arc<UniPlayerRuntime>,
) {
    let mut rx = runtime.subscribe();
    tauri::async_runtime::spawn(async move {
        while let Ok(event) = rx.recv().await {
            if let Err(err) = app.emit("sky_event", &event) {
                tracing::warn!(error = %err, "failed to emit sky_event to webview");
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
        while let Ok(status) = rx.recv().await {
            runtime.emit_typed(channels::UPDATE_STATUS, &status);
        }
    });
}

/// Registers the Kotlin `UniPlayerMediaPlugin` on Android builds.
#[cfg(target_os = "android")]
fn register_android_media_plugin<R: Runtime + 'static>(
    builder: tauri::Builder<R>,
) -> tauri::Builder<R> {
    let plugin = tauri::plugin::Builder::<R>::new("uniplayer-media")
        .setup(|app, api| {
            let handle = api.register_android_plugin(
                android_bridge::ANDROID_PLUGIN_PACKAGE,
                android_bridge::ANDROID_PLUGIN_CLASS,
            )?;
            let bridge = Arc::new(android_bridge::AndroidMediaBridge::new(handle));
            app.manage(bridge);
            Ok(())
        })
        .build();
    builder.plugin(plugin)
}

/// Starts the Tauri v2 desktop or mobile application.
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let mut builder = tauri::Builder::default()
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_deep_link::init())
        .plugin(tauri_plugin_notification::init());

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

    #[cfg(target_os = "android")]
    {
        builder = register_android_media_plugin(builder);
    }

    builder = builder
        .invoke_handler(tauri::generate_handler![sky_invoke, android_audio_event])
        .setup(|app| {
            let app_handle = app.handle().clone();

            #[cfg(target_os = "android")]
            let android_bridge = app
                .try_state::<Arc<android_bridge::AndroidMediaBridge<tauri::Wry>>>()
                .map(|s| Arc::clone(s.inner()));

            let platform_host = Arc::new(TauriPlatformHost::new(
                app_handle.clone(),
                #[cfg(target_os = "android")]
                android_bridge.clone(),
            )?);

            let updater_host = Arc::new(TauriUpdaterHost::new(app_handle.clone()));

            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            let audio_backend: Arc<dyn AudioBackend> = Arc::new(DesktopAudioBackend::new()?);

            #[cfg(target_os = "android")]
            let (audio_backend, android_audio_handle): (
                Arc<dyn AudioBackend>,
                Option<Arc<ExternalAudioHandle>>,
            ) = {
                let (backend, handle) = ExternalAudioBackend::new("android-media3");
                let handle = Arc::new(handle);
                if let Some(bridge) = android_bridge {
                    bridge.spawn_command_pump(Arc::clone(&handle));
                }
                (Arc::new(backend), Some(handle))
            };

            #[cfg(target_os = "ios")]
            let audio_backend: Arc<dyn AudioBackend> =
                Arc::new(uniplayer_core::NoopAudioBackend::new());

            let data_dir = platform_host.paths().data_dir.clone();

            #[cfg(target_os = "android")]
            let vault: Arc<dyn SecretVault> = match &android_bridge {
                Some(bridge) => Arc::new(android_bridge::AndroidKeystoreVault::new(Arc::clone(
                    bridge,
                ))),
                None => Arc::new(FileVault::new(
                    data_dir.join("secrets.json"),
                    PlaintextCipher,
                )),
            };

            #[cfg(not(target_os = "android"))]
            let vault: Arc<dyn SecretVault> = Arc::new(FileVault::new(
                data_dir.join("secrets.json"),
                PlaintextCipher,
            ));

            let http = Arc::new(HttpClientFactory::new(None));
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
                    packaged: !cfg!(debug_assertions),
                    ..RuntimeConfig::default()
                },
            });

            let rt_bridges = Arc::clone(&runtime);
            tauri::async_runtime::spawn(async move {
                rt_bridges.start_event_bridges().await;
            });

            spawn_event_forwarder(app_handle.clone(), Arc::clone(&runtime));
            spawn_updater_forwarder(Arc::clone(&runtime), updater_host);

            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            {
                if let Err(err) = setup_tray(&app_handle, Arc::clone(&runtime)) {
                    tracing::warn!(error = %err, "failed to initialize system tray");
                }
                setup_global_shortcuts(&app_handle, Arc::clone(&runtime));
                setup_deep_links(&app_handle, Arc::clone(&runtime));
            }

            app.manage(AppState {
                runtime,
                #[cfg(target_os = "android")]
                android_audio: android_audio_handle,
            });

            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { .. } = event {
                if let Some(state) = window.try_state::<AppState>() {
                    state.runtime.flush_all();
                }
            }
        });

    if let Err(err) = builder.run(tauri::generate_context!()) {
        tracing::error!(error = %err, "Tauri application exited with an error");
    }
}
