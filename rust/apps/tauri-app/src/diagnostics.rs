//! Structured rotating session/crash logging and lifecycle diagnostics for the Tauri shell.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use uniplayer_runtime::dispatch::{
    append_rotating_log, format_utc_timestamp_ms, sanitize_diagnostic_text,
};
use url::Url;

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn panic_payload_message(info: &std::panic::PanicHookInfo<'_>) -> String {
    if let Some(s) = info.payload().downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = info.payload().downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic payload".to_string()
    }
}

/// Formats a structured session lifecycle log line with sanitized detail text.
#[must_use]
pub(crate) fn format_session_line(
    timestamp: &str,
    meta: &SessionMeta,
    event: &str,
    detail: &str,
) -> String {
    let clean_detail = sanitize_diagnostic_text(detail);
    format!(
        "[{timestamp}] version={} session_id={} pid={} os={} arch={} event={} {}",
        meta.version, meta.session_id, meta.pid, meta.os, meta.arch, event, clean_detail
    )
}

/// Formats a structured panic record including Rust thread name, source location, and sanitized message.
#[must_use]
pub(crate) fn format_panic_line(
    timestamp: &str,
    meta: &SessionMeta,
    thread_name: &str,
    location: Option<&str>,
    message: &str,
) -> String {
    let clean_loc = sanitize_diagnostic_text(location.unwrap_or("unknown"));
    let clean_msg = sanitize_diagnostic_text(message);
    format!(
        "[{timestamp}] PANIC version={} session_id={} pid={} os={} arch={} thread={} location={} message={}",
        meta.version,
        meta.session_id,
        meta.pid,
        meta.os,
        meta.arch,
        thread_name,
        clean_loc,
        clean_msg
    )
}

/// Strips paths, query parameters, and embedded credentials from a WebView page-load URL.
#[must_use]
pub(crate) fn sanitize_page_load_url(url: &Url) -> String {
    let scheme = url.scheme();
    match url.host_str() {
        Some(host) if !host.is_empty() => format!("{scheme}://{host}"),
        _ => format!("{scheme}://<REDACTED>"),
    }
}

/// Static process and build metadata attached to every structured log line.
#[derive(Debug, Clone)]
pub(crate) struct SessionMeta {
    pub version: &'static str,
    pub session_id: String,
    pub pid: u32,
    pub os: &'static str,
    pub arch: &'static str,
}

/// Rotating `session.log` and `crash.log` writer tracking shell lifecycle boundaries.
pub(crate) struct SessionLogger {
    meta: SessionMeta,
    logs_dir: Mutex<Option<PathBuf>>,
}

impl SessionLogger {
    /// Creates a new logger with a fresh random `session_id` and current process metadata.
    #[must_use]
    pub(crate) fn new() -> Self {
        let rand_id: u64 = rand::random();
        Self {
            meta: SessionMeta {
                version: env!("CARGO_PKG_VERSION"),
                session_id: format!("{rand_id:016x}"),
                pid: std::process::id(),
                os: std::env::consts::OS,
                arch: std::env::consts::ARCH,
            },
            logs_dir: Mutex::new(None),
        }
    }

    /// Binds the resolved Tauri log directory once `TauriPlatformHost` initializes.
    pub(crate) fn set_logs_dir(&self, dir: PathBuf) {
        let mut guard = match self.logs_dir.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        *guard = Some(dir);
    }

    fn current_logs_dir(&self) -> Option<PathBuf> {
        let guard = match self.logs_dir.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.clone()
    }

    /// Appends a lifecycle event line to `<logs_dir>/session.log`.
    pub(crate) fn log_session(&self, event: &str, detail: &str) {
        let Some(dir) = self.current_logs_dir() else {
            return;
        };
        let ts = format_utc_timestamp_ms(now_unix_ms());
        let line = format_session_line(&ts, &self.meta, event, detail);
        let _ = append_rotating_log(&dir.join("session.log"), &line);
    }

