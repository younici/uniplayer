//! Rust-to-Kotlin bridge for the AndroidX Media3 / ExoPlayer, Keystore, Custom Tabs, and MediaStore plugin.

#[cfg(target_os = "android")]
use serde::{Deserialize, Serialize};
#[cfg(target_os = "android")]
use tauri::{
    Runtime,
    ipc::{Channel, InvokeResponseBody},
    plugin::PluginHandle,
};
#[cfg(target_os = "android")]
use uniplayer_audio::ExternalAudioHandle;
#[cfg(target_os = "android")]
use uniplayer_core::{AudioCommand, AudioEvent, AudioTrackMeta, CoreError};
#[cfg(target_os = "android")]
use uniplayer_types::{NormalizeLevel, StreamProtocol};

/// Package and class name for the Kotlin Tauri plugin in `rust/plugins/android-media/`.
#[cfg(target_os = "android")]
pub const ANDROID_PLUGIN_PACKAGE: &str = "com.younici.uniplayer.media";
#[cfg(target_os = "android")]
pub const ANDROID_PLUGIN_CLASS: &str = "UniPlayerMediaPlugin";

/// Handle wrapping the Tauri v2 Android `UniPlayerMediaPlugin` instance.
#[cfg(target_os = "android")]
pub struct AndroidMediaBridge<R: Runtime> {
    plugin: PluginHandle<R>,
}

#[cfg(target_os = "android")]
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct OpenCustomTabArgs<'a> {
    url: &'a str,
}

#[cfg(target_os = "android")]
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct OpenSoundCloudSignInArgs<'a> {
    prev_token: Option<&'a str>,
    clear_existing: bool,
}

#[cfg(target_os = "android")]
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenSoundCloudSignInResponse {
    token: Option<String>,
}

#[cfg(target_os = "android")]
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct KeystoreKeyArgs<'a> {
    key: &'a str,
}

#[cfg(target_os = "android")]
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct KeystoreSetArgs<'a> {
    key: &'a str,
    value: &'a str,
}

#[cfg(target_os = "android")]
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct KeystoreGetResponse {
    value: Option<String>,
}

#[cfg(target_os = "android")]
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct KeystoreKeysResponse {
    keys: Vec<String>,
}

#[cfg(target_os = "android")]
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct LoadArgs<'a> {
    url: &'a str,
    protocol: StreamProtocol,
    start_at_sec: f64,
    autoplay: bool,
    meta: &'a AudioTrackMeta,
}

#[cfg(target_os = "android")]
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SeekArgs {
    position_sec: f64,
}

#[cfg(target_os = "android")]
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct VolumeArgs {
    volume: f32,
}

#[cfg(target_os = "android")]
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct MutedArgs {
    muted: bool,
}

#[cfg(target_os = "android")]
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct NormalizationArgs {
    enabled: bool,
    level: NormalizeLevel,
}

#[cfg(target_os = "android")]
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct EqArgs {
    enabled: bool,
    gains: Vec<f32>,
}

#[cfg(target_os = "android")]
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct CrossfadeArgs {
    seconds: f32,
}

#[cfg(target_os = "android")]
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct PrefetchArgs<'a> {
    url: &'a str,
    protocol: StreamProtocol,
    meta: Option<&'a AudioTrackMeta>,
    #[serde(skip_serializing_if = "Option::is_none")]
    transition_id: Option<u64>,
}

#[cfg(target_os = "android")]
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct UpdateMetadataArgs<'a> {
    meta: &'a AudioTrackMeta,
}

#[cfg(target_os = "android")]
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AndroidAudioFile {
    /// Content URI granted via SAF / MediaStore.
    pub uri: String,
    /// Display file name returned by the content resolver.
    pub name: String,
    /// Optional file size in bytes.
    pub size: Option<u64>,
}

#[cfg(target_os = "android")]
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PickLocalAudioResponse {
    files: Vec<AndroidAudioFile>,
}

