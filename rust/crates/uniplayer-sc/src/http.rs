//! Rate-limited, cached HTTP client for SoundCloud `api-v2`.
//!
//! Port of `src/main/soundcloud/http.ts`. Enforces at most 4 concurrent requests, deduplicates
//! identical in-flight GETs, caches GET responses with expiry pruning before FIFO eviction at
//! 500 entries, pauses globally on HTTP 429, refreshes `client_id` once on 401/403, and maps
//! DataDome bot challenges to [`CoreError::Verify`].

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use regex::Regex;
use reqwest::Method;
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, RETRY_AFTER};
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::sync::{Mutex, Semaphore, watch};
use uniplayer_core::CoreError;
use uniplayer_net::HttpClientFactory;
use uniplayer_types::ErrorCode;
use url::Url;

use crate::client_id::ClientId;

/// SoundCloud `api-v2` base URL.
pub const API_V2: &str = "https://api-v2.soundcloud.com";

/// SoundCloud `api-v2` host allowed by [`ScHttp`].
pub const API_HOST: &str = "api-v2.soundcloud.com";

const MAX_PARALLEL: usize = 4;
const MAX_TRIES: usize = 4;

/// Maximum number of cached GET responses retained before FIFO eviction of live entries.
pub const CACHE_LIMIT: usize = 500;

static REDACT_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"[A-Za-z0-9_-]{20,}").ok());

/// Whether a request requires, optionally attaches, or omits the OAuth token.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RequestAuth {
    /// Fail immediately with [`CoreError::Unauthorized`] when no token is present.
    Required,
    /// Attach the token when signed in; proceed anonymously otherwise.
    #[default]
    Optional,
    /// Never attach a token.
    None,
}

/// Options controlling a single [`ScHttp`] request.
#[derive(Debug, Clone, Default)]
pub struct RequestOptions {
    /// HTTP method (`GET` by default).
    pub method: Method,
    /// Optional JSON request body.
    pub body: Option<Value>,
    /// Token requirement policy.
    pub auth: RequestAuth,
    /// Optional TTL for caching GET responses.
    pub ttl: Option<Duration>,
}

impl RequestOptions {
    /// Convenience constructor for a cached `GET` request with optional auth.
    #[must_use]
    pub fn get_cached(ttl: Duration) -> Self {
        Self {
            method: Method::GET,
            body: None,
            auth: RequestAuth::Optional,
            ttl: Some(ttl),
        }
    }

    /// Convenience constructor for an authenticated `GET` request with caching.
    #[must_use]
    pub fn get_auth_cached(ttl: Duration) -> Self {
        Self {
            method: Method::GET,
            body: None,
            auth: RequestAuth::Required,
            ttl: Some(ttl),
        }
    }

    /// Convenience constructor for an authenticated `PUT` request.
    #[must_use]
    pub fn put_auth() -> Self {
        Self {
            method: Method::PUT,
            body: None,
            auth: RequestAuth::Required,
            ttl: None,
        }
    }

    /// Convenience constructor for an authenticated `DELETE` request.
    #[must_use]
    pub fn delete_auth() -> Self {
        Self {
            method: Method::DELETE,
            body: None,
            auth: RequestAuth::Required,
            ttl: None,
        }
    }
}

/// Callback returning the current SoundCloud OAuth token, if signed in.
pub type TokenGetter = Arc<dyn Fn() -> Option<String> + Send + Sync>;

/// Optional async callback attempting to renew a rejected token; returns `true` when updated.
pub type TokenRenewer = Arc<dyn Fn() -> Pin<Box<dyn Future<Output = bool> + Send>> + Send + Sync>;

struct CacheEntry {
    inserted_at: Instant,
    ttl: Duration,
    data: Value,
}

impl CacheEntry {
    fn is_expired(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.inserted_at) >= self.ttl
    }
}

#[derive(Default)]
struct ResponseCache {
    entries: HashMap<String, CacheEntry>,
    order: VecDeque<String>,
}

impl ResponseCache {
    fn get(&mut self, key: &str, now: Instant) -> Option<Value> {
        let hit = self.entries.get(key)?;
        if hit.is_expired(now) {
            self.entries.remove(key);
            self.order.retain(|k| k != key);
            return None;
        }
        Some(hit.data.clone())
    }

