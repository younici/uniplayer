//! Desktop SoundCloud sign-in flows: native in-app WebView window (`auth:window`) with
//! cookie extraction and loopback HTTP helper server (`auth:browser`) with bookmarklet callback.

use std::fmt::Write as _;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use rand::RngCore;
use tauri::webview::NewWindowResponse;
use tauri::{AppHandle, Manager, Runtime, WebviewUrl, WebviewWindowBuilder, WindowEvent};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{oneshot, watch};
use uniplayer_runtime::UniPlayerRuntime;
use uniplayer_runtime::events::channels;
use uniplayer_sc::{is_valid_token, matches_active_nonce, parse_flexible_token};
use uniplayer_types::{AppErrorInfo, AuthStatus, ErrorCode, Language};
use url::Url;

const SIGNIN_WINDOW_LABEL: &str = "soundcloud-signin";
const SOUNDCLOUD_SIGNIN_URL: &str = "https://soundcloud.com/signin";
const LOOPBACK_PORTS: [u16; 4] = [45821, 45822, 45823, 0];
const WAIT_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const GRACE_SHUTDOWN: Duration = Duration::from_secs(5);
const COOKIE_POLL_INTERVAL: Duration = Duration::from_millis(450);
const MAX_HTTP_HEADER_BYTES: usize = 8192;

/// Transparent 1x1 GIF returned by `GET /ping` so the bookmarklet can probe the loopback server.
const PIXEL_GIF: &[u8] = &[
    0x47, 0x49, 0x46, 0x38, 0x39, 0x61, 0x01, 0x00, 0x01, 0x00, 0x80, 0x00, 0x00, 0x00, 0x00, 0x00,
    0xff, 0xff, 0xff, 0x21, 0xf9, 0x04, 0x01, 0x00, 0x00, 0x00, 0x00, 0x2c, 0x00, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x01, 0x00, 0x00, 0x02, 0x02, 0x44, 0x01, 0x00, 0x3b,
];

/// Acquires a [`Mutex`] guard without panicking if an earlier holder poisoned the lock.
fn lock_unpoison<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Generates a 256-bit hex-encoded CSRF nonce for browser OAuth callbacks and deep links.
pub fn generate_oauth_nonce() -> String {
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Returns `true` if `url` points to Google's OAuth endpoints, which refuse embedded WebViews.
fn is_google_oauth_url(url: &Url) -> bool {
    let Some(host) = url.host_str().map(str::to_ascii_lowercase) else {
        return false;
    };
    if host.starts_with("accounts.google.") {
        return true;
    }
    host.contains(".google.") && url.path().starts_with("/o/oauth2")
}

/// Returns `true` if `url` is an allowed SoundCloud or federated OAuth popup destination.
fn is_allowed_oauth_popup(url: &Url) -> bool {
    if url.as_str() == "about:blank" {
        return true;
    }
    if url.scheme() != "https" {
        return false;
    }
    let Some(host) = url.host_str().map(str::to_ascii_lowercase) else {
        return false;
    };
    matches!(
        host.as_str(),
        "soundcloud.com" | "apple.com" | "facebook.com" | "fbcdn.net"
    ) || host.ends_with(".soundcloud.com")
        || host.ends_with(".apple.com")
        || host.ends_with(".facebook.com")
        || host.ends_with(".fbcdn.net")
}

/// Returns `true` when `domain` belongs to `soundcloud.com` (with or without a leading dot).
fn is_soundcloud_cookie_domain(domain: Option<&str>) -> bool {
    let Some(raw) = domain else {
        return false;
    };
    let clean = raw.trim().trim_start_matches('.').to_ascii_lowercase();
    clean == "soundcloud.com" || clean.ends_with(".soundcloud.com")
}

/// Extracts a valid SoundCloud `oauth_token` value from cookie `(name, value, domain)` tuples,
/// skipping any token matching `prev_token`.
fn extract_soundcloud_token<'a, I>(cookies: I, prev_token: Option<&str>) -> Option<String>
where
    I: IntoIterator<Item = (&'a str, &'a str, Option<&'a str>)>,
{
    for (name, value, domain) in cookies {
        if name != "oauth_token" {
            continue;
        }
        if !is_soundcloud_cookie_domain(domain) {
            continue;
        }
        let trimmed = value.trim();
        if !is_valid_token(trimmed) {
            continue;
        }
        if prev_token.is_some_and(|prev| prev == trimmed) {
            continue;
        }
        return Some(trimmed.to_string());
    }
    None
}

/// Validates that an HTTP `Host` header targets `127.0.0.1:<port>` to prevent DNS rebinding.
fn is_valid_loopback_host(host: &str) -> bool {
    let Some(port_str) = host.trim().strip_prefix("127.0.0.1:") else {
        return false;
    };
    !port_str.is_empty() && port_str.bytes().all(|b| b.is_ascii_digit())
}

/// Resolves the UI language for browser helper HTML pages from `prefs.language` or OS locale.
fn resolve_ui_lang(lang: Language) -> &'static str {
    match lang {
        Language::En => "en",
        Language::Ru => "ru",
        Language::Uk => "uk",
        Language::Auto => {
            let env_lang = std::env::var("LC_ALL")
                .or_else(|_| std::env::var("LANG"))
                .unwrap_or_default()
                .to_ascii_lowercase();
            if env_lang.starts_with("uk") {
                "uk"
            } else if env_lang.starts_with("ru") || env_lang.starts_with("be") {
                "ru"
            } else {
                "en"
            }
        }
    }
}

/// Escapes HTML special characters for safe interpolation inside helper and result pages.
fn escape_html(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

/// Percent-encodes a UTF-8 string using RFC 3986 unreserved characters (matching JS `encodeURIComponent`).
fn encode_uri_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            )
        {
            out.push(char::from(byte));
        } else {
            let _ = write!(&mut out, "%{byte:02X}");
        }
    }
    out
}

