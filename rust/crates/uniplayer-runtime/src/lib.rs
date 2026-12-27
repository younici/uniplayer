//! Headless UniPlayer v4 runtime unifying all core services, stores, events, and IPC dispatch.
//!
//! Intentionally carries zero `tauri` dependency so desktop shells, Android JNI/UniFFI bindings,
//! future iOS hosts, and headless integration tests all drive the exact same runtime.

pub mod dispatch;
pub mod events;
pub mod runtime;
mod sync_adapter;
pub mod updater;

pub use events::{RuntimeEvent, channels as event_channels};
pub use runtime::{
    DynProvider, LayeredProvider, RUNTIME_EVENT_CAPACITY, RuntimeConfig, RuntimeDeps,
    UniPlayerRuntime,
};
pub use updater::{NoopUpdaterHost, UpdaterHost};

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use std::sync::{Arc, Mutex};

    use async_trait::async_trait;
    use serde_json::json;
    use tempfile::tempdir;
    use uniplayer_core::{
        AudioCommand, CoreError, NoopAudioBackend, PlatformCapabilities, PlatformHost,
        PlatformKind, PlatformPaths, WebViewEngine,
    };
    use uniplayer_net::HttpClientFactory;
    use uniplayer_sc::{AuthManager, DemoProvider};
    use uniplayer_store::MemoryVault;
    use uniplayer_types::{IpcResult, UpdateStatus};

    use super::*;

    struct TestHost {
        platform: PlatformKind,
        webview: WebViewEngine,
        paths: PlatformPaths,
        clipboard: Mutex<String>,
    }

    impl TestHost {
        fn new(root: &std::path::Path, platform: PlatformKind, webview: WebViewEngine) -> Self {
            Self {
                platform,
                webview,
                paths: PlatformPaths {
                    data_dir: root.join("data"),
                    cache_dir: root.join("cache"),
                    logs_dir: root.join("logs"),
                },
                clipboard: Mutex::new(String::new()),
            }
        }
    }

    #[async_trait]
    impl PlatformHost for TestHost {
        fn platform(&self) -> PlatformKind {
            self.platform
        }

        fn capabilities(&self) -> PlatformCapabilities {
            PlatformCapabilities::for_target(self.platform, self.webview)
        }

        fn paths(&self) -> &PlatformPaths {
            &self.paths
        }

        async fn open_external_url(&self, _url: &str) -> Result<(), CoreError> {
            Ok(())
        }

        async fn open_oauth_url(&self, _url: &str) -> Result<(), CoreError> {
            Ok(())
        }

        async fn clipboard_read(&self) -> Result<String, CoreError> {
            Ok(self.clipboard.lock().unwrap().clone())
        }

        async fn clipboard_write(&self, text: &str) -> Result<(), CoreError> {
            *self.clipboard.lock().unwrap() = text.to_string();
            Ok(())
        }
    }

    fn make_runtime(
        dir: &std::path::Path,
        platform: PlatformKind,
        webview: WebViewEngine,
    ) -> Arc<UniPlayerRuntime> {
        let host = Arc::new(TestHost::new(dir, platform, webview));
        let audio = Arc::new(NoopAudioBackend::new());
        let vault = Arc::new(MemoryVault::new());
        let updater = Arc::new(NoopUpdaterHost::new());
        let http = Arc::new(HttpClientFactory::new(None));
        let auth = Arc::new(AuthManager::new(vault.clone()));
        let base_provider = Arc::new(DemoProvider::new());

        UniPlayerRuntime::new(RuntimeDeps {
            host,
            audio,
            vault,
            updater,
            http,
            auth,
            base_provider,
            web_provider: None,
            alternatives: None,
            config: RuntimeConfig {
                app_version: "4.0.0-test".to_string(),
                server_base: None,
                device_name: "TestDevice".to_string(),
                portable: false,
                packaged: false,
                memory_saver: false,
            },
        })
    }

    fn unwrap_ipc(res: IpcResult<serde_json::Value>) -> serde_json::Value {
        match res {
            IpcResult::Ok(v) => v,
            IpcResult::Err(err) => panic!("unexpected IPC error: {err}"),
        }
    }

    #[tokio::test]
    async fn runtime_dispatches_core_channels_cleanly() {
        let dir = tempdir().unwrap();
        let rt = make_runtime(dir.path(), PlatformKind::MacOs, WebViewEngine::WkWebView);
        let mut events = rt.subscribe();

        let info = unwrap_ipc(rt.invoke("app:info", vec![]).await);
        assert_eq!(info["version"], "4.0.0-test");
        assert_eq!(info["builtinProxy"], false);

        let caps = unwrap_ipc(rt.invoke("app:capabilities", vec![]).await);
        assert_eq!(caps["autoLiteUi"], false);
        assert_eq!(caps["supportsTray"], true);

        let state = unwrap_ipc(rt.invoke("store:get", vec![]).await);
        assert_eq!(state["prefs"]["look"]["lite"], false);

        let feed = unwrap_ipc(rt.invoke("data:feed", vec![serde_json::Value::Null]).await);
        assert!(
            feed["items"]
                .as_array()
                .is_some_and(|items| !items.is_empty())
        );

        let cmd_json = serde_json::to_value(AudioCommand::Play).unwrap();
        let audio_res = unwrap_ipc(rt.invoke("audio:command", vec![cmd_json]).await);
        assert!(audio_res.is_null());

        let update_val = unwrap_ipc(rt.invoke("update:installNow", vec![]).await);
        let status: UpdateStatus = serde_json::from_value(update_val).unwrap();
        assert_eq!(status, UpdateStatus::None);

        let first_ev = events.try_recv().unwrap();
        assert_eq!(first_ev.channel, event_channels::UPDATE_STATUS);

        // Whisper lyrics sync must short-circuit to null when disabled.
        let sync_res = unwrap_ipc(
            rt.invoke("lyricsSync:run", vec![json!({}), json!([])])
                .await,
        );
        assert!(sync_res.is_null());

        // connect:transfer accepts both legacy 1-arg and new 2-arg (target + playback) shapes.
        assert!(matches!(
            rt.invoke("connect:transfer", vec![json!(null)]).await,
            IpcResult::Err(_)
        ));
        let playback_arg = json!({
            "track": null,
            "queue": [],
            "index": -1,
            "position": 10.0,
            "playing": true,
            "volume": 0.8,
            "muted": false,
            "shuffle": false,
            "repeat": "off",
            "at": 1700000000000_u64
        });
        match rt
            .invoke("connect:transfer", vec![json!(42), playback_arg])
            .await
        {
            IpcResult::Err(err) => assert_eq!(err.code, uniplayer_types::ErrorCode::Unavailable),
            IpcResult::Ok(_) => panic!("expected Unavailable without configured server"),
        }

        rt.shutdown().await;
    }

    #[tokio::test]
    async fn auto_lite_ui_enables_lite_mode_unless_explicitly_disabled() {
        let dir = tempdir().unwrap();
        let rt = make_runtime(
            dir.path(),
            PlatformKind::Android,
            WebViewEngine::AndroidWebView,
        );
        let state = unwrap_ipc(rt.invoke("store:get", vec![]).await);
        assert_eq!(state["prefs"]["look"]["lite"], true);

        // Explicitly disable lite mode and flush to disk.
        let _ = unwrap_ipc(
            rt.invoke(
                "store:set",
                vec![json!({ "prefs": { "look": { "lite": false } } })],
            )
            .await,
        );
        rt.flush_all();

        // Reloading on Android must respect the user's explicit lite=false preference.
        let reloaded = make_runtime(
            dir.path(),
            PlatformKind::Android,
            WebViewEngine::AndroidWebView,
        );
        let reloaded_state = unwrap_ipc(reloaded.invoke("store:get", vec![]).await);
        assert_eq!(reloaded_state["prefs"]["look"]["lite"], false);
        reloaded.shutdown().await;
        rt.shutdown().await;
    }
}
