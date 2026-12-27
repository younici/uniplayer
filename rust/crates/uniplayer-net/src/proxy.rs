//! Proxy configuration, host allowlisting, and `Auto` route switching.
//!
//! Ports the routing behavior of `src/main/system/proxy.ts` onto `reqwest` with `rustls-tls`.

use std::fmt;
use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant};

use reqwest::header::{HeaderMap, HeaderValue, USER_AGENT};
use reqwest::{Client, ClientBuilder, Proxy};
use uniplayer_types::{ProxyMode, ProxyRoute, ProxySettings};
use url::Url;

use crate::NetError;

/// Chrome-shaped User-Agent sent on SoundCloud web and API requests.
///
/// Mirrors `chromeUserAgent()` in `src/main/soundcloud/session.ts` so requests are not flagged
/// by SoundCloud's bot protection as an unexpected embedded client.
pub const DEFAULT_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/136.0.0.0 Safari/537.36";

/// Domains allowed to traverse UniPlayer's built-in proxy (exact domain or any subdomain).
///
/// The server's forward proxy carries only SoundCloud traffic and LRCLIB lyrics; everything else
/// connects directly.
pub const BUILTIN_PROXY_HOSTS: &[&str] = &["soundcloud.com", "sndcdn.com", "lrclib.net"];

/// Hosts probed directly over the user's own connection when deciding the `Auto` route.
const AUTO_PROBES: &[&str] = &[
    "https://soundcloud.com/",
    "https://api-v2.soundcloud.com/",
    "https://i1.sndcdn.com/",
    "https://cf-hls-media.sndcdn.com/",
];

/// Per-host timeout used for `Auto` route probes.
const PROBE_TIMEOUT: Duration = Duration::from_secs(8);

/// Minimum bytes read past the initial TLS/HTTP headers so throttled connections are detected.
const PROBE_BYTES: usize = 24 * 1024;

/// Minimum interval between automatic re-checks triggered by request failures.
const TROUBLE_COOLDOWN: Duration = Duration::from_secs(30);

/// Credentials for authenticating against an HTTP or SOCKS5 proxy.
#[derive(Clone, PartialEq, Eq)]
pub struct ProxyCredentials {
    /// Proxy username.
    pub username: String,
    /// Proxy password (redacted in `Debug` output).
    pub password: String,
}

impl fmt::Debug for ProxyCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProxyCredentials")
            .field("username", &self.username)
            .field("password", &"***")
            .finish()
    }
}

/// Configuration for UniPlayer's optional built-in forward proxy.
#[derive(Clone, PartialEq, Eq)]
pub struct BuiltinProxyConfig {
    /// Proxy endpoint URL (e.g. `https://proxy.example.com:443` or `http://127.0.0.1:8080`).
    pub url: String,
    /// Username sent in `Proxy-Authorization`.
    pub username: String,
    /// Password sent in `Proxy-Authorization` (redacted in `Debug` output).
    pub password: String,
}

impl fmt::Debug for BuiltinProxyConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BuiltinProxyConfig")
            .field("url", &self.url)
            .field("username", &self.username)
            .field("password", &"***")
            .finish()
    }
}

/// Returns `true` when `host` is permitted to route through UniPlayer's built-in proxy.
///
/// Matches exact entries in [`BUILTIN_PROXY_HOSTS`] and any subdomain thereof, ignoring case,
/// trailing dots, and IPv6 brackets.
#[must_use]
pub fn is_builtin_proxy_host(host: &str) -> bool {
    let clean = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if clean.is_empty() {
        return false;
    }
    BUILTIN_PROXY_HOSTS.iter().any(|allowed| {
        clean == *allowed
            || clean
                .strip_suffix(allowed)
                .is_some_and(|prefix| prefix.ends_with('.'))
    })
}

