//! Complete IPC channel dispatcher covering every channel in `src/shared/ipc.ts` `InvokeMap`
//! plus `"update:installNow"`, `"audio:command"`, and `"app:capabilities"`.

use std::fmt::Write as _;
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use uniplayer_core::{AudioCommand, CoreError, MusicProvider, SearchPage};
use uniplayer_library::{HistoryClearKind, SaveThemeInput, is_local_playlist_id};
use uniplayer_lyrics::LyricsQuery;
use uniplayer_net::run_netcheck;
use uniplayer_sc::{is_valid_token, parse_flexible_token};
use uniplayer_social::{CreateRoomRequest, FriendAction, ProfilePatch, PublishThemeRequest};
use uniplayer_store::{AtomicWriteOptions, write_file_atomic_async};
use uniplayer_sync::DirtyKind;
use uniplayer_types::{
    AppErrorInfo, AppInfo, BgFileType, BgSource, ConnectCommand, ConnectPlayback, ErrorCode,
    HistoryPlaylistEntry, ImportItem, IpcResult, Look, MessageState, Page, Playlist, QueueSource,
    RoomOp, SearchKind, SocialTrack, SyncRequest, Track, UpdateStatus, UserIdOrMe, WsSort,
    is_local_track,
};

use crate::events::channels;
use crate::runtime::{SECRET_PROXY_PASSWORD, UniPlayerRuntime};

const BG_DIR_NAME: &str = "backgrounds";

/// Maximum size of a single rotating log file (`session.log` / `crash.log`) before rotation to `.1`.
pub const LOG_MAX_BYTES: u64 = 512 * 1024;
const REPORT_LOG_TAIL_BYTES: usize = 64 * 1024;
const REPORT_MAX_BYTES: usize = 256 * 1024;