/// Manages the temporary loopback HTTP server backing desktop "Sign in with your browser".
pub struct BrowserSignInManager {
    active_oauth_nonce: Arc<Mutex<Option<String>>>,
    shutdown: Mutex<Option<watch::Sender<bool>>>,
}

#[derive(Clone)]
struct CompletedSignIn {
    username: Option<String>,
}

struct LoopbackServerContext<R: Runtime> {
    app: AppHandle<R>,
    runtime: Arc<UniPlayerRuntime>,
    active_oauth_nonce: Arc<Mutex<Option<String>>>,
    expected_nonce: String,
    port: u16,
    lang: &'static str,
    completed: Arc<Mutex<Option<CompletedSignIn>>>,
    shutdown_tx: watch::Sender<bool>,
}

impl BrowserSignInManager {
    /// Creates a manager sharing `active_oauth_nonce` with the `uniplayer://` deep-link handler.
    #[must_use]
    pub fn new(active_oauth_nonce: Arc<Mutex<Option<String>>>) -> Self {
        Self {
            active_oauth_nonce,
            shutdown: Mutex::new(None),
        }
    }

    /// Starts (or restarts) the loopback helper server and opens its start page in the system browser.
    pub async fn start<R: Runtime + 'static>(
        &self,
        app: AppHandle<R>,
        runtime: Arc<UniPlayerRuntime>,
    ) -> Result<(), AppErrorInfo> {
        self.stop();

        let listener = bind_loopback().await.map_err(|err| {
            AppErrorInfo::new(
                ErrorCode::Unavailable,
                format!("failed to start local browser sign-in helper: {err}"),
            )
        })?;
        let port = listener
            .local_addr()
            .map_err(|err| {
                AppErrorInfo::new(
                    ErrorCode::Unavailable,
                    format!("failed to inspect local helper port: {err}"),
                )
            })?
            .port();

        let nonce = generate_oauth_nonce();
        *lock_unpoison(&self.active_oauth_nonce) = Some(nonce.clone());

        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        *lock_unpoison(&self.shutdown) = Some(shutdown_tx.clone());

        let lang = resolve_ui_lang(runtime.settings.get().prefs.language);
        let ctx = Arc::new(LoopbackServerContext {
            app,
            runtime: Arc::clone(&runtime),
            active_oauth_nonce: Arc::clone(&self.active_oauth_nonce),
            expected_nonce: nonce.clone(),
            port,
            lang,
            completed: Arc::new(Mutex::new(None)),
            shutdown_tx,
        });

        let task_ctx = Arc::clone(&ctx);
        tauri::async_runtime::spawn(async move {
            let expire = tokio::time::sleep(WAIT_TIMEOUT);
            tokio::pin!(expire);
            loop {
                tokio::select! {
                    _ = &mut expire => break,
                    changed = shutdown_rx.changed() => {
                        if changed.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    accepted = listener.accept() => {
                        match accepted {
                            Ok((stream, _peer)) => {
                                let req_ctx = Arc::clone(&task_ctx);
                                tauri::async_runtime::spawn(async move {
                                    handle_connection(stream, req_ctx).await;
                                });
                            }
                            Err(err) => {
                                tracing::warn!(error = %err, "browser sign-in accept error");
                                break;
                            }
                        }
                    }
                }
            }
            let mut guard = lock_unpoison(&task_ctx.active_oauth_nonce);
            if guard.as_deref() == Some(task_ctx.expected_nonce.as_str()) {
                *guard = None;
            }
        });

        let start_url = format!("http://127.0.0.1:{port}/start/{nonce}");
        if let Err(err) = runtime.host.open_external_url(&start_url).await {
            self.stop();
            return Err(AppErrorInfo::new(
                ErrorCode::Unavailable,
                format!("failed to open system browser: {err}"),
            ));
        }

        Ok(())
    }

    /// Stops any running loopback helper server and clears the active OAuth CSRF nonce.
    pub fn stop(&self) {
        if let Some(tx) = lock_unpoison(&self.shutdown).take() {
            let _ = tx.send(true);
        }
        *lock_unpoison(&self.active_oauth_nonce) = None;
    }
}

/// Attempts to bind a loopback TCP listener on `127.0.0.1` across the preferred ports.
async fn bind_loopback() -> std::io::Result<TcpListener> {
    let mut last_err = None;
    for port in LOOPBACK_PORTS {
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        match TcpListener::bind(addr).await {
            Ok(listener) => return Ok(listener),
            Err(err) => last_err = Some(err),
        }
    }
    Err(last_err.unwrap_or_else(|| std::io::Error::other("could not bind loopback port")))
}

/// Parsed HTTP/1.1 request line and `Host` header.
struct ParsedHttpRequest {
    method: String,
    target: String,
    host: String,
}

/// Parses the minimal HTTP/1.1 request head needed for the loopback helper routes.
fn parse_http_request(raw: &[u8]) -> Option<ParsedHttpRequest> {
    let text = std::str::from_utf8(raw).ok()?;
    let mut lines = text.split("\r\n");
    let request_line = lines.next()?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?.to_string();
    let target = parts.next()?.to_string();
    let mut host = String::new();
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("host") {
                host = value.trim().to_string();
                break;
            }
        }
    }
    Some(ParsedHttpRequest {
        method,
        target,
        host,
    })
}