/// Parses and normalizes a user-supplied proxy address into `<scheme>://<host>:<port>`.
///
/// Accepts `http`, `https`, `socks`, `socks4`, and `socks5` schemes; omits default to `http` and
/// `socks` normalizes to `socks5`. Embedded userinfo is stripped so credentials are stored only
/// in the secret vault. Returns `None` when the input is malformed or lacks a valid port.
#[must_use]
pub fn normalize_proxy_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    let (scheme, rest) = match trimmed.split_once("://") {
        Some((s, r)) => {
            let lower = s.to_ascii_lowercase();
            let normalized = match lower.as_str() {
                "http" => "http",
                "https" => "https",
                "socks" | "socks5" => "socks5",
                "socks4" => "socks4",
                _ => return None,
            };
            (normalized, r)
        }
        None => ("http", trimmed),
    };

    let rest = rest.strip_suffix('/').unwrap_or(rest);
    if rest.contains('/') || rest.chars().any(char::is_whitespace) {
        return None;
    }

    // Strip optional `user:pass@` prefix without keeping credentials in the normalized URL.
    let host_port = match rest.rsplit_once('@') {
        Some((_, hp)) => hp,
        None => rest,
    };

    let (host, port_str) = if host_port.starts_with('[') {
        let end = host_port.find(']')?;
        let ipv6 = &host_port[..=end];
        let after = host_port.get(end + 1..)?;
        let port = after.strip_prefix(':')?;
        let inner = &ipv6[1..end];
        if inner.is_empty() || !inner.bytes().all(|b| b.is_ascii_hexdigit() || b == b':') {
            return None;
        }
        (ipv6, port)
    } else {
        let (h, p) = host_port.rsplit_once(':')?;
        if h.is_empty()
            || !h
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-' || b == b'_')
        {
            return None;
        }
        (h, p)
    };

    if port_str.is_empty() || port_str.len() > 5 || !port_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let port: u16 = port_str.parse().ok()?;
    if port == 0 {
        return None;
    }

    Some(format!("{scheme}://{host}:{port}"))
}

fn read_unpoison<T>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    match lock.read() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

