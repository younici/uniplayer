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
}