#[cfg(target_os = "android")]
#[derive(Serialize)]
struct RegisterListenerArgs<'a> {
    event: &'a str,
    handler: Channel,
}

#[cfg(target_os = "android")]
#[derive(Debug, Deserialize)]
struct AudioEventEnvelope {
    event: AudioEvent,
}

#[cfg(target_os = "android")]
impl<R: Runtime + 'static> AndroidMediaBridge<R> {
    /// Wraps an already-registered Tauri Android [`PluginHandle`].
    #[must_use]
    pub fn new(plugin: PluginHandle<R>) -> Self {
        Self { plugin }
    }

    /// Reads the current item and clock from Media3 on its application thread.
    pub async fn playback_position(&self) -> Result<serde_json::Value, CoreError> {
        self.plugin
            .run_mobile_plugin_async("playbackPosition", serde_json::json!({}))
            .await
            .map_err(|err| CoreError::Unavailable(format!("Android playback position: {err}")))
    }

    /// Forwards a single [`AudioCommand`] from `uniplayer-core` to the matching `UniPlayerMediaPlugin` method.
    pub fn dispatch_command(&self, command: AudioCommand) -> Result<(), CoreError> {
        let map_err = |err: tauri::plugin::mobile::PluginInvokeError| {
            CoreError::Unavailable(format!("android media command failed: {err}"))
        };
        match command {
            AudioCommand::Load {
                url,
                protocol,
                start_at_sec,
                autoplay,
                meta,
            } => self
                .plugin
                .run_mobile_plugin::<serde_json::Value>(
                    "load",
                    LoadArgs {
                        url: &url,
                        protocol,
                        start_at_sec,
                        autoplay,
                        meta: &meta,
                    },
                )
                .map(|_| ())
                .map_err(map_err),
            AudioCommand::Play => self
                .plugin
                .run_mobile_plugin::<serde_json::Value>("play", serde_json::json!({}))
                .map(|_| ())
                .map_err(map_err),
            AudioCommand::Pause => self
                .plugin
                .run_mobile_plugin::<serde_json::Value>("pause", serde_json::json!({}))
                .map(|_| ())
                .map_err(map_err),
            AudioCommand::Stop => self
                .plugin
                .run_mobile_plugin::<serde_json::Value>("stop", serde_json::json!({}))
                .map(|_| ())
                .map_err(map_err),
            AudioCommand::Seek { position_sec } => self
                .plugin
                .run_mobile_plugin::<serde_json::Value>("seek", SeekArgs { position_sec })
                .map(|_| ())
                .map_err(map_err),
            AudioCommand::SetVolume { volume } => self
                .plugin
                .run_mobile_plugin::<serde_json::Value>("setVolume", VolumeArgs { volume })
                .map(|_| ())
                .map_err(map_err),
            AudioCommand::SetMuted { muted } => self
                .plugin
                .run_mobile_plugin::<serde_json::Value>("setMuted", MutedArgs { muted })
                .map(|_| ())
                .map_err(map_err),
            AudioCommand::SetGain { volume, muted, .. } => {
                self.plugin
                    .run_mobile_plugin::<serde_json::Value>("setVolume", VolumeArgs { volume })
                    .map(|_| ())
                    .map_err(map_err)?;
                self.plugin
                    .run_mobile_plugin::<serde_json::Value>("setMuted", MutedArgs { muted })
                    .map(|_| ())
                    .map_err(map_err)
            }
            AudioCommand::SetNormalization { enabled, level } => self
                .plugin
                .run_mobile_plugin::<serde_json::Value>(
                    "setNormalization",
                    NormalizationArgs { enabled, level },
                )
                .map(|_| ())
                .map_err(map_err),
            AudioCommand::UpdateMetadata(meta) => self
                .plugin
                .run_mobile_plugin::<serde_json::Value>(
                    "updateMetadata",
                    UpdateMetadataArgs { meta: &meta },
                )
                .map(|_| ())
                .map_err(map_err),
            AudioCommand::SetEq { enabled, gains } => self
                .plugin
                .run_mobile_plugin::<serde_json::Value>(
                    "setEq",
                    EqArgs {
                        enabled,
                        gains: gains.to_vec(),
                    },
                )
                .map(|_| ())
                .map_err(map_err),
            AudioCommand::Prefetch {
                url,
                protocol,
                meta,
                transition_id,
            } => self
                .plugin
                .run_mobile_plugin::<serde_json::Value>(
                    "prefetch",
                    PrefetchArgs {
                        url: &url,
                        protocol,
                        meta: meta.as_ref(),
                        transition_id,
                    },
                )
                .map(|_| ())
                .map_err(map_err),
            AudioCommand::SetCrossfade { seconds } => self
                .plugin
                .run_mobile_plugin::<serde_json::Value>("setCrossfade", CrossfadeArgs { seconds })
                .map(|_| ())
                .map_err(map_err),
            // Desktop audio device routing is not applicable on Android Media3.
            AudioCommand::SetOutputDevice { .. } => Ok(()),
        }
    }

    /// Opens an OAuth authorization URL in Android Custom Tabs.
    pub fn open_custom_tab(&self, url: &str) -> Result<(), CoreError> {
        self.plugin
            .run_mobile_plugin::<serde_json::Value>("openCustomTab", OpenCustomTabArgs { url })
            .map(|_| ())
            .map_err(|err| CoreError::Other(format!("failed to open Custom Tab: {err}")))
    }

    /// Launches the dedicated Android WebView SoundCloud sign-in activity and returns the captured
    /// `oauth_token` cookie, or `Ok(None)` when the user cancels.
    pub fn open_soundcloud_sign_in(
        &self,
        prev_token: Option<&str>,
        clear_existing: bool,
    ) -> Result<Option<String>, CoreError> {
        let resp = self
            .plugin
            .run_mobile_plugin::<OpenSoundCloudSignInResponse>(
                "openSoundCloudSignIn",
                OpenSoundCloudSignInArgs {
                    prev_token,
                    clear_existing,
                },
            )
            .map_err(|err| CoreError::Other(format!("failed to open SoundCloud sign-in: {err}")))?;
        Ok(resp.token)
    }

    /// Reads an encrypted secret from Android `EncryptedSharedPreferences`.
    pub fn keystore_get(&self, key: &str) -> Result<Option<String>, CoreError> {
        let resp = self
            .plugin
            .run_mobile_plugin::<KeystoreGetResponse>("keystoreGet", KeystoreKeyArgs { key })
            .map_err(|err| CoreError::Other(format!("android keystore get failed: {err}")))?;
        Ok(resp.value)
    }

    /// Writes an encrypted secret to Android `EncryptedSharedPreferences`.
    pub fn keystore_set(&self, key: &str, value: &str) -> Result<(), CoreError> {
        self.plugin
            .run_mobile_plugin::<serde_json::Value>("keystoreSet", KeystoreSetArgs { key, value })
            .map(|_| ())
            .map_err(|err| CoreError::Other(format!("android keystore set failed: {err}")))
    }

    /// Removes an encrypted secret from Android `EncryptedSharedPreferences`.
    pub fn keystore_delete(&self, key: &str) -> Result<(), CoreError> {
        self.plugin
            .run_mobile_plugin::<serde_json::Value>("keystoreDelete", KeystoreKeyArgs { key })
            .map(|_| ())
            .map_err(|err| CoreError::Other(format!("android keystore delete failed: {err}")))
    }

    /// Lists all keys stored in Android `EncryptedSharedPreferences`.
    pub fn keystore_keys(&self) -> Result<Vec<String>, CoreError> {
        let resp = self
            .plugin
            .run_mobile_plugin::<KeystoreKeysResponse>("keystoreKeys", serde_json::json!({}))
            .map_err(|err| CoreError::Other(format!("android keystore keys failed: {err}")))?;
        Ok(resp.keys)
    }

    /// Opens the SAF / MediaStore audio picker and returns selected audio URIs.
    pub fn pick_local_audio(&self) -> Result<Vec<AndroidAudioFile>, CoreError> {
        let resp = self
            .plugin
            .run_mobile_plugin::<PickLocalAudioResponse>("pickLocalAudio", serde_json::json!({}))
            .map_err(|err| CoreError::Other(format!("android audio picker failed: {err}")))?;
        Ok(resp.files)
    }

    /// Registers a direct Tauri [`Channel`] listener on `UniPlayerMediaPlugin`'s `"audioEvent"`
    /// stream so Media3 playback and lockscreen remote events reach Rust even while backgrounded.
    pub fn register_audio_event_channel(
        &self,
        handle: std::sync::Arc<ExternalAudioHandle>,
    ) -> Result<(), CoreError> {
        let channel = Channel::new(move |body| {
            if let InvokeResponseBody::Json(payload) = body {
                match serde_json::from_str::<AudioEventEnvelope>(&payload) {
                    Ok(envelope) => {
                        handle.emit_event(envelope.event);
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "ignored unparseable Android audioEvent payload");
                    }
                }
            }
            Ok(())
        });

        self.plugin
            .run_mobile_plugin::<serde_json::Value>(
                "registerListener",
                RegisterListenerArgs {
                    event: "audioEvent",
                    handler: channel,
                },
            )
            .map(|_| ())
            .map_err(|err| {
                CoreError::Other(format!(
                    "failed to register Android audioEvent channel listener: {err}"
                ))
            })
    }

    /// Spawns a background task draining commands from [`ExternalAudioHandle`] into Media3.
    pub fn spawn_command_pump(
        self: std::sync::Arc<Self>,
        handle: std::sync::Arc<ExternalAudioHandle>,
    ) {
        tauri::async_runtime::spawn(async move {
            while let Some(cmd) = handle.recv_command().await {
                if let Err(err) = self.dispatch_command(cmd) {
                    tracing::warn!(error = %err, "failed to dispatch audio command to Android Media3");
                }
            }
        });
    }
}