fn write_unpoison<T>(lock: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    match lock.write() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

struct FactoryState {
    settings: ProxySettings,
    custom_password: Option<String>,
    route: Option<ProxyRoute>,
    active_client: Client,
    streaming_client: Client,
    last_checked: Option<Instant>,
}

/// Thread-safe builder and holder of `reqwest::Client` instances configured for UniPlayer's proxy modes.
///
/// Built with `rustls-tls` only (zero OpenSSL). Reconfiguring proxy settings swaps the cached
/// client atomically behind an internal lock so concurrent callers always receive a valid client.
pub struct HttpClientFactory {
    builtin: Option<BuiltinProxyConfig>,
    user_agent: String,
    state: RwLock<FactoryState>,
    probe_lock: tokio::sync::Mutex<()>,
}

impl HttpClientFactory {
    /// Creates a new factory starting with default [`ProxySettings`] (`Auto` mode).
    ///
    /// When `builtin` is `None`, `Auto` behaves like `System` and `Builtin` falls back to `System`.
    pub fn new(builtin: Option<BuiltinProxyConfig>) -> Self {
        let user_agent = DEFAULT_USER_AGENT.to_string();
        let settings = ProxySettings::default();
        let route = builtin.as_ref().map(|_| ProxyRoute::Own);
        let (active_client, streaming_client) =
            build_client_pair(&settings, None, builtin.as_ref(), route, &user_agent)
                .unwrap_or_else(|_| (Client::new(), Client::new()));

        Self {
            builtin,
            user_agent,
            state: RwLock::new(FactoryState {
                settings,
                custom_password: None,
                route,
                active_client,
                streaming_client,
                last_checked: None,
            }),
            probe_lock: tokio::sync::Mutex::new(()),
        }
    }

    /// Overrides the User-Agent header applied to all clients built by this factory.
    #[must_use]
    pub fn with_user_agent(mut self, user_agent: impl Into<String>) -> Self {
        self.user_agent = user_agent.into();
        let (settings, custom_password, route) = {
            let guard = read_unpoison(&self.state);
            (
                guard.settings.clone(),
                guard.custom_password.clone(),
                guard.route,
            )
        };
        if let Ok((rebuilt, rebuilt_streaming)) = build_client_pair(
            &settings,
            custom_password.as_deref(),
            self.builtin.as_ref(),
            route,
            &self.user_agent,
        ) {
            let mut guard = write_unpoison(&self.state);
            guard.active_client = rebuilt;
            guard.streaming_client = rebuilt_streaming;
        }
        self
    }

    /// Returns the User-Agent header attached to outbound requests.
    #[must_use]
    pub fn user_agent(&self) -> &str {
        &self.user_agent
    }

    /// Returns `true` when this build carries UniPlayer's built-in proxy configuration.
    #[must_use]
    pub fn has_builtin_proxy(&self) -> bool {
        self.builtin.is_some()
    }

    /// Returns a cloned snapshot of the built-in proxy configuration, if present.
    #[must_use]
    pub fn builtin_config(&self) -> Option<BuiltinProxyConfig> {
        self.builtin.clone()
    }

    /// Returns a cloned snapshot of the currently applied [`ProxySettings`].
    #[must_use]
    pub fn settings(&self) -> ProxySettings {
        read_unpoison(&self.state).settings.clone()
    }

    /// Returns the active route when in [`ProxyMode::Auto`] with a built-in proxy configured.
    #[must_use]
    pub fn route(&self) -> Option<ProxyRoute> {
        read_unpoison(&self.state).route
    }

    /// Applies new [`ProxySettings`] and optional custom proxy password, rebuilding the active client.
    pub fn apply_settings(
        &self,
        settings: ProxySettings,
        custom_password: Option<String>,
    ) -> Result<(), NetError> {
        self.apply_settings_with_route(settings, custom_password, None)
    }

    /// Applies new [`ProxySettings`] with an explicit starting [`ProxyRoute`] for `Auto` mode.
    ///
    /// Pass the last persisted `proxyRoute` on startup so UniPlayer begins on the route that
    /// worked previously while background probing verifies it.
    pub fn apply_settings_with_route(
        &self,
        settings: ProxySettings,
        custom_password: Option<String>,
        initial_route: Option<ProxyRoute>,
    ) -> Result<(), NetError> {
        let next_route = if settings.mode == ProxyMode::Auto && self.builtin.is_some() {
            Some(initial_route.unwrap_or(ProxyRoute::Own))
        } else {
            None
        };
        let (rebuilt, rebuilt_streaming) = build_client_pair(
            &settings,
            custom_password.as_deref(),
            self.builtin.as_ref(),
            next_route,
            &self.user_agent,
        )?;
        let mut guard = write_unpoison(&self.state);
        guard.settings = settings;
        guard.custom_password = custom_password;
        guard.route = next_route;
        guard.active_client = rebuilt;
        guard.streaming_client = rebuilt_streaming;
        Ok(())
    }

    /// Switches the active [`ProxyRoute`] while in [`ProxyMode::Auto`] and rebuilds the client.
    ///
    /// Returns `Ok(true)` if the route actually changed, `Ok(false)` otherwise.
    pub fn set_auto_route(&self, next: ProxyRoute) -> Result<bool, NetError> {
        let (settings, custom_password, prev_route) = {
            let guard = read_unpoison(&self.state);
            if guard.settings.mode != ProxyMode::Auto || self.builtin.is_none() {
                return Ok(false);
            }
            (
                guard.settings.clone(),
                guard.custom_password.clone(),
                guard.route,
            )
        };
        if prev_route == Some(next) {
            return Ok(false);
        }
        let (rebuilt, rebuilt_streaming) = build_client_pair(
            &settings,
            custom_password.as_deref(),
            self.builtin.as_ref(),
            Some(next),
            &self.user_agent,
        )?;
        let mut guard = write_unpoison(&self.state);
        if guard.settings.mode != ProxyMode::Auto {
            return Ok(false);
        }
        let changed = guard.route != Some(next);
        guard.route = Some(next);
        guard.active_client = rebuilt;
        guard.streaming_client = rebuilt_streaming;
        if changed {
            tracing::info!(
                route = ?next,
                "proxy auto: switched SoundCloud route"
            );
        }
        Ok(changed)
    }

    /// Returns a cloned handle to the currently active `reqwest::Client`.
    pub fn client(&self) -> Result<Client, NetError> {
        Ok(read_unpoison(&self.state).active_client.clone())
    }

    /// Returns a cloned handle to the long-lived streaming `reqwest::Client` without a total
    /// request timeout, suitable for SSE connections.
    pub fn streaming_client(&self) -> Result<Client, NetError> {
        Ok(read_unpoison(&self.state).streaming_client.clone())
    }

    /// Builds a fresh client that bypasses all proxies.
    pub fn direct_client(&self) -> Result<Client, NetError> {
        base_builder(&self.user_agent)?
            .no_proxy()
            .build()
            .map_err(NetError::ClientBuild)
    }

    /// Builds a fresh client following the operating system / environment proxy settings.
    pub fn system_client(&self) -> Result<Client, NetError> {
        base_builder(&self.user_agent)?
            .build()
            .map_err(NetError::ClientBuild)
    }

    /// Builds a fresh client routed through UniPlayer's built-in proxy for allowlisted hosts.
    pub fn builtin_client(&self) -> Result<Client, NetError> {
        let cfg = self
            .builtin
            .as_ref()
            .ok_or(NetError::BuiltinProxyNotConfigured)?;
        let proxy = build_builtin_proxy(cfg)?;
        base_builder(&self.user_agent)?
            .no_proxy()
            .proxy(proxy)
            .build()
            .map_err(NetError::ClientBuild)
    }

    /// Probes SoundCloud over the user's own connection and updates the `Auto` route if needed.
    ///
    /// Mirrors `check()` in `src/main/system/proxy.ts`: retries once after 2 seconds when switching
    /// away from `Own` so a brief hiccup does not push traffic onto the built-in proxy. Returns
    /// `Ok(true)` if the route changed.
    pub async fn probe_and_update_route(&self) -> Result<bool, NetError> {
        {
            let guard = read_unpoison(&self.state);
            if guard.settings.mode != ProxyMode::Auto || self.builtin.is_none() {
                return Ok(false);
            }
        }
        let _probe_guard = self.probe_lock.lock().await;
        // Check mode/route again after acquiring the probe lock in case state changed while waiting.
        let current_route = {
            let guard = read_unpoison(&self.state);
            if guard.settings.mode != ProxyMode::Auto || self.builtin.is_none() {
                return Ok(false);
            }
            guard.route.unwrap_or(ProxyRoute::Own)
        };
        let probe_client = self.system_client()?;
        let mut own = probe_own_connection(&probe_client).await;
        if !own && current_route == ProxyRoute::Own {
            tokio::time::sleep(Duration::from_secs(2)).await;
            own = probe_own_connection(&probe_client).await;
        }
        write_unpoison(&self.state).last_checked = Some(Instant::now());
        let next = if own {
            ProxyRoute::Own
        } else {
            ProxyRoute::Ours
        };
        self.set_auto_route(next)
    }

    /// Notifies `Auto` mode that an outbound request failed before receiving a response.
    ///
    /// Throttled to at most one probe every 30 seconds. Returns `Ok(true)` when the route switched.
    pub async fn report_net_trouble(&self) -> Result<bool, NetError> {
        let should_probe = {
            let guard = read_unpoison(&self.state);
            if guard.settings.mode != ProxyMode::Auto || self.builtin.is_none() {
                return Ok(false);
            }
            guard
                .last_checked
                .is_none_or(|t| t.elapsed() >= TROUBLE_COOLDOWN)
        };
        if !should_probe {
            return Ok(false);
        }
        self.probe_and_update_route().await
    }
}

fn base_builder_with_options(
    user_agent: &str,
    request_timeout: Option<Duration>,
    tcp_keepalive: Option<Duration>,
) -> Result<ClientBuilder, NetError> {
    let mut headers = HeaderMap::new();
    if let Ok(val) = HeaderValue::from_str(user_agent) {
        headers.insert(USER_AGENT, val);
    }
    let mut builder = Client::builder()
        .default_headers(headers)
        .connect_timeout(Duration::from_secs(10));
    if let Some(timeout) = request_timeout {
        builder = builder.timeout(timeout);
    }
    if let Some(keepalive) = tcp_keepalive {
        builder = builder.tcp_keepalive(keepalive);
    }
    Ok(builder)
}

fn base_builder(user_agent: &str) -> Result<ClientBuilder, NetError> {
    base_builder_with_options(user_agent, Some(Duration::from_secs(30)), None)
}

fn streaming_base_builder(user_agent: &str) -> Result<ClientBuilder, NetError> {
    base_builder_with_options(user_agent, None, Some(Duration::from_secs(30)))
}

fn build_builtin_proxy(cfg: &BuiltinProxyConfig) -> Result<Proxy, NetError> {
    let normalized =
        normalize_proxy_url(&cfg.url).ok_or_else(|| NetError::InvalidProxyUrl(cfg.url.clone()))?;
    let target = Url::parse(&normalized).map_err(|_| NetError::InvalidProxyUrl(cfg.url.clone()))?;
    let mut proxy = Proxy::custom(move |url| {
        if url.host_str().is_some_and(is_builtin_proxy_host) {
            Some(target.clone())
        } else {
            None
        }
    });
    if !cfg.username.is_empty() {
        proxy = proxy.basic_auth(&cfg.username, &cfg.password);
    }
    Ok(proxy)
}

fn build_custom_proxy(
    raw_url: &str,
    username: &str,
    password: Option<&str>,
) -> Result<Proxy, NetError> {
    let normalized = normalize_proxy_url(raw_url)
        .ok_or_else(|| NetError::InvalidProxyUrl(raw_url.to_string()))?;
    let mut proxy =
        Proxy::all(&normalized).map_err(|_| NetError::InvalidProxyUrl(raw_url.to_string()))?;
    if !username.is_empty() {
        if let Some(pw) = password {
            proxy = proxy.basic_auth(username, pw);
        }
    }
    Ok(proxy)
}

fn configure_proxy(
    builder: ClientBuilder,
    settings: &ProxySettings,
    custom_password: Option<&str>,
    builtin: Option<&BuiltinProxyConfig>,
    route: Option<ProxyRoute>,
) -> Result<Client, NetError> {
    let builder = match settings.mode {
        ProxyMode::Direct => builder.no_proxy(),
        ProxyMode::System => builder,
        ProxyMode::Custom => {
            if settings.url.trim().is_empty() {
                builder
            } else {
                let proxy = build_custom_proxy(&settings.url, &settings.username, custom_password)?;
                builder.no_proxy().proxy(proxy)
            }
        }
        ProxyMode::Builtin => match builtin {
            Some(cfg) => builder.no_proxy().proxy(build_builtin_proxy(cfg)?),
            None => builder,
        },
        ProxyMode::Auto => match (builtin, route) {
            (Some(cfg), Some(ProxyRoute::Ours)) => {
                builder.no_proxy().proxy(build_builtin_proxy(cfg)?)
            }
            _ => builder,
        },
    };
    builder.build().map_err(NetError::ClientBuild)
}

fn build_client_pair(
    settings: &ProxySettings,
    custom_password: Option<&str>,
    builtin: Option<&BuiltinProxyConfig>,
    route: Option<ProxyRoute>,
    user_agent: &str,
) -> Result<(Client, Client), NetError> {
    let active = configure_proxy(
        base_builder(user_agent)?,
        settings,
        custom_password,
        builtin,
        route,
    )?;
    let streaming = configure_proxy(
        streaming_base_builder(user_agent)?,
        settings,
        custom_password,
        builtin,
        route,
    )?;
    Ok((active, streaming))
}

async fn probe_host(client: &Client, url: &str) -> bool {
    let req = client
        .get(url)
        .timeout(PROBE_TIMEOUT)
        .header(reqwest::header::CACHE_CONTROL, "no-store")
        .send();
    let mut res = match req.await {
        Ok(r) => r,
        Err(_) => return false,
    };
    let mut received = 0usize;
    while received < PROBE_BYTES {
        match tokio::time::timeout(PROBE_TIMEOUT, res.chunk()).await {
            Ok(Ok(Some(chunk))) => {
                received = received.saturating_add(chunk.len());
            }
            Ok(Ok(None)) => break,
            Ok(Err(_)) | Err(_) => return false,
        }
    }
    true
}

async fn probe_own_connection(client: &Client) -> bool {
    let (a, b, c, d) = tokio::join!(
        probe_host(client, AUTO_PROBES[0]),
        probe_host(client, AUTO_PROBES[1]),
        probe_host(client, AUTO_PROBES[2]),
        probe_host(client, AUTO_PROBES[3]),
    );
    a && b && c && d
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn normalize_proxy_url_accepts_valid_inputs() {
        assert_eq!(
            normalize_proxy_url("127.0.0.1:8080"),
            Some("http://127.0.0.1:8080".to_string())
        );
        assert_eq!(
            normalize_proxy_url("socks://127.0.0.1:1080/"),
            Some("socks5://127.0.0.1:1080".to_string())
        );
        assert_eq!(
            normalize_proxy_url("socks5://user:pass@proxy.example.com:1080"),
            Some("socks5://proxy.example.com:1080".to_string())
        );
        assert_eq!(
            normalize_proxy_url("https://[::1]:8443"),
            Some("https://[::1]:8443".to_string())
        );
        assert_eq!(
            normalize_proxy_url("socks4://10.0.0.1:9050"),
            Some("socks4://10.0.0.1:9050".to_string())
        );
    }

    #[test]
    fn normalize_proxy_url_rejects_invalid_inputs() {
        assert_eq!(normalize_proxy_url(""), None);
        assert_eq!(normalize_proxy_url("ftp://127.0.0.1:21"), None);
        assert_eq!(normalize_proxy_url("http://127.0.0.1:0"), None);
        assert_eq!(normalize_proxy_url("http://127.0.0.1:99999"), None);
        assert_eq!(normalize_proxy_url("http://127.0.0.1"), None);
        assert_eq!(normalize_proxy_url("http://127.0.0.1:8080/path"), None);
        assert_eq!(normalize_proxy_url("http://bad host:8080"), None);
    }

    #[test]
    fn builtin_proxy_host_allowlist_matches_exact_and_subdomains() {
        assert!(is_builtin_proxy_host("soundcloud.com"));
        assert!(is_builtin_proxy_host("api-v2.soundcloud.com"));
        assert!(is_builtin_proxy_host("CF-HLS-MEDIA.SNDCDN.COM."));
        assert!(is_builtin_proxy_host("i1.sndcdn.com"));
        assert!(is_builtin_proxy_host("lrclib.net"));
        assert!(is_builtin_proxy_host("api.lrclib.net"));

        assert!(!is_builtin_proxy_host("github.com"));
        assert!(!is_builtin_proxy_host("evil-soundcloud.com"));
        assert!(!is_builtin_proxy_host("soundcloud.com.evil.test"));
        assert!(!is_builtin_proxy_host("fake-lrclib.net"));
        assert!(!is_builtin_proxy_host(""));
    }

    #[test]
    fn builtin_proxy_debug_redacts_password() {
        let cfg = BuiltinProxyConfig {
            url: "https://proxy.example.com:443".to_string(),
            username: "uni".to_string(),
            password: "super-secret-password".to_string(),
        };
        let rendered = format!("{cfg:?}");
        assert!(!rendered.contains("super-secret-password"));
        assert!(rendered.contains("***"));
    }

    #[test]
    fn factory_switches_modes_and_auto_route() {
        let builtin = BuiltinProxyConfig {
            url: "https://proxy.example.com:443".to_string(),
            username: "u".to_string(),
            password: "p".to_string(),
        };
        let factory = HttpClientFactory::new(Some(builtin));
        assert!(factory.has_builtin_proxy());
        assert_eq!(factory.route(), Some(ProxyRoute::Own));

        assert!(factory.set_auto_route(ProxyRoute::Ours).unwrap());
        assert_eq!(factory.route(), Some(ProxyRoute::Ours));
        assert!(!factory.set_auto_route(ProxyRoute::Ours).unwrap());

        let custom = ProxySettings {
            mode: ProxyMode::Custom,
            url: "socks5://127.0.0.1:1080".to_string(),
            username: "alice".to_string(),
            v: Some(2),
        };
        factory
            .apply_settings(custom, Some("secret".to_string()))
            .unwrap();
        assert_eq!(factory.route(), None);
        assert!(factory.client().is_ok());
        assert!(factory.streaming_client().is_ok());
        assert!(!factory.set_auto_route(ProxyRoute::Own).unwrap());
    }

    #[test]
    fn streaming_client_builds_across_proxy_modes() {
        let builtin = BuiltinProxyConfig {
            url: "https://proxy.example.com:443".to_string(),
            username: "u".to_string(),
            password: "p".to_string(),
        };
        let factory = HttpClientFactory::new(Some(builtin)).with_user_agent("uniplayer-test/4.0");
        assert!(factory.streaming_client().is_ok());

        assert!(factory.set_auto_route(ProxyRoute::Ours).unwrap());
        assert!(factory.streaming_client().is_ok());

        for mode in [
            ProxyMode::Direct,
            ProxyMode::System,
            ProxyMode::Builtin,
            ProxyMode::Auto,
        ] {
            factory
                .apply_settings(
                    ProxySettings {
                        mode,
                        ..ProxySettings::default()
                    },
                    None,
                )
                .unwrap();
            assert!(factory.streaming_client().is_ok());
        }
    }
}