    fn insert(&mut self, key: String, ttl: Duration, data: Value, now: Instant) {
        if self.entries.len() >= CACHE_LIMIT {
            // Prune expired entries first so live entries are only evicted FIFO when truly full.
            self.entries.retain(|_, entry| !entry.is_expired(now));
            self.order.retain(|k| self.entries.contains_key(k));

            while self.entries.len() >= CACHE_LIMIT && !self.entries.contains_key(&key) {
                let Some(oldest) = self.order.pop_front() else {
                    break;
                };
                self.entries.remove(&oldest);
            }
        }
        if self.entries.contains_key(&key) {
            self.order.retain(|k| k != &key);
        }
        self.order.push_back(key.clone());
        self.entries.insert(
            key,
            CacheEntry {
                inserted_at: now,
                ttl,
                data,
            },
        );
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
    }
}

type InflightResult = Result<Value, (ErrorCode, String)>;

fn core_error_from_parts(code: ErrorCode, msg: String) -> CoreError {
    match code {
        ErrorCode::Offline => CoreError::Offline(msg),
        ErrorCode::Unauthorized => CoreError::Unauthorized(msg),
        ErrorCode::RateLimited => CoreError::RateLimited(msg),
        ErrorCode::ApiChanged => CoreError::ApiChanged(msg),
        ErrorCode::NotFound => CoreError::NotFound(msg),
        ErrorCode::Unavailable => CoreError::Unavailable(msg),
        ErrorCode::Verify => CoreError::Verify(msg),
        ErrorCode::Subscription => CoreError::Subscription(msg),
        ErrorCode::DeviceLimitReached => CoreError::DeviceLimitReached(msg),
        ErrorCode::AudioDevice => CoreError::AudioDevice(msg),
        ErrorCode::Unknown => CoreError::Other(msg),
    }
}

/// Checks whether a 401/403 response came from SoundCloud's DataDome bot protection.
#[must_use]
pub fn is_datadome_challenge(has_datadome_header: bool, body: &str) -> bool {
    if has_datadome_header {
        return true;
    }
    let lower = body.to_ascii_lowercase();
    lower.contains("datadome") || lower.contains("captcha-delivery")
}

/// Redacts long token-like runs from HTTP error snippets before logging.
fn redact_snippet(body: &str) -> String {
    let redacted = match REDACT_RE.as_ref() {
        Some(re) => re.replace_all(body, "…"),
        None => std::borrow::Cow::Borrowed(body),
    };
    redacted.chars().take(240).collect()
}

/// Maps a non-DataDome 401/403 HTTP rejection to a [`CoreError`].
///
/// Only HTTP 401 with an attached token indicates an invalid session; HTTP 403 commonly comes
/// from WAF, proxy, or geo-restrictions even when the OAuth token is valid.
fn classify_auth_rejection(status: u16, has_token: bool) -> CoreError {
    if status == 401 && has_token {
        CoreError::Unauthorized(format!("SoundCloud answered {status}"))
    } else {
        CoreError::Unavailable(format!("SoundCloud answered {status}"))
    }
}

/// Client for SoundCloud's internal `api-v2` JSON endpoints.
pub struct ScHttp {
    net: Arc<HttpClientFactory>,
    client_id: Arc<ClientId>,
    token: TokenGetter,
    renew: Option<TokenRenewer>,
    semaphore: Arc<Semaphore>,
    cache: Arc<Mutex<ResponseCache>>,
    inflight: Arc<Mutex<HashMap<String, watch::Receiver<Option<InflightResult>>>>>,
    paused_until: Arc<Mutex<Option<Instant>>>,
}

impl ScHttp {
    /// Creates a new `api-v2` client.
    #[must_use]
    pub fn new(
        net: Arc<HttpClientFactory>,
        client_id: Arc<ClientId>,
        token: TokenGetter,
        renew: Option<TokenRenewer>,
    ) -> Self {
        Self {
            net,
            client_id,
            token,
            renew,
            semaphore: Arc::new(Semaphore::new(MAX_PARALLEL)),
            cache: Arc::new(Mutex::new(ResponseCache::default())),
            inflight: Arc::new(Mutex::new(HashMap::new())),
            paused_until: Arc::new(Mutex::new(None)),
        }
    }