/// Writes a complete HTTP/1.1 response with strict no-cache and no-referrer headers.
async fn write_http_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    content_type: &str,
    body: &[u8],
) {
    let header = format!(
        "HTTP/1.1 {status} {reason}\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {}\r\n\
         Cache-Control: no-store\r\n\
         Referrer-Policy: no-referrer\r\n\
         Connection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(header.as_bytes()).await;
    if !body.is_empty() {
        let _ = stream.write_all(body).await;
    }
    let _ = stream.shutdown().await;
}

/// Reads and dispatches a single HTTP connection on the loopback helper server.
async fn handle_connection<R: Runtime + 'static>(
    mut stream: TcpStream,
    ctx: Arc<LoopbackServerContext<R>>,
) {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    let read_result = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let n = stream.read(&mut chunk).await?;
            if n == 0 {
                break;
            }
            let remaining = MAX_HTTP_HEADER_BYTES.saturating_sub(buf.len());
            buf.extend_from_slice(&chunk[..n.min(remaining)]);
            if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() >= MAX_HTTP_HEADER_BYTES {
                break;
            }
        }
        Ok::<(), std::io::Error>(())
    })
    .await;

    if !matches!(read_result, Ok(Ok(()))) || buf.is_empty() {
        return;
    }

    let Some(req) = parse_http_request(&buf) else {
        write_http_response(
            &mut stream,
            400,
            "Bad Request",
            "text/plain; charset=utf-8",
            b"Bad request",
        )
        .await;
        return;
    };

    if !is_valid_loopback_host(&req.host) {
        write_http_response(
            &mut stream,
            403,
            "Forbidden",
            "text/plain; charset=utf-8",
            b"Forbidden",
        )
        .await;
        return;
    }

    let Ok(parsed_url) = Url::parse(&format!("http://127.0.0.1:{}{}", ctx.port, req.target)) else {
        write_http_response(
            &mut stream,
            400,
            "Bad Request",
            "text/plain; charset=utf-8",
            b"Bad request",
        )
        .await;
        return;
    };

    if req.method != "GET" {
        write_http_response(
            &mut stream,
            405,
            "Method Not Allowed",
            "text/plain; charset=utf-8",
            b"Method not allowed",
        )
        .await;
        return;
    }

    let path = parsed_url.path();
    if path == "/favicon.ico" {
        write_http_response(&mut stream, 204, "No Content", "text/plain", &[]).await;
        return;
    }

    if path == "/ping" {
        write_http_response(&mut stream, 200, "OK", "image/gif", PIXEL_GIF).await;
        return;
    }

    if let Some(req_nonce) = path.strip_prefix("/status/") {
        if !matches_active_nonce(Some(req_nonce), &ctx.expected_nonce) {
            write_http_response(
                &mut stream,
                404,
                "Not Found",
                "text/plain; charset=utf-8",
                b"Not found",
            )
            .await;
            return;
        }
        let payload = {
            let guard = lock_unpoison(&ctx.completed);
            serde_json::json!({
                "done": guard.is_some(),
                "username": guard.as_ref().and_then(|c| c.username.clone()),
            })
        };
        write_http_response(
            &mut stream,
            200,
            "OK",
            "application/json; charset=utf-8",
            payload.to_string().as_bytes(),
        )
        .await;
        return;
    }

    if let Some(req_nonce) = path.strip_prefix("/start/") {
        if !matches_active_nonce(Some(req_nonce), &ctx.expected_nonce) {
            write_http_response(
                &mut stream,
                404,
                "Not Found",
                "text/plain; charset=utf-8",
                b"Not found",
            )
            .await;
            return;
        }
        let html = render_helper_page(ctx.lang, ctx.port, &ctx.expected_nonce);
        write_http_response(
            &mut stream,
            200,
            "OK",
            "text/html; charset=utf-8",
            html.as_bytes(),
        )
        .await;
        return;
    }

    if path == "/callback" {
        let mut req_nonce = None;
        let mut raw_token = None;
        for (key, value) in parsed_url.query_pairs() {
            if key == "nonce" {
                req_nonce = Some(value.into_owned());
            } else if key == "token" {
                raw_token = Some(value.into_owned());
            }
        }

        let nonce_ok = matches_active_nonce(req_nonce.as_deref(), &ctx.expected_nonce);
        let token = raw_token.as_deref().and_then(parse_flexible_token);

        if !nonce_ok {
            let html = render_result_page(ctx.lang, false, copy_for(ctx.lang).failed);
            write_http_response(
                &mut stream,
                403,
                "Forbidden",
                "text/html; charset=utf-8",
                html.as_bytes(),
            )
            .await;
            return;
        }

        let Some(token) = token else {
            let html = render_result_page(ctx.lang, false, copy_for(ctx.lang).failed);
            write_http_response(
                &mut stream,
                400,
                "Bad Request",
                "text/html; charset=utf-8",
                html.as_bytes(),
            )
            .await;
            return;
        };

        match ctx.runtime.auth.set_token(&token).await {
            Ok(status) => {
                let username = status.user.as_ref().map(|u| u.username.clone());
                ctx.runtime.emit_typed(channels::AUTH_CHANGED, &status);
                *lock_unpoison(&ctx.completed) = Some(CompletedSignIn {
                    username: username.clone(),
                });
                {
                    let mut guard = lock_unpoison(&ctx.active_oauth_nonce);
                    if guard.as_deref() == Some(ctx.expected_nonce.as_str()) {
                        *guard = None;
                    }
                }
                crate::show_main_window(&ctx.app);
                let tx = ctx.shutdown_tx.clone();
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(GRACE_SHUTDOWN).await;
                    let _ = tx.send(true);
                });
                let copy = copy_for(ctx.lang);
                let msg = match username.as_deref() {
                    Some(name) if !name.is_empty() => copy.done_named.replace("{user}", name),
                    _ => copy.done_plain.to_string(),
                };
                let html = render_result_page(ctx.lang, true, &msg);
                write_http_response(
                    &mut stream,
                    200,
                    "OK",
                    "text/html; charset=utf-8",
                    html.as_bytes(),
                )
                .await;
            }
            Err(err) => {
                tracing::warn!(error = %err, "rejected SoundCloud token from loopback callback");
                ctx.runtime
                    .emit(channels::AUTH_BROWSER_REFUSED, serde_json::Value::Null);
                let html = render_result_page(ctx.lang, false, copy_for(ctx.lang).failed);
                write_http_response(
                    &mut stream,
                    200,
                    "OK",
                    "text/html; charset=utf-8",
                    html.as_bytes(),
                )
                .await;
            }
        }
        return;
    }

    write_http_response(
        &mut stream,
        404,
        "Not Found",
        "text/plain; charset=utf-8",
        b"Not found",
    )
    .await;
}

