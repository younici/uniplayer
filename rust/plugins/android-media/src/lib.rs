//! Tauri v2 mobile plugin registering Kotlin `UniPlayerMediaPlugin` on Android.

#[cfg(target_os = "android")]
use tauri::Manager;
use tauri::{
    Runtime,
    plugin::{Builder, TauriPlugin},
};

#[cfg(target_os = "android")]
use tauri::plugin::PluginHandle;

/// Kotlin package and class registered via Tauri's Android plugin loader.
#[cfg(target_os = "android")]
pub const PLUGIN_PACKAGE: &str = "com.younici.uniplayer.media";
#[cfg(target_os = "android")]
pub const PLUGIN_CLASS: &str = "UniPlayerMediaPlugin";

/// Managed state wrapping the live Android [`PluginHandle`].
#[cfg(target_os = "android")]
pub struct AndroidMediaPluginHandle<R: Runtime>(pub PluginHandle<R>);

/// Initializes the `uniplayer-media` Tauri v2 plugin.
///
/// On Android, binds to `com.younici.uniplayer.media.UniPlayerMediaPlugin` and stores its
/// [`PluginHandle`] in Tauri app state so `uniplayer-tauri` can drive Media3/ExoPlayer,
/// Android Keystore, Custom Tabs, and SAF/MediaStore. On non-Android platforms this is a no-op.
pub fn init<R: Runtime>() -> TauriPlugin<R> {
    Builder::new("uniplayer-media")
        .setup(|app, api| {
            #[cfg(target_os = "android")]
            {
                let handle = api.register_android_plugin(PLUGIN_PACKAGE, PLUGIN_CLASS)?;
                app.manage(AndroidMediaPluginHandle(handle));
            }
            #[cfg(not(target_os = "android"))]
            {
                let _ = (app, api);
            }
            Ok(())
        })
        .build()
}
