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
        opened_paths: Mutex<Vec<std::path::PathBuf>>,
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
                opened_paths: Mutex::new(Vec::new()),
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

        async fn open_path(&self, path: &std::path::Path) -> Result<(), CoreError> {
            self.opened_paths.lock().unwrap().push(path.to_path_buf());
            Ok(())
        }
    }

    fn make_runtime(
        dir: &std::path::Path,
        platform: PlatformKind,
        webview: WebViewEngine,
    ) -> Arc<UniPlayerRuntime> {
        make_runtime_with_provider(dir, platform, webview, Arc::new(DemoProvider::new()))
    }

    fn make_runtime_with_provider(
        dir: &std::path::Path,
        platform: PlatformKind,
        webview: WebViewEngine,
        base_provider: Arc<dyn uniplayer_core::MusicProvider>,
    ) -> Arc<UniPlayerRuntime> {
        let host = Arc::new(TestHost::new(dir, platform, webview));
        let audio = Arc::new(NoopAudioBackend::new());
        let vault = Arc::new(MemoryVault::new());
        let updater = Arc::new(NoopUpdaterHost::new());
        let http = Arc::new(HttpClientFactory::new(None));
        let auth = Arc::new(AuthManager::new(vault.clone()));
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

    #[derive(Default)]
    struct LibraryTestProvider {
        track_batches: Option<Mutex<Vec<usize>>>,
        playlists: Option<Vec<uniplayer_types::Page<uniplayer_types::Playlist>>>,
    }

    #[async_trait]
    impl uniplayer_core::MusicProvider for LibraryTestProvider {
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
            cursor: Option<&str>,
        ) -> Result<uniplayer_types::Page<uniplayer_types::Playlist>, CoreError> {
            let Some(pages) = &self.playlists else {
                return Err(CoreError::Offline("offline".into()));
            };
            let index = match cursor {
                None => 0,
                Some("remote-page-2") => 1,
                Some(_) => unreachable!("unexpected playlist cursor"),
            };
            pages
                .get(index)
                .cloned()
                .ok_or_else(|| CoreError::Unauthorized("signed out".into()))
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
        async fn get_tracks(&self, ids: &[u64]) -> Result<Vec<uniplayer_types::Track>, CoreError> {
            let Some(batches) = &self.track_batches else {
                return Err(CoreError::Offline("offline".into()));
            };
            batches.lock().unwrap().push(ids.len());
            // Match the production limit and only return tracks that have metadata.
            Ok(ids
                .iter()
                .take(200)
                .copied()
                .filter(|id| (1..=1000).contains(id))
                .map(|id| uniplayer_types::Track {
                    id,
                    title: format!("Track {id}"),
                    artist: "Artist".into(),
                    user: uniplayer_types::UserRef {
                        id: 1,
                        username: "Artist".into(),
                        permalink_url: String::new(),
                    },
                    duration_ms: 1000,
                    artwork_url: None,
                    waveform_url: None,
                    permalink_url: String::new(),
                    playability: uniplayer_types::Playability::Ok,
                    genre: None,
                    tags: None,
                    plays: None,
                    likes: None,
                })
                .collect())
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
    async fn creates_full_playlists_with_ordered_provider_batches() {
        let dir = tempdir().unwrap();
        let provider = Arc::new(LibraryTestProvider {
            track_batches: Some(Mutex::default()),
            ..LibraryTestProvider::default()
        });
        let rt = make_runtime_with_provider(
            dir.path(),
            PlatformKind::MacOs,
            WebViewEngine::WkWebView,
            provider.clone(),
        );
        for count in [199_u64, 200, 201, 500, 1000] {
            let ids: Vec<_> = (1..=count).rev().collect();
            let mut saved = 0;
            for part in ids.chunks(500) {
                let playlist: uniplayer_types::Playlist = serde_json::from_value(unwrap_ipc(
                    rt.invoke("data:createPlaylist", vec![json!("Playlist"), json!(part)])
                        .await,
                ))
                .unwrap();
                assert_eq!(rt.local_playlists.track_ids(&playlist.id).unwrap(), part);
                saved += playlist.track_count;
            }
            assert_eq!(saved, count);
        }
        let batches = provider
            .track_batches
            .as_ref()
            .unwrap()
            .lock()
            .unwrap()
            .clone();
        assert_eq!(
            batches,
            [
                199, 200, 200, 1, 200, 200, 100, 200, 200, 100, 200, 200, 100
            ]
        );

        let ids: Vec<_> = (1..=1000).collect();
        assert!(matches!(
            rt.invoke("data:createPlaylist", vec![json!("Too large"), json!(ids)])
                .await,
            IpcResult::Err(err) if err.code == uniplayer_types::ErrorCode::Unknown
        ));

        let playlist: uniplayer_types::Playlist = serde_json::from_value(unwrap_ipc(
            rt.invoke(
                "data:createPlaylist",
                vec![json!("Missing metadata"), json!([2, 1001, 1, 2])],
            )
            .await,
        ))
        .unwrap();
        assert_eq!(playlist.track_count, 2);
        assert_eq!(rt.local_playlists.track_ids(&playlist.id).unwrap(), [2, 1]);
        let before = rt.local_playlists.list().len();
        assert!(matches!(
            rt.invoke("data:createPlaylist", vec![json!("No metadata"), json!([1001])])
                .await,
            IpcResult::Err(err) if err.code == uniplayer_types::ErrorCode::NotFound
        ));
        assert_eq!(rt.local_playlists.list().len(), before);
        rt.shutdown().await;
    }

    #[tokio::test]
    async fn library_pages_merge_local_and_remote_playlists() {
        use uniplayer_types::{Page, Playlist, PlaylistRelation, UserRef};

        let dir = tempdir().unwrap();
        let remote_playlist = |id: &str| Playlist {
            id: id.into(),
            title: id.into(),
            user: UserRef {
                id: 1,
                username: "Artist".into(),
                permalink_url: String::new(),
            },
            artwork_url: None,
            track_count: 1,
            duration_ms: 1000,
            permalink_url: String::new(),
            is_album: false,
            relation: Some(PlaylistRelation::Liked),
            release_date: None,
            genre: None,
        };
        let provider = Arc::new(LibraryTestProvider {
            playlists: Some(vec![
                Page {
                    items: vec![
                        remote_playlist("saved"),
                        remote_playlist("hidden"),
                        remote_playlist("first"),
                    ],
                    next: Some("remote-page-2".into()),
                },
                Page {
                    items: vec![
                        remote_playlist("hidden"),
                        remote_playlist("second"),
                        remote_playlist("saved"),
                    ],
                    next: None,
                },
            ]),
            ..LibraryTestProvider::default()
        });
        let rt = make_runtime_with_provider(
            dir.path(),
            PlatformKind::MacOs,
            WebViewEngine::WkWebView,
            provider,
        );
        let local = rt.local_playlists.create("Local", &[]);
        rt.local_likes
            .set_playlist_saved("saved", Some(remote_playlist("saved")));
        rt.local_likes.set_playlist_saved("hidden", None);

        let first: Page<Playlist> = serde_json::from_value(unwrap_ipc(
            rt.invoke("data:playlists", vec![json!(null)]).await,
        ))
        .unwrap();
        let first_ids: Vec<_> = first
            .items
            .iter()
            .map(|playlist| playlist.id.as_str())
            .collect();
        assert_eq!(first_ids, [local.id.as_str(), "saved", "first"]);
        assert_eq!(first.next.as_deref(), Some("remote-page-2"));
        let second: Page<Playlist> = serde_json::from_value(unwrap_ipc(
            rt.invoke("data:playlists", vec![json!(first.next)]).await,
        ))
        .unwrap();
        assert_eq!(second.items, [remote_playlist("second")]);
        assert!(second.next.is_none());
        rt.shutdown().await;

        let offline = make_runtime_with_provider(
            dir.path(),
            PlatformKind::MacOs,
            WebViewEngine::WkWebView,
            Arc::new(LibraryTestProvider::default()),
        );
        let page: Page<Playlist> = serde_json::from_value(unwrap_ipc(
            offline.invoke("data:playlists", vec![json!(null)]).await,
        ))
        .unwrap();
        assert_eq!(page.items, first.items[..2]);
        assert!(page.next.is_none());
        offline.shutdown().await;

        let signed_out = make_runtime_with_provider(
            dir.path(),
            PlatformKind::MacOs,
            WebViewEngine::WkWebView,
            Arc::new(LibraryTestProvider {
                playlists: Some(Vec::new()),
                ..LibraryTestProvider::default()
            }),
        );
        let page: Page<Playlist> = serde_json::from_value(unwrap_ipc(
            signed_out.invoke("data:playlists", vec![json!(null)]).await,
        ))
        .unwrap();
        assert_eq!(page.items, first.items[..2]);
        assert!(page.next.is_none());
        signed_out.shutdown().await;
    }

    #[tokio::test]
    async fn offline_ipc_channels_and_provider_fallbacks() {
        let dir = tempdir().unwrap();
        let rt = make_runtime_with_provider(
            dir.path(),
            PlatformKind::MacOs,
            WebViewEngine::WkWebView,
            Arc::new(LibraryTestProvider::default()),
        );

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
            artwork_url: Some("https://i1.sndcdn.com/fixture-large.jpg".into()),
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
        let original = "https://i1.sndcdn.com/fixture-large.jpg";
        let missing = unwrap_ipc(rt.invoke("offline:covers", vec![]).await);
        assert_eq!(missing.get(original), Some(&serde_json::Value::Null));
        assert!(rt.offline.save_cover(4242, b"\xff\xd8\xff\xe0fixture"));
        let cached = unwrap_ipc(rt.invoke("offline:covers", vec![]).await);
        assert_eq!(
            cached[original],
            json!(rt.offline.cover_path(4242).unwrap())
        );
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

    #[tokio::test]
    async fn create_playlist_preserves_mixed_local_and_remote_order_online_and_offline() {
        use uniplayer_library::ImportedAudioFile;
        use uniplayer_types::{
            ErrorCode, OfflinePlaylistState, Page, Playability, Playlist, Track, UserRef,
        };

        let dir = tempdir().unwrap();
        let provider = Arc::new(LibraryTestProvider {
            track_batches: Some(Mutex::default()),
            ..LibraryTestProvider::default()
        });
        let rt = make_runtime_with_provider(
            dir.path(),
            PlatformKind::MacOs,
            WebViewEngine::WkWebView,
            provider.clone(),
        );

        let added = rt
            .local_tracks
            .add_from_bytes(vec![
                ImportedAudioFile {
                    file_name: "First Local.mp3".into(),
                    bytes: b"local-1".to_vec(),
                    title: Some("First Local".into()),
                    artist: Some("Local Artist".into()),
                    duration_ms: Some(10_000),
                },
                ImportedAudioFile {
                    file_name: "Second Local.mp3".into(),
                    bytes: b"local-2".to_vec(),
                    title: Some("Second Local".into()),
                    artist: Some("Local Artist".into()),
                    duration_ms: Some(20_000),
                },
            ])
            .await
            .unwrap();
        assert_eq!(added, 2);
        let mut local_ids: Vec<u64> = rt.local_tracks.list().into_iter().map(|t| t.id).collect();
        local_ids.sort_unstable();
        let (local1, local2) = (local_ids[0], local_ids[1]);

        // Online mixed chunk: resolves local tracks directly and only sends remote IDs to provider.
        let mixed_online: Playlist = serde_json::from_value(unwrap_ipc(
            rt.invoke(
                "data:createPlaylist",
                vec![json!("Mixed Online"), json!([local1, 1001, 10, local2])],
            )
            .await,
        ))
        .unwrap();
        assert_eq!(mixed_online.track_count, 3);
        assert_eq!(
            rt.local_playlists.track_ids(&mixed_online.id).unwrap(),
            [local1, 10, local2]
        );
        assert_eq!(
            provider
                .track_batches
                .as_ref()
                .unwrap()
                .lock()
                .unwrap()
                .as_slice(),
            &[2]
        );

        // Saving a local playlist must be rejected even if cached in the offline store.
        let _ = rt
            .offline
            .upsert_playlist_start(mixed_online.clone(), vec![]);
        assert!(matches!(
            rt.invoke(
                "data:setPlaylistSaved",
                vec![json!(mixed_online.id), json!(true)]
            )
            .await,
            IpcResult::Err(err) if err.code == ErrorCode::Unknown
        ));
        assert!(rt.local_likes.saved_playlists().is_empty());

        // Offline mixed chunk: uses local_tracks + offline-cached SoundCloud track in original order.
        let user = UserRef {
            id: 1,
            username: "Artist".into(),
            permalink_url: "https://soundcloud.com/artist".into(),
        };
        let cached_track = Track {
            id: 4242,
            title: "Cached Track".into(),
            artist: "Artist".into(),
            user: user.clone(),
            duration_ms: 120_000,
            artwork_url: None,
            waveform_url: None,
            permalink_url: "https://soundcloud.com/artist/cached-track".into(),
            playability: Playability::Ok,
            genre: None,
            tags: None,
            plays: None,
            likes: None,
        };
        let remote_pl = Playlist {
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
            .upsert_playlist_start(remote_pl, vec![cached_track]);
        std::fs::write(rt.offline.tracks_dir().join("4242.mp3"), b"mp3-bytes").unwrap();
        rt.offline
            .record_track_downloaded(4242, "4242.mp3".into(), "audio/mpeg".into(), 9);
        rt.offline
            .update_playlist_progress("777", OfflinePlaylistState::Downloaded, 1, 0);
        rt.flush_all();
        rt.shutdown().await;

        let offline = make_runtime_with_provider(
            dir.path(),
            PlatformKind::MacOs,
            WebViewEngine::WkWebView,
            Arc::new(LibraryTestProvider::default()),
        );
        let mixed_offline: Playlist = serde_json::from_value(unwrap_ipc(
            offline
                .invoke(
                    "data:createPlaylist",
                    vec![json!("Mixed Offline"), json!([local2, 4242, local1])],
                )
                .await,
        ))
        .unwrap();
        assert_eq!(mixed_offline.track_count, 3);
        assert_eq!(
            offline
                .local_playlists
                .track_ids(&mixed_offline.id)
                .unwrap(),
            [local2, 4242, local1]
        );

        // Empty cursor normalizes to None and returns local playlists offline;
        // non-empty cursor propagates Unauthorized instead of returning an empty page.
        let empty_cursor_page: Page<Playlist> = serde_json::from_value(unwrap_ipc(
            offline.invoke("data:playlists", vec![json!("")]).await,
        ))
        .unwrap();
        assert_eq!(empty_cursor_page.items.len(), 2);
        offline.shutdown().await;

        let signed_out = make_runtime_with_provider(
            dir.path(),
            PlatformKind::MacOs,
            WebViewEngine::WkWebView,
            Arc::new(LibraryTestProvider {
                playlists: Some(Vec::new()),
                ..LibraryTestProvider::default()
            }),
        );
        assert!(matches!(
            signed_out
                .invoke("data:playlists", vec![json!("remote-page-2")])
                .await,
            IpcResult::Err(err) if err.code == ErrorCode::Unauthorized
        ));
        signed_out.shutdown().await;
    }

    #[tokio::test]
    async fn offline_fallbacks_cover_saved_playlists_and_partial_create_playlist_errors() {
        use uniplayer_types::{
            ErrorCode, OfflinePlaylistState, Playability, Playlist, PlaylistRelation, Track,
            UserRef,
        };

        let dir = tempdir().unwrap();
        let rt = make_runtime_with_provider(
            dir.path(),
            PlatformKind::MacOs,
            WebViewEngine::WkWebView,
            Arc::new(LibraryTestProvider::default()),
        );

        let user = UserRef {
            id: 1,
            username: "Artist".into(),
            permalink_url: "https://soundcloud.com/artist".into(),
        };
        let saved_only = Playlist {
            id: "saved-only".into(),
            title: "Saved Offline Fallback".into(),
            user: user.clone(),
            artwork_url: None,
            track_count: 3,
            duration_ms: 90_000,
            permalink_url: "https://soundcloud.com/artist/sets/saved-only".into(),
            is_album: false,
            relation: Some(PlaylistRelation::Liked),
            release_date: None,
            genre: None,
        };
        rt.local_likes
            .set_playlist_saved("saved-only", Some(saved_only.clone()));

        // (a) data:playlist falls back to local_likes.saved_playlists() when provider fails and offline misses.
        let resolved: Playlist = serde_json::from_value(unwrap_ipc(
            rt.invoke("data:playlist", vec![json!("saved-only")]).await,
        ))
        .unwrap();
        assert_eq!(resolved, saved_only);
        assert!(matches!(
            rt.invoke("data:playlist", vec![json!("missing-playlist")])
                .await,
            IpcResult::Err(err) if err.code == ErrorCode::Offline
        ));

        let cached_track = Track {
            id: 4242,
            title: "Cached Track".into(),
            artist: "Artist".into(),
            user: user.clone(),
            duration_ms: 120_000,
            artwork_url: None,
            waveform_url: None,
            permalink_url: "https://soundcloud.com/artist/cached-track".into(),
            playability: Playability::Ok,
            genre: None,
            tags: None,
            plays: None,
            likes: None,
        };
        let offline_pl = Playlist {
            id: "offline-only".into(),
            title: "Offline Cached Set".into(),
            user,
            artwork_url: None,
            track_count: 1,
            duration_ms: 120_000,
            permalink_url: "https://soundcloud.com/artist/sets/offline-only".into(),
            is_album: false,
            relation: None,
            release_date: None,
            genre: None,
        };
        let _ = rt
            .offline
            .upsert_playlist_start(offline_pl.clone(), vec![cached_track]);
        std::fs::write(rt.offline.tracks_dir().join("4242.mp3"), b"mp3-bytes").unwrap();
        rt.offline
            .record_track_downloaded(4242, "4242.mp3".into(), "audio/mpeg".into(), 9);
        rt.offline
            .update_playlist_progress("offline-only", OfflinePlaylistState::Downloaded, 1, 0);

        // (b) data:setPlaylistSaved falls back to offline.get_playlist() when provider fails.
        let save_res = unwrap_ipc(
            rt.invoke(
                "data:setPlaylistSaved",
                vec![json!("offline-only"), json!(true)],
            )
            .await,
        );
        assert!(save_res.is_null());
        assert!(
            rt.local_likes
                .saved_playlists()
                .iter()
                .any(|p| p.id == "offline-only" && p.title == "Offline Cached Set")
        );
        assert!(matches!(
            rt.invoke(
                "data:setPlaylistSaved",
                vec![json!("uncached-remote"), json!(true)]
            )
            .await,
            IpcResult::Err(err) if err.code == ErrorCode::Offline
        ));

        // (c) data:createPlaylist propagates provider error when offline and cached.len() < missing.len().
        let before = rt.local_playlists.list().len();
        assert!(matches!(
            rt.invoke(
                "data:createPlaylist",
                vec![json!("Partial Offline"), json!([4242, 9999])]
            )
            .await,
            IpcResult::Err(err) if err.code == ErrorCode::Offline
        ));
        assert_eq!(rt.local_playlists.list().len(), before);

        rt.shutdown().await;
    }

    #[tokio::test]
    async fn lyrics_sync_ipc_contract_distinguishes_disabled_and_unsupported_across_platforms() {
        use uniplayer_lyrics::{LyricsSyncBefore, LyricsSyncUnavailableReason};
        use uniplayer_types::{LyricsSyncModelState, LyricsSyncStatus};

        let dir = tempdir().unwrap();
        let desktop = make_runtime(dir.path(), PlatformKind::MacOs, WebViewEngine::WkWebView);
        let req = json!({
            "trackId": 1001,
            "source": "lrclib",
            "lyricsId": 77,
            "plain": "line one\nline two"
        });

        // Disabled pref returns explicit `unavailable` with reason `disabled`.
        let before_disabled: LyricsSyncBefore = serde_json::from_value(unwrap_ipc(
            desktop.invoke("lyricsSync:before", vec![req.clone()]).await,
        ))
        .unwrap();
        assert_eq!(
            before_disabled,
            LyricsSyncBefore::Unavailable {
                reason: LyricsSyncUnavailableReason::Disabled
            }
        );

        // Enabling the pref without an attached Whisper runner must still report unavailable/error.
        let _ = unwrap_ipc(
            desktop
                .invoke(
                    "store:set",
                    vec![json!({ "prefs": { "autoSyncLyrics": true } })],
                )
                .await,
        );
        let status: LyricsSyncStatus = serde_json::from_value(unwrap_ipc(
            desktop.invoke("lyricsSync:status", vec![]).await,
        ))
        .unwrap();
        assert_eq!(status.model, LyricsSyncModelState::Error);

        let before_no_runner: LyricsSyncBefore = serde_json::from_value(unwrap_ipc(
            desktop.invoke("lyricsSync:before", vec![req.clone()]).await,
        ))
        .unwrap();
        assert_eq!(
            before_no_runner,
            LyricsSyncBefore::Unavailable {
                reason: LyricsSyncUnavailableReason::Unsupported
            }
        );
        desktop.shutdown().await;

        // Mobile hosts must always report unsupported even if the pref is enabled.
        let android_dir = tempdir().unwrap();
        let android = make_runtime(
            android_dir.path(),
            PlatformKind::Android,
            WebViewEngine::AndroidWebView,
        );
        let _ = unwrap_ipc(
            android
                .invoke(
                    "store:set",
                    vec![json!({ "prefs": { "autoSyncLyrics": true } })],
                )
                .await,
        );
        let android_status: LyricsSyncStatus = serde_json::from_value(unwrap_ipc(
            android.invoke("lyricsSync:status", vec![]).await,
        ))
        .unwrap();
        assert_eq!(android_status.model, LyricsSyncModelState::Error);

        let android_before: LyricsSyncBefore = serde_json::from_value(unwrap_ipc(
            android.invoke("lyricsSync:before", vec![req]).await,
        ))
        .unwrap();
        assert_eq!(
            android_before,
            LyricsSyncBefore::Unavailable {
                reason: LyricsSyncUnavailableReason::Unsupported
            }
        );
        android.shutdown().await;
    }

    #[cfg(feature = "desktop-whisper")]
    #[tokio::test]
    async fn lyrics_sync_ipc_full_lifecycle_miss_ready_no_match_and_cancel() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use uniplayer_lyrics::{
            LyricsSyncBefore, LyricsSyncError, LyricsSyncUnavailableReason, MODELS, WhisperRunner,
            WindowResult,
        };
        use uniplayer_types::{LyricsSyncModelState, LyricsSyncStatus, SyncResult};

        struct RuntimeMockRunner {
            prob: Mutex<f64>,
            calls: AtomicUsize,
            on_forward: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
        }

        impl RuntimeMockRunner {
            fn new(prob: f64) -> Self {
                Self {
                    prob: Mutex::new(prob),
                    calls: AtomicUsize::new(0),
                    on_forward: Mutex::new(None),
                }
            }
        }

        #[async_trait]
        impl WhisperRunner for RuntimeMockRunner {
            fn encode(&self, _word: &str) -> Vec<u32> {
                vec![1]
            }

            async fn forward(
                &self,
                _window: &[f32],
                ids: &[u32],
            ) -> Result<WindowResult, LyricsSyncError> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                if let Some(cb) = self.on_forward.lock().unwrap().as_ref() {
                    cb();
                }
                let prob = *self.prob.lock().unwrap();
                let starts: Vec<f64> = (0..ids.len()).map(|i| 0.4 + (i as f64) * 0.4).collect();
                let end = starts.last().copied().unwrap_or(0.4) + 0.4;
                Ok(WindowResult {
                    starts,
                    end,
                    p: vec![prob; ids.len()],
                })
            }
        }

        let dir = tempdir().unwrap();
        let rt = make_runtime(dir.path(), PlatformKind::MacOs, WebViewEngine::WkWebView);
        let _ = unwrap_ipc(
            rt.invoke(
                "store:set",
                vec![json!({ "prefs": { "autoSyncLyrics": true } })],
            )
            .await,
        );

        let runner = Arc::new(RuntimeMockRunner::new(0.9));
        rt.set_whisper_runner(Some(runner.clone()));

        let req_ok = json!({
            "trackId": 3001,
            "source": "lrclib",
            "lyricsId": 12,
            "plain": "hello world\nsecond line"
        });

        // Runner attached, model files missing -> missingModel.
        let before_missing: LyricsSyncBefore = serde_json::from_value(unwrap_ipc(
            rt.invoke("lyricsSync:before", vec![req_ok.clone()]).await,
        ))
        .unwrap();
        assert_eq!(
            before_missing,
            LyricsSyncBefore::Unavailable {
                reason: LyricsSyncUnavailableReason::MissingModel
            }
        );

        // Install pinned base model files -> status ready & before miss.
        let base_dir = dir.path().join("data").join("models").join(MODELS[0].id);
        for file in MODELS[0].files {
            let target = base_dir.join(file.path);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            let f = std::fs::File::create(&target).unwrap();
            f.set_len(file.size).unwrap();
        }
        let ready_status: LyricsSyncStatus =
            serde_json::from_value(unwrap_ipc(rt.invoke("lyricsSync:status", vec![]).await))
                .unwrap();
        assert_eq!(ready_status.model, LyricsSyncModelState::Ready);

        let before_miss: LyricsSyncBefore = serde_json::from_value(unwrap_ipc(
            rt.invoke("lyricsSync:before", vec![req_ok.clone()]).await,
        ))
        .unwrap();
        assert_eq!(before_miss, LyricsSyncBefore::Miss);

        // Run alignment -> Ready cached result.
        let pcm = vec![0.0_f32; 5 * 16_000];
        let run_val = unwrap_ipc(
            rt.invoke("lyricsSync:run", vec![req_ok.clone(), json!(pcm)])
                .await,
        );
        let run_res: SyncResult = serde_json::from_value(run_val).unwrap();
        assert!(matches!(run_res, SyncResult::Lines { .. }));

        let before_ready: LyricsSyncBefore = serde_json::from_value(unwrap_ipc(
            rt.invoke("lyricsSync:before", vec![req_ok]).await,
        ))
        .unwrap();
        assert!(matches!(
            before_ready,
            LyricsSyncBefore::Ready {
                result: SyncResult::Lines { .. }
            }
        ));

        // Low-confidence track -> null from run and NoMatch from before; force=true re-runs.
        *runner.prob.lock().unwrap() = 0.10;
        let req_nomatch = json!({
            "trackId": 3002,
            "source": "lrclib",
            "lyricsId": 13,
            "plain": "unmatched words\nsecond line"
        });
        let nomatch_val = unwrap_ipc(
            rt.invoke("lyricsSync:run", vec![req_nomatch.clone(), json!(pcm)])
                .await,
        );
        assert!(nomatch_val.is_null());
        let calls_after_nomatch = runner.calls.load(Ordering::SeqCst);

        let before_nomatch: LyricsSyncBefore = serde_json::from_value(unwrap_ipc(
            rt.invoke("lyricsSync:before", vec![req_nomatch.clone()])
                .await,
        ))
        .unwrap();
        assert_eq!(before_nomatch, LyricsSyncBefore::NoMatch);

        // Without force=true, lyricsSync:run returns cached null without invoking runner.
        let cached_nomatch = unwrap_ipc(
            rt.invoke("lyricsSync:run", vec![req_nomatch.clone(), json!(pcm)])
                .await,
        );
        assert!(cached_nomatch.is_null());
        assert_eq!(runner.calls.load(Ordering::SeqCst), calls_after_nomatch);

        // With force=true, manual retry re-runs Whisper.
        *runner.prob.lock().unwrap() = 0.90;
        let retried_val = unwrap_ipc(
            rt.invoke(
                "lyricsSync:run",
                vec![req_nomatch.clone(), json!(pcm), json!(true)],
            )
            .await,
        );
        assert!(!retried_val.is_null());
        assert!(runner.calls.load(Ordering::SeqCst) > calls_after_nomatch);

        // Cancelled run must not write NoMatch into cache.
        let req_cancel = json!({
            "trackId": 3003,
            "source": "lrclib",
            "lyricsId": 14,
            "plain": "cancelled words\nsecond line"
        });
        *runner.prob.lock().unwrap() = 0.10;
        let mgr_for_cancel = Arc::clone(&rt.lyrics_sync);
        *runner.on_forward.lock().unwrap() = Some(Box::new(move || {
            mgr_for_cancel.cancel();
        }));
        let cancel_val = unwrap_ipc(
            rt.invoke("lyricsSync:run", vec![req_cancel.clone(), json!(pcm)])
                .await,
        );
        assert!(cancel_val.is_null());
        let before_after_cancel: LyricsSyncBefore = serde_json::from_value(unwrap_ipc(
            rt.invoke("lyricsSync:before", vec![req_cancel]).await,
        ))
        .unwrap();
        assert_eq!(before_after_cancel, LyricsSyncBefore::Miss);

        rt.shutdown().await;
    }

    #[test]
    fn sanitize_diagnostic_text_redacts_secrets_urls_and_home_paths() {
        use crate::dispatch::sanitize_diagnostic_text;

        let raw = concat!(
            "oauth_token=2-291234-secret-tok&client_id=cid_999 ",
            "Authorization: Bearer eyJsecret.jwt.token\n",
            "OAuth 2-291234-oauth-tok ",
            "Cookie: sid=super_secret_cookie; pref=1\n",
            "Set-Cookie: session=abc_xyz; HttpOnly\n",
            "X-Session: sess_secret_42\n",
            "token=tok_inline_123 password=my_pass_99 secret=shhh ",
            "{\"password\": \"json_pw\", \"client_id\": \"json_cid\"} ",
            "GET https://api.soundcloud.com/me?oauth_token=url_secret&client_id=url_cid ",
            "path1=/Users/alice/Music/track.mp3 ",
            "path2=C:\\Users\\Bob\\AppData\\Local\\UniPlayer ",
            "path3=/home/charlie/.local/share ",
            "rejected OAuth deep link error on Speakers (Realtek) rate=48000"
        );
        let sanitized = sanitize_diagnostic_text(raw);

        for leaked in [
            "2-291234-secret-tok",
            "cid_999",
            "eyJsecret.jwt.token",
            "2-291234-oauth-tok",
            "super_secret_cookie",
            "abc_xyz",
            "sess_secret_42",
            "tok_inline_123",
            "my_pass_99",
            "shhh",
            "json_pw",
            "json_cid",
            "https://api.soundcloud.com",
            "url_secret",
            "url_cid",
            "/Users/alice",
            "C:\\Users\\Bob",
            "/home/charlie",
        ] {
            assert!(
                !sanitized.contains(leaked),
                "sanitized output leaked {leaked:?}: {sanitized}"
            );
        }

        assert!(sanitized.contains("<REDACTED>"));
        assert!(sanitized.contains("<REDACTED_URL>"));
        assert!(sanitized.contains("<HOME>/Music/track.mp3"));
        assert!(sanitized.contains("<HOME>\\AppData\\Local\\UniPlayer"));
        assert!(sanitized.contains("<HOME>/.local/share"));
        assert!(
            sanitized.contains("rejected OAuth deep link error on Speakers (Realtek) rate=48000")
        );

        // Sanitization must be idempotent.
        assert_eq!(sanitize_diagnostic_text(&sanitized), sanitized);
    }

    #[tokio::test]
    async fn diag_report_open_logs_clear_cache_and_audio_ipc_channels_work() {
        use uniplayer_core::{AudioDiagnostics, AudioOutputDevice};

        let dir = tempdir().unwrap();
        let host = Arc::new(TestHost::new(
            dir.path(),
            PlatformKind::Windows,
            WebViewEngine::WebView2,
        ));
        let audio = Arc::new(NoopAudioBackend::unavailable(
            "failed to open WASAPI for /Users/alice with token=secret_audio_tok",
        ));
        let vault = Arc::new(MemoryVault::new());
        let updater = Arc::new(NoopUpdaterHost::new());
        let http = Arc::new(HttpClientFactory::new(None));
        let auth = Arc::new(AuthManager::new(vault.clone()));

        let rt = UniPlayerRuntime::new(RuntimeDeps {
            host: host.clone(),
            audio,
            vault,
            updater,
            http,
            auth,
            base_provider: Arc::new(DemoProvider::new()),
            web_provider: None,
            alternatives: None,
            config: RuntimeConfig {
                app_version: "4.3.10-test".to_string(),
                server_base: None,
                device_name: "WinBox".to_string(),
                portable: false,
                packaged: true,
                memory_saver: false,
            },
        });

        // audio:devices and audio:diagnostics dispatch cleanly.
        let devices: Vec<AudioOutputDevice> =
            serde_json::from_value(unwrap_ipc(rt.invoke("audio:devices", vec![]).await)).unwrap();
        assert!(devices.is_empty());

        let diag: AudioDiagnostics =
            serde_json::from_value(unwrap_ipc(rt.invoke("audio:diagnostics", vec![]).await))
                .unwrap();
        assert_eq!(diag.backend, "noop");
        assert!(!diag.available);
        assert!(
            diag.output_error
                .as_deref()
                .is_some_and(|e| e.contains("WASAPI"))
        );

        // Configure proxy settings with sensitive fields; report must only emit proxy mode.
        let _ = unwrap_ipc(
            rt.invoke(
                "store:set",
                vec![json!({
                    "prefs": {
                        "proxy": {
                            "mode": "custom",
                            "url": "http://secretuser:secretpass@10.20.30.40:8080",
                            "username": "secretuser"
                        },
                        "crossfade": 4.0
                    }
                })],
            )
            .await,
        );

        // Write huge session.log and crash.log (> 256 KiB combined) with secrets to verify tail + cap + sanitization.
        std::fs::create_dir_all(&host.paths.logs_dir).unwrap();
        let noisy_line =
            "line payload oauth_token=leak_me https://example.com/private?a=1 /Users/alice/foo\n";
        let big_session = noisy_line.repeat(4_000);
        std::fs::write(host.paths.logs_dir.join("session.log"), &big_session).unwrap();
        std::fs::write(
            host.paths.logs_dir.join("crash.log"),
            "PANIC at /home/bob/src/main.rs: Bearer secret_bearer_99\n",
        )
        .unwrap();

        // log:write appends a sanitized line to session.log.
        let log_res = unwrap_ipc(
            rt.invoke(
                "log:write",
                vec![json!(
                    "renderer error token=renderer_secret https://evil.test/x"
                )],
            )
            .await,
        );
        assert!(log_res.is_null());
        let session_after_log =
            std::fs::read_to_string(host.paths.logs_dir.join("session.log")).unwrap();
        assert!(!session_after_log.contains("renderer_secret"));
        assert!(!session_after_log.contains("https://evil.test"));
        assert!(session_after_log.contains("renderer error token=<REDACTED> <REDACTED_URL>"));

        // diag:openLogs calls PlatformHost::open_path with logs_dir.
        let open_res = unwrap_ipc(rt.invoke("diag:openLogs", vec![]).await);
        assert!(open_res.is_null());
        assert_eq!(
            host.opened_paths.lock().unwrap().as_slice(),
            std::slice::from_ref(&host.paths.logs_dir)
        );

        // diag:report writes bounded sanitized report <= 256 KiB and opens logs_dir.
        let report_res = unwrap_ipc(rt.invoke("diag:report", vec![]).await);
        assert_eq!(report_res, json!(true));
        assert_eq!(host.opened_paths.lock().unwrap().len(), 2);

        let report_files: Vec<_> = std::fs::read_dir(&host.paths.logs_dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("uniplayer-report-") && n.ends_with(".txt"))
            })
            .collect();
        assert_eq!(report_files.len(), 1);
        let report_bytes = std::fs::read(&report_files[0]).unwrap();
        assert!(
            report_bytes.len() <= 256 * 1024,
            "report exceeded 256 KiB: {} bytes",
            report_bytes.len()
        );
        let report_text = String::from_utf8(report_bytes).unwrap();
        assert!(report_text.contains("App Version: 4.3.10-test"));
        assert!(report_text.contains("Proxy Mode: Custom"));
        assert!(report_text.contains("Crossfade Sec: 4.00"));
        assert!(report_text.contains("Available: false"));
        for secret in [
            "secret_audio_tok",
            "secretuser",
            "secretpass",
            "10.20.30.40",
            "leak_me",
            "https://example.com",
            "/Users/alice",
            "/home/bob",
            "secret_bearer_99",
            "renderer_secret",
        ] {
            assert!(
                !report_text.contains(secret),
                "diagnostic report leaked {secret:?}"
            );
        }

        // diag:clearCache removes cache files while keeping data_dir and offline intact.
        let nested_cache = host.paths.cache_dir.join("artwork");
        std::fs::create_dir_all(&nested_cache).unwrap();
        std::fs::write(nested_cache.join("img.jpg"), b"cached").unwrap();
        std::fs::create_dir_all(host.paths.data_dir.join("offline")).unwrap();
        let offline_marker = host.paths.data_dir.join("offline").join("keep.txt");
        std::fs::write(&offline_marker, b"keep").unwrap();

        let clear_res = unwrap_ipc(rt.invoke("diag:clearCache", vec![]).await);
        assert!(clear_res.is_null());
        assert!(!nested_cache.join("img.jpg").exists());
        assert!(offline_marker.exists());

        rt.shutdown().await;
    }
}