/// Opens a dedicated SoundCloud sign-in `WebviewWindow` and watches for the `oauth_token` cookie.
///
/// Uses an isolated (`incognito`) WebView store so stale cookies never block switching accounts,
/// polls `cookies()` via `spawn_blocking` (preventing Windows WebView2 deadlocks and avoiding
/// `wry`'s macOS `cookies_for_url` leading-dot domain mismatch), and falls back to the system
/// browser helper if the user clicks Google OAuth.
pub async fn sign_in_window<R: Runtime + 'static>(
    app: AppHandle<R>,
    runtime: Arc<UniPlayerRuntime>,
    browser_signin: Arc<BrowserSignInManager>,
) -> Result<AuthStatus, AppErrorInfo> {
    if let Some(existing) = app.get_webview_window(SIGNIN_WINDOW_LABEL) {
        let _ = existing.show();
        let _ = existing.unminimize();
        let _ = existing.set_focus();
        return runtime
            .auth
            .status()
            .await
            .map_err(|err| AppErrorInfo::new(err.code(), err.to_string()));
    }

    let signin_url = Url::parse(SOUNDCLOUD_SIGNIN_URL).map_err(|err| {
        AppErrorInfo::new(
            ErrorCode::Unavailable,
            format!("invalid SoundCloud sign-in URL: {err}"),
        )
    })?;

    let prev_token = runtime.auth.current_token();
    let google_triggered = Arc::new(AtomicBool::new(false));

    let nav_google = Arc::clone(&google_triggered);
    let nav_app = app.clone();
    let nav_rt = Arc::clone(&runtime);
    let nav_browser = Arc::clone(&browser_signin);

    let popup_google = Arc::clone(&google_triggered);
    let popup_app = app.clone();
    let popup_rt = Arc::clone(&runtime);
    let popup_browser = Arc::clone(&browser_signin);

    let win =
        WebviewWindowBuilder::new(&app, SIGNIN_WINDOW_LABEL, WebviewUrl::External(signin_url))
            .title("SoundCloud")
            .inner_size(520.0, 740.0)
            .min_inner_size(420.0, 560.0)
            .center()
            .decorations(true)
            .incognito(true)
            .focused(true)
            .on_navigation(move |url| {
                if is_google_oauth_url(url) {
                    if !nav_google.swap(true, Ordering::SeqCst) {
                        let app_clone = nav_app.clone();
                        let rt_clone = Arc::clone(&nav_rt);
                        let browser_clone = Arc::clone(&nav_browser);
                        tauri::async_runtime::spawn(async move {
                            if let Some(w) = app_clone.get_webview_window(SIGNIN_WINDOW_LABEL) {
                                let _ = w.close();
                            }
                            let _ = browser_clone.start(app_clone, rt_clone).await;
                        });
                    }
                    return false;
                }
                url.scheme() == "https" || url.as_str() == "about:blank"
            })
            .on_new_window(move |url, _features| {
                if is_google_oauth_url(&url) {
                    if !popup_google.swap(true, Ordering::SeqCst) {
                        let app_clone = popup_app.clone();
                        let rt_clone = Arc::clone(&popup_rt);
                        let browser_clone = Arc::clone(&popup_browser);
                        tauri::async_runtime::spawn(async move {
                            if let Some(w) = app_clone.get_webview_window(SIGNIN_WINDOW_LABEL) {
                                let _ = w.close();
                            }
                            let _ = browser_clone.start(app_clone, rt_clone).await;
                        });
                    }
                    return NewWindowResponse::Deny;
                }
                if is_allowed_oauth_popup(&url) {
                    return NewWindowResponse::Allow;
                }
                if url.scheme() == "https" {
                    let rt_clone = Arc::clone(&popup_rt);
                    let href = url.to_string();
                    tauri::async_runtime::spawn(async move {
                        let _ = rt_clone.host.open_external_url(&href).await;
                    });
                }
                NewWindowResponse::Deny
            })
            .build()
            .map_err(|err| {
                AppErrorInfo::new(
                    ErrorCode::Unavailable,
                    format!("failed to open SoundCloud sign-in window: {err}"),
                )
            })?;

    let (closed_tx, mut closed_rx) = oneshot::channel::<()>();
    let closed_tx = Mutex::new(Some(closed_tx));
    win.on_window_event(move |event| {
        if matches!(event, WindowEvent::Destroyed) {
            if let Some(tx) = lock_unpoison(&closed_tx).take() {
                let _ = tx.send(());
            }
        }
    });

    let mut ticker = tokio::time::interval(COOKIE_POLL_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let found_token: Option<String> = loop {
        tokio::select! {
            _ = &mut closed_rx => break None,
            _ = ticker.tick() => {
                if google_triggered.load(Ordering::SeqCst) {
                    break None;
                }
                let Some(live_win) = app.get_webview_window(SIGNIN_WINDOW_LABEL) else {
                    break None;
                };
                let prev = prev_token.clone();
                let candidate = tokio::task::spawn_blocking(move || {
                    let cookies = live_win.cookies().ok()?;
                    extract_soundcloud_token(
                        cookies.iter().map(|c| (c.name(), c.value(), c.domain())),
                        prev.as_deref(),
                    )
                })
                .await
                .ok()
                .flatten();

                if let Some(token) = candidate {
                    break Some(token);
                }
            }
        }
    };

    if let Some(token) = found_token {
        let status = runtime
            .auth
            .set_token(&token)
            .await
            .map_err(|err| AppErrorInfo::new(err.code(), err.to_string()))?;
        runtime.emit_typed(channels::AUTH_CHANGED, &status);
        if let Some(live_win) = app.get_webview_window(SIGNIN_WINDOW_LABEL) {
            let _ = live_win.close();
        }
        crate::show_main_window(&app);
        return Ok(status);
    }

    runtime
        .auth
        .status()
        .await
        .map_err(|err| AppErrorInfo::new(err.code(), err.to_string()))
}

// ---- Studio dark-glass helper & callback HTML pages -------------------------------------------

struct HelperCopy {
    title: &'static str,
    bar_hint: &'static str,
    h1: &'static str,
    lead: &'static str,
    drag_notice: &'static str,
    step1a: &'static str,
    step1b_prefix: &'static str,
    step2a: &'static str,
    step2_btn: &'static str,
    step2b: &'static str,
    step3: &'static str,
    no_bar_title: &'static str,
    no_bar_prefix: &'static str,
    no_bar_suffix: &'static str,
    copy_cmd: &'static str,
    copied_cmd: &'static str,
    done_named: &'static str,
    done_plain: &'static str,
    failed: &'static str,
    footer: &'static str,
}

fn copy_for(lang: &str) -> HelperCopy {
    match lang {
        "ru" => HelperCopy {
            title: "UniPlayer — вход через браузер",
            bar_hint: "↑ Панель закладок",
            h1: "Вход через браузер",
            lead: "Это займёт минуту, а в следующий раз — в один клик.",
            drag_notice: "Перетащите на панель закладок, а не нажимайте здесь.",
            step1a: "<b>Перетащите эту кнопку на панель закладок</b> (не нажимайте здесь):",
            step1b_prefix: "Нет панели закладок? Нажмите ",
            step2a: "<b>Откройте SoundCloud</b> и войдите как обычно:",
            step2_btn: "Открыть soundcloud.com/signin",
            step2b: "Уже вошли? Просто откройте <a href=\"https://soundcloud.com/\" target=\"_blank\" rel=\"noopener noreferrer\">soundcloud.com</a>.",
            step3: "<b>На soundcloud.com нажмите закладку «UniPlayer».</b> Она сразу передаст вход в UniPlayer на этом компьютере.",
            no_bar_title: "Без панели закладок",
            no_bar_prefix: "На soundcloud.com откройте консоль разработчика (",
            no_bar_suffix: "), вставьте эту команду, чтобы скопировать токен, затем нажмите <b>Вставить токен</b> в UniPlayer:",
            copy_cmd: "Скопировать команду",
            copied_cmd: "Скопировано",
            done_named: "Вы вошли как @{user} — эту вкладку можно закрыть.",
            done_plain: "Вы вошли — эту вкладку можно закрыть.",
            failed: "Не удалось завершить вход. Попробуйте ещё раз из UniPlayer.",
            footer: "Закладка лишь передаёт ваш вход SoundCloud в UniPlayer на этом компьютере; она никуда ничего не отправляет. Относитесь к ней как к паролю: не делитесь снимками экрана адреса, который она открывает.",
        },
        "uk" => HelperCopy {
            title: "UniPlayer — вхід через браузер",
            bar_hint: "↑ Панель закладок",
            h1: "Вхід через браузер",
            lead: "Це займе хвилину, а наступного разу — в один клік.",
            drag_notice: "Перетягніть на панель закладок, а не натискайте тут.",
            step1a: "<b>Перетягніть цю кнопку на панель закладок</b> (не натискайте тут):",
            step1b_prefix: "Немає панелі закладок? Натисніть ",
            step2a: "<b>Відкрийте SoundCloud</b> і увійдіть як зазвичай:",
            step2_btn: "Відкрити soundcloud.com/signin",
            step2b: "Уже ввійшли? Просто відкрийте <a href=\"https://soundcloud.com/\" target=\"_blank\" rel=\"noopener noreferrer\">soundcloud.com</a>.",
            step3: "<b>На soundcloud.com натисніть закладку «UniPlayer».</b> Вона одразу передасть вхід до UniPlayer на цьому комп'ютері.",
            no_bar_title: "Без панелі закладок",
            no_bar_prefix: "На soundcloud.com відкрийте консоль розробника (",
            no_bar_suffix: "), вставте цю команду, щоб скопіювати токен, а потім натисніть <b>Вставити токен</b> у UniPlayer:",
            copy_cmd: "Скопіювати команду",
            copied_cmd: "Скопійовано",
            done_named: "Ви ввійшли як @{user} — цю вкладку можна закрити.",
            done_plain: "Ви ввійшли — цю вкладку можна закрити.",
            failed: "Не вдалося завершити вхід. Спробуйте ще раз із UniPlayer.",
            footer: "Закладка лише передає ваш вхід SoundCloud до UniPlayer на цьому комп'ютері; вона нікуди нічого не надсилає. Ставтеся до неї як до пароля: не діліться знімками екрана адреси, яку вона відкриває.",
        },
        _ => HelperCopy {
            title: "UniPlayer — sign in with your browser",
            bar_hint: "↑ Bookmarks bar",
            h1: "Sign in with your browser",
            lead: "It takes a minute, and next time it's one click.",
            drag_notice: "Drag it up to the bookmarks bar instead of clicking.",
            step1a: "<b>Drag this pill to your bookmarks bar</b> (don't click it here):",
            step1b_prefix: "No bookmarks bar? Press ",
            step2a: "<b>Open SoundCloud</b> and sign in as usual:",
            step2_btn: "Open soundcloud.com/signin",
            step2b: "Already signed in? Just open <a href=\"https://soundcloud.com/\" target=\"_blank\" rel=\"noopener noreferrer\">soundcloud.com</a>.",
            step3: "<b>On soundcloud.com, click the “UniPlayer” bookmark.</b> It sends your sign-in straight back to UniPlayer on this computer.",
            no_bar_title: "Without bookmarks bar",
            no_bar_prefix: "On soundcloud.com, open DevTools Console (",
            no_bar_suffix: "), paste this command to copy your token, then click <b>Paste token</b> in UniPlayer:",
            copy_cmd: "Copy command",
            copied_cmd: "Copied",
            done_named: "Signed in as @{user} — you can close this tab.",
            done_plain: "Signed in — you can close this tab.",
            failed: "Could not complete sign-in. Please try again from UniPlayer.",
            footer: "The bookmark only passes your SoundCloud sign-in to UniPlayer on this computer; it sends nothing anywhere else. Treat it like a password: don't share screenshots of the address it opens.",
        },
    }
}

fn render_page_shell(lang: &str, title: &str, body: &str) -> String {
    format!(
        r#"<!doctype html>
<html lang="{lang}"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>{title}</title>
<style>
  :root {{ color-scheme: dark; }}
  * {{ box-sizing: border-box; }}
  body {{
    margin: 0; min-height: 100vh; display: grid; place-items: center; padding: 40px 16px;
    color: #ececef; font: 500 15px/1.55 -apple-system, BlinkMacSystemFont, "Segoe UI", system-ui, sans-serif; letter-spacing: -0.003em;
    background:
      radial-gradient(900px 600px at 18% 0%, rgba(178, 160, 230, 0.16), transparent 65%),
      radial-gradient(700px 500px at 100% 100%, rgba(110, 90, 190, 0.12), transparent 60%),
      #050506;
  }}
  main {{ width: 100%; max-width: 620px; }}
  .bar-hint {{ position: fixed; top: 10px; left: 22px; display: inline-flex; align-items: center; gap: 6px; padding: 5px 11px; border-radius: 999px; background: rgba(178, 160, 230, 0.12); border: 1px solid rgba(178, 160, 230, 0.25); color: rgb(206, 194, 244); font-size: 12px; pointer-events: none; }}
  .brand {{ display: flex; align-items: center; gap: 9px; margin: 0 0 14px 4px; font-weight: 600; font-size: 13px; }}
  .card {{ padding: 28px 28px 22px; border-radius: 10px; background: rgba(14, 14, 17, 0.72); border: 1px solid rgba(255, 255, 255, 0.075); backdrop-filter: blur(30px); box-shadow: 0 24px 70px rgba(0, 0, 0, 0.45); }}
  h1 {{ font-size: 24px; font-weight: 600; letter-spacing: -0.02em; line-height: 1.2; margin: 0 0 8px; }}
  .lead {{ color: #9b9ba4; margin: 0 0 22px; }}
  ol {{ list-style: none; padding: 0; margin: 0; counter-reset: step; }}
  li {{ position: relative; padding: 0 0 22px 44px; counter-increment: step; transition: opacity 0.2s; }}
  li::before {{
    content: counter(step); position: absolute; left: 0; top: -1px; width: 28px; height: 28px; border-radius: 50%;
    display: grid; place-items: center; font-size: 13px; font-weight: 600; color: rgb(178, 160, 230);
    background: rgba(178, 160, 230, 0.1); box-shadow: inset 0 0 0 1px rgba(178, 160, 230, 0.35); transition: all 0.2s;
  }}
  li:not(:last-child)::after {{ content: ""; position: absolute; left: 14px; top: 34px; bottom: 6px; width: 1px; background: rgba(255, 255, 255, 0.08); }}
  li.done {{ opacity: 0.65; }}
  li.done::before {{ content: "✓"; color: #b7f4c9; background: rgba(183, 244, 201, 0.14); box-shadow: inset 0 0 0 1px rgba(183, 244, 201, 0.4); }}
  li.active::before {{ color: #0b0b0d; background: rgb(178, 160, 230); box-shadow: 0 0 16px rgba(178, 160, 230, 0.45); }}
  b {{ font-weight: 600; }}
  .muted {{ color: #9b9ba4; font-size: 13px; }}
  a {{ color: rgb(178, 160, 230); text-decoration: none; }}
  a:hover {{ text-decoration: underline; }}
  .btn, .bookmark {{
    display: inline-flex; align-items: center; gap: 8px; margin: 10px 0 4px; padding: 9px 16px; border-radius: 7px; border: 0;
    background: #ececef; color: #0b0b0d; font: 600 13.5px/1.2 -apple-system, BlinkMacSystemFont, "Segoe UI", system-ui, sans-serif; cursor: pointer; text-decoration: none; transition: background 0.15s;
  }}
  .btn:hover, .bookmark:hover {{ background: #fff; text-decoration: none; }}
  .bookmark {{ border-radius: 999px; padding: 9px 18px; cursor: grab; box-shadow: 0 0 0 1px rgba(255, 255, 255, 0.15), 0 8px 20px rgba(0, 0, 0, 0.35); }}
  kbd {{ display: inline-block; padding: 0 6px; border-radius: 5px; background: rgba(255, 255, 255, 0.06); box-shadow: inset 0 0 0 1px rgba(255, 255, 255, 0.12); font: 500 12px/1.6 inherit; color: #ececef; }}
  details {{ margin: 8px 0 0; padding: 12px 14px; border-radius: 8px; background: rgba(255, 255, 255, 0.03); border: 1px solid rgba(255, 255, 255, 0.075); }}
  summary {{ cursor: pointer; font-size: 13px; font-weight: 600; color: #cfc9e6; }}
  pre {{ margin: 10px 0 8px; padding: 10px 12px; border-radius: 6px; background: rgba(0, 0, 0, 0.35); border: 1px solid rgba(255, 255, 255, 0.08); font: 400 12px/1.45 ui-monospace, Consolas, monospace; overflow-x: auto; color: #ececef; }}
  .foot {{ margin: 16px 0 0; padding-top: 16px; border-top: 1px solid rgba(255, 255, 255, 0.075); }}
  .ok {{ color: #b7f4c9; }}
  .err {{ color: #f6b3b3; }}
</style></head>
<body><main>
  <div class="brand">UniPlayer</div>
  <div class="card" id="card">{body}</div>
</main></body></html>"#,
        lang = escape_html(lang),
        title = escape_html(title),
        body = body,
    )
}

fn render_helper_page(lang: &str, port: u16, nonce: &str) -> String {
    let t = copy_for(lang);
    let mod_key = if cfg!(target_os = "macos") {
        "Cmd"
    } else {
        "Ctrl"
    };
    let enc_nonce = encode_uri_component(nonce);
    let callback_base = format!("http://127.0.0.1:{port}/callback?nonce={enc_nonce}&token=");
    let deep_link_base = format!("uniplayer://signin?nonce={enc_nonce}&token=");
    let bookmarklet = format!(
        r#"(()=>{{if(!/(^|\.)soundcloud\.com$/.test(location.hostname)){{location.href="https://soundcloud.com/signin";return}}const m=document.cookie.match(/(?:^|;\s*)oauth_token=([^;]+)/);if(!m){{location.href="https://soundcloud.com/signin";return}}const t=encodeURIComponent(m[1]),i=new Image();let d=0;const f=()=>{{if(d)return;d=1;location.href="{deep_link_base}"+t}};const k=setTimeout(f,400);i.onload=()=>{{if(d)return;d=1;clearTimeout(k);location.href="{callback_base}"+t}};i.onerror=()=>{{clearTimeout(k);f()}};i.src="http://127.0.0.1:{port}/ping?_="+Date.now()}})()"#
    );
    let href = format!("javascript:{}", encode_uri_component(&bookmarklet));
    let console_cmd =
        r#"copy((document.cookie.match(/(?:^|;\s*)oauth_token=([^;]+)/)||[])[1]||"")"#;
    let done_named_js = serde_json::to_string(t.done_named).unwrap_or_else(|_| "\"\"".to_string());
    let done_plain_js = serde_json::to_string(t.done_plain).unwrap_or_else(|_| "\"\"".to_string());
    let drag_notice_js =
        serde_json::to_string(t.drag_notice).unwrap_or_else(|_| "\"\"".to_string());
    let copied_cmd_js = serde_json::to_string(t.copied_cmd).unwrap_or_else(|_| "\"\"".to_string());

    let body = format!(
        r#"
  <div class="bar-hint">{bar_hint}</div>
  <h1>{h1}</h1>
  <p class="lead">{lead}</p>
  <ol>
    <li id="step1" class="active">{step1a}<br>
      <a class="bookmark" id="bm" href="{href}">UniPlayer</a><br>
      <span class="muted">{step1b_prefix}<kbd>{mod_key}</kbd>+<kbd>Shift</kbd>+<kbd>B</kbd>.</span></li>
    <li id="step2">{step2a}<br>
      <a class="btn" href="https://soundcloud.com/signin" target="_blank" rel="noopener noreferrer">{step2_btn}</a><br>
      <span class="muted">{step2b}</span></li>
    <li id="step3">{step3}</li>
  </ol>
  <details>
    <summary>{no_bar_title}</summary>
    <p class="muted">{no_bar_prefix}<kbd>{mod_key}</kbd>+<kbd>Shift</kbd>+<kbd>J</kbd>{no_bar_suffix}</p>
    <pre id="cmd">{console_cmd}</pre>
    <button type="button" class="btn" id="copyBtn">{copy_cmd}</button>
  </details>
  <p class="muted foot">{footer}</p>
  <script>
    const bm = document.getElementById("bm");
    bm.addEventListener("click", (e) => {{ e.preventDefault(); alert({drag_notice_js}); }});
    bm.addEventListener("dragend", () => {{
      document.getElementById("step1").className = "done";
      document.getElementById("step2").className = "active";
    }});
    document.getElementById("copyBtn").addEventListener("click", function () {{
      navigator.clipboard.writeText(document.getElementById("cmd").textContent).then(() => {{
        this.textContent = {copied_cmd_js};
      }});
    }});
    const poll = setInterval(async () => {{
      try {{
        const res = await fetch("/status/{enc_nonce}", {{ cache: "no-store" }});
        if (!res.ok) return;
        const data = await res.json();
        if (!data.done) return;
        clearInterval(poll);
        const msg = data.username ? {done_named_js}.replace("{{user}}", data.username) : {done_plain_js};
        const h1 = document.createElement("h1");
        h1.className = "ok";
        h1.textContent = msg;
        document.getElementById("card").replaceChildren(h1);
      }} catch {{}}
    }}, 1200);
  </script>"#,
        bar_hint = t.bar_hint,
        h1 = t.h1,
        lead = t.lead,
        step1a = t.step1a,
        href = href,
        step1b_prefix = t.step1b_prefix,
        mod_key = mod_key,
        step2a = t.step2a,
        step2_btn = t.step2_btn,
        step2b = t.step2b,
        step3 = t.step3,
        no_bar_title = t.no_bar_title,
        no_bar_prefix = t.no_bar_prefix,
        no_bar_suffix = t.no_bar_suffix,
        console_cmd = escape_html(console_cmd),
        copy_cmd = t.copy_cmd,
        footer = t.footer,
        drag_notice_js = drag_notice_js,
        copied_cmd_js = copied_cmd_js,
        enc_nonce = enc_nonce,
        done_named_js = done_named_js,
        done_plain_js = done_plain_js,
    );

    render_page_shell(lang, t.title, &body)
}

fn render_result_page(lang: &str, ok: bool, message: &str) -> String {
    let class = if ok { "ok" } else { "err" };
    let close_script = if ok {
        "<script>setTimeout(()=>{try{window.close()}catch{}},1500)</script>"
    } else {
        ""
    };
    let body = format!(
        r#"<h1 class="{class}">{}</h1>{close_script}"#,
        escape_html(message)
    );
    render_page_shell(lang, "UniPlayer", &body)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn google_oauth_detection() {
        assert!(is_google_oauth_url(
            &Url::parse("https://accounts.google.com/o/oauth2/v2/auth").unwrap()
        ));
        assert!(is_google_oauth_url(
            &Url::parse("https://www.google.com/o/oauth2/auth").unwrap()
        ));
        assert!(!is_google_oauth_url(
            &Url::parse("https://soundcloud.com/signin").unwrap()
        ));
    }

    #[test]
    fn allowed_oauth_popup_hosts() {
        assert!(is_allowed_oauth_popup(
            &Url::parse("https://secure.soundcloud.com/connect").unwrap()
        ));
        assert!(is_allowed_oauth_popup(
            &Url::parse("https://appleid.apple.com/auth/authorize").unwrap()
        ));
        assert!(is_allowed_oauth_popup(
            &Url::parse("https://www.facebook.com/v18.0/dialog/oauth").unwrap()
        ));
        assert!(!is_allowed_oauth_popup(
            &Url::parse("https://evil.example/phish").unwrap()
        ));
        assert!(!is_allowed_oauth_popup(
            &Url::parse("http://soundcloud.com/signin").unwrap()
        ));
    }

    #[test]
    fn extracts_leading_dot_soundcloud_oauth_cookie() {
        let valid = "2-123456-987654321-AbCdEfGhIjKlMn";
        let prev = "2-111111-222222222-OldTokenValue1";
        let cookies = [
            ("oauth_token", valid, Some(".evil.com")),
            ("oauth_token", prev, Some(".soundcloud.com")),
            ("other", valid, Some(".soundcloud.com")),
            ("oauth_token", valid, Some(".soundcloud.com")),
        ];
        assert_eq!(
            extract_soundcloud_token(cookies, Some(prev)).as_deref(),
            Some(valid)
        );
        let same_only = [("oauth_token", valid, Some(".soundcloud.com"))];
        assert_eq!(extract_soundcloud_token(same_only, Some(valid)), None);
    }

    #[test]
    fn loopback_host_validation_rejects_rebinding() {
        assert!(is_valid_loopback_host("127.0.0.1:45821"));
        assert!(!is_valid_loopback_host("localhost:45821"));
        assert!(!is_valid_loopback_host("127.0.0.1.evil.com:45821"));
        assert!(!is_valid_loopback_host("127.0.0.1:"));
    }

    #[test]
    fn parses_http_request_head() {
        let raw = b"GET /callback?nonce=abc&token=xyz HTTP/1.1\r\nHost: 127.0.0.1:45821\r\nUser-Agent: test\r\n\r\n";
        let parsed = parse_http_request(raw).unwrap();
        assert_eq!(parsed.method, "GET");
        assert_eq!(parsed.target, "/callback?nonce=abc&token=xyz");
        assert_eq!(parsed.host, "127.0.0.1:45821");
    }

    #[test]
    fn helper_page_contains_callback_and_bookmarklet() {
        let html = render_helper_page("uk", 45821, "deadbeef");
        assert!(html.contains("http%3A%2F%2F127.0.0.1%3A45821%2Fcallback"));
        assert!(html.contains("uniplayer%3A%2F%2Fsignin"));
        assert!(html.contains("/status/deadbeef"));
    }
}