static LOG_FILE_LOCK: Mutex<()> = Mutex::new(());

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Formats a Unix epoch timestamp in milliseconds as an ISO-8601 UTC string (`YYYY-MM-DDTHH:MM:SS.sssZ`).
#[must_use]
pub fn format_utc_timestamp_ms(unix_ms: u64) -> String {
    let total_secs = unix_ms / 1_000;
    let millis = unix_ms % 1_000;
    let days = (total_secs / 86_400) as i64;
    let secs_of_day = total_secs % 86_400;
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + i64::from(m <= 2);

    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

/// Appends a single log line to `path`, rotating the file to `<path>.1` once it reaches [`LOG_MAX_BYTES`].
pub fn append_rotating_log(path: &Path, line: &str) -> std::io::Result<()> {
    let _guard = match LOG_FILE_LOCK.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    if std::fs::metadata(path).is_ok_and(|meta| meta.len() >= LOG_MAX_BYTES) {
        let mut backup_os = path.as_os_str().to_os_string();
        backup_os.push(".1");
        let backup = PathBuf::from(backup_os);
        let _ = std::fs::remove_file(&backup);
        let _ = std::fs::rename(path, &backup);
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    let trimmed = line.trim_end_matches(['\r', '\n']);
    writeln!(file, "{trimmed}")
}

fn is_home_stop_byte(b: u8) -> bool {
    matches!(
        b,
        b' ' | b'\t'
            | b'\r'
            | b'\n'
            | b'/'
            | b'\\'
            | b'"'
            | b'\''
            | b','
            | b';'
            | b')'
            | b']'
            | b'}'
            | b'<'
            | b'>'
            | b'?'
            | b'&'
            | b':'
    )
}

fn is_url_stop_byte(b: u8) -> bool {
    matches!(
        b,
        b' ' | b'\t' | b'\r' | b'\n' | b'"' | b'\'' | b'<' | b'>' | b')' | b']' | b'}' | b'`'
    )
}

fn is_value_stop_byte(b: u8) -> bool {
    matches!(
        b,
        b' ' | b'\t' | b'\r' | b'\n' | b'&' | b';' | b',' | b')' | b']' | b'}' | b'"' | b'\''
    )
}

fn has_ascii_case_prefix(haystack: &[u8], prefix: &[u8]) -> bool {
    haystack
        .get(..prefix.len())
        .is_some_and(|slice| slice.eq_ignore_ascii_case(prefix))
}

fn replace_home_literal(input: &str, needle: &str, case_insensitive: bool) -> String {
    if needle.is_empty() {
        return input.to_string();
    }
    let hay = input.as_bytes();
    let ned = needle.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < hay.len() {
        let matched = if case_insensitive {
            has_ascii_case_prefix(&hay[i..], ned)
        } else {
            hay[i..].starts_with(ned)
        };
        let end = i.saturating_add(ned.len());
        let next_ok = matched && hay.get(end).copied().is_none_or(is_home_stop_byte);
        if next_ok {
            out.push_str("<HOME>");
            i = end;
        } else if let Some(ch) = input.get(i..).and_then(|s| s.chars().next()) {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn redact_home_paths(input: &str) -> String {
    let mut s = input.to_string();
    for var_name in ["HOME", "USERPROFILE"] {
        if let Ok(val) = std::env::var(var_name) {
            let trimmed = val.trim();
            if trimmed.len() > 1 {
                let is_windows_style = trimmed.contains('\\');
                s = replace_home_literal(&s, trimmed, is_windows_style);
                if is_windows_style {
                    let forward = trimmed.replace('\\', "/");
                    s = replace_home_literal(&s, &forward, true);
                }
            }
        }
    }

    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < bytes.len() {
        let prev_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
        // Match `/Users/<name>` or `/home/<name>`.
        let unix_prefix_len = if bytes[i..].starts_with(b"/Users/") {
            Some(7)
        } else if bytes[i..].starts_with(b"/home/") {
            Some(6)
        } else {
            None
        };
        if let Some(plen) = unix_prefix_len {
            let mut end = i + plen;
            while end < bytes.len() && !is_home_stop_byte(bytes[end]) {
                end += 1;
            }
            if end > i + plen {
                out.push_str("<HOME>");
                i = end;
                continue;
            }
        }

        // Match `<drive>:\Users\<name>` or `<drive>:/Users/<name>` case-insensitively.
        if prev_ok
            && i + 9 < bytes.len()
            && bytes[i].is_ascii_alphabetic()
            && bytes[i + 1] == b':'
            && (has_ascii_case_prefix(&bytes[i + 2..], b"\\users\\")
                || has_ascii_case_prefix(&bytes[i + 2..], b"/users/"))
        {
            let prefix_len = 9;
            let mut end = i + prefix_len;
            while end < bytes.len() && !is_home_stop_byte(bytes[end]) {
                end += 1;
            }
            if end > i + prefix_len {
                out.push_str("<HOME>");
                i = end;
                continue;
            }
        }

        if let Some(ch) = s.get(i..).and_then(|rest| rest.chars().next()) {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn redact_urls(input: &str) -> String {
    const SCHEMES: [&[u8]; 5] = [
        b"https://",
        b"http://",
        b"wss://",
        b"ws://",
        b"uniplayer://",
    ];
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        let prev_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
        let matched = if prev_ok {
            SCHEMES
                .iter()
                .find(|scheme| has_ascii_case_prefix(&bytes[i..], scheme))
                .copied()
        } else {
            None
        };
        if let Some(scheme) = matched {
            let mut end = i + scheme.len();
            while end < bytes.len() && !is_url_stop_byte(bytes[end]) {
                end += 1;
            }
            if end > i + scheme.len()
                && matches!(bytes[end - 1], b',' | b';' | b'.')
                && (end == bytes.len() || bytes[end].is_ascii_whitespace())
            {
                end -= 1;
            }
            out.push_str("<REDACTED_URL>");
            i = end;
            continue;
        }
        if let Some(ch) = input.get(i..).and_then(|rest| rest.chars().next()) {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn skip_hspace(bytes: &[u8], mut idx: usize) -> usize {
    while idx < bytes.len() && matches!(bytes[idx], b' ' | b'\t') {
        idx += 1;
    }
    idx
}

fn find_quoted_end(bytes: &[u8], quote_idx: usize) -> Option<usize> {
    let quote = bytes[quote_idx];
    let mut j = quote_idx + 1;
    while j < bytes.len() {
        if bytes[j] == b'\\' && j + 1 < bytes.len() {
            j += 2;
            continue;
        }
        if bytes[j] == quote {
            return Some(j);
        }
        if matches!(bytes[j], b'\r' | b'\n') {
            return None;
        }
        j += 1;
    }
    None
}

fn is_oauth_prose_word(word: &str) -> bool {
    matches!(
        word.to_ascii_lowercase().as_str(),
        "token"
            | "deep"
            | "deep-link"
            | "session"
            | "csrf"
            | "url"
            | "flow"
            | "login"
            | "popup"
            | "callback"
            | "callbacks"
            | "authorization"
            | "error"
            | "failed"
            | "window"
            | "helper"
            | "sign-in"
            | "signin"
    )
}

fn redact_secrets(input: &str) -> String {
    const HEADER_KEYS: [&[u8]; 5] = [
        b"x-session-token",
        b"authorization",
        b"set-cookie",
        b"x-session",
        b"cookie",
    ];
    const KV_KEYS: [&[u8]; 18] = [
        b"x-session-token",
        b"x_session_token",
        b"moderator_token",
        b"session_token",
        b"refresh_token",
        b"client_secret",
        b"social_secret",
        b"access_token",
        b"oauth_token",
        b"auth_token",
        b"client_id",
        b"x-session",
        b"x_session",
        b"id_token",
        b"password",
        b"passwd",
        b"secret",
        b"token",
    ];

    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;

    while i < bytes.len() {
        let word_start = i == 0 || (!bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b'_');

        if word_start {
            // 1. Header-style secrets (`Authorization:`, `Cookie:`, `Set-Cookie:`, `X-Session:`).
            if let Some(&hkey) = HEADER_KEYS
                .iter()
                .find(|k| has_ascii_case_prefix(&bytes[i..], k))
            {
                let mut pos = i + hkey.len();
                if i > 0
                    && matches!(bytes[i - 1], b'"' | b'\'')
                    && pos < bytes.len()
                    && bytes[pos] == bytes[i - 1]
                {
                    pos += 1;
                }
                pos = skip_hspace(bytes, pos);
                if pos < bytes.len() && bytes[pos] == b':' {
                    let val_start = skip_hspace(bytes, pos + 1);
                    if val_start < bytes.len() && matches!(bytes[val_start], b'"' | b'\'') {
                        let close_opt = find_quoted_end(bytes, val_start);
                        if let Some(close_idx) = close_opt {
                            let prefix = &input[i..=val_start];
                            let quote = bytes[val_start] as char;
                            out.push_str(prefix);
                            out.push_str("<REDACTED>");
                            out.push(quote);
                            i = close_idx + 1;
                            continue;
                        }
                    } else if val_start < bytes.len() && !matches!(bytes[val_start], b'\r' | b'\n')
                    {
                        let mut end = val_start;
                        while end < bytes.len() && !matches!(bytes[end], b'\r' | b'\n') {
                            end += 1;
                        }
                        out.push_str(&input[i..val_start]);
                        out.push_str("<REDACTED>");
                        i = end;
                        continue;
                    }
                }
            }

            // 2. `Bearer <token>` and `OAuth <token>` schemes.
            let scheme = if has_ascii_case_prefix(&bytes[i..], b"bearer") {
                Some((6_usize, true))
            } else if has_ascii_case_prefix(&bytes[i..], b"oauth") {
                Some((5_usize, false))
            } else {
                None
            };
            if let Some((slen, always_redact)) = scheme {
                let after_kw = i + slen;
                if after_kw < bytes.len() && matches!(bytes[after_kw], b' ' | b'\t') {
                    let tok_start = skip_hspace(bytes, after_kw);
                    if tok_start < bytes.len()
                        && !has_ascii_case_prefix(&bytes[tok_start..], b"<REDACTED")
                    {
                        let mut tok_end = tok_start;
                        while tok_end < bytes.len()
                            && !is_value_stop_byte(bytes[tok_end])
                            && !matches!(bytes[tok_end], b'<' | b'>')
                        {
                            tok_end += 1;
                        }
                        if tok_end > tok_start {
                            let tok_slice = &input[tok_start..tok_end];
                            if always_redact || !is_oauth_prose_word(tok_slice) {
                                out.push_str(&input[i..tok_start]);
                                out.push_str("<REDACTED>");
                                i = tok_end;
                                continue;
                            }
                        }
                    }
                }
            }

            // 3. Key-value secrets (`token=...`, `"password": "..."`, `client_id=...`).
            if let Some(&kkey) = KV_KEYS
                .iter()
                .find(|k| has_ascii_case_prefix(&bytes[i..], k))
            {
                let mut pos = i + kkey.len();
                if i > 0
                    && matches!(bytes[i - 1], b'"' | b'\'')
                    && pos < bytes.len()
                    && bytes[pos] == bytes[i - 1]
                {
                    pos += 1;
                }
                pos = skip_hspace(bytes, pos);
                if pos < bytes.len() && matches!(bytes[pos], b'=' | b':') {
                    let val_start = skip_hspace(bytes, pos + 1);
                    if val_start < bytes.len() && matches!(bytes[val_start], b'"' | b'\'') {
                        let close_opt = find_quoted_end(bytes, val_start);
                        if let Some(close_idx) = close_opt {
                            let quote = bytes[val_start] as char;
                            out.push_str(&input[i..=val_start]);
                            out.push_str("<REDACTED>");
                            out.push(quote);
                            i = close_idx + 1;
                            continue;
                        }
                    } else if val_start < bytes.len()
                        && !is_value_stop_byte(bytes[val_start])
                        && !has_ascii_case_prefix(&bytes[val_start..], b"<REDACTED")
                    {
                        let mut end = val_start;
                        while end < bytes.len() && !is_value_stop_byte(bytes[end]) {
                            end += 1;
                        }
                        if end > val_start {
                            out.push_str(&input[i..val_start]);
                            out.push_str("<REDACTED>");
                            i = end;
                            continue;
                        }
                    }
                }
            }
        }

        if let Some(ch) = input.get(i..).and_then(|rest| rest.chars().next()) {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }

    out
}

/// Sanitizes diagnostic logs and reports by redacting credentials, tokens, URLs, and home paths.
#[must_use]
pub fn sanitize_diagnostic_text(input: &str) -> String {
    let without_homes = redact_home_paths(input);
    let without_urls = redact_urls(&without_homes);
    redact_secrets(&without_urls)
}

fn read_sanitized_log_tail(path: &Path, max_bytes: usize) -> String {
    let Ok(mut file) = std::fs::File::open(path) else {
        return "(not present)\n".to_string();
    };
    let Ok(meta) = file.metadata() else {
        return "(unreadable)\n".to_string();
    };
    let total_len = meta.len();
    if total_len == 0 {
        return "(empty)\n".to_string();
    }
    let truncated = total_len > max_bytes as u64;
    if truncated {
        let offset = total_len.saturating_sub(max_bytes as u64);
        if file.seek(SeekFrom::Start(offset)).is_err() {
            return "(unreadable)\n".to_string();
        }
    }
    let mut buf = Vec::with_capacity(max_bytes.min(total_len as usize));
    if file.take(max_bytes as u64).read_to_end(&mut buf).is_err() {
        return "(unreadable)\n".to_string();
    }
    let raw = String::from_utf8_lossy(&buf);
    let slice = if truncated {
        raw.find('\n')
            .and_then(|idx| raw.get(idx + 1..))
            .unwrap_or(raw.as_ref())
    } else {
        raw.as_ref()
    };
    let sanitized = sanitize_diagnostic_text(slice);
    if truncated {
        format!("... (truncated to last {max_bytes} bytes)\n{sanitized}")
    } else {
        sanitized
    }
}

fn truncate_utf8_to_bytes(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    const NOTICE: &str = "\n... [report truncated at 256 KiB]\n";
    let budget = max_bytes.saturating_sub(NOTICE.len());
    let mut end = budget.min(s.len());
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = String::with_capacity(end + NOTICE.len());
    out.push_str(&s[..end]);
    out.push_str(NOTICE);
    out
}

fn clear_dir_contents(dir: &Path, protected: &[&Path]) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if entry.file_name() == "offline"
            || protected.iter().any(|p| path == *p || p.starts_with(&path))
        {
            continue;
        }
        match entry.file_type() {
            Ok(ft) if ft.is_dir() => {
                clear_dir_contents(&path, protected);
                let _ = std::fs::remove_dir(&path);
            }
            Ok(_) => {
                let _ = std::fs::remove_file(&path);
            }
            Err(_) => {}
        }
    }
}

fn clear_cache_dir_safely(cache_dir: &Path, data_dir: &Path, logs_dir: &Path) {
    if !cache_dir.exists() {
        return;
    }
    let offline_dir = data_dir.join("offline");
    let protected = [data_dir, logs_dir, offline_dir.as_path()];
    clear_dir_contents(cache_dir, &protected);
}

fn bad_arg(msg: impl Into<String>) -> AppErrorInfo {
    AppErrorInfo::new(ErrorCode::Unknown, msg)
}

fn core_err(err: CoreError) -> AppErrorInfo {
    AppErrorInfo::from(&err)
}

fn ok_json<T: Serialize>(value: T) -> Result<Value, AppErrorInfo> {
    serde_json::to_value(value).map_err(|e| AppErrorInfo::new(ErrorCode::Unknown, e.to_string()))
}

fn ok_null() -> Result<Value, AppErrorInfo> {
    Ok(Value::Null)
}

fn arg<T: DeserializeOwned>(args: &[Value], index: usize) -> Result<T, AppErrorInfo> {
    let raw = args
        .get(index)
        .ok_or_else(|| bad_arg(format!("missing argument {index}")))?;
    serde_json::from_value(raw.clone())
        .map_err(|e| bad_arg(format!("invalid argument {index}: {e}")))
}

fn opt_arg<T: DeserializeOwned>(args: &[Value], index: usize) -> Result<Option<T>, AppErrorInfo> {
    match args.get(index) {
        None | Some(Value::Null) => Ok(None),
        Some(raw) => serde_json::from_value(raw.clone())
            .map(Some)
            .map_err(|e| bad_arg(format!("invalid argument {index}: {e}"))),
    }
}

fn opt_str_arg(args: &[Value], index: usize) -> Option<String> {
    args.get(index).and_then(Value::as_str).map(str::to_string)
}

fn parse_user_id_or_me(raw: &Value) -> Result<UserIdOrMe, AppErrorInfo> {
    if raw.as_str() == Some("me") {
        return Ok(UserIdOrMe::Me);
    }
    raw.as_u64()
        .map(UserIdOrMe::Id)
        .ok_or_else(|| bad_arg("expected numeric user id or \"me\""))
}

fn parse_search_kind(raw: &Value) -> Result<SearchKind, AppErrorInfo> {
    match raw.as_str() {
        Some("tracks") => Ok(SearchKind::Tracks),
        Some("playlists") => Ok(SearchKind::Playlists),
        Some("users") => Ok(SearchKind::Users),
        _ => Err(bad_arg("invalid search kind")),
    }
}

fn parse_history_clear_kind(raw: Option<&Value>) -> Result<HistoryClearKind, AppErrorInfo> {
    match raw {
        None | Some(Value::Null) => Ok(HistoryClearKind::All),
        Some(v) => match v.as_str() {
            Some("all") => Ok(HistoryClearKind::All),
            Some("tracks") => Ok(HistoryClearKind::Tracks),
            Some("playlists") => Ok(HistoryClearKind::Playlists),
            Some("stations") => Ok(HistoryClearKind::Stations),
            _ => Err(bad_arg("invalid history clear kind")),
        },
    }
}

fn parse_ws_sort(raw: Option<&Value>) -> WsSort {
    match raw.and_then(Value::as_str) {
        Some("top") => WsSort::Top,
        _ => WsSort::New,
    }
}

fn is_safe_bg_filename(name: &str) -> bool {
    if name.is_empty()
        || name.contains('/')
        || name.contains('\\')
        || name.contains("..")
        || name.contains(':')
        || name.contains('\0')
    {
        return false;
    }
    let mut components = Path::new(name).components();
    matches!(
        (components.next(), components.next()),
        (Some(std::path::Component::Normal(_)), None)
    )
}

/// Recursively overlays JSON object keys so partial nested patches such as
/// `{ "prefs": { "look": { "lite": false } } }` preserve sibling fields.
fn deep_merge_json(base: &mut Value, patch: Value) {
    match (base, patch) {
        (Value::Object(base_map), Value::Object(patch_map)) => {
            for (key, value) in patch_map {
                match base_map.get_mut(&key) {
                    Some(existing) => deep_merge_json(existing, value),
                    None => {
                        base_map.insert(key, value);
                    }
                }
            }
        }
        (target, replacement) => {
            *target = replacement;
        }
    }
}

fn social_track_from_track(track: &Track) -> SocialTrack {
    SocialTrack {
        id: track.id,
        title: track.title.clone(),
        artist: track.artist.clone(),
        artwork_url: track.artwork_url.clone(),
        permalink_url: track.permalink_url.clone(),
        duration_ms: track.duration_ms,
    }
}

impl UniPlayerRuntime {
    /// Dispatches an IPC invocation for any channel in `src/shared/ipc.ts` `InvokeMap` plus
    /// `"update:installNow"`, `"audio:command"`, and `"app:capabilities"`.
    pub async fn invoke(&self, channel: &str, args: Vec<Value>) -> IpcResult<Value> {
        let result = if channel.starts_with("auth:") || channel.starts_with("data:") {
            self.dispatch_auth_sc(channel, &args).await
        } else if channel.starts_with("local:")
            || channel.starts_with("history:")
            || channel.starts_with("themes:")
        {
            self.dispatch_library_local(channel, &args).await
        } else if channel.starts_with("offline:") {
            self.dispatch_offline(channel, &args).await
        } else if channel.starts_with("sync:") || channel.starts_with("account:") {
            self.dispatch_sync_account(channel, &args).await
        } else if channel.starts_with("social:")
            || channel.starts_with("room:")
            || channel.starts_with("ws:")
            || channel.starts_with("mod:")
            || channel.starts_with("sub:")
            || channel.starts_with("connect:")
        {
            self.dispatch_social_rooms_connect(channel, &args).await
        } else if channel.starts_with("lyrics:")
            || channel.starts_with("lyricsSync:")
            || channel.starts_with("import:")
        {
            self.dispatch_lyrics_import(channel, &args).await
        } else {
            self.dispatch_audio_system(channel, &args).await
        };

        IpcResult::from(result)
    }

    async fn dispatch_auth_sc(&self, channel: &str, args: &[Value]) -> Result<Value, AppErrorInfo> {
        match channel {
            "auth:status" => {
                let status = self.auth.status().await.map_err(core_err)?;
                ok_json(status)
            }
            "auth:logout" => {
                self.auth.logout().await.map_err(core_err)?;
                let status = self.auth.status().await.map_err(core_err)?;
                self.emit_typed(channels::AUTH_CHANGED, &status);
                ok_json(status)
            }
            "auth:window" => Err(AppErrorInfo::new(
                ErrorCode::Unavailable,
                "interactive sign-in window is managed by the platform shell",
            )),
            "auth:token" => {
                let raw: String = arg(args, 0)?;
                let token = parse_flexible_token(&raw)
                    .or_else(|| {
                        let trimmed = raw.trim();
                        is_valid_token(trimmed).then(|| trimmed.to_string())
                    })
                    .ok_or_else(|| {
                        AppErrorInfo::new(ErrorCode::Unauthorized, "invalid SoundCloud token")
                    })?;
                let status = self.auth.set_token(&token).await.map_err(core_err)?;
                self.emit_typed(channels::AUTH_CHANGED, &status);
                ok_json(status)
            }
            "auth:paste" => {
                let raw = self.host.clipboard_read().await.map_err(core_err)?;
                let token = parse_flexible_token(&raw).ok_or_else(|| {
                    AppErrorInfo::new(
                        ErrorCode::Unauthorized,
                        "no SoundCloud oauth_token found in clipboard",
                    )
                })?;
                let status = self.auth.set_token(&token).await.map_err(core_err)?;
                let _ = self.host.clipboard_write("").await;
                self.emit_typed(channels::AUTH_CHANGED, &status);
                ok_json(status)
            }
            "auth:browser" | "auth:browserCancel" => ok_null(),
            "auth:check" => {
                let url: String = arg(args, 0)?;
                self.host.open_external_url(&url).await.map_err(core_err)?;
                ok_null()
            }

            "data:me" => ok_json(self.provider.get_me().await.map_err(core_err)?),
            "data:likes" => {
                let cursor = opt_str_arg(args, 0);
                ok_json(
                    self.provider
                        .get_likes(cursor.as_deref())
                        .await
                        .map_err(core_err)?,
                )
            }
            "data:playlists" => {
                let cursor = opt_str_arg(args, 0).filter(|s| !s.is_empty());
                let remote = match self.provider.get_playlists(cursor.as_deref()).await {
                    Ok(page) => page,
                    Err(CoreError::Unauthorized(_) | CoreError::Offline(_)) if cursor.is_none() => {
                        Page {
                            items: Vec::new(),
                            next: None,
                        }
                    }
                    Err(err) => return Err(core_err(err)),
                };
                let mut items = Vec::new();
                if cursor.is_none() {
                    items = self.local_playlists.list();
                    items.extend(self.local_likes.saved_playlists());
                }
                items.extend(self.local_likes.visible_playlists(remote.items));
                ok_json(Page {
                    items,
                    next: remote.next,
                })
            }
            "data:playlist" => {
                let id: String = arg(args, 0)?;
                if is_local_playlist_id(&id) {
                    let pl = self
                        .local_playlists
                        .get(&id)
                        .map_err(|e| core_err(e.into()))?;
                    ok_json(pl)
                } else {
                    match self.provider.get_playlist(&id).await {
                        Ok(pl) => ok_json(pl),
                        Err(err) => {
                            let cached = self.offline.get_playlist(&id).or_else(|| {
                                self.local_likes
                                    .saved_playlists()
                                    .into_iter()
                                    .find(|p| p.id == id)
                            });
                            ok_json(cached.ok_or_else(|| core_err(err))?)
                        }
                    }
                }
            }
            "data:playlistCover" => {
                let id: String = arg(args, 0)?;
                let playlist = if is_local_playlist_id(&id) {
                    self.local_playlists
                        .get(&id)
                        .map_err(|e| core_err(e.into()))?
                } else {
                    self.provider.get_playlist(&id).await.map_err(core_err)?
                };
                if let Some(cover) = playlist.artwork_url {
                    return ok_json(Some(cover));
                }
                let page = if is_local_playlist_id(&id) {
                    self.local_playlists
                        .get_tracks_page(&id, None, self.provider.as_ref())
                        .await
                        .map_err(core_err)?
                } else {
                    self.provider
                        .get_playlist_tracks(&id, None)
                        .await
                        .map_err(core_err)?
                };
                let cover = page.items.into_iter().find_map(|t| t.artwork_url);
                ok_json(cover)
            }
            "data:playlistTracks" => {
                let id: String = arg(args, 0)?;
                let cursor = opt_str_arg(args, 1);
                if is_local_playlist_id(&id) {
                    match self
                        .local_playlists
                        .get_tracks_page(&id, cursor.as_deref(), self.provider.as_ref())
                        .await
                    {
                        Ok(page) => ok_json(page),
                        Err(err) => {
                            if cursor.is_none() {
                                if let Some(items) = self.offline.get_playlist_tracks(&id) {
                                    return ok_json(Page { items, next: None });
                                }
                            }
                            Err(core_err(err))
                        }
                    }
                } else {
                    match self
                        .provider
                        .get_playlist_tracks(&id, cursor.as_deref())
                        .await
                    {
                        Ok(page) => ok_json(page),
                        Err(err) => {
                            if cursor.is_none() {
                                if let Some(items) = self.offline.get_playlist_tracks(&id) {
                                    return ok_json(Page { items, next: None });
                                }
                            }
                            Err(core_err(err))
                        }
                    }
                }
            }
            "data:user" => {
                let id: u64 = arg(args, 0)?;
                ok_json(self.provider.get_user(id).await.map_err(core_err)?)
            }
            "data:userLikes" => {
                let user_id: u64 = arg(args, 0)?;
                let cursor = opt_str_arg(args, 1);
                ok_json(
                    self.provider
                        .get_user_likes(user_id, cursor.as_deref())
                        .await
                        .map_err(core_err)?,
                )
            }
            "data:userTracks" => {
                let user_id: u64 = arg(args, 0)?;
                let cursor = opt_str_arg(args, 1);
                ok_json(
                    self.provider
                        .get_user_tracks(user_id, cursor.as_deref())
                        .await
                        .map_err(core_err)?,
                )
            }
            "data:userPlaylists" => {
                let user_id: u64 = arg(args, 0)?;
                let cursor = opt_str_arg(args, 1);
                ok_json(
                    self.provider
                        .get_user_playlists(user_id, cursor.as_deref())
                        .await
                        .map_err(core_err)?,
                )
            }
            "data:followings" => {
                let raw_user = args
                    .first()
                    .ok_or_else(|| bad_arg("missing userId argument"))?;
                let user_id = parse_user_id_or_me(raw_user)?;
                let cursor = opt_str_arg(args, 1);
                ok_json(
                    self.provider
                        .get_followings(user_id, cursor.as_deref())
                        .await
                        .map_err(core_err)?,
                )
            }
            "data:resolve" => {
                let url: String = arg(args, 0)?;
                ok_json(self.provider.resolve(&url).await.map_err(core_err)?)
            }
            "data:tracks" => {
                let ids: Vec<u64> = arg(args, 0)?;
                match self.provider.get_tracks(&ids).await {
                    Ok(tracks) => ok_json(tracks),
                    Err(err) => {
                        let cached = self.offline.get_cached_tracks(&ids);
                        if !cached.is_empty() {
                            ok_json(cached)
                        } else {
                            Err(core_err(err))
                        }
                    }
                }
            }
            "data:sourceIds" => {
                let source: QueueSource = arg(args, 0)?;
                match &source {
                    QueueSource::Playlist { playlist_id, .. }
                        if is_local_playlist_id(playlist_id) =>
                    {
                        ok_json(
                            self.local_playlists
                                .track_ids(playlist_id)
                                .map_err(|e| core_err(e.into()))?,
                        )
                    }
                    QueueSource::Playlist { playlist_id, .. } => {
                        match self.provider.get_source_ids(&source).await {
                            Ok(ids) => ok_json(ids),
                            Err(err) => match self.offline.get_playlist_track_ids(playlist_id) {
                                Some(ids) => ok_json(ids),
                                None => Err(core_err(err)),
                            },
                        }
                    }
                    _ => ok_json(
                        self.provider
                            .get_source_ids(&source)
                            .await
                            .map_err(core_err)?,
                    ),
                }
            }
            "data:related" => {
                let track_id: u64 = arg(args, 0)?;
                ok_json(
                    self.provider
                        .get_related(track_id)
                        .await
                        .map_err(core_err)?,
                )
            }
            "data:trackStation" => {
                let track_id: u64 = arg(args, 0)?;
                if track_id == 0 {
                    return Err(bad_arg("trackId must be positive"));
                }
                ok_json(
                    self.provider
                        .get_track_station(track_id)
                        .await
                        .map_err(core_err)?,
                )
            }
            "data:trackDetails" => {
                let track_id: u64 = arg(args, 0)?;
                ok_json(
                    self.provider
                        .get_track_details(track_id)
                        .await
                        .map_err(core_err)?,
                )
            }
            "data:alternatives" => {
                let track_id: u64 = arg(args, 0)?;
                let deep = opt_arg::<bool>(args, 1)?.unwrap_or(false);
                ok_json(
                    self.provider
                        .get_alternatives(track_id, deep)
                        .await
                        .map_err(core_err)?,
                )
            }
            "data:feed" => {
                let cursor = opt_str_arg(args, 0);
                ok_json(
                    self.provider
                        .get_feed(cursor.as_deref())
                        .await
                        .map_err(core_err)?,
                )
            }
            "data:likedIds" => {
                let refresh = opt_arg::<bool>(args, 0)?.unwrap_or(false);
                ok_json(
                    self.provider
                        .get_liked_ids(refresh)
                        .await
                        .map_err(core_err)?,
                )
            }
            "data:setLiked" => {
                let track_id: u64 = arg(args, 0)?;
                let liked: bool = arg(args, 1)?;
                if liked {
                    self.provider.like(track_id).await.map_err(core_err)?;
                } else {
                    self.provider.unlike(track_id).await.map_err(core_err)?;
                }
                ok_null()
            }
            "data:savedPlaylists" => {
                let ids: Vec<String> = self
                    .local_likes
                    .saved_playlists()
                    .into_iter()
                    .map(|p| p.id)
                    .collect();
                ok_json(ids)
            }
            "data:setPlaylistSaved" => {
                let playlist_id: String = arg(args, 0)?;
                let saved: bool = arg(args, 1)?;
                if is_local_playlist_id(&playlist_id) {
                    return Err(bad_arg(
                        "local playlists cannot be saved as liked playlists",
                    ));
                }
                if saved {
                    let playlist = match self.provider.get_playlist(&playlist_id).await {
                        Ok(playlist) => playlist,
                        Err(err) => self
                            .offline
                            .get_playlist(&playlist_id)
                            .ok_or_else(|| core_err(err))?,
                    };
                    self.local_likes
                        .set_playlist_saved(&playlist_id, Some(playlist));
                } else {
                    self.local_likes.set_playlist_saved(&playlist_id, None);
                }
                ok_null()
            }
            "data:myPlaylists" => ok_json(self.local_playlists.list()),
            "data:addToPlaylist" => {
                let playlist_id: String = arg(args, 0)?;
                let track_id: u64 = arg(args, 1)?;
                let tracks = self
                    .provider
                    .get_tracks(&[track_id])
                    .await
                    .map_err(core_err)?;
                let track = tracks
                    .into_iter()
                    .next()
                    .ok_or_else(|| AppErrorInfo::new(ErrorCode::NotFound, "track not found"))?;
                self.local_playlists
                    .add_track(&playlist_id, &track)
                    .map_err(|e| core_err(e.into()))?;
                ok_null()
            }
            "data:createPlaylist" => {
                let title: String = arg(args, 0)?;
                let mut track_ids: Vec<u64> = arg(args, 1)?;
                let mut seen = std::collections::HashSet::new();
                track_ids.retain(|id| seen.insert(*id));
                if track_ids.len() > uniplayer_library::MAX_PLAYLIST_TRACKS {
                    return Err(bad_arg("too many tracks for one playlist"));
                }
                let mut local_by_id: std::collections::HashMap<u64, Track> =
                    if track_ids.iter().any(|&id| is_local_track(id)) {
                        self.local_tracks
                            .list()
                            .into_iter()
                            .map(|track| (track.id, track))
                            .collect()
                    } else {
                        std::collections::HashMap::new()
                    };
                let mut tracks = Vec::with_capacity(track_ids.len());
                // The provider accepts at most 200 IDs, regardless of the playlist size.
                for chunk in track_ids.chunks(200) {
                    let mut by_id = std::collections::HashMap::new();
                    let mut remote_ids = Vec::new();
                    for &id in chunk {
                        if is_local_track(id) {
                            if let Some(track) = local_by_id.remove(&id) {
                                by_id.insert(id, track);
                            }
                        } else {
                            remote_ids.push(id);
                        }
                    }
                    if !remote_ids.is_empty() {
                        let (found, error) = match self.provider.get_tracks(&remote_ids).await {
                            Ok(found) => (found, None),
                            Err(CoreError::NotFound(_) | CoreError::Unavailable(_)) => {
                                (Vec::new(), None)
                            }
                            Err(err) => (Vec::new(), Some(err)),
                        };
                        by_id.extend(found.into_iter().map(|track| (track.id, track)));
                        let missing: Vec<_> = remote_ids
                            .iter()
                            .copied()
                            .filter(|id| !by_id.contains_key(id))
                            .collect();
                        if !missing.is_empty() {
                            let cached = self.offline.get_cached_tracks(&missing);
                            if let Some(err) = error.filter(|_| cached.len() < missing.len()) {
                                return Err(core_err(err));
                            }
                            by_id.extend(cached.into_iter().map(|track| (track.id, track)));
                        }
                    }
                    tracks.extend(chunk.iter().filter_map(|id| by_id.remove(id)));
                }
                if !track_ids.is_empty() && tracks.is_empty() {
                    return Err(AppErrorInfo::new(ErrorCode::NotFound, "no tracks found"));
                }
                ok_json(self.local_playlists.create(&title, &tracks))
            }
            "data:copyPlaylist" => {
                let playlist_id: String = arg(args, 0)?;
                let existing = self.local_playlists.copies_of(&playlist_id);
                if !existing.is_empty() {
                    return ok_json(json!({ "made": existing, "existed": true }));
                }
                let playlist = self
                    .provider
                    .get_playlist(&playlist_id)
                    .await
                    .map_err(core_err)?;
                let mut tracks = Vec::new();
                let mut cursor: Option<String> = None;
                loop {
                    let page = self
                        .provider
                        .get_playlist_tracks(&playlist_id, cursor.as_deref())
                        .await
                        .map_err(core_err)?;
                    tracks.extend(page.items);
                    match page.next {
                        Some(next) if !next.is_empty() && tracks.len() < 10_000 => {
                            cursor = Some(next);
                        }
                        _ => break,
                    }
                }
                let made = self.local_playlists.copy_soundcloud_playlist(
                    &playlist_id,
                    &playlist.title,
                    tracks,
                    now_unix_ms(),
                );
                ok_json(json!({ "made": made, "existed": false }))
            }
            "data:setPlaylistTracks" => {
                let playlist_id: String = arg(args, 0)?;
                let track_ids: Vec<u64> = arg(args, 1)?;
                self.local_playlists
                    .set_tracks(&playlist_id, &track_ids)
                    .map_err(|e| core_err(e.into()))?;
                ok_null()
            }
            "data:renamePlaylist" => {
                let playlist_id: String = arg(args, 0)?;
                let title: String = arg(args, 1)?;
                self.local_playlists
                    .rename(&playlist_id, &title)
                    .map_err(|e| core_err(e.into()))?;
                ok_null()
            }
            "data:deletePlaylist" => {
                let playlist_id: String = arg(args, 0)?;
                self.local_playlists
                    .delete(&playlist_id)
                    .map_err(|e| core_err(e.into()))?;
                ok_null()
            }
            "data:exportPlaylists" => {
                // Native file-save dialogs live in the desktop/mobile shell.
                ok_null()
            }
            "data:importPlaylists" => {
                if let Some(json_text) = opt_str_arg(args, 0) {
                    let count = self
                        .local_playlists
                        .import_json(&json_text)
                        .map_err(|e| core_err(e.into()))?;
                    ok_json(Some(count))
                } else {
                    ok_null()
                }
            }
            "data:search" => {
                let query: String = arg(args, 0)?;
                let raw_kind = args
                    .get(1)
                    .ok_or_else(|| bad_arg("missing search kind argument"))?;
                let kind = parse_search_kind(raw_kind)?;
                let cursor = opt_str_arg(args, 2);
                let page = self
                    .provider
                    .search(&query, kind, cursor.as_deref())
                    .await
                    .map_err(core_err)?;
                match page {
                    SearchPage::Tracks(p) => ok_json(p),
                    SearchPage::Playlists(p) => ok_json(p),
                    SearchPage::Users(p) => ok_json(p),
                }
            }
            "data:suggest" => {
                let query: String = arg(args, 0)?;
                ok_json(
                    self.provider
                        .search_suggestions(&query)
                        .await
                        .map_err(core_err)?,
                )
            }
            "data:stream" => {
                let track_id: u64 = arg(args, 0)?;
                if let Some(info) = self.offline.track_stream_info(track_id) {
                    return ok_json(info);
                }
                ok_json(
                    self.provider
                        .get_stream_url(track_id)
                        .await
                        .map_err(core_err)?,
                )
            }
            "data:waveform" => {
                let url: String = arg(args, 0)?;
                ok_json(self.provider.get_waveform(&url).await.map_err(core_err)?)
            }

            _ => Err(AppErrorInfo::new(
                ErrorCode::NotFound,
                format!("unknown channel: {channel}"),
            )),
        }
    }

    async fn dispatch_library_local(
        &self,
        channel: &str,
        args: &[Value],
    ) -> Result<Value, AppErrorInfo> {
        match channel {
            "local:list" => ok_json(self.local_tracks.list()),
            "local:add" => ok_json(0_usize),
            "local:addPaths" => {
                let raw_paths: Vec<String> = arg(args, 0)?;
                let paths: Vec<PathBuf> = raw_paths.into_iter().map(PathBuf::from).collect();
                let count = self
                    .local_tracks
                    .add_paths(paths)
                    .await
                    .map_err(|e| core_err(e.into()))?;
                ok_json(count)
            }
            "local:remove" => {
                let track_id: u64 = arg(args, 0)?;
                let _ = self.local_tracks.remove(track_id).await;
                ok_null()
            }
            "local:show" => ok_null(),

            "history:get" => ok_json(self.local_history.get()),
            "history:recordTrack" => {
                let track: Track = arg(args, 0)?;
                self.local_history.record_track(track, now_unix_ms());
                self.emit_typed(channels::HISTORY_CHANGED, &self.local_history.get());
                ok_null()
            }
            "history:recordPlaylist" => {
                let raw = args
                    .first()
                    .ok_or_else(|| bad_arg("missing playlist history entry"))?;
                let mut map = raw
                    .as_object()
                    .cloned()
                    .ok_or_else(|| bad_arg("expected playlist history object"))?;
                let now = now_unix_ms();
                map.entry("at").or_insert_with(|| json!(now));
                let entry: HistoryPlaylistEntry = serde_json::from_value(Value::Object(map))
                    .map_err(|e| bad_arg(format!("invalid playlist history entry: {e}")))?;
                self.local_history.record_playlist(entry, now);
                self.emit_typed(channels::HISTORY_CHANGED, &self.local_history.get());
                ok_null()
            }
            "history:recordStation" => {
                let seed: Track = arg(args, 0)?;
                self.local_history.record_station(seed, now_unix_ms());
                self.emit_typed(channels::HISTORY_CHANGED, &self.local_history.get());
                ok_null()
            }
            "history:clear" => {
                let kind = parse_history_clear_kind(args.first())?;
                self.local_history.clear(kind);
                self.emit_typed(channels::HISTORY_CHANGED, &self.local_history.get());
                ok_null()
            }

            "themes:list" => ok_json(self.local_themes.list()),
            "themes:save" => {
                #[derive(serde::Deserialize)]
                #[serde(rename_all = "camelCase")]
                struct SaveInput {
                    #[serde(default)]
                    id: Option<String>,
                    name: String,
                    look: Look,
                    #[serde(default)]
                    workshop_id: Option<String>,
                }
                let input: SaveInput = arg(args, 0)?;
                let list = self
                    .local_themes
                    .save(SaveThemeInput {
                        id: input.id,
                        name: input.name,
                        look: input.look,
                        workshop_id: input.workshop_id,
                    })
                    .map_err(|e| core_err(e.into()))?;
                ok_json(list)
            }
            "themes:delete" => {
                let id: String = arg(args, 0)?;
                let list = self
                    .local_themes
                    .delete(&id)
                    .map_err(|e| core_err(e.into()))?;
                ok_json(list)
            }
            "themes:apply" => {
                let id: String = arg(args, 0)?;
                let look = self
                    .local_themes
                    .apply(&id)
                    .map_err(|e| core_err(e.into()))?;
                ok_json(look)
            }

            _ => Err(AppErrorInfo::new(
                ErrorCode::NotFound,
                format!("unknown channel: {channel}"),
            )),
        }
    }

    async fn dispatch_offline(&self, channel: &str, args: &[Value]) -> Result<Value, AppErrorInfo> {
        match channel {
            "offline:list" => ok_json(self.offline_downloads.overview()),
            "offline:tracks" => ok_json(self.offline.all_downloaded_tracks()),
            "offline:covers" => {
                let repair = opt_arg::<bool>(args, 0)?.unwrap_or(false);
                ok_json(self.offline_downloads.covers(&self.http, repair).await)
            }
            "offline:downloadPlaylist" => {
                let playlist_id: String = arg(args, 0)?;
                let overview = self
                    .offline_downloads
                    .start_playlist(&self.offline_context(), playlist_id)
                    .await
                    .map_err(core_err)?;
                ok_json(overview)
            }
            "offline:cancelPlaylist" => {
                let playlist_id: String = arg(args, 0)?;
                ok_json(self.offline_downloads.cancel_playlist(&playlist_id))
            }
            "offline:removePlaylist" => {
                let playlist_id: String = arg(args, 0)?;
                ok_json(self.offline_downloads.remove_playlist(&playlist_id))
            }
            "offline:clearAll" => ok_json(self.offline_downloads.clear_all()),
            _ => Err(AppErrorInfo::new(
                ErrorCode::NotFound,
                format!("unknown channel: {channel}"),
            )),
        }
    }

    async fn dispatch_sync_account(
        &self,
        channel: &str,
        args: &[Value],
    ) -> Result<Value, AppErrorInfo> {
        match channel {
            "sync:status" => {
                self.sync.ensure_status_hydrated().await;
                ok_json(self.sync.status())
            }
            "sync:now" => {
                self.sync.sync_now().await;
                ok_json(self.sync.status())
            }
            "sync:useKey" => {
                let key: String = arg(args, 0)?;
                self.sync
                    .use_code(&key)
                    .await
                    .map_err(|e| core_err(e.into()))?;
                ok_json(self.sync.status())
            }

            "account:newCode" => {
                let code = self.accounts.recovery_code_for_sign_up().await;
                ok_json(json!({ "code": code.code, "existing": code.existing }))
            }
            "account:available" => {
                let login: String = arg(args, 0)?;
                let free = self
                    .accounts
                    .available(&login)
                    .await
                    .map_err(|e| core_err(e.into()))?;
                ok_json(free)
            }
            "account:register" => {
                let login: String = arg(args, 0)?;
                let password: String = arg(args, 1)?;
                let code: String = arg(args, 2)?;
                self.accounts
                    .register(&login, &password, &code)
                    .await
                    .map_err(|e| core_err(e.into()))?;
                self.connect.reconnect().await;
                ok_null()
            }
            "account:signIn" => {
                let login: String = arg(args, 0)?;
                let password: String = arg(args, 1)?;
                self.accounts
                    .sign_in(&login, &password)
                    .await
                    .map_err(|e| core_err(e.into()))?;
                self.connect.reconnect().await;
                ok_null()
            }
            "account:recover" => {
                let code: String = arg(args, 0)?;
                let password: String = arg(args, 1)?;
                let login = self
                    .accounts
                    .recover(&code, &password)
                    .await
                    .map_err(|e| core_err(e.into()))?;
                self.connect.reconnect().await;
                ok_json(login)
            }
            "account:password" => {
                let old: String = arg(args, 0)?;
                let password: String = arg(args, 1)?;
                let sign_out_others = opt_arg::<bool>(args, 2)?.unwrap_or(true);
                self.accounts
                    .change_password(&old, &password, sign_out_others)
                    .await
                    .map_err(|e| core_err(e.into()))?;
                ok_null()
            }
            "account:devices" => {
                let devices = self
                    .accounts
                    .devices()
                    .await
                    .map_err(|e| core_err(e.into()))?;
                ok_json(devices)
            }
            "account:revoke" => {
                let id = opt_arg::<u64>(args, 0)?;
                self.accounts
                    .revoke(id)
                    .await
                    .map_err(|e| core_err(e.into()))?;
                ok_null()
            }
            "account:signOut" => {
                self.accounts.sign_out().await;
                self.connect.disconnect().await;
                ok_null()
            }
            "account:delete" => {
                let password: String = arg(args, 0)?;
                self.accounts
                    .delete_account(&password)
                    .await
                    .map_err(|e| core_err(e.into()))?;
                self.connect.disconnect().await;
                ok_null()
            }
            "account:saveCode" => ok_json(false),

            _ => Err(AppErrorInfo::new(
                ErrorCode::NotFound,
                format!("unknown channel: {channel}"),
            )),
        }
    }

    async fn dispatch_social_rooms_connect(
        &self,
        channel: &str,
        args: &[Value],
    ) -> Result<Value, AppErrorInfo> {
        match channel {
            "social:status" => ok_json(self.social.status().await.map_err(core_err)?),
            "social:join" => {
                let name: String = arg(args, 0)?;
                let status = self.social.join(&name).await.map_err(core_err)?;
                self.refresh_social_credentials().await;
                ok_json(status)
            }
            "social:profile" => {
                #[derive(serde::Deserialize)]
                #[serde(rename_all = "camelCase")]
                struct PatchInput {
                    #[serde(default)]
                    name: Option<String>,
                    #[serde(default)]
                    share_now: Option<bool>,
                }
                let patch: PatchInput = arg(args, 0)?;
                let status = self
                    .social
                    .update_profile(ProfilePatch {
                        name: patch.name,
                        share_now: patch.share_now,
                    })
                    .await
                    .map_err(core_err)?;
                ok_json(status)
            }
            "social:inviteLink" => ok_json(self.social.invite_link().await),
            "social:leave" => {
                let status = self.social.leave().await.map_err(core_err)?;
                self.refresh_social_credentials().await;
                ok_json(status)
            }
            "social:friends" => ok_json(self.social.get_friends().await.map_err(core_err)?),
            "social:addFriend" => {
                let code: String = arg(args, 0)?;
                ok_json(
                    self.social
                        .friend_action(FriendAction::Add, &code)
                        .await
                        .map_err(core_err)?,
                )
            }
            "social:accept" => {
                let code: String = arg(args, 0)?;
                ok_json(
                    self.social
                        .friend_action(FriendAction::Accept, &code)
                        .await
                        .map_err(core_err)?,
                )
            }
            "social:removeFriend" => {
                let code: String = arg(args, 0)?;
                ok_json(
                    self.social
                        .friend_action(FriendAction::Remove, &code)
                        .await
                        .map_err(core_err)?,
                )
            }
            "social:send" => {
                let codes: Vec<String> = arg(args, 0)?;
                let track: SocialTrack = arg(args, 1)?;
                let ids = self
                    .social
                    .send_track(&codes, &track, None)
                    .await
                    .map_err(core_err)?;
                ok_json(ids)
            }
            "social:sendPlaylist" => {
                let codes: Vec<String> = arg(args, 0)?;
                let playlist_id: String = arg(args, 1)?;
                let playlist: Playlist = self
                    .local_playlists
                    .get(&playlist_id)
                    .map_err(|e| core_err(e.into()))?;
                let track_ids = self
                    .local_playlists
                    .track_ids(&playlist_id)
                    .map_err(|e| core_err(e.into()))?;
                let first_id = track_ids
                    .first()
                    .copied()
                    .ok_or_else(|| AppErrorInfo::new(ErrorCode::Unknown, "playlist is empty"))?;
                let fetched = self
                    .provider
                    .get_tracks(&[first_id])
                    .await
                    .map_err(core_err)?;
                let first_track = fetched.into_iter().next().ok_or_else(|| {
                    AppErrorInfo::new(ErrorCode::NotFound, "first playlist track not found")
                })?;
                let social_track = social_track_from_track(&first_track);
                let shared = uniplayer_types::SharedPlaylist {
                    title: playlist.title,
                    ids: track_ids,
                };
                let ids = self
                    .social
                    .send_track(&codes, &social_track, Some(&shared))
                    .await
                    .map_err(core_err)?;
                ok_json(json!({
                    "ids": ids,
                    "track": social_track,
                    "playlist": shared,
                }))
            }
            "social:chat" => {
                let code: String = arg(args, 0)?;
                let before = opt_arg::<u64>(args, 1)?;
                ok_json(self.social.chat(&code, before).await.map_err(core_err)?)
            }
            "social:seen" => {
                let code: String = arg(args, 0)?;
                self.social.seen(&code).await.map_err(core_err)?;
                ok_null()
            }
            "social:recent" => ok_json(self.social.recent().await.map_err(core_err)?),
            "social:state" => {
                let message_id: u64 = arg(args, 0)?;
                let state: MessageState = arg(args, 1)?;
                self.social
                    .set_state(message_id, state)
                    .await
                    .map_err(core_err)?;
                ok_null()
            }
            "social:now" => {
                let track = opt_arg::<SocialTrack>(args, 0)?;
                self.social.now(track.as_ref()).await.map_err(core_err)?;
                ok_null()
            }
            "social:poll" => {
                let _ = self.social.poll().await.map_err(core_err)?;
                ok_null()
            }
            "social:listened" => {
                let track_id: u64 = arg(args, 0)?;
                let share = self.settings.get().prefs.share_listening;
                self.social
                    .listened(track_id, share)
                    .await
                    .map_err(core_err)?;
                ok_null()
            }
            "social:listening" => ok_json(self.social.listening().await.map_err(core_err)?),

            "room:state" => ok_json(self.rooms.state()),
            "room:create" => {
                #[derive(serde::Deserialize)]
                #[serde(rename_all = "camelCase")]
                struct CreateInput {
                    #[serde(default)]
                    start_together: bool,
                    #[serde(default)]
                    invite: Vec<String>,
                    #[serde(default)]
                    track: Option<SocialTrack>,
                    #[serde(default)]
                    position: f64,
                    #[serde(default)]
                    playing: bool,
                }
                let input: CreateInput = arg(args, 0)?;
                let room = self
                    .rooms
                    .create(CreateRoomRequest {
                        start_together: input.start_together,
                        invite: input.invite,
                        track: input.track,
                        position: input.position,
                        playing: input.playing,
                    })
                    .await
                    .map_err(core_err)?;
                ok_json(room)
            }
            "room:invite" => {
                let codes: Vec<String> = arg(args, 0)?;
                self.rooms.invite(&codes).await.map_err(core_err)?;
                ok_null()
            }
            "room:join" => {
                let room_id: String = arg(args, 0)?;
                ok_json(self.rooms.join(&room_id).await.map_err(core_err)?)
            }
            "room:leave" => {
                self.rooms.leave().await.map_err(core_err)?;
                ok_null()
            }
            "room:do" => {
                let op: RoomOp = arg(args, 0)?;
                ok_json(self.rooms.do_op(op).await.map_err(core_err)?)
            }
            "room:history" => ok_json(self.rooms.history().await.map_err(core_err)?),

            "ws:list" => {
                let sort = parse_ws_sort(args.first());
                let page = opt_arg::<u32>(args, 1)?.unwrap_or(0);
                let q = opt_str_arg(args, 2).unwrap_or_default();
                let mine = opt_arg::<bool>(args, 3)?.unwrap_or(false);
                ok_json(
                    self.social
                        .ws_list(sort, page, &q, mine)
                        .await
                        .map_err(core_err)?,
                )
            }
            "ws:get" => {
                let id: String = arg(args, 0)?;
                ok_json(self.social.ws_get(&id).await.map_err(core_err)?)
            }
            "ws:capture" => ok_null(),
            "ws:publish" => {
                #[derive(serde::Deserialize)]
                #[serde(rename_all = "camelCase")]
                struct PublishInput {
                    name: String,
                    #[serde(default)]
                    description: String,
                    #[serde(default)]
                    with_background: bool,
                    #[serde(default)]
                    video: Option<Vec<u8>>,
                }
                let input: PublishInput = arg(args, 0)?;
                let look = self.settings.get().prefs.look;
                let bg_bytes = if input.video.is_some() {
                    input.video
                } else if input.with_background && is_safe_bg_filename(&look.bg_file) {
                    let path = self
                        .host
                        .paths()
                        .data_dir
                        .join(BG_DIR_NAME)
                        .join(&look.bg_file);
                    tokio::fs::read(path).await.ok()
                } else {
                    None
                };
                let id = self
                    .social
                    .ws_publish(PublishThemeRequest {
                        name: input.name,
                        description: input.description,
                        look,
                        with_background: input.with_background,
                        background: bg_bytes,
                        preview: None,
                    })
                    .await
                    .map_err(core_err)?;
                ok_json(id)
            }
            "ws:install" => {
                let id: String = arg(args, 0)?;
                let current = self.settings.get().prefs.look;
                let mut installed = self
                    .social
                    .ws_install(&id, &current)
                    .await
                    .map_err(core_err)?;
                if let Some(bg) = installed.background {
                    let ext = match bg.ext.as_str() {
                        "mp4" | "webm" => (bg.ext.as_str(), BgFileType::Video),
                        "png" | "jpg" | "jpeg" | "gif" | "webp" => {
                            (bg.ext.as_str(), BgFileType::Image)
                        }
                        _ => ("", BgFileType::None),
                    };
                    if !ext.0.is_empty() {
                        let bg_dir = self.host.paths().data_dir.join(BG_DIR_NAME);
                        let _ = tokio::fs::create_dir_all(&bg_dir).await;
                        let filename = format!("ws-{id}.{}", ext.0);
                        if is_safe_bg_filename(&filename)
                            && tokio::fs::write(bg_dir.join(&filename), &bg.bytes)
                                .await
                                .is_ok()
                        {
                            installed.look.bg_file = filename;
                            installed.look.bg_file_type = ext.1;
                            installed.look.bg_source = Some(BgSource::Workshop);
                        }
                    }
                }
                ok_json(installed.look)
            }
            "ws:like" => {
                let id: String = arg(args, 0)?;
                ok_json(self.social.ws_like(&id).await.map_err(core_err)?)
            }
            "ws:report" => {
                let id: String = arg(args, 0)?;
                let reason: String = arg(args, 1)?;
                self.social
                    .ws_report(&id, &reason)
                    .await
                    .map_err(core_err)?;
                ok_null()
            }
            "ws:delete" => {
                let id: String = arg(args, 0)?;
                let moderator = opt_arg::<bool>(args, 1)?.unwrap_or(false);
                self.social
                    .ws_delete(&id, moderator)
                    .await
                    .map_err(core_err)?;
                ok_null()
            }
            "ws:reports" => ok_json(self.social.ws_reports().await.map_err(core_err)?),
            "ws:moderate" => {
                let id: String = arg(args, 0)?;
                let hide: bool = arg(args, 1)?;
                self.social.ws_moderate(&id, hide).await.map_err(core_err)?;
                ok_null()
            }

            "mod:roles" => ok_json(self.social.mod_roles().await),
            "mod:setKey" => {
                let key = opt_str_arg(args, 0);
                let roles = self
                    .social
                    .set_moderator(key.as_deref())
                    .await
                    .map_err(core_err)?;
                self.refresh_social_credentials().await;
                ok_json(roles)
            }

            "sub:status" => ok_json(self.social.sub_status().await),
            "sub:activate" => {
                let token: String = arg(args, 0)?;
                ok_json(self.social.sub_activate(&token).await.map_err(core_err)?)
            }
            "sub:disconnect" => ok_json(self.social.sub_disconnect().await),

            "connect:state" => ok_json(self.connect.state()),
            "connect:push" => {
                let playback: ConnectPlayback = arg(args, 0)?;
                let claim = opt_arg::<bool>(args, 1)?.unwrap_or(false);
                self.connect
                    .push(&playback, claim)
                    .await
                    .map_err(core_err)?;
                ok_null()
            }
            "connect:command" => {
                let cmd: ConnectCommand = arg(args, 0)?;
                let target = opt_arg::<u64>(args, 1)?;
                self.connect
                    .send_command(&cmd, target)
                    .await
                    .map_err(core_err)?;
                ok_null()
            }
            "connect:transfer" => {
                let target = opt_arg::<u64>(args, 0)?;
                let playback = opt_arg::<ConnectPlayback>(args, 1)?;
                self.connect
                    .transfer(target, playback)
                    .await
                    .map_err(core_err)?;
                ok_null()
            }

            _ => Err(AppErrorInfo::new(
                ErrorCode::NotFound,
                format!("unknown channel: {channel}"),
            )),
        }
    }

    async fn dispatch_lyrics_import(
        &self,
        channel: &str,
        args: &[Value],
    ) -> Result<Value, AppErrorInfo> {
        match channel {
            "lyrics:get" => {
                #[derive(serde::Deserialize)]
                #[serde(rename_all = "camelCase")]
                struct LyricsReq {
                    track_id: u64,
                    artist: String,
                    title: String,
                    duration_ms: u64,
                }
                let q: LyricsReq = arg(args, 0)?;
                self.refresh_social_credentials().await;
                let found = self
                    .lyrics
                    .get(&LyricsQuery {
                        track_id: q.track_id,
                        artist: q.artist,
                        title: q.title,
                        duration_ms: q.duration_ms,
                    })
                    .await
                    .map_err(|e| core_err(e.into()))?;
                ok_json(found)
            }
            "lyrics:search" => {
                let text: String = arg(args, 0)?;
                let hits = self
                    .lyrics
                    .search(&text)
                    .await
                    .map_err(|e| core_err(e.into()))?;
                ok_json(hits)
            }
            "lyrics:pick" => {
                let track_id: u64 = arg(args, 0)?;
                let lyrics_id: u64 = arg(args, 1)?;
                let found = self
                    .lyrics
                    .pick(track_id, lyrics_id)
                    .await
                    .map_err(|e| core_err(e.into()))?;
                ok_json(found)
            }
            "lyrics:setOwn" => {
                #[derive(serde::Deserialize)]
                #[serde(rename_all = "camelCase")]
                struct OwnTrack {
                    track_id: u64,
                    artist: String,
                    title: String,
                }
                let track: OwnTrack = arg(args, 0)?;
                let text = opt_str_arg(args, 1);
                let result = self.lyrics.set_own(
                    track.track_id,
                    &track.artist,
                    &track.title,
                    text.as_deref(),
                );
                self.sync.notify_changed(DirtyKind::Lyrics);
                ok_json(result)
            }
            "lyrics:suggest" => {
                #[derive(serde::Deserialize)]
                #[serde(rename_all = "camelCase")]
                struct SuggestTrack {
                    track_id: u64,
                    artist: String,
                    title: String,
                    duration_ms: u64,
                }
                let track: SuggestTrack = arg(args, 0)?;
                self.refresh_social_credentials().await;
                let state = self
                    .lyrics
                    .suggest(
                        track.track_id,
                        &track.title,
                        &track.artist,
                        track.duration_ms,
                    )
                    .await
                    .map_err(|e| core_err(e.into()))?;
                ok_json(state)
            }
            "lyrics:suggestion" => {
                let track_id: u64 = arg(args, 0)?;
                self.refresh_social_credentials().await;
                let state = self
                    .lyrics
                    .suggestion(track_id)
                    .await
                    .map_err(|e| core_err(e.into()))?;
                ok_json(state)
            }
            "lyrics:review" => {
                self.refresh_social_credentials().await;
                let items = self.lyrics.review().await.map_err(|e| core_err(e.into()))?;
                ok_json(items)
            }
            "lyrics:decide" => {
                let id: u64 = arg(args, 0)?;
                let approve: bool = arg(args, 1)?;
                let track_id: u64 = arg(args, 2)?;
                self.refresh_social_credentials().await;
                self.lyrics
                    .decide(id, approve, track_id)
                    .await
                    .map_err(|e| core_err(e.into()))?;
                ok_null()
            }
            "lyrics:history" => {
                self.refresh_social_credentials().await;
                let items = self
                    .lyrics
                    .history()
                    .await
                    .map_err(|e| core_err(e.into()))?;
                ok_json(items)
            }

            "lyricsSync:status" => {
                if !self.host.capabilities().supports_whisper_desktop {
                    return ok_json(self.lyrics_sync.unavailable_status(
                        "Local lyrics auto-sync is not available on this platform",
                    ));
                }
                ok_json(self.lyrics_sync.status())
            }
            "lyricsSync:download" => {
                if !self.host.capabilities().supports_whisper_desktop {
                    return ok_json(self.lyrics_sync.unavailable_status(
                        "Local lyrics auto-sync is not available on this platform",
                    ));
                }
                if !self.settings.get().prefs.auto_sync_lyrics {
                    return ok_json(self.lyrics_sync.status());
                }
                let status = self.lyrics_sync.download_model();
                self.emit_typed(channels::LYRICS_SYNC_STATUS, &status);
                ok_json(status)
            }
            "lyricsSync:deleteModel" => {
                if !self.host.capabilities().supports_whisper_desktop {
                    return ok_json(self.lyrics_sync.unavailable_status(
                        "Local lyrics auto-sync is not available on this platform",
                    ));
                }
                let status = self.lyrics_sync.delete_model();
                self.emit_typed(channels::LYRICS_SYNC_STATUS, &status);
                ok_json(status)
            }
            "lyricsSync:before" => {
                let req: SyncRequest = arg(args, 0)?;
                let enabled = self.settings.get().prefs.auto_sync_lyrics;
                let supported = self.host.capabilities().supports_whisper_desktop;
                ok_json(self.lyrics_sync.before(&req, enabled, supported))
            }
            "lyricsSync:run" => {
                // Respect the AI voice-to-text disable flag and platform capability matrix:
                // return null immediately without touching Whisper.
                if !self.settings.get().prefs.auto_sync_lyrics
                    || !self.host.capabilities().supports_whisper_desktop
                {
                    return ok_null();
                }
                let req: SyncRequest = arg(args, 0)?;
                let pcm: Vec<f32> = arg(args, 1)?;
                let force = opt_arg::<bool>(args, 2)?.unwrap_or(false);
                match self
                    .lyrics_sync
                    .sync_words_with_force(&req, &pcm, force)
                    .await
                {
                    Ok(res) => ok_json(res),
                    Err(uniplayer_lyrics::LyricsSyncError::Cancelled) => ok_null(),
                    Err(err) => Err(AppErrorInfo::new(ErrorCode::Unavailable, err.to_string())),
                }
            }
            "lyricsSync:cancel" => {
                self.lyrics_sync.cancel();
                ok_null()
            }

            "import:read" => {
                let text: String = arg(args, 0)?;
                let list = self
                    .import
                    .read_import(&text)
                    .await
                    .map_err(|e| core_err(e.into()))?;
                ok_json(list)
            }
            "import:vk" => Err(AppErrorInfo::new(
                ErrorCode::Unavailable,
                "VK import requires an interactive window in the platform shell",
            )),
            "import:vkBookmark" => ok_null(),
            "import:match" => {
                let item: ImportItem = arg(args, 0)?;
                let matched = self
                    .import
                    .match_item(self.provider.as_ref(), &item)
                    .await
                    .map_err(|e| core_err(e.into()))?;
                ok_json(matched)
            }

            _ => Err(AppErrorInfo::new(
                ErrorCode::NotFound,
                format!("unknown channel: {channel}"),
            )),
        }
    }

    async fn dispatch_audio_system(
        &self,
        channel: &str,
        args: &[Value],
    ) -> Result<Value, AppErrorInfo> {
        match channel {
            "audio:command" => {
                let cmd: AudioCommand = arg(args, 0)?;
                self.audio.send(cmd).await.map_err(core_err)?;
                ok_null()
            }
            "audio:devices" => ok_json(self.audio.list_output_devices().await.map_err(core_err)?),
            "audio:diagnostics" => ok_json(self.audio.diagnostics().await),
            "app:capabilities" => ok_json(self.host.capabilities()),
            "app:info" => {
                let info = AppInfo {
                    version: self.config.app_version.clone(),
                    portable: self.config.portable,
                    packaged: self.config.packaged,
                    logs_dir: self.host.paths().logs_dir.to_string_lossy().to_string(),
                    builtin_proxy: self.http.has_builtin_proxy(),
                    proxy_route: self.http.route(),
                    memory_saver: self.config.memory_saver,
                };
                ok_json(info)
            }
            "app:relaunch" => ok_null(),

            "store:get" => ok_json(self.settings.get()),
            "store:set" => {
                let patch = args
                    .first()
                    .cloned()
                    .ok_or_else(|| bad_arg("missing patch argument"))?;
                if !patch.is_object() {
                    return Err(bad_arg("store:set expects a JSON object patch"));
                }
                let prev_state = self.settings.get();
                let prev_prefs = prev_state.prefs.clone();
                let mut merged = serde_json::to_value(prev_state)
                    .map_err(|e| AppErrorInfo::new(ErrorCode::Unknown, e.to_string()))?;
                deep_merge_json(&mut merged, patch);
                let next_state: uniplayer_types::RendererState = serde_json::from_value(merged)
                    .map_err(|e| bad_arg(format!("invalid state patch: {e}")))?;
                let next_prefs = next_state.prefs.clone();
                self.settings.update(|state| {
                    *state = next_state;
                });
                if next_prefs.accurate_sync != prev_prefs.accurate_sync {
                    self.lyrics_sync.set_accurate(next_prefs.accurate_sync);
                }
                if let Some(ref web) = self.web_provider {
                    if next_prefs.stream_quality != prev_prefs.stream_quality {
                        web.set_stream_quality(next_prefs.stream_quality);
                    }
                    if (next_prefs.substitute_tolerance - prev_prefs.substitute_tolerance).abs()
                        > f64::EPSILON
                    {
                        web.set_substitute_tolerance(next_prefs.substitute_tolerance);
                    }
                }
                if next_prefs.proxy != prev_prefs.proxy {
                    let target_changed = next_prefs.proxy.url != prev_prefs.proxy.url
                        || next_prefs.proxy.username != prev_prefs.proxy.username;
                    let password = if target_changed {
                        if let Err(err) = self.vault.delete(SECRET_PROXY_PASSWORD).await {
                            tracing::warn!(%err, "failed to clear stale proxy password");
                        }
                        None
                    } else {
                        self.vault.get(SECRET_PROXY_PASSWORD).await.ok().flatten()
                    };
                    let _ = self.http.apply_settings(next_prefs.proxy, password);
                }
                ok_null()
            }

            "shell:open" => {
                let url: String = arg(args, 0)?;
                self.host.open_external_url(&url).await.map_err(core_err)?;
                ok_null()
            }
            "clipboard:write" => {
                let text: String = arg(args, 0)?;
                self.host.clipboard_write(&text).await.map_err(core_err)?;
                ok_null()
            }
            "clipboard:read" => ok_json(self.host.clipboard_read().await.map_err(core_err)?),

            "player:state" => {
                // Platform shells listen to player info for tray tooltips and media session updates.
                ok_null()
            }
            "hotkeys:suspend" | "popup:preview" => ok_null(),

            "win:minimize" | "win:toggleMaximize" | "win:close" => ok_null(),

            "bg:pick" | "bg:steamOpen" => ok_null(),
            "bg:steamFind" => ok_json(json!({
                "found": false,
                "id": "",
                "reason": "missing"
            })),
            "bg:keepImport" => {
                let url: String = arg(args, 0)?;
                ok_json(json!({ "file": url, "type": "video" }))
            }
            "bg:saveVideo" => {
                let data: Vec<u8> = arg(args, 0)?;
                let bg_dir = self.host.paths().data_dir.join(BG_DIR_NAME);
                tokio::fs::create_dir_all(&bg_dir)
                    .await
                    .map_err(|e| AppErrorInfo::new(ErrorCode::Unknown, e.to_string()))?;
                let filename = format!("bg-{}.mp4", now_unix_ms());
                tokio::fs::write(bg_dir.join(&filename), &data)
                    .await
                    .map_err(|e| AppErrorInfo::new(ErrorCode::Unknown, e.to_string()))?;
                ok_json(json!({ "file": filename, "type": "video" }))
            }
            "bg:size" => {
                let file: String = arg(args, 0)?;
                if !is_safe_bg_filename(&file) {
                    return ok_json(0_u64);
                }
                let path = self.host.paths().data_dir.join(BG_DIR_NAME).join(file);
                let size = tokio::fs::metadata(path)
                    .await
                    .map(|m| m.len())
                    .unwrap_or(0);
                ok_json(size)
            }

            "log:write" => {
                let message: String = arg(args, 0)?;
                let sanitized = sanitize_diagnostic_text(&message);
                tracing::info!(target: "renderer", "{sanitized}");
                let log_path = self.host.paths().logs_dir.join("session.log");
                let ts = format_utc_timestamp_ms(now_unix_ms());
                let line = format!("[{ts}] [renderer] {sanitized}");
                if let Err(err) = append_rotating_log(&log_path, &line) {
                    tracing::warn!(error = %err, "failed to append renderer log line");
                }
                ok_null()
            }
            "diag:openLogs" => {
                let logs_dir = self.host.paths().logs_dir.clone();
                std::fs::create_dir_all(&logs_dir)
                    .map_err(|e| AppErrorInfo::new(ErrorCode::Unknown, e.to_string()))?;
                self.host.open_path(&logs_dir).await.map_err(core_err)?;
                ok_null()
            }
            "diag:clearCache" => {
                let cache_dir = self.host.paths().cache_dir.clone();
                let data_dir = self.host.paths().data_dir.clone();
                let logs_dir = self.host.paths().logs_dir.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    clear_cache_dir_safely(&cache_dir, &data_dir, &logs_dir);
                })
                .await;
                ok_null()
            }
            "diag:report" => {
                let now_ms = now_unix_ms();
                let unix_ts = now_ms / 1_000;
                let logs_dir = self.host.paths().logs_dir.clone();
                let audio_diag = self.audio.diagnostics().await;
                let devices_res = self.audio.list_output_devices().await;
                let prefs = self.settings.get().prefs;

                let mut raw = String::new();
                let _ = writeln!(raw, "UniPlayer Diagnostic Report");
                let _ = writeln!(raw, "Generated: {}", format_utc_timestamp_ms(now_ms));
                let _ = writeln!(raw, "App Version: {}", self.config.app_version);
                let _ = writeln!(raw, "OS: {:?}", self.host.platform());
                let _ = writeln!(raw, "Packaged: {}", self.config.packaged);
                let _ = writeln!(raw, "Portable: {}", self.config.portable);
                let _ = writeln!(raw, "Memory Saver: {}", self.config.memory_saver);
                let _ = writeln!(raw, "PID: {}", std::process::id());
                let _ = writeln!(raw);

                let _ = writeln!(raw, "=== Audio Diagnostics ===");
                let _ = writeln!(raw, "Backend: {}", audio_diag.backend);
                let _ = writeln!(raw, "Available: {}", audio_diag.available);
                let _ = writeln!(raw, "Position Sec: {:.3}", audio_diag.position_sec);
                let _ = writeln!(raw, "Buffer Frames: {}", audio_diag.buffer_frames);
                let _ = writeln!(raw, "Output Rate Hz: {}", audio_diag.output_rate);
                let _ = writeln!(raw, "Callbacks Total: {}", audio_diag.callbacks_total);
                let _ = writeln!(raw, "Frames Rendered: {}", audio_diag.frames_rendered);
                let _ = writeln!(raw, "Pre-Gain Peak: {:.4}", audio_diag.pre_gain_peak);
                let _ = writeln!(raw, "Post-Gain Peak: {:.4}", audio_diag.post_gain_peak);
                let _ = writeln!(raw, "Volume: {:.3}", audio_diag.volume);
                let _ = writeln!(raw, "Muted: {}", audio_diag.muted);
                let _ = writeln!(raw, "Gain Seq: {}", audio_diag.gain_seq);
                let _ = writeln!(
                    raw,
                    "Requested Device ID: {}",
                    audio_diag
                        .requested_device_id
                        .as_deref()
                        .unwrap_or("default")
                );
                let _ = writeln!(
                    raw,
                    "Active Device ID: {}",
                    audio_diag.active_device_id.as_deref().unwrap_or("none")
                );
                let _ = writeln!(
                    raw,
                    "Active Device Name: {}",
                    audio_diag.active_device_name.as_deref().unwrap_or("none")
                );
                let _ = writeln!(
                    raw,
                    "Output Error: {}",
                    audio_diag.output_error.as_deref().unwrap_or("none")
                );
                match devices_res {
                    Ok(devices) => {
                        let _ = writeln!(raw, "Output Devices ({}):", devices.len());
                        for dev in devices {
                            let mark = if dev.is_default { "*" } else { " " };
                            let _ = writeln!(raw, "  [{mark}] {} (id={})", dev.name, dev.id);
                        }
                    }
                    Err(err) => {
                        let _ = writeln!(raw, "Output Devices: error ({err})");
                    }
                }
                let _ = writeln!(raw);

                let _ = writeln!(raw, "=== Settings Snapshot (non-sensitive) ===");
                let _ = writeln!(raw, "Proxy Mode: {:?}", prefs.proxy.mode);
                let _ = writeln!(raw, "Crossfade Sec: {:.2}", prefs.crossfade);
                let _ = writeln!(raw, "Normalize Volume: {}", prefs.normalize_volume);
                let _ = writeln!(raw, "Normalize Level: {:?}", prefs.normalize_level);
                let _ = writeln!(raw, "EQ Enabled: {}", prefs.eq.enabled);
                let _ = writeln!(raw, "Lite Mode: {}", prefs.look.lite);
                let _ = writeln!(raw, "Check Updates: {}", prefs.check_updates);
                let _ = writeln!(raw, "Close To Tray: {}", prefs.close_to_tray);
                let _ = writeln!(raw);

                let session_path = logs_dir.join("session.log");
                let crash_path = logs_dir.join("crash.log");
                let (session_tail, crash_tail) = tokio::task::spawn_blocking(move || {
                    (
                        read_sanitized_log_tail(&session_path, REPORT_LOG_TAIL_BYTES),
                        read_sanitized_log_tail(&crash_path, REPORT_LOG_TAIL_BYTES),
                    )
                })
                .await
                .unwrap_or_else(|_| ("(read error)\n".to_string(), "(read error)\n".to_string()));

                let _ = writeln!(raw, "=== session.log (tail <= 64 KiB) ===");
                raw.push_str(&session_tail);
                if !session_tail.ends_with('\n') {
                    raw.push('\n');
                }
                let _ = writeln!(raw, "=== crash.log (tail <= 64 KiB) ===");
                raw.push_str(&crash_tail);
                if !crash_tail.ends_with('\n') {
                    raw.push('\n');
                }

                let sanitized = sanitize_diagnostic_text(&raw);
                let bounded = truncate_utf8_to_bytes(&sanitized, REPORT_MAX_BYTES);

                if let Err(err) = tokio::fs::create_dir_all(&logs_dir).await {
                    tracing::warn!(error = %err, "failed to create logs dir for diagnostic report");
                    return ok_json(false);
                }
                let report_path = logs_dir.join(format!("uniplayer-report-{unix_ts}.txt"));
                match write_file_atomic_async(
                    &report_path,
                    bounded.as_bytes(),
                    &AtomicWriteOptions::default(),
                    || false,
                )
                .await
                {
                    Ok(()) => {
                        let _ = self.host.open_path(&logs_dir).await;
                        ok_json(true)
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "failed to write diagnostic report");
                        ok_json(false)
                    }
                }
            }
            "diag:netcheck" => ok_json(run_netcheck(&self.http).await),

            "proxy:setPassword" => {
                let password: String = arg(args, 0)?;
                let trimmed = password.trim();
                let proxy = self.settings.get().prefs.proxy;
                if trimmed.is_empty() {
                    self.vault
                        .delete(SECRET_PROXY_PASSWORD)
                        .await
                        .map_err(|e| core_err(CoreError::Store(e)))?;
                    let _ = self.http.apply_settings(proxy, None);
                    ok_json(false)
                } else {
                    self.vault
                        .set(SECRET_PROXY_PASSWORD, trimmed)
                        .await
                        .map_err(|e| core_err(CoreError::Store(e)))?;
                    let _ = self.http.apply_settings(proxy, Some(trimmed.to_string()));
                    ok_json(true)
                }
            }
            "proxy:hasPassword" => {
                let has = self
                    .vault
                    .get(SECRET_PROXY_PASSWORD)
                    .await
                    .map_err(|e| core_err(CoreError::Store(e)))?
                    .is_some();
                ok_json(has)
            }

            "update:check" => {
                let status = self.updater.check().await.map_err(core_err)?;
                self.emit_typed(channels::UPDATE_STATUS, &status);
                ok_json(status)
            }
            "update:download" => {
                self.updater.download().await.map_err(core_err)?;
                ok_null()
            }
            "update:install" => {
                self.updater.install().await.map_err(core_err)?;
                ok_null()
            }
            "update:installNow" => {
                let tx = self.events_tx.clone();
                let last_emitted = Arc::new(std::sync::Mutex::new(None::<UpdateStatus>));
                let progress_last = Arc::clone(&last_emitted);
                let progress = Box::new(move |status: UpdateStatus| {
                    if let Ok(mut guard) = progress_last.lock() {
                        *guard = Some(status.clone());
                    }
                    let _ = tx.send(crate::events::RuntimeEvent::from_serializable(
                        channels::UPDATE_STATUS,
                        &status,
                    ));
                });
                let status = self.updater.install_now(progress).await.map_err(core_err)?;
                let already_emitted = last_emitted
                    .lock()
                    .ok()
                    .is_some_and(|guard| guard.as_ref() == Some(&status));
                if !already_emitted {
                    self.emit_typed(channels::UPDATE_STATUS, &status);
                }
                ok_json(status)
            }

            _ => Err(AppErrorInfo::new(
                ErrorCode::NotFound,
                format!("unknown channel: {channel}"),
            )),
        }
    }
}

/// Ensures `Arc` remains imported cleanly for callers inspecting runtime internals.
#[allow(dead_code)]
fn _assert_send_sync<T: Send + Sync>() {}
#[allow(dead_code)]
fn _check_runtime_bounds() {
    _assert_send_sync::<Arc<UniPlayerRuntime>>();
}
