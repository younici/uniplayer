//! Headless UniPlayer v4 runtime unifying all core services, stores, events, and IPC dispatch.
//!
//! Intentionally carries zero `tauri` dependency so desktop shells, Android JNI/UniFFI bindings,
//! future iOS hosts, and headless integration tests all drive the exact same runtime.

pub mod dispatch;
pub mod events;
pub mod offline;
pub mod runtime;
mod sync_adapter;
pub mod updater;

pub use events::{RuntimeEvent, channels as event_channels};
pub use offline::{OfflineDownloadContext, OfflineDownloadManager};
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

    struct OfflineFailingProvider;

    #[async_trait]
    impl uniplayer_core::MusicProvider for OfflineFailingProvider {
        async fn get_me(&self) -> Result<Option<uniplayer_types::User>, CoreError> {
            Err(CoreError::Offline("offline".into()))
        }
        async fn get_likes(
            &self,
            _cursor: Option<&str>,
        ) -> Result<uniplayer_types::Page<uniplayer_types::Track>, CoreError> {
            Err(CoreError::Offline("offline".into()))
        }
        async fn get_playlists(
            &self,
            _cursor: Option<&str>,
        ) -> Result<uniplayer_types::Page<uniplayer_types::Playlist>, CoreError> {
            Err(CoreError::Offline("offline".into()))
        }
        async fn get_playlist(&self, _id: &str) -> Result<uniplayer_types::Playlist, CoreError> {
            Err(CoreError::Offline("offline".into()))
        }
        async fn get_playlist_tracks(
            &self,
            _id: &str,
            _cursor: Option<&str>,
        ) -> Result<uniplayer_types::Page<uniplayer_types::Track>, CoreError> {
            Err(CoreError::Offline("offline".into()))
        }
        async fn get_user(&self, _id: u64) -> Result<uniplayer_types::User, CoreError> {
            Err(CoreError::Offline("offline".into()))
        }
        async fn get_user_likes(
            &self,
            _user_id: u64,
            _cursor: Option<&str>,
        ) -> Result<uniplayer_types::Page<uniplayer_types::Track>, CoreError> {
            Err(CoreError::Offline("offline".into()))
        }
        async fn get_user_tracks(
            &self,
            _user_id: u64,
            _cursor: Option<&str>,
        ) -> Result<uniplayer_types::Page<uniplayer_types::Track>, CoreError> {
            Err(CoreError::Offline("offline".into()))
        }
        async fn get_feed(
            &self,
            _cursor: Option<&str>,
        ) -> Result<uniplayer_types::Page<uniplayer_types::Track>, CoreError> {
            Err(CoreError::Offline("offline".into()))
        }
        async fn get_user_playlists(
            &self,
            _user_id: u64,
            _cursor: Option<&str>,
        ) -> Result<uniplayer_types::Page<uniplayer_types::Playlist>, CoreError> {
            Err(CoreError::Offline("offline".into()))
        }
        async fn get_followings(
            &self,
            _user_id: uniplayer_types::UserIdOrMe,
            _cursor: Option<&str>,
        ) -> Result<uniplayer_types::Page<uniplayer_types::User>, CoreError> {
            Err(CoreError::Offline("offline".into()))
        }
        async fn resolve(&self, _url: &str) -> Result<uniplayer_types::Resolved, CoreError> {
            Err(CoreError::Offline("offline".into()))
        }
        async fn get_tracks(&self, _ids: &[u64]) -> Result<Vec<uniplayer_types::Track>, CoreError> {
            Err(CoreError::Offline("offline".into()))
        }
        async fn get_source_ids(
            &self,
            _source: &uniplayer_types::QueueSource,
        ) -> Result<Vec<u64>, CoreError> {
            Err(CoreError::Offline("offline".into()))
        }
        async fn get_track_details(
            &self,
            _track_id: u64,
        ) -> Result<uniplayer_types::TrackDetails, CoreError> {
            Err(CoreError::Offline("offline".into()))
        }
        async fn get_alternatives(
            &self,
            _track_id: u64,
            _deep: bool,
        ) -> Result<Vec<uniplayer_types::Track>, CoreError> {
            Err(CoreError::Offline("offline".into()))
        }
        async fn get_related(
            &self,
            _track_id: u64,
        ) -> Result<Vec<uniplayer_types::Track>, CoreError> {
            Err(CoreError::Offline("offline".into()))
        }
        async fn search(
            &self,
            _query: &str,
            _kind: uniplayer_types::SearchKind,
            _cursor: Option<&str>,
        ) -> Result<uniplayer_core::SearchPage, CoreError> {
            Err(CoreError::Offline("offline".into()))
        }
        async fn search_suggestions(&self, _query: &str) -> Result<Vec<String>, CoreError> {
            Err(CoreError::Offline("offline".into()))
        }
        async fn get_stream_url(
            &self,
            _track_id: u64,
        ) -> Result<uniplayer_types::StreamInfo, CoreError> {
            Err(CoreError::Offline("offline".into()))
        }
        async fn get_waveform(&self, _url: &str) -> Result<Vec<f32>, CoreError> {
            Err(CoreError::Offline("offline".into()))
        }
        async fn get_liked_ids(&self, _refresh: bool) -> Result<Vec<u64>, CoreError> {
            Err(CoreError::Offline("offline".into()))
        }
        async fn like(&self, _track_id: u64) -> Result<(), CoreError> {
            Err(CoreError::Offline("offline".into()))
        }
        async fn unlike(&self, _track_id: u64) -> Result<(), CoreError> {
            Err(CoreError::Offline("offline".into()))
        }
    }

    #[tokio::test]
    async fn offline_ipc_channels_and_provider_fallbacks() {
        let dir = tempdir().unwrap();
        let host = Arc::new(TestHost::new(
            dir.path(),
            PlatformKind::MacOs,
            WebViewEngine::WkWebView,
        ));
        let vault = Arc::new(MemoryVault::new());
        let http = Arc::new(HttpClientFactory::new(None));
        let auth = Arc::new(AuthManager::new(vault.clone()));
        let rt = UniPlayerRuntime::new(RuntimeDeps {
            host,
            audio: Arc::new(NoopAudioBackend::new()),
            vault,
            updater: Arc::new(NoopUpdaterHost::new()),
            http,
            auth,
            base_provider: Arc::new(OfflineFailingProvider),
            web_provider: None,
            alternatives: None,
            config: RuntimeConfig::default(),
        });

        let mut events = rt.subscribe();
        let initial: uniplayer_types::OfflineOverview =
            serde_json::from_value(unwrap_ipc(rt.invoke("offline:list", vec![]).await)).unwrap();
        assert_eq!(initial, uniplayer_types::OfflineOverview::default());

        let user = uniplayer_types::UserRef {
            id: 1,
            username: "Artist".into(),
            permalink_url: "https://soundcloud.com/artist".into(),
        };
        let track = uniplayer_types::Track {
            id: 4242,
            title: "Cached Track".into(),
            artist: "Artist".into(),
            user: user.clone(),
            duration_ms: 120_000,
            artwork_url: None,
            waveform_url: None,
            permalink_url: "https://soundcloud.com/artist/cached-track".into(),
            playability: uniplayer_types::Playability::Ok,
            genre: None,
            tags: None,
            plays: None,
            likes: None,
        };
        let playlist = uniplayer_types::Playlist {
            id: "777".into(),
            title: "Offline Set".into(),
            user,
            artwork_url: None,
            track_count: 1,
            duration_ms: 120_000,
            permalink_url: "https://soundcloud.com/artist/sets/offline-set".into(),
            is_album: false,
            relation: None,
            release_date: None,
            genre: None,
        };

        let _ = rt
            .offline
            .upsert_playlist_start(playlist.clone(), vec![track.clone()]);
        std::fs::write(rt.offline.tracks_dir().join("4242.mp3"), b"mp3-bytes").unwrap();
        rt.offline
            .record_track_downloaded(4242, "4242.mp3".into(), "audio/mpeg".into(), 9);
        rt.offline.update_playlist_progress(
            "777",
            uniplayer_types::OfflinePlaylistState::Downloaded,
            1,
            0,
        );

        let stream: uniplayer_types::StreamInfo = serde_json::from_value(unwrap_ipc(
            rt.invoke("data:stream", vec![json!(4242)]).await,
        ))
        .unwrap();
        assert_eq!(
            stream.protocol,
            uniplayer_types::StreamProtocol::Progressive
        );
        assert!(stream.url.starts_with("file://"));

        let pl_val = unwrap_ipc(rt.invoke("data:playlist", vec![json!("777")]).await);
        assert_eq!(pl_val["title"], "Offline Set");

        let page_val = unwrap_ipc(
            rt.invoke(
                "data:playlistTracks",
                vec![json!("777"), serde_json::Value::Null],
            )
            .await,
        );
        assert_eq!(page_val["items"][0]["id"], 4242);
        assert!(page_val["next"].is_null());

        let ids_val = unwrap_ipc(
            rt.invoke(
                "data:sourceIds",
                vec![json!({ "kind": "playlist", "playlistId": "777", "cursor": null })],
            )
            .await,
        );
        assert_eq!(ids_val, json!([4242]));

        let tracks_val = unwrap_ipc(rt.invoke("data:tracks", vec![json!([4242])]).await);
        assert_eq!(tracks_val[0]["title"], "Cached Track");

        let after_remove: uniplayer_types::OfflineOverview = serde_json::from_value(unwrap_ipc(
            rt.invoke("offline:removePlaylist", vec![json!("777")])
                .await,
        ))
        .unwrap();
        assert!(after_remove.playlists.is_empty());
        assert!(after_remove.track_ids.is_empty());

        let ev = events.try_recv().unwrap();
        assert_eq!(ev.channel, event_channels::OFFLINE_CHANGED);

        let cleared: uniplayer_types::OfflineOverview =
            serde_json::from_value(unwrap_ipc(rt.invoke("offline:clearAll", vec![]).await))
                .unwrap();
        assert_eq!(cleared, uniplayer_types::OfflineOverview::default());

        rt.shutdown().await;
    }
}