    /// Returns the shared [`HttpClientFactory`] used for outbound requests.
    #[must_use]
    pub fn net(&self) -> &Arc<HttpClientFactory> {
        &self.net
    }

    /// Clears all cached GET responses.
    pub async fn clear_cache(&self) {
        self.cache.lock().await.clear();
    }

    /// Sends a JSON request to an `api-v2` path or full `api-v2` URL and deserializes the response.
    pub async fn json<T: DeserializeOwned>(
        &self,
        path_or_url: &str,
        params: &[(&str, String)],
        opts: RequestOptions,
    ) -> Result<T, CoreError> {
        let value = self.json_value(path_or_url, params, opts).await?;
        serde_json::from_value(value)
            .map_err(|err| CoreError::ApiChanged(format!("unexpected SoundCloud response: {err}")))
    }

    /// Sends a JSON request to an `api-v2` path or full `api-v2` URL and returns raw [`Value`].
    pub async fn json_value(
        &self,
        path_or_url: &str,
        params: &[(&str, String)],
        opts: RequestOptions,
    ) -> Result<Value, CoreError> {
        let base = Url::parse(API_V2)
            .map_err(|err| CoreError::Other(format!("invalid API base URL: {err}")))?;
        let mut url = base
            .join(path_or_url)
            .map_err(|err| CoreError::Other(format!("invalid API URL: {err}")))?;
        if url.scheme() != "https" || url.host_str() != Some(API_HOST) {
            return Err(CoreError::Other(format!(
                "refusing to fetch {}",
                url.host_str().unwrap_or("unknown")
            )));
        }

        // Rebuild query params while replacing caller-supplied keys and stripping client_id.
        let mut query_map: Vec<(String, String)> = url
            .query_pairs()
            .filter(|(k, _)| k != "client_id")
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        for (k, v) in params {
            if *k == "client_id" {
                continue;
            }
            if let Some(existing) = query_map.iter_mut().find(|(ek, _)| ek == *k) {
                existing.1 = v.clone();
            } else {
                query_map.push(((*k).to_string(), v.clone()));
            }
        }
        {
            let mut pairs = url.query_pairs_mut();
            pairs.clear();
            for (k, v) in &query_map {
                pairs.append_pair(k, v);
            }
        }

        let token = match opts.auth {
            RequestAuth::None => None,
            RequestAuth::Optional => (self.token)(),
            RequestAuth::Required => {
                let tok = (self.token)()
                    .ok_or_else(|| CoreError::Unauthorized("not signed in".to_string()))?;
                Some(tok)
            }
        };

        let is_get = opts.method == Method::GET;
        let cache_key = format!(
            "{} {} {}",
            opts.method.as_str(),
            if token.is_some() { '1' } else { '0' },
            url.as_str()
        );

        let inflight_tx = if is_get {
            if let Some(hit) = self.cache.lock().await.get(&cache_key, Instant::now()) {
                return Ok(hit);
            }
            let mut inflight = self.inflight.lock().await;
            if let Some(existing_rx) = inflight.get(&cache_key).cloned() {
                drop(inflight);
                let mut rx = existing_rx;
                loop {
                    if let Some(result) = rx.borrow().clone() {
                        return result.map_err(|(code, msg)| core_error_from_parts(code, msg));
                    }
                    if rx.changed().await.is_err() {
                        break;
                    }
                }
                return Err(CoreError::Other("in-flight request cancelled".to_string()));
            }
            let (tx, rx) = watch::channel(None);
            inflight.insert(cache_key.clone(), rx);
            Some(tx)
        } else {
            // Writes invalidate cached list responses.
            self.cache.lock().await.clear();
            None
        };

        let result = self
            .send_with_slot(&url, &opts.method, token, opts.body.as_ref())
            .await;

        if is_get {
            if let (Ok(data), Some(ttl)) = (&result, opts.ttl) {
                self.cache.lock().await.insert(
                    cache_key.clone(),
                    ttl,
                    data.clone(),
                    Instant::now(),
                );
            }
            self.inflight.lock().await.remove(&cache_key);
            if let Some(tx) = inflight_tx {
                let wire = match &result {
                    Ok(v) => Ok(v.clone()),
                    Err(e) => Err((e.code(), e.to_string())),
                };
                let _ = tx.send(Some(wire));
            }
        }

        result
    }

