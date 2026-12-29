//! Core traits, error types, and platform capabilities for UniPlayer v4.
//!
//! This crate is intentionally free of any `tauri` dependency and keeps Whisper ONNX support gated
//! behind the opt-in `desktop-whisper` feature so desktop, Android, and future iOS shells can all
//! bind directly to the same core logic.

pub mod audio;
pub mod error;
pub mod platform;
pub mod provider;

pub use audio::{
    AudioBackend, AudioCommand, AudioEvent, AudioTrackMeta, NoopAudioBackend, RemoteMediaAction,
};
pub use error::CoreError;
pub use platform::{
    PlatformCapabilities, PlatformHost, PlatformKind, PlatformPaths, WebViewEngine,
};
pub use provider::{MAX_SOURCE_IDS, MusicProvider, SearchPage};

/// Returns `true` when the desktop-only `desktop-whisper` Cargo feature is compiled in.
#[must_use]
pub const fn whisper_feature_enabled() -> bool {
    cfg!(feature = "desktop-whisper")
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use uniplayer_types::{AppErrorInfo, ErrorCode, StreamProtocol};

    #[test]
    fn android_enables_lite_ui_and_media3_without_desktop_features() {
        let caps =
            PlatformCapabilities::for_target(PlatformKind::Android, WebViewEngine::AndroidWebView);
        assert!(caps.auto_lite_ui);
        assert!(caps.uses_media3_audio);
        assert!(!caps.supports_tray);
        assert!(!caps.supports_global_hotkeys);
        assert!(!caps.supports_autostart);
        assert!(!caps.supports_discord_rpc);
        assert!(!caps.supports_windows_thumbar);
        assert!(!caps.supports_track_popup);
        assert!(!caps.supports_steam_wallpaper);
        assert!(!caps.supports_loopback_oauth);
        // Whisper ONNX must never be enabled on mobile even when the feature flag is turned on.
        assert!(!caps.supports_whisper_desktop);
    }

    #[test]
    fn ios_disables_desktop_features_and_media3() {
        let caps = PlatformCapabilities::for_target(PlatformKind::Ios, WebViewEngine::Native);
        assert!(!caps.auto_lite_ui);
        assert!(!caps.uses_media3_audio);
        assert!(!caps.supports_tray);
        assert!(!caps.supports_loopback_oauth);
        assert!(!caps.supports_whisper_desktop);
    }

    #[test]
    fn linux_webkitgtk_enables_lite_ui_and_desktop_features() {
        let caps = PlatformCapabilities::for_target(PlatformKind::Linux, WebViewEngine::WebKitGtk);
        assert!(caps.auto_lite_ui);
        assert!(!caps.uses_media3_audio);
        assert!(caps.supports_tray);
        assert!(caps.supports_global_hotkeys);
        assert!(caps.supports_autostart);
        assert!(caps.supports_discord_rpc);
        assert!(!caps.supports_windows_thumbar);
        assert!(caps.supports_track_popup);
        assert!(caps.supports_steam_wallpaper);
        assert!(caps.supports_loopback_oauth);
        assert_eq!(caps.supports_whisper_desktop, whisper_feature_enabled());
    }

    #[test]
    fn windows_and_macos_keep_lite_ui_off_by_default() {
        let win = PlatformCapabilities::for_target(PlatformKind::Windows, WebViewEngine::WebView2);
        assert!(!win.auto_lite_ui);
        assert!(win.supports_windows_thumbar);
        assert!(!win.uses_media3_audio);
        assert_eq!(win.supports_whisper_desktop, whisper_feature_enabled());

        let mac = PlatformCapabilities::for_target(PlatformKind::MacOs, WebViewEngine::WkWebView);
        assert!(!mac.auto_lite_ui);
        assert!(!mac.supports_windows_thumbar);
        assert!(!mac.uses_media3_audio);
        assert_eq!(mac.supports_whisper_desktop, whisper_feature_enabled());
    }

    #[test]
    fn core_error_converts_to_app_error_info() {
        let cases = [
            (
                CoreError::Offline("no net".into()),
                ErrorCode::Offline,
                "no net",
            ),
            (
                CoreError::Unauthorized("expired".into()),
                ErrorCode::Unauthorized,
                "expired",
            ),
            (
                CoreError::RateLimited("slow down".into()),
                ErrorCode::RateLimited,
                "slow down",
            ),
            (
                CoreError::ApiChanged("bad shape".into()),
                ErrorCode::ApiChanged,
                "bad shape",
            ),
            (
                CoreError::NotFound("missing".into()),
                ErrorCode::NotFound,
                "missing",
            ),
            (
                CoreError::Unavailable("geo".into()),
                ErrorCode::Unavailable,
                "geo",
            ),
            (
                CoreError::Verify("captcha".into()),
                ErrorCode::Verify,
                "captcha",
            ),
            (
                CoreError::Subscription("go+".into()),
                ErrorCode::Subscription,
                "go+",
            ),
            (
                CoreError::DeviceLimitReached("max devices".into()),
                ErrorCode::DeviceLimitReached,
                "max devices",
            ),
            (CoreError::Other("boom".into()), ErrorCode::Unknown, "boom"),
        ];

        for (err, expected_code, expected_msg) in cases {
            let info = AppErrorInfo::from(&err);
            assert_eq!(info.code, expected_code);
            assert_eq!(info.message, expected_msg);
        }
    }

    #[tokio::test]
    async fn noop_audio_backend_accepts_commands_and_subscribes() {
        let backend = NoopAudioBackend::new();
        assert_eq!(backend.backend_name(), "noop");

        let mut rx = backend.subscribe();
        let meta = AudioTrackMeta {
            id: 42,
            title: "Test Track".into(),
            artist: "Test Artist".into(),
            artwork_url: None,
            duration_ms: 180_000,
        };
        backend
            .send(AudioCommand::Load {
                url: "https://example.com/stream.m3u8".into(),
                protocol: StreamProtocol::Hls,
                start_at_sec: 0.0,
                autoplay: true,
                meta,
            })
            .await
            .unwrap();
        backend.send(AudioCommand::Play).await.unwrap();
        backend.send(AudioCommand::Pause).await.unwrap();
        backend.send(AudioCommand::Stop).await.unwrap();

        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn max_source_ids_matches_ts_constant() {
        assert_eq!(MAX_SOURCE_IDS, 10_000);
    }

    #[test]
    fn audio_commands_and_events_serialize_as_camel_case() {
        let cmd = AudioCommand::Seek { position_sec: 12.5 };
        let json = serde_json::to_string(&cmd).unwrap();
        assert!(json.contains("\"seek\""));
        assert!(json.contains("\"positionSec\""));

        let ev = AudioEvent::SnippetDetected { track_id: 99 };
        let ev_json = serde_json::to_string(&ev).unwrap();
        assert!(ev_json.contains("\"snippetDetected\""));
        assert!(ev_json.contains("\"trackId\""));

        let norm = AudioCommand::SetNormalization {
            enabled: true,
            level: uniplayer_types::NormalizeLevel::Loud,
        };
        let norm_json = serde_json::to_string(&norm).unwrap();
        assert_eq!(
            norm_json,
            r#"{"setNormalization":{"enabled":true,"level":"loud"}}"#
        );

        let clear_prefetch = AudioCommand::Prefetch {
            url: String::new(),
            protocol: uniplayer_types::StreamProtocol::Progressive,
            meta: None,
        };
        let clear_json = serde_json::to_string(&clear_prefetch).unwrap();
        assert_eq!(
            clear_json,
            r#"{"prefetch":{"url":"","protocol":"progressive"}}"#
        );
        let decoded: AudioCommand = serde_json::from_str(&clear_json).unwrap();
        assert!(matches!(decoded, AudioCommand::Prefetch { meta: None, .. }));
    }
}
