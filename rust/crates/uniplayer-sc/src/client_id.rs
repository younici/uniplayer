//! Scrapes and caches SoundCloud's public web `client_id`.
//!
//! Port of `src/main/soundcloud/client-id.ts`. `client_id` is embedded in SoundCloud's public
//! frontend JS bundles and rotates periodically.

use std::sync::{Arc, LazyLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, RwLock};
use uniplayer_core::CoreError;
use uniplayer_net::HttpClientFactory;

const MAX_AGE: Duration = Duration::from_secs(3 * 24 * 3600);
const RECHECK_MIN_AGE: Duration = Duration::from_secs(10 * 60);

static ID_RE: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"^[a-zA-Z0-9]{32}$").ok());

static SCRIPT_RE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r#"<script[^>]+src="(https://a-v2\.sndcdn\.com/assets/[^"]+\.js)""#).ok()
});

static CLIENT_ID_OBJ_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r#"[{,\s]client_id\s*:\s*"([a-zA-Z0-9]{32})""#).ok());

static CLIENT_ID_QS_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"client_id=([a-zA-Z0-9]{32})").ok());

fn is_valid_client_id(id: &str) -> bool {
    ID_RE.as_ref().is_some_and(|re| re.is_match(id))
}

/// Persisted public `client_id` entry with its Unix-millisecond fetch timestamp.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedClientId {
    /// 32-character alphanumeric public SoundCloud `client_id`.
    pub value: String,
    /// Timestamp (ms since Unix epoch) when this ID was learned or scraped.
    pub at: u64,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

fn is_fresh(entry: &CachedClientId, max_age: Duration) -> bool {
    let max_ms = u64::try_from(max_age.as_millis()).unwrap_or(u64::MAX);
    now_ms().saturating_sub(entry.at) < max_ms
}

/// Thread-safe cache and scraper for SoundCloud's public web `client_id`.
pub struct ClientId {
    net: Arc<HttpClientFactory>,
    cache: RwLock<Option<CachedClientId>>,
    scrape_lock: Mutex<()>,
}

impl ClientId {
    /// Creates a new `ClientId` scraper backed by `net` with an empty cache.
    #[must_use]
    pub fn new(net: Arc<HttpClientFactory>) -> Self {
        Self::with_cache(net, None)
    }

    /// Creates a new `ClientId` scraper seeded with an optional previously saved entry.
    #[must_use]
    pub fn with_cache(net: Arc<HttpClientFactory>, initial: Option<CachedClientId>) -> Self {
        let valid = initial.filter(|c| is_valid_client_id(&c.value));
        Self {
            net,
            cache: RwLock::new(valid),
            scrape_lock: Mutex::new(()),
        }
    }

    /// Returns a snapshot of the currently cached entry, if any.
    pub async fn cached(&self) -> Option<CachedClientId> {
        self.cache.read().await.clone()
    }

    /// Returns a fresh `client_id`, scraping `soundcloud.com` when absent or expired.
    pub async fn get(&self) -> Result<String, CoreError> {
        if let Some(entry) = self.cache.read().await.as_ref() {
            if is_fresh(entry, MAX_AGE) {
                return Ok(entry.value.clone());
            }
        }
        self.refresh().await
    }

    /// Forgets the current freshness window and scrapes a new `client_id` (coalescing concurrent calls).
    pub async fn refresh(&self) -> Result<String, CoreError> {
        let _guard = self.scrape_lock.lock().await;
        // Another caller may have finished scraping while we waited on the lock.
        if let Some(entry) = self.cache.read().await.as_ref() {
            if is_fresh(entry, Duration::from_secs(30)) {
                return Ok(entry.value.clone());
            }
        }
        let scraped = self.scrape().await?;
        let entry = CachedClientId {
            value: scraped.clone(),
            at: now_ms(),
        };
        *self.cache.write().await = Some(entry);
        Ok(scraped)
    }