    async fn send_with_slot(
        &self,
        url: &Url,
        method: &Method,
        token: Option<String>,
        body: Option<&Value>,
    ) -> Result<Value, CoreError> {
        let _permit = self
            .semaphore
            .acquire()
            .await
            .map_err(|_| CoreError::Other("request limiter closed".to_string()))?;
        self.send(url, method, token, body).await
    }

    async fn send(
        &self,
        base_url: &Url,
        method: &Method,
        mut token: Option<String>,
        body: Option<&Value>,
    ) -> Result<Value, CoreError> {
        let mut client_id_retried = false;
        let mut token_renewed = false;
        let mut network_retried = false;
        let mut server_retried = false;

        for attempt in 0..MAX_TRIES {
            let sleep_for = {
                let paused = *self.paused_until.lock().await;
                paused.and_then(|until| until.checked_duration_since(Instant::now()))
            };
            if let Some(dur) = sleep_for {
                tokio::time::sleep(dur).await;
            }

            let cid = self.client_id.get().await?;
            let mut url = base_url.clone();
            url.query_pairs_mut().append_pair("client_id", &cid);

            let client = self.net.client().map_err(CoreError::from)?;
            let mut req = client.request(method.clone(), url.clone());
            req = req.header(ACCEPT, "application/json");
            if let Some(tok) = token.as_deref() {
                req = req.header(AUTHORIZATION, format!("OAuth {tok}"));
            }
            if let Some(payload) = body {
                req = req.header(CONTENT_TYPE, "application/json").json(payload);
            }

            let res = match req.send().await {
                Ok(r) => r,
                Err(err) => {
                    if !network_retried {
                        network_retried = true;
                        let switched = self.net.report_net_trouble().await.unwrap_or(false);
                        if !switched {
                            tokio::time::sleep(Duration::from_secs(1)).await;
                        }
                        continue;
                    }
                    return Err(CoreError::Offline(err.to_string()));
                }
            };

            let status = res.status().as_u16();
            if status == 429 {
                let retry_after = res
                    .headers()
                    .get(RETRY_AFTER)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.trim().parse::<u64>().ok())
                    .filter(|&secs| secs > 0);
                let wait = retry_after.map(Duration::from_secs).unwrap_or_else(|| {
                    let exp = 2_000u64.saturating_mul(1u64 << attempt.min(10));
                    Duration::from_millis(exp.min(30_000))
                });
                let until = Instant::now() + wait;
                let mut paused = self.paused_until.lock().await;
                *paused = Some(paused.map_or(until, |prev| prev.max(until)));
                drop(paused);
                if attempt + 1 < MAX_TRIES {
                    continue;
                }
                return Err(CoreError::RateLimited(format!(
                    "SoundCloud asks to slow down (retry in {} s)",
                    wait.as_secs()
                )));
            }

            if status == 401 || status == 403 {
                let has_dd_header = res.headers().contains_key("x-datadome");
                let content_type = res
                    .headers()
                    .get(CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                let text = res.text().await.unwrap_or_default();
                let datadome = is_datadome_challenge(has_dd_header, &text);
                let snippet = redact_snippet(&text);
                tracing::warn!(
                    method = method.as_str(),
                    path = url.path(),
                    status,
                    datadome,
                    content_type = content_type.as_str(),
                    snippet = snippet.as_str(),
                    "SoundCloud rejected request"
                );
                if datadome {
                    return Err(CoreError::Verify(
                        "SoundCloud's bot protection asks for a check".to_string(),
                    ));
                }
                if !client_id_retried {
                    client_id_retried = true;
                    if self.client_id.recheck().await? {
                        continue;
                    }
                }
                if token.is_some() && !token_renewed {
                    if let Some(renew) = &self.renew {
                        token_renewed = true;
                        if renew().await {
                            token = (self.token)();
                            continue;
                        }
                    }
                }
                return Err(classify_auth_rejection(status, token.is_some()));
            }

            if status == 404 {
                return Err(CoreError::NotFound(format!("not found: {}", url.path())));
            }

            if status >= 500 {
                if !server_retried {
                    server_retried = true;
                    tokio::time::sleep(Duration::from_millis(1500)).await;
                    continue;
                }
                return Err(CoreError::Other(format!(
                    "SoundCloud server error {status}"
                )));
            }

            if !res.status().is_success() {
                return Err(CoreError::Other(format!("SoundCloud answered {status}")));
            }

            let text = res
                .text()
                .await
                .map_err(|err| CoreError::Offline(err.to_string()))?;
            if text.is_empty() {
                return Ok(Value::Null);
            }
            return serde_json::from_str(&text)
                .map_err(|_| CoreError::ApiChanged(format!("not JSON from {}", url.path())));
        }

        Err(CoreError::Other("too many retries".to_string()))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn cache_prunes_expired_before_fifo_evicting_live_entries() {
        let mut cache = ResponseCache::default();
        let start = Instant::now();
        // Fill cache with 250 expired entries followed by 250 live entries.
        for i in 0..250 {
            cache.insert(
                format!("expired-{i}"),
                Duration::from_secs(1),
                Value::from(i),
                start,
            );
        }
        for i in 0..250 {
            cache.insert(
                format!("live-{i}"),
                Duration::from_secs(60),
                Value::from(i),
                start,
            );
        }
        assert_eq!(cache.entries.len(), CACHE_LIMIT);

        // Inserting after the short TTL expires should prune expired-* and preserve every live-*.
        let later = start + Duration::from_secs(5);
        cache.insert(
            "new-entry".to_string(),
            Duration::from_secs(60),
            Value::Bool(true),
            later,
        );
        assert_eq!(cache.entries.len(), 251);
        assert!(cache.entries.contains_key("live-0"));
        assert!(!cache.entries.contains_key("expired-0"));
        assert!(cache.entries.contains_key("new-entry"));
    }

    #[test]
    fn cache_evicts_oldest_live_entry_when_all_entries_are_live() {
        let mut cache = ResponseCache::default();
        let now = Instant::now();
        for i in 0..CACHE_LIMIT {
            cache.insert(
                format!("k-{i}"),
                Duration::from_secs(60),
                Value::from(i),
                now,
            );
        }
        cache.insert(
            "k-overflow".to_string(),
            Duration::from_secs(60),
            Value::from(999),
            now,
        );
        assert_eq!(cache.entries.len(), CACHE_LIMIT);
        assert!(!cache.entries.contains_key("k-0"));
        assert!(cache.entries.contains_key("k-1"));
        assert!(cache.entries.contains_key("k-overflow"));
    }

    #[test]
    fn datadome_detection_checks_header_and_body() {
        assert!(is_datadome_challenge(true, "forbidden"));
        assert!(is_datadome_challenge(
            false,
            r#"{"url":"https://geo.captcha-delivery.com/..."}"#
        ));
        assert!(is_datadome_challenge(false, "DataDome challenge"));
        assert!(!is_datadome_challenge(false, "Unauthorized"));
    }

    #[test]
    fn redact_snippet_hides_long_tokens() {
        let text = "error token=abcdefghijklmnopqrstuvwxyz123456 end";
        let redacted = redact_snippet(text);
        assert!(!redacted.contains("abcdefghijklmnopqrstuvwxyz123456"));
        assert!(redacted.contains("…"));
    }

    #[test]
    fn auth_rejection_only_treats_401_with_token_as_unauthorized() {
        assert!(matches!(
            classify_auth_rejection(401, true),
            CoreError::Unauthorized(_)
        ));
        assert!(matches!(
            classify_auth_rejection(401, false),
            CoreError::Unavailable(_)
        ));
        assert!(matches!(
            classify_auth_rejection(403, true),
            CoreError::Unavailable(_)
        ));
        assert!(matches!(
            classify_auth_rejection(403, false),
            CoreError::Unavailable(_)
        ));
    }
}