    /// Appends a critical shell/audio error line to both `<logs_dir>/crash.log` and `session.log`.
    pub(crate) fn log_crash_and_session(&self, event: &str, detail: &str) {
        let Some(dir) = self.current_logs_dir() else {
            return;
        };
        let ts = format_utc_timestamp_ms(now_unix_ms());
        let line = format_session_line(&ts, &self.meta, event, detail);
        let _ = append_rotating_log(&dir.join("crash.log"), &line);
        let _ = append_rotating_log(&dir.join("session.log"), &line);
    }

    /// Records a panic with Rust thread name, source location, and sanitized message to both logs.
    pub(crate) fn log_panic(&self, info: &std::panic::PanicHookInfo<'_>) {
        let Some(dir) = self.current_logs_dir() else {
            return;
        };
        let ts = format_utc_timestamp_ms(now_unix_ms());
        let thread = std::thread::current();
        let thread_name = thread.name().unwrap_or("unnamed");
        let loc_str = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()));
        let msg = panic_payload_message(info);
        let line = format_panic_line(&ts, &self.meta, thread_name, loc_str.as_deref(), &msg);
        append_to_both(&dir, &line);
    }
}

fn append_to_both(dir: &Path, line: &str) {
    let _ = append_rotating_log(&dir.join("crash.log"), line);
    let _ = append_rotating_log(&dir.join("session.log"), line);
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use uniplayer_runtime::dispatch::LOG_MAX_BYTES;

    use super::*;

    struct TempTestDir(PathBuf);

    impl TempTestDir {
        fn new(label: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "uniplayer-{label}-{}-{:016x}",
                std::process::id(),
                rand::random::<u64>()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempTestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn session_log_rotates_at_512_kib_keeping_single_backup() {
        let dir = TempTestDir::new("log-rotate");
        let logger = SessionLogger::new();
        logger.set_logs_dir(dir.0.clone());

        let log_path = dir.0.join("session.log");
        let backup_path = dir.0.join("session.log.1");

        // Pre-fill just above LOG_MAX_BYTES so the next write rotates cleanly.
        let initial = vec![b'x'; LOG_MAX_BYTES as usize + 128];
        std::fs::write(&log_path, initial).unwrap();

        logger.log_session("startup", "after threshold");

        assert!(backup_path.exists(), "expected rotated session.log.1");
        assert!(log_path.exists(), "expected fresh session.log");
        let current = std::fs::read_to_string(&log_path).unwrap();
        assert!(current.contains("event=startup"));
        assert!(current.contains("after threshold"));
        assert!(current.len() < LOG_MAX_BYTES as usize);
    }

    #[test]
    fn panic_line_includes_thread_name_metadata_and_sanitizes_secrets() {
        let meta = SessionMeta {
            version: "4.3.10",
            session_id: "0123456789abcdef".to_string(),
            pid: 4242,
            os: "windows",
            arch: "x86_64",
        };
        let line = format_panic_line(
            "2026-12-30T19:00:00.000Z",
            &meta,
            "audio-output",
            Some("/Users/alice/src/lib.rs:10:5"),
            "failed oauth_token=secret123 at https://api.soundcloud.com/me?token=abc",
        );

        assert!(line.contains("PANIC"));
        assert!(line.contains("version=4.3.10"));
        assert!(line.contains("session_id=0123456789abcdef"));
        assert!(line.contains("pid=4242"));
        assert!(line.contains("thread=audio-output"));
        assert!(line.contains("location=<HOME>/src/lib.rs:10:5"));
        assert!(!line.contains("secret123"));
        assert!(!line.contains("https://api.soundcloud.com"));
        assert!(!line.contains("/Users/alice"));
        assert!(line.contains("<REDACTED>"));
        assert!(line.contains("<REDACTED_URL>"));
    }

    #[test]
    fn page_load_url_sanitizer_strips_paths_and_queries() {
        let u = Url::parse("https://tauri.localhost/index.html?oauth_token=secret#hash").unwrap();
        assert_eq!(sanitize_page_load_url(&u), "https://tauri.localhost");

        let custom = Url::parse("uniplayer://signin?token=secret_tok").unwrap();
        assert_eq!(sanitize_page_load_url(&custom), "uniplayer://signin");
    }
}