/// [`uniplayer_store::SecretVault`] backed by Android `EncryptedSharedPreferences` (AES-256-GCM).
#[cfg(target_os = "android")]
pub struct AndroidKeystoreVault<R: Runtime> {
    bridge: std::sync::Arc<AndroidMediaBridge<R>>,
}

#[cfg(target_os = "android")]
impl<R: Runtime + 'static> AndroidKeystoreVault<R> {
    /// Creates a new vault delegating secret persistence to [`AndroidMediaBridge`].
    #[must_use]
    pub fn new(bridge: std::sync::Arc<AndroidMediaBridge<R>>) -> Self {
        Self { bridge }
    }
}

#[cfg(target_os = "android")]
#[async_trait::async_trait]
impl<R: Runtime + 'static> uniplayer_store::SecretVault for AndroidKeystoreVault<R> {
    async fn get(&self, key: &str) -> Result<Option<String>, uniplayer_store::StoreError> {
        self.bridge
            .keystore_get(key)
            .map_err(|err| uniplayer_store::StoreError::Vault(err.to_string()))
    }

    async fn set(&self, key: &str, value: &str) -> Result<(), uniplayer_store::StoreError> {
        self.bridge
            .keystore_set(key, value)
            .map_err(|err| uniplayer_store::StoreError::Vault(err.to_string()))
    }

    async fn delete(&self, key: &str) -> Result<(), uniplayer_store::StoreError> {
        self.bridge
            .keystore_delete(key)
            .map_err(|err| uniplayer_store::StoreError::Vault(err.to_string()))
    }

    async fn keys(&self) -> Result<Vec<String>, uniplayer_store::StoreError> {
        self.bridge
            .keystore_keys()
            .map_err(|err| uniplayer_store::StoreError::Vault(err.to_string()))
    }
}