    /// Re-checks `soundcloud.com` after a 401/403 unless the current ID is younger than 10 minutes.
    ///
    /// Returns `Ok(true)` if the `client_id` changed.
    pub async fn recheck(&self) -> Result<bool, CoreError> {
        let prev = self.cache.read().await.clone();
        if let Some(entry) = prev.as_ref() {
            if is_fresh(entry, RECHECK_MIN_AGE) {
                return Ok(false);
            }
        }
        let fresh = self.refresh().await?;
        Ok(prev.map(|p| p.value).as_deref() != Some(fresh.as_str()))
    }

    /// Records a valid `client_id` observed directly from SoundCloud traffic.
    pub async fn learn(&self, id: &str) {
        if !is_valid_client_id(id) {
            return;
        }
        let mut guard = self.cache.write().await;
        if guard.as_ref().map(|e| e.value.as_str()) != Some(id) {
            *guard = Some(CachedClientId {
                value: id.to_string(),
                at: now_ms(),
            });
        }
    }

    async fn fetch_text(&self, url: &str) -> Result<String, CoreError> {
        let client = self.net.client().map_err(CoreError::from)?;
        let res = match client.get(url).send().await {
            Ok(r) => r,
            Err(err) => {
                let _ = self.net.report_net_trouble().await;
                return Err(CoreError::Offline(format!(
                    "soundcloud.com unreachable: {err}"
                )));
            }
        };
        if !res.status().is_success() {
            return Err(CoreError::Other(format!(
                "soundcloud.com answered {}",
                res.status().as_u16()
            )));
        }
        res.text()
            .await
            .map_err(|err| CoreError::Offline(format!("soundcloud.com read failed: {err}")))
    }

    async fn scrape(&self) -> Result<String, CoreError> {
        let html = self.fetch_text("https://soundcloud.com/").await?;
        let scripts = extract_script_urls(&html);
        if scripts.is_empty() {
            return Err(CoreError::ApiChanged(
                "no app scripts found on soundcloud.com".to_string(),
            ));
        }
        // The client_id usually lives in one of the final app bundles.
        for src in scripts.into_iter().rev() {
            let js = self.fetch_text(&src).await?;
            if let Some(id) = extract_client_id(&js) {
                return Ok(id);
            }
        }
        Err(CoreError::ApiChanged(
            "client_id not found in soundcloud.com scripts".to_string(),
        ))
    }
}

/// Extracts SoundCloud asset bundle `<script>` URLs from the homepage HTML.
#[must_use]
pub fn extract_script_urls(html: &str) -> Vec<String> {
    let Some(re) = SCRIPT_RE.as_ref() else {
        return Vec::new();
    };
    re.captures_iter(html)
        .filter_map(|caps| caps.get(1).map(|m| m.as_str().to_string()))
        .collect()
}

/// Searches a JavaScript bundle for SoundCloud's 32-character public `client_id`.
#[must_use]
pub fn extract_client_id(js: &str) -> Option<String> {
    CLIENT_ID_OBJ_RE
        .as_ref()
        .and_then(|re| re.captures(js))
        .or_else(|| CLIENT_ID_QS_RE.as_ref().and_then(|re| re.captures(js)))
        .and_then(|caps| caps.get(1).map(|m| m.as_str().to_string()))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn extracts_scripts_and_client_ids() {
        let html = r#"<script src="https://a-v2.sndcdn.com/assets/1-abc.js"></script><script src="https://other.test/x.js"></script>"#;
        assert_eq!(
            extract_script_urls(html),
            vec!["https://a-v2.sndcdn.com/assets/1-abc.js"]
        );

        let id = "a1b2c3d4e5f6g7h8i9j0k1l2m3n4o5p6";
        assert_eq!(
            extract_client_id(&format!(r#"{{client_id:"{id}"}}"#)),
            Some(id.to_string())
        );
        assert_eq!(
            extract_client_id(&format!(
                r#"https://api-v2.soundcloud.com?client_id={id}&foo=1"#
            )),
            Some(id.to_string())
        );
        assert_eq!(extract_client_id("no client id here"), None);
    }
}
