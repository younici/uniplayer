//! UniPlayer API client for the social messenger, Theme Workshop, moderation, community lyrics,
//! and Telegram Stars subscriptions.
//!
//! The server base URL is always supplied via [`SocialConfig`] (never hardcoded to a live host).
//! Secrets live strictly in [`SecretVault`], and non-secret cursor/install state lives in
//! [`JsonFile`].

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::header::{
    AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue, USER_AGENT,
};
use reqwest::{Client, Method, StatusCode};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, broadcast};
use uniplayer_core::CoreError;
use uniplayer_net::HttpClientFactory;
use uniplayer_store::{JsonFile, SecretVault};
use uniplayer_types::{
    BackgroundKind, BgSource, Design, Friends, Look, Message, MessageState, ModRoles,
    SharedPlaylist, SocialProfile, SocialStatus, SocialTrack, SocialUpdate, SubscriptionPlan,
    SubscriptionStatus, ThemeLook, WsPage, WsReported, WsSort, WsTheme, WsThemeFull,
};

/// Vault key holding the social messenger bearer secret.
pub const SECRET_SOCIAL: &str = "socialSecret";
/// Vault key holding the Telegram Stars subscription token.
pub const SECRET_SUBSCRIPTION_TOKEN: &str = "subscriptionToken";
/// Vault key holding the moderator admin key.
pub const SECRET_MODERATOR_TOKEN: &str = "moderatorToken";
/// Vault key caching comma-separated moderator roles (`"lyrics,workshop"`).
pub const SECRET_MODERATOR_ROLES: &str = "moderatorRoles";
/// Vault key holding the UniPlayer account session token (shared with Connect).
pub const SECRET_ACCOUNT_SESSION: &str = "accountSession";

/// Maximum workshop background upload size (25 MiB).
pub const MAX_WORKSHOP_BACKGROUND_BYTES: usize = 25 * 1024 * 1024;

/// Maximum free online workshop installs before a subscription is required.
const FREE_INSTALL_LIMIT: usize = 2;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(15);
const PREVIEW_UPLOAD_TIMEOUT: Duration = Duration::from_secs(60);
const BG_UPLOAD_TIMEOUT: Duration = Duration::from_secs(120);
const BG_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(180);
const LYRICS_TIMEOUT: Duration = Duration::from_secs(4);
const ONLINE_TIMEOUT: Duration = Duration::from_secs(10);
const ROLES_TIMEOUT: Duration = Duration::from_secs(5);
const UPDATE_CHANNEL_CAPACITY: usize = 32;

static ENTROPY_SEQ: AtomicU64 = AtomicU64::new(0);

fn default_friends_version() -> i64 {
    -1
}

/// Configuration for [`SocialClient`].
#[derive(Debug, Clone)]
pub struct SocialConfig {
    /// Base URL of the UniPlayer API server (for example `http://127.0.0.1:8099`), or `None`
    /// when this build has no social server configured.
    pub server_base: Option<String>,
    /// Application version sent in the `User-Agent` header and daily ping.
    pub app_version: String,
    /// Human-readable device name sent when activating a subscription (truncated to 40 chars).
    pub device_name: String,
}

impl SocialConfig {
    /// Creates a new configuration with the trailing slash stripped from `server_base`.
    #[must_use]
    pub fn new(
        server_base: Option<String>,
        app_version: impl Into<String>,
        device_name: impl Into<String>,
    ) -> Self {
        let normalized = server_base
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty());
        Self {
            server_base: normalized,
            app_version: app_version.into(),
            device_name: device_name.into(),
        }
    }
}

/// Non-secret local social state persisted in `social.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SocialLocalState {
    /// Highest message ID seen by polling.
    #[serde(default)]
    pub since: u64,
    /// Last seen friends list version (`-1` before the first poll).
    #[serde(default = "default_friends_version")]
    pub v: i64,
    /// Random anonymous install identifier used for user counts.
    #[serde(default)]
    pub install: String,
    /// UTC date string (`YYYY-MM-DD`) of the last anonymous daily ping.
    #[serde(default)]
    pub pinged: String,
    /// Per-app instance tag sent as `X-Instance` alongside the friend code secret.
    #[serde(default)]
    pub instance: String,
    /// Distinct online workshop theme IDs downloaded on this machine (free 2-install cap).
    #[serde(default)]
    pub installed_themes: Vec<String>,
}

impl Default for SocialLocalState {
    fn default() -> Self {
        Self {
            since: 0,
            v: -1,
            install: String::new(),
            pinged: String::new(),
            instance: String::new(),
            installed_themes: Vec::new(),
        }
    }
}

/// Patch payload for updating the current user's social profile.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfilePatch {
    /// New display name (truncated to 32 chars when sent).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Whether friends may see the currently playing track.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub share_now: Option<bool>,
}

/// Relationship mutation performed on a friend code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FriendAction {
    /// Send a friend request.
    Add,
    /// Accept an incoming friend request.
    Accept,
    /// Decline, cancel, or remove a friend.
    Remove,
}

/// Request payload for publishing the current look to the Theme Workshop.
#[derive(Debug, Clone)]
pub struct PublishThemeRequest {
    /// Theme title.
    pub name: String,
    /// Theme description.
    pub description: String,
    /// Current appearance look.
    pub look: Look,
    /// Whether to upload the background alongside the theme.
    pub with_background: bool,
    /// Optional raw background bytes (for example a transcoded MP4 or read background file).
    pub background: Option<Vec<u8>>,
    /// JPEG/PNG/WebP preview image bytes; if `None`, falls back to the last captured preview.
    pub preview: Option<Vec<u8>>,
}

/// Result of liking or unliking a workshop theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WsLikeResult {
    /// Total likes on the theme after toggling.
    pub likes: u64,
    /// Whether this device now likes the theme.
    pub liked: bool,
}

/// Downloaded workshop theme background payload for the host shell to persist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadedBackground {
    /// File extension without leading dot (`"png"`, `"jpg"`, `"gif"`, `"webp"`, `"mp4"`, `"webm"`).
    pub ext: String,
    /// Raw background media bytes.
    pub bytes: Vec<u8>,
}

/// Result of installing a workshop theme.
#[derive(Debug, Clone, PartialEq)]
pub struct WsInstallResult {
    /// Appearance look to apply (caller persists `background` and fills `bg_file`/`bg_file_type`).
    pub look: Look,
    /// Optional background file bytes downloaded from the workshop.
    pub background: Option<DownloadedBackground>,
}

/// Track play count summary returned by `GET /v1/listening`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListeningTrack {
    /// SoundCloud track ID.
    pub id: u64,
    /// Timestamp (ms since epoch) of the most recent play.
    pub at: u64,
    /// Number of recorded plays.
    pub plays: u64,
}

/// Approved community lyrics returned by `GET /v1/lyrics/{track_id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovedLyrics {
    /// LRC-formatted lyrics text.
    pub lrc: String,
    /// Display name of the contributor.
    pub by: String,
}

/// Submission payload for community lyrics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LyricsSuggestionRequest {
    /// SoundCloud track ID.
    pub track: u64,
    /// Track title.
    pub title: String,
    /// Track artist.
    pub artist: String,
    /// Track duration in milliseconds.
    pub duration_ms: u64,
    /// LRC lyrics text.
    pub lrc: String,
}

/// Pending community lyrics submission returned to moderators.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LyricsForReviewItem {
    /// Submission ID.
    pub id: u64,
    /// SoundCloud track ID.
    pub track: u64,
    /// Track title.
    pub title: String,
    /// Track artist.
    pub artist: String,
    /// Track duration in milliseconds.
    pub duration_ms: u64,
    /// LRC lyrics text.
    pub lrc: String,
    /// Creation timestamp (ms since epoch).
    pub created: u64,
    /// Contributor display name.
    pub by: String,
    /// Contributor friend code.
    pub by_code: String,
    /// Whether approval replaces existing approved lyrics.
    pub replaces: bool,
}

/// Decided community lyrics submission returned to moderators.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DecidedLyrics {
    /// Submission ID.
    pub id: u64,
    /// SoundCloud track ID.
    pub track: u64,
    /// Track title.
    pub title: String,
    /// Track artist.
    pub artist: String,
    /// Track duration in milliseconds.
    pub duration_ms: u64,
    /// LRC lyrics text.
    pub lrc: String,
    /// Creation timestamp (ms since epoch).
    pub created: u64,
    /// Contributor display name.
    pub by: String,
    /// Contributor friend code.
    pub by_code: String,
    /// Outcome (`"approved"`, `"rejected"`, or `"replaced"`).
    pub status: String,
    /// Decision timestamp (ms since epoch).
    pub decided: u64,
    /// Moderator display name.
    pub moderator: String,
    /// Moderator friend code.
    pub moderator_code: String,
    /// Moderator key category.
    pub key: String,
}

#[derive(Default)]
struct SocialMemory {
    profile: Option<SocialProfile>,
    friends: Option<Friends>,
    last_now: String,
    polling: bool,
    roles_checked: bool,
    preview: Option<Vec<u8>>,
}

/// Options for an internal API call.
pub(crate) struct RequestOpts<'a> {
    pub body: Option<serde_json::Value>,
    pub raw: Option<Vec<u8>>,
    pub auth: bool,
    pub timeout: Duration,
    pub admin: Option<&'a str>,
    pub extra_headers: &'a [(&'a str, &'a str)],
}

impl Default for RequestOpts<'_> {
    fn default() -> Self {
        Self {
            body: None,
            raw: None,
            auth: true,
            timeout: DEFAULT_TIMEOUT,
            admin: None,
            extra_headers: &[],
        }
    }
}

/// Async client for UniPlayer's social, workshop, moderation, lyrics, and subscription APIs.
pub struct SocialClient {
    base_url: Option<String>,
    app_version: String,
    device_name: String,
    http: Arc<HttpClientFactory>,
    vault: Arc<dyn SecretVault>,
    local: JsonFile<SocialLocalState>,
    memory: Mutex<SocialMemory>,
    updates_tx: broadcast::Sender<SocialUpdate>,
}

impl SocialClient {
    /// Creates a new [`SocialClient`], initializing local install/instance IDs if missing.
    pub fn new(
        config: SocialConfig,
        http: Arc<HttpClientFactory>,
        vault: Arc<dyn SecretVault>,
        local_path: impl Into<PathBuf>,
    ) -> Self {
        let local = JsonFile::new(local_path, SocialLocalState::default());
        let needs_ids = {
            let cur = local.get();
            cur.install.is_empty() || !is_valid_instance_tag(&cur.instance)
        };
        if needs_ids {
            local.update(|s| {
                if s.install.is_empty() {
                    s.install = generate_uuid_v4();
                }
                if !is_valid_instance_tag(&s.instance) {
                    s.instance = encode_base64url_no_pad(&random_bytes_16());
                }
            });
            local.flush();
        }
        let (updates_tx, _) = broadcast::channel(UPDATE_CHANNEL_CAPACITY);
        Self {
            base_url: config.server_base,
            app_version: config.app_version,
            device_name: config.device_name,
            http,
            vault,
            local,
            memory: Mutex::new(SocialMemory::default()),
            updates_tx,
        }
    }

    /// Subscribes to live [`SocialUpdate`] payloads emitted by [`Self::poll`].
    #[must_use]
    pub fn subscribe_updates(&self) -> broadcast::Receiver<SocialUpdate> {
        self.updates_tx.subscribe()
    }

    /// Returns the configured API server base URL (without trailing slash), if any.
    #[must_use]
    pub fn server_base(&self) -> Option<&str> {
        self.base_url.as_deref()
    }

    /// Returns this installation's `X-Instance` tag.
    #[must_use]
    pub fn instance_tag(&self) -> String {
        self.local.get().instance
    }

    /// Returns the `User-Agent` value sent to the UniPlayer API server.
    #[must_use]
    pub(crate) fn user_agent(&self) -> String {
        format!("uniplayer/{}", self.app_version)
    }

    /// Returns a cloned `reqwest::Client` from the shared HTTP factory.
    pub(crate) fn http_client(&self) -> Result<Client, CoreError> {
        self.http.client().map_err(CoreError::from)
    }

    /// Returns a cloned long-lived streaming `reqwest::Client` (no total request timeout)
    /// from the shared HTTP factory.
    pub(crate) fn streaming_client(&self) -> Result<Client, CoreError> {
        self.http.streaming_client().map_err(CoreError::from)
    }

    /// Reads a secret from the underlying [`SecretVault`].
    pub(crate) async fn get_secret(&self, key: &str) -> Result<Option<String>, CoreError> {
        self.vault.get(key).await.map_err(CoreError::from)
    }

    /// Persists or deletes a secret in the underlying [`SecretVault`].
    pub(crate) async fn set_secret(&self, key: &str, value: Option<&str>) -> Result<(), CoreError> {
        match value {
            Some(v) => self.vault.set(key, v).await.map_err(CoreError::from),
            None => self.vault.delete(key).await.map_err(CoreError::from),
        }
    }

    /// Returns `true` when a server URL is configured and a social secret is stored.
    pub async fn joined(&self) -> bool {
        self.profile_configured().await.unwrap_or(false)
    }

    // A temporary failure to read the device vault must not offer to register a new profile.
    async fn profile_configured(&self) -> Result<bool, CoreError> {
        Ok(self.base_url.is_some()
            && self
                .get_secret(SECRET_SOCIAL)
                .await?
                .is_some_and(|s| !s.is_empty()))
    }

    /// Returns the currently cached friend code, or an empty string if unknown.
    pub async fn my_code(&self) -> String {
        self.memory
            .lock()
            .await
            .profile
            .as_ref()
            .map(|p| p.code.clone())
            .unwrap_or_default()
    }

    /// Builds the shareable friend-invite link, or an empty string when unjoined.
    pub async fn invite_link(&self) -> String {
        let code = self.my_code().await;
        match (&self.base_url, code.is_empty()) {
            (Some(base), false) => format!("{base}/v1/invite/{}", encode_path_segment(&code)),
            _ => String::new(),
        }
    }

    /// Resolves a friend's display name from the cached friends list, falling back to `code`.
    pub async fn friend_name(&self, code: &str) -> String {
        let guard = self.memory.lock().await;
        guard
            .friends
            .as_ref()
            .and_then(|f| f.friends.iter().find(|entry| entry.code == code))
            .map(|entry| {
                if entry.name.is_empty() {
                    code.to_string()
                } else {
                    entry.name.clone()
                }
            })
            .unwrap_or_else(|| code.to_string())
    }

    /// Adopts a friend-code secret restored from an encrypted backup.
    pub async fn adopt_friend_secret(&self, secret: &str) -> Result<SocialStatus, CoreError> {
        self.set_secret(SECRET_SOCIAL, Some(secret)).await?;
        {
            let mut mem = self.memory.lock().await;
            mem.profile = None;
            mem.friends = None;
        }
        self.status().await
    }

    /// Returns a snapshot of the non-secret local social state.
    #[must_use]
    pub fn local_state(&self) -> SocialLocalState {
        self.local.get()
    }

    /// Executes a JSON API request against the configured UniPlayer server.
    pub(crate) async fn api_json<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        opts: RequestOpts<'_>,
    ) -> Result<T, CoreError> {
        let res = self.send_raw(method, path, opts).await?;
        let text = res
            .text()
            .await
            .map_err(|_| CoreError::Offline("UniPlayer's server didn't answer".to_string()))?;
        if text.trim().is_empty() {
            return serde_json::from_str("null")
                .map_err(|e| CoreError::ApiChanged(format!("unexpected empty response: {e}")));
        }
        serde_json::from_str(&text)
            .map_err(|e| CoreError::ApiChanged(format!("invalid server JSON: {e}")))
    }

    /// Executes an API request expecting raw binary bytes on success.
    pub(crate) async fn api_bytes(
        &self,
        method: Method,
        path: &str,
        opts: RequestOpts<'_>,
    ) -> Result<Vec<u8>, CoreError> {
        let res = self.send_raw(method, path, opts).await?;
        res.bytes()
            .await
            .map(|b| b.to_vec())
            .map_err(|_| CoreError::Offline("UniPlayer's server didn't answer".to_string()))
    }

    /// Executes an API request discarding the response body on success.
    pub(crate) async fn api_empty(
        &self,
        method: Method,
        path: &str,
        opts: RequestOpts<'_>,
    ) -> Result<(), CoreError> {
        let _res = self.send_raw(method, path, opts).await?;
        Ok(())
    }

    async fn send_raw(
        &self,
        method: Method,
        path: &str,
        opts: RequestOpts<'_>,
    ) -> Result<reqwest::Response, CoreError> {
        let base = self
            .base_url
            .as_deref()
            .ok_or_else(|| CoreError::Unavailable("no server in this build".to_string()))?;
        let client = self.http_client()?;
        let url = format!("{base}{path}");

        let mut headers = HeaderMap::new();
        insert_header(&mut headers, USER_AGENT, &self.user_agent());
        insert_header_name(&mut headers, "x-sc-features", "rooms");

        let social_secret = self.get_secret(SECRET_SOCIAL).await?;
        let has_extra_sub_token = opts
            .extra_headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("x-sub-token"));

        if let Some(admin_key) = opts.admin {
            insert_header(&mut headers, AUTHORIZATION, &format!("Admin {admin_key}"));
        } else {
            let instance = self.instance_tag();
            if opts.auth {
                if let Some(secret) = social_secret.as_deref() {
                    if !secret.is_empty() {
                        insert_header(&mut headers, AUTHORIZATION, &format!("Bearer {secret}"));
                        insert_header_name(&mut headers, "x-instance", &instance);
                    }
                }
            }
            if !has_extra_sub_token {
                insert_header_name(&mut headers, "x-sub-device", &instance);
                if let Some(sub_token) = self.get_secret(SECRET_SUBSCRIPTION_TOKEN).await? {
                    if !sub_token.is_empty() {
                        insert_header_name(&mut headers, "x-sub-token", &sub_token);
                    }
                }
            }
            if let Some(acc_session) = self.get_secret(SECRET_ACCOUNT_SESSION).await? {
                if !acc_session.is_empty() {
                    insert_header_name(&mut headers, "x-account-session", &acc_session);
                }
            }
        }

        if opts.body.is_some() {
            insert_header(&mut headers, CONTENT_TYPE, "application/json");
        }
        for (k, v) in opts.extra_headers {
            insert_header_name(&mut headers, k, v);
        }

        let mut req = client
            .request(method, &url)
            .headers(headers)
            .timeout(opts.timeout);
        if let Some(raw) = opts.raw {
            req = req.body(raw);
        } else if let Some(body) = opts.body {
            let serialized =
                serde_json::to_vec(&body).map_err(|e| CoreError::Other(e.to_string()))?;
            req = req.body(serialized);
        }

        let res = req
            .send()
            .await
            .map_err(|_| CoreError::Offline("UniPlayer's server didn't answer".to_string()))?;

        if res.status().is_success() {
            return Ok(res);
        }

        let status = res.status();
        let content_type = res
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let text = res.text().await.unwrap_or_default();
        let message = parse_error_message(&text, &content_type, status);

        if status == StatusCode::UNAUTHORIZED
            && social_secret.as_deref().is_some_and(|s| !s.is_empty())
            && opts.admin.is_none()
            && !path.starts_with("/v1/subscription/")
        {
            let _ = self.set_secret(SECRET_SOCIAL, None).await;
            self.memory.lock().await.profile = None;
        }

        Err(map_http_error(status, message))
    }

    async fn need_profile(&self) -> Result<(), CoreError> {
        if !self.joined().await {
            return Err(CoreError::Unauthorized("no profile yet".to_string()));
        }
        Ok(())
    }

    async fn moderator_key(&self) -> Result<String, CoreError> {
        match self.get_secret(SECRET_MODERATOR_TOKEN).await? {
            Some(key) if !key.is_empty() => Ok(key),
            _ => Err(CoreError::Unauthorized(
                "no moderator key on this computer".to_string(),
            )),
        }
    }

    // ---- Social messenger (`social:*`) --------------------------------------------------------

    /// Returns server availability and the current user's profile (`social:status`).
    pub async fn status(&self) -> Result<SocialStatus, CoreError> {
        if self.base_url.is_none() {
            return Ok(SocialStatus {
                available: false,
                profile: None,
            });
        }
        let need_fetch =
            self.profile_configured().await? && self.memory.lock().await.profile.is_none();
        if need_fetch {
            match self
                .api_json::<SocialProfile>(Method::GET, "/v1/me", RequestOpts::default())
                .await
            {
                Ok(p) => {
                    self.memory.lock().await.profile = Some(p);
                }
                Err(CoreError::Unauthorized(_)) => {
                    // Secret was rejected and cleared by send_raw.
                }
                Err(e) => return Err(e),
            }
        }
        let profile = self.memory.lock().await.profile.clone();
        Ok(SocialStatus {
            available: true,
            profile,
        })
    }

    /// Registers a new messenger profile with display name `name` (`social:join`).
    pub async fn join(&self, name: &str) -> Result<SocialStatus, CoreError> {
        if self.profile_configured().await? {
            return self.status().await;
        }
        #[derive(Deserialize)]
        struct RegisterResp {
            code: String,
            secret: String,
            name: String,
        }
        let resp: RegisterResp = self
            .api_json(
                Method::POST,
                "/v1/register",
                RequestOpts {
                    body: Some(serde_json::json!({ "name": name })),
                    auth: false,
                    ..RequestOpts::default()
                },
            )
            .await?;
        self.set_secret(SECRET_SOCIAL, Some(&resp.secret)).await?;
        let profile = SocialProfile {
            code: resp.code,
            name: resp.name,
            share_now: false,
        };
        self.memory.lock().await.profile = Some(profile.clone());
        self.local.update(|s| {
            s.since = 0;
            s.v = -1;
        });
        self.local.flush();
        Ok(SocialStatus {
            available: true,
            profile: Some(profile),
        })
    }

    /// Updates the current user's display name or `shareNow` flag (`social:profile`).
    pub async fn update_profile(&self, patch: ProfilePatch) -> Result<SocialStatus, CoreError> {
        self.need_profile().await?;
        let body = serde_json::to_value(&patch).map_err(|e| CoreError::Other(e.to_string()))?;
        let profile: SocialProfile = self
            .api_json(
                Method::PUT,
                "/v1/me",
                RequestOpts {
                    body: Some(body),
                    ..RequestOpts::default()
                },
            )
            .await?;
        self.memory.lock().await.profile = Some(profile.clone());
        Ok(SocialStatus {
            available: true,
            profile: Some(profile),
        })
    }

    /// Deletes the messenger profile on the server and clears local credentials (`social:leave`).
    pub async fn leave(&self) -> Result<SocialStatus, CoreError> {
        if self.joined().await {
            self.api_empty(Method::DELETE, "/v1/me", RequestOpts::default())
                .await?;
        }
        self.set_secret(SECRET_SOCIAL, None).await?;
        {
            let mut mem = self.memory.lock().await;
            mem.profile = None;
            mem.friends = None;
            mem.last_now.clear();
        }
        self.local.update(|s| {
            s.since = 0;
            s.v = -1;
        });
        self.local.flush();
        Ok(SocialStatus {
            available: self.base_url.is_some(),
            profile: None,
        })
    }

    /// Fetches the user's friends list and pending requests (`social:friends`).
    pub async fn get_friends(&self) -> Result<Friends, CoreError> {
        self.need_profile().await?;
        let friends: Friends = self
            .api_json(Method::GET, "/v1/friends", RequestOpts::default())
            .await?;
        self.memory.lock().await.friends = Some(friends.clone());
        Ok(friends)
    }

    /// Performs a friend relationship action (`social:addFriend`, `social:accept`, `social:removeFriend`).
    pub async fn friend_action(
        &self,
        kind: FriendAction,
        code: &str,
    ) -> Result<Friends, CoreError> {
        self.need_profile().await?;
        let encoded = encode_path_segment(code.trim());
        let friends: Friends = match kind {
            FriendAction::Add => {
                self.api_json(
                    Method::POST,
                    "/v1/friends",
                    RequestOpts {
                        body: Some(serde_json::json!({ "code": code })),
                        ..RequestOpts::default()
                    },
                )
                .await?
            }
            FriendAction::Accept => {
                self.api_json(
                    Method::POST,
                    &format!("/v1/friends/{encoded}/accept"),
                    RequestOpts::default(),
                )
                .await?
            }
            FriendAction::Remove => {
                self.api_json(
                    Method::DELETE,
                    &format!("/v1/friends/{encoded}"),
                    RequestOpts::default(),
                )
                .await?
            }
        };
        self.memory.lock().await.friends = Some(friends.clone());
        Ok(friends)
    }

    /// Sends a track (and optional shared playlist) to friend codes (`social:send`).
    pub async fn send_track(
        &self,
        codes: &[String],
        track: &SocialTrack,
        playlist: Option<&SharedPlaylist>,
    ) -> Result<Vec<u64>, CoreError> {
        self.need_profile().await?;
        #[derive(Serialize)]
        struct SendBody<'a> {
            to: &'a [String],
            track: &'a SocialTrack,
            #[serde(skip_serializing_if = "Option::is_none")]
            playlist: Option<&'a SharedPlaylist>,
        }
        #[derive(Deserialize)]
        struct SendResp {
            ids: Vec<u64>,
        }
        let body = serde_json::to_value(SendBody {
            to: codes,
            track,
            playlist,
        })
        .map_err(|e| CoreError::Other(e.to_string()))?;
        let resp: SendResp = self
            .api_json(
                Method::POST,
                "/v1/send",
                RequestOpts {
                    body: Some(body),
                    ..RequestOpts::default()
                },
            )
            .await?;
        Ok(resp.ids)
    }

    /// Fetches conversation history with one friend (`social:chat`).
    pub async fn chat(&self, code: &str, before: Option<u64>) -> Result<Vec<Message>, CoreError> {
        self.need_profile().await?;
        #[derive(Deserialize)]
        struct ChatResp {
            messages: Vec<Message>,
        }
        let encoded = encode_path_segment(code);
        let path = match before {
            Some(id) => format!("/v1/chat/{encoded}?before={id}"),
            None => format!("/v1/chat/{encoded}"),
        };
        let resp: ChatResp = self
            .api_json(Method::GET, &path, RequestOpts::default())
            .await?;
        Ok(resp.messages)
    }

    /// Fetches the newest tracks sent by friends, or an empty list when unjoined (`social:recent`).
    pub async fn recent(&self) -> Result<Vec<Message>, CoreError> {
        if !self.joined().await {
            return Ok(Vec::new());
        }
        #[derive(Deserialize)]
        struct RecentResp {
            messages: Vec<Message>,
        }
        let resp: RecentResp = self
            .api_json(Method::GET, "/v1/recent", RequestOpts::default())
            .await?;
        Ok(resp.messages)
    }

    /// Marks messages from a friend as seen (`social:seen`).
    pub async fn seen(&self, code: &str) -> Result<(), CoreError> {
        self.need_profile().await?;
        let encoded = encode_path_segment(code);
        self.api_empty(
            Method::POST,
            &format!("/v1/chat/{encoded}/seen"),
            RequestOpts::default(),
        )
        .await
    }

    /// Records the recipient reaction state on a message (`social:state`).
    pub async fn set_state(&self, message_id: u64, state: MessageState) -> Result<(), CoreError> {
        self.need_profile().await?;
        let body = serde_json::json!({ "state": state });
        self.api_empty(
            Method::POST,
            &format!("/v1/messages/{message_id}/state"),
            RequestOpts {
                body: Some(body),
                ..RequestOpts::default()
            },
        )
        .await
    }

    /// Publishes the currently playing track when `shareNow` is enabled (`social:now`).
    pub async fn now(&self, track: Option<&SocialTrack>) -> Result<(), CoreError> {
        if !self.joined().await {
            return Ok(());
        }
        let key = track.map(|t| t.id.to_string()).unwrap_or_default();
        {
            let mut mem = self.memory.lock().await;
            let sharing = mem.profile.as_ref().is_some_and(|p| p.share_now);
            if !sharing || mem.last_now == key {
                return Ok(());
            }
            mem.last_now = key;
        }
        let body = serde_json::json!({ "track": track });
        let _ = self
            .api_empty(
                Method::PUT,
                "/v1/me/now",
                RequestOpts {
                    body: Some(body),
                    ..RequestOpts::default()
                },
            )
            .await;
        Ok(())
    }

    /// Polls `/v1/updates`, updates cursor/friends state, and broadcasts updates (`social:poll`).
    pub async fn poll(&self) -> Result<Option<SocialUpdate>, CoreError> {
        if !self.joined().await {
            return Ok(None);
        }
        {
            let mut mem = self.memory.lock().await;
            if mem.polling {
                return Ok(None);
            }
            mem.polling = true;
        }
        let result = self.poll_inner().await;
        self.memory.lock().await.polling = false;
        result
    }

    async fn poll_inner(&self) -> Result<Option<SocialUpdate>, CoreError> {
        let local_snap = self.local.get();
        let path = format!("/v1/updates?since={}&v={}", local_snap.since, local_snap.v);
        let update: SocialUpdate = self
            .api_json(Method::GET, &path, RequestOpts::default())
            .await?;

        let mut next_since = local_snap.since;
        let mut next_v = local_snap.v;
        if let Some(ref f) = update.friends {
            next_v = i64::try_from(f.v).unwrap_or(i64::MAX);
            self.memory.lock().await.friends = Some(f.clone());
        }
        if let Some(max_id) = update.messages.iter().map(|m| m.id).max() {
            if max_id > next_since {
                next_since = max_id;
            }
        }
        self.local.update(|s| {
            s.since = next_since;
            s.v = next_v;
        });
        self.local.flush();
        let _ = self.updates_tx.send(update.clone());
        Ok(Some(update))
    }

    /// Reports an anonymous track play when `share_listening` is enabled (`social:listened`).
    pub async fn listened(&self, track_id: u64, share_listening: bool) -> Result<(), CoreError> {
        if self.base_url.is_none() || !share_listening {
            return Ok(());
        }
        let _ = self
            .api_empty(
                Method::POST,
                "/v1/listening",
                RequestOpts {
                    body: Some(serde_json::json!({ "id": track_id })),
                    auth: false,
                    ..RequestOpts::default()
                },
            )
            .await;
        Ok(())
    }

    /// Returns recently played anonymous track IDs (`social:listening`).
    pub async fn listening(&self) -> Result<Vec<ListeningTrack>, CoreError> {
        if self.base_url.is_none() {
            return Ok(Vec::new());
        }
        #[derive(Deserialize)]
        struct ListeningResp {
            tracks: Vec<ListeningTrack>,
        }
        let resp: ListeningResp = self
            .api_json(
                Method::GET,
                "/v1/listening",
                RequestOpts {
                    auth: false,
                    ..RequestOpts::default()
                },
            )
            .await?;
        Ok(resp.tracks)
    }

    /// Sends the anonymous daily user-count ping when `count_me` is enabled.
    pub async fn ping(&self, count_me: bool) -> Result<(), CoreError> {
        if self.base_url.is_none() || !count_me {
            return Ok(());
        }
        let today = current_utc_date();
        let install = {
            let s = self.local.get();
            if s.pinged == today {
                return Ok(());
            }
            s.install
        };
        self.api_empty(
            Method::POST,
            "/v1/ping",
            RequestOpts {
                body: Some(serde_json::json!({
                    "install": install,
                    "version": self.app_version,
                })),
                auth: false,
                ..RequestOpts::default()
            },
        )
        .await?;
        self.local.update(|s| {
            s.pinged = today;
        });
        self.local.flush();
        Ok(())
    }

    /// Sends the periodic anonymous online heartbeat when `count_me` is enabled.
    pub async fn still_on(&self, count_me: bool) -> Result<(), CoreError> {
        if self.base_url.is_none() || !count_me {
            return Ok(());
        }
        let install = self.local.get().install;
        let _ = self
            .api_empty(
                Method::POST,
                "/v1/online",
                RequestOpts {
                    body: Some(serde_json::json!({ "install": install })),
                    auth: false,
                    timeout: ONLINE_TIMEOUT,
                    ..RequestOpts::default()
                },
            )
            .await;
        Ok(())
    }

    // ---- Theme Workshop (`ws:*`) --------------------------------------------------------------

    async fn fetch_preview_data_url(&self, id: &str, admin: Option<&str>) -> String {
        let path = format!("/v1/themes/{}/preview", encode_path_segment(id));
        match self
            .api_bytes(
                Method::GET,
                &path,
                RequestOpts {
                    admin,
                    timeout: DEFAULT_TIMEOUT,
                    ..RequestOpts::default()
                },
            )
            .await
        {
            Ok(bytes) if !bytes.is_empty() => {
                let mime = sniff_preview_mime(&bytes);
                let b64 = encode_base64(&bytes);
                format!("data:{mime};base64,{b64}")
            }
            _ => String::new(),
        }
    }

    /// Lists Theme Workshop entries (`ws:list`).
    pub async fn ws_list(
        &self,
        sort: WsSort,
        page: u32,
        query: &str,
        mine: bool,
    ) -> Result<WsPage, CoreError> {
        let sort_str = match sort {
            WsSort::New => "new",
            WsSort::Top => "top",
        };
        let path = {
            let mut qs = url::form_urlencoded::Serializer::new(String::new());
            qs.append_pair("sort", sort_str);
            qs.append_pair("page", &page.to_string());
            qs.append_pair("q", query);
            if mine {
                qs.append_pair("mine", "1");
            }
            format!("/v1/themes?{}", qs.finish())
        };
        let mut resp: WsPage = self
            .api_json(Method::GET, &path, RequestOpts::default())
            .await?;

        let mut themes: Vec<WsTheme> = Vec::with_capacity(resp.themes.len());
        for mut theme in resp.themes {
            theme.preview_url = self.fetch_preview_data_url(&theme.id, None).await;
            themes.push(theme);
        }
        resp.themes = themes;
        if resp.install_count.is_none() {
            resp.install_count = Some(self.local.get().installed_themes.len() as u64);
        }
        Ok(resp)
    }

    /// Fetches a single workshop theme including its look and preview data URL (`ws:get`).
    pub async fn ws_get(&self, id: &str) -> Result<WsThemeFull, CoreError> {
        let path = format!("/v1/themes/{}", encode_path_segment(id));
        let mut theme: WsThemeFull = self
            .api_json(Method::GET, &path, RequestOpts::default())
            .await?;
        let local_installed = self
            .local
            .get()
            .installed_themes
            .iter()
            .any(|item| item == id);
        theme.installed = Some(theme.installed.unwrap_or(false) || local_installed);
        theme.preview_url = self.fetch_preview_data_url(&theme.id, None).await;
        Ok(theme)
    }

    /// Stores a captured preview image to be uploaded by the next [`Self::ws_publish`] call (`ws:capture`).
    pub async fn ws_set_preview(&self, jpeg_bytes: Vec<u8>) {
        self.memory.lock().await.preview = Some(jpeg_bytes);
    }

    /// Publishes the current look, optional background, and preview image (`ws:publish`).
    pub async fn ws_publish(&self, req: PublishThemeRequest) -> Result<String, CoreError> {
        self.need_profile().await?;
        if req.with_background && req.look.bg == BackgroundKind::File {
            let valid_steam = req.look.bg_source == Some(BgSource::Steam)
                && req
                    .look
                    .steam_workshop_id
                    .as_deref()
                    .is_some_and(is_steam_workshop_id);
            if !valid_steam {
                return Err(CoreError::Other(
                    "Online Workshop themes only allow Steam Wallpaper Engine backgrounds"
                        .to_string(),
                ));
            }
        }
        let bg = if req.with_background && req.look.bg == BackgroundKind::File {
            req.background
        } else {
            None
        };
        if let Some(ref data) = bg {
            if data.len() > MAX_WORKSHOP_BACKGROUND_BYTES {
                return Err(CoreError::Other(
                    "The background is too big for the workshop (25 MB at most)".to_string(),
                ));
            }
        }
        let picture = match req.preview {
            Some(bytes) => {
                self.memory.lock().await.preview = None;
                bytes
            }
            None => self
                .memory
                .lock()
                .await
                .preview
                .take()
                .ok_or_else(|| CoreError::Other("no picture of the look".to_string()))?,
        };

        let mut published_look = theme_look_from_look(&req.look);
        if req.look.bg == BackgroundKind::File && bg.is_none() {
            published_look.bg = BackgroundKind::Liquid;
            published_look.steam_workshop_id = Some(String::new());
        }

        #[derive(Deserialize)]
        struct PublishResp {
            id: String,
        }
        let resp: PublishResp = self
            .api_json(
                Method::POST,
                "/v1/themes",
                RequestOpts {
                    body: Some(serde_json::json!({
                        "name": req.name,
                        "description": req.description,
                        "look": published_look,
                        "css": "",
                    })),
                    ..RequestOpts::default()
                },
            )
            .await?;

        let encoded_id = encode_path_segment(&resp.id);
        if let Some(bg_bytes) = bg {
            self.api_empty(
                Method::PUT,
                &format!("/v1/themes/{encoded_id}/background"),
                RequestOpts {
                    raw: Some(bg_bytes),
                    timeout: BG_UPLOAD_TIMEOUT,
                    ..RequestOpts::default()
                },
            )
            .await?;
        }
        self.api_empty(
            Method::PUT,
            &format!("/v1/themes/{encoded_id}/preview"),
            RequestOpts {
                raw: Some(picture),
                timeout: PREVIEW_UPLOAD_TIMEOUT,
                ..RequestOpts::default()
            },
        )
        .await?;
        Ok(resp.id)
    }

    /// Downloads a workshop theme and its optional background bytes (`ws:install`).
    ///
    /// Enforces the 2-install free cap before downloading the background. The host shell persists
    /// [`WsInstallResult::background`] (if present) and assigns `look.bg_file`/`look.bg_file_type`.
    pub async fn ws_install(&self, id: &str, current: &Look) -> Result<WsInstallResult, CoreError> {
        let theme = self.ws_get(id).await?;
        let already_local = self
            .local
            .get()
            .installed_themes
            .iter()
            .any(|item| item == id);

        if self.joined().await {
            self.api_empty(
                Method::POST,
                &format!("/v1/themes/{}/install", encode_path_segment(id)),
                RequestOpts::default(),
            )
            .await?;
        } else if !theme.mine && !already_local {
            let sub = self.sub_status().await;
            let local_count = self.local.get().installed_themes.len();
            if !sub.active && local_count >= FREE_INSTALL_LIMIT {
                return Err(CoreError::Other("install_limit_reached".to_string()));
            }
        }

        let mut look = current.clone();
        look.design = Design::Studio;
        look.bg = theme.look.bg;
        look.bg_blur = theme.look.bg_blur;
        look.bg_dim = theme.look.bg_dim;
        look.bg_react = theme.look.bg_react;
        look.panel_opacity = theme.look.panel_opacity;
        look.panel_blur = theme.look.panel_blur;
        look.accent = theme.look.accent;
        look.surface = theme.look.surface.unwrap_or_default();
        look.lite = current.lite;

        let background = match background_ext_for_mime(&theme.background) {
            Some(ext) => {
                let bytes = self
                    .api_bytes(
                        Method::GET,
                        &format!("/v1/themes/{}/background", encode_path_segment(id)),
                        RequestOpts {
                            timeout: BG_DOWNLOAD_TIMEOUT,
                            ..RequestOpts::default()
                        },
                    )
                    .await?;
                look.bg_source = Some(BgSource::Workshop);
                look.steam_workshop_id = Some(theme.look.steam_workshop_id.unwrap_or_default());
                Some(DownloadedBackground {
                    ext: ext.to_string(),
                    bytes,
                })
            }
            None => {
                if look.bg == BackgroundKind::File {
                    look.bg = BackgroundKind::Liquid;
                }
                None
            }
        };

        if !theme.mine && !already_local {
            self.local.update(|s| {
                if !s.installed_themes.iter().any(|item| item == id) {
                    s.installed_themes.push(id.to_string());
                }
            });
            self.local.flush();
        }

        Ok(WsInstallResult { look, background })
    }

    /// Toggles the like state on a workshop theme (`ws:like`).
    pub async fn ws_like(&self, id: &str) -> Result<WsLikeResult, CoreError> {
        self.need_profile().await?;
        let path = format!("/v1/themes/{}/like", encode_path_segment(id));
        self.api_json(Method::POST, &path, RequestOpts::default())
            .await
    }

    /// Reports a workshop theme for moderation (`ws:report`).
    pub async fn ws_report(&self, id: &str, reason: &str) -> Result<(), CoreError> {
        self.need_profile().await?;
        let path = format!("/v1/themes/{}/report", encode_path_segment(id));
        self.api_empty(
            Method::POST,
            &path,
            RequestOpts {
                body: Some(serde_json::json!({ "reason": reason })),
                ..RequestOpts::default()
            },
        )
        .await
    }

    /// Deletes a workshop theme (`ws:delete`). Pass `moderator = true` to use the moderator key.
    pub async fn ws_delete(&self, id: &str, moderator: bool) -> Result<(), CoreError> {
        let admin = if moderator {
            Some(self.moderator_key().await?)
        } else {
            self.need_profile().await?;
            None
        };
        let path = format!("/v1/themes/{}", encode_path_segment(id));
        self.api_empty(
            Method::DELETE,
            &path,
            RequestOpts {
                admin: admin.as_deref(),
                ..RequestOpts::default()
            },
        )
        .await
    }

    /// Lists reported and hidden workshop themes for moderators (`ws:reports`).
    pub async fn ws_reports(&self) -> Result<Vec<WsReported>, CoreError> {
        let key = self.moderator_key().await?;
        #[derive(Deserialize)]
        struct ReportsResp {
            themes: Vec<WsReportedRaw>,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct WsReportedRaw {
            id: String,
            name: String,
            description: String,
            author: String,
            likes: u64,
            installs: u64,
            created: u64,
            background: String,
            #[serde(default)]
            liked: Option<bool>,
            #[serde(default)]
            published: Option<bool>,
            #[serde(default)]
            hidden: Option<bool>,
            reports: u64,
            reasons: String,
            author_code: String,
            #[serde(default)]
            reporters: Option<Vec<uniplayer_types::WsReporter>>,
        }
        let resp: ReportsResp = self
            .api_json(
                Method::GET,
                "/v1/admin/themes",
                RequestOpts {
                    admin: Some(&key),
                    ..RequestOpts::default()
                },
            )
            .await?;

        let mut out = Vec::with_capacity(resp.themes.len());
        for t in resp.themes {
            let preview_url = self.fetch_preview_data_url(&t.id, Some(&key)).await;
            out.push(WsReported {
                id: t.id,
                name: t.name,
                description: t.description,
                author: t.author,
                likes: t.likes,
                installs: t.installs,
                created: t.created,
                preview_url,
                background: t.background,
                liked: t.liked,
                published: t.published,
                hidden: t.hidden,
                reports: t.reports,
                reasons: t.reasons,
                author_code: t.author_code,
                reporters: t.reporters,
            });
        }
        Ok(out)
    }

    /// Hides a reported theme or restores it and clears its reports (`ws:moderate`).
    pub async fn ws_moderate(&self, id: &str, hide: bool) -> Result<(), CoreError> {
        let key = self.moderator_key().await?;
        let action = if hide { "hide" } else { "keep" };
        let path = format!("/v1/admin/themes/{}/{action}", encode_path_segment(id));
        self.api_empty(
            Method::POST,
            &path,
            RequestOpts {
                admin: Some(&key),
                ..RequestOpts::default()
            },
        )
        .await
    }

    // ---- Community lyrics ---------------------------------------------------------------------

    /// Fetches approved community lyrics for a track, returning `Ok(None)` when absent.
    pub async fn approved_lyrics(
        &self,
        track_id: u64,
    ) -> Result<Option<ApprovedLyrics>, CoreError> {
        if self.base_url.is_none() {
            return Ok(None);
        }
        match self
            .api_json::<ApprovedLyrics>(
                Method::GET,
                &format!("/v1/lyrics/{track_id}"),
                RequestOpts {
                    auth: false,
                    timeout: LYRICS_TIMEOUT,
                    ..RequestOpts::default()
                },
            )
            .await
        {
            Ok(found) => Ok(Some(found)),
            Err(CoreError::NotFound(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Submits timed community lyrics for moderator review.
    pub async fn suggest_lyrics(&self, req: &LyricsSuggestionRequest) -> Result<String, CoreError> {
        self.need_profile().await?;
        #[derive(Deserialize)]
        struct StatusResp {
            status: String,
        }
        let body = serde_json::to_value(req).map_err(|e| CoreError::Other(e.to_string()))?;
        let resp: StatusResp = self
            .api_json(
                Method::POST,
                "/v1/lyrics",
                RequestOpts {
                    body: Some(body),
                    ..RequestOpts::default()
                },
            )
            .await?;
        Ok(resp.status)
    }

    /// Checks the moderation status of the current user's lyrics submission for a track.
    pub async fn lyrics_status(&self, track_id: u64) -> Result<String, CoreError> {
        if !self.joined().await {
            return Ok(String::new());
        }
        #[derive(Deserialize)]
        struct StatusResp {
            status: String,
        }
        let resp: StatusResp = self
            .api_json(
                Method::GET,
                &format!("/v1/lyrics/mine?track={track_id}"),
                RequestOpts::default(),
            )
            .await?;
        Ok(resp.status)
    }

    /// Lists pending community lyrics submissions for moderation.
    pub async fn review_lyrics(&self) -> Result<Vec<LyricsForReviewItem>, CoreError> {
        let key = self.moderator_key().await?;
        #[derive(Deserialize)]
        struct ReviewResp {
            lyrics: Vec<LyricsForReviewItem>,
        }
        let resp: ReviewResp = self
            .api_json(
                Method::GET,
                "/v1/admin/lyrics",
                RequestOpts {
                    admin: Some(&key),
                    ..RequestOpts::default()
                },
            )
            .await?;
        Ok(resp.lyrics)
    }

    /// Approves or rejects a community lyrics submission.
    pub async fn decide_lyrics(&self, id: u64, approve: bool) -> Result<(), CoreError> {
        let key = self.moderator_key().await?;
        let device = self.get_secret(SECRET_SOCIAL).await?;
        let action = if approve { "approve" } else { "reject" };
        let extra: Vec<(&str, &str)> = match device.as_deref() {
            Some(tok) if !tok.is_empty() => vec![("x-sc-device", tok)],
            _ => Vec::new(),
        };
        self.api_empty(
            Method::POST,
            &format!("/v1/admin/lyrics/{id}/{action}"),
            RequestOpts {
                admin: Some(&key),
                extra_headers: &extra,
                ..RequestOpts::default()
            },
        )
        .await
    }

    /// Returns recent moderator decisions on community lyrics.
    pub async fn lyrics_history(&self) -> Result<Vec<DecidedLyrics>, CoreError> {
        let key = self.moderator_key().await?;
        #[derive(Deserialize)]
        struct HistoryResp {
            lyrics: Vec<DecidedLyrics>,
        }
        let resp: HistoryResp = self
            .api_json(
                Method::GET,
                "/v1/admin/lyrics/history",
                RequestOpts {
                    admin: Some(&key),
                    ..RequestOpts::default()
                },
            )
            .await?;
        Ok(resp.lyrics)
    }

    // ---- Moderator roles & key (`mod:*`) ------------------------------------------------------

    async fn ask_roles(&self, key: &str, timeout: Duration) -> Result<ModRoles, CoreError> {
        match self
            .api_json::<ModRoles>(
                Method::GET,
                "/v1/admin/me",
                RequestOpts {
                    admin: Some(key),
                    timeout,
                    ..RequestOpts::default()
                },
            )
            .await
        {
            Ok(roles) => Ok(roles),
            Err(CoreError::NotFound(_)) => {
                // Pre-2.4 server without `/v1/admin/me`: a valid key can access `/v1/admin/themes`
                // and has both roles.
                let _: serde_json::Value = self
                    .api_json(
                        Method::GET,
                        "/v1/admin/themes",
                        RequestOpts {
                            admin: Some(key),
                            timeout,
                            ..RequestOpts::default()
                        },
                    )
                    .await?;
                Ok(ModRoles {
                    lyrics: true,
                    workshop: true,
                })
            }
            Err(e) => Err(e),
        }
    }

    /// Returns the permissions granted by the stored moderator key (`mod:roles`).
    pub async fn mod_roles(&self) -> ModRoles {
        let key = match self.get_secret(SECRET_MODERATOR_TOKEN).await.ok().flatten() {
            Some(k) if !k.is_empty() => k,
            _ => return ModRoles::default(),
        };
        let kept = self.get_secret(SECRET_MODERATOR_ROLES).await.ok().flatten();
        let checked = self.memory.lock().await.roles_checked;
        if checked {
            if let Some(ref raw) = kept {
                return roles_from_text(raw);
            }
        }
        match self.ask_roles(&key, ROLES_TIMEOUT).await {
            Ok(roles) => {
                let _ = self
                    .set_secret(SECRET_MODERATOR_ROLES, Some(&roles_to_text(roles)))
                    .await;
                self.memory.lock().await.roles_checked = true;
                roles
            }
            Err(CoreError::NotFound(_)) => {
                let _ = self.set_secret(SECRET_MODERATOR_ROLES, Some("")).await;
                self.memory.lock().await.roles_checked = true;
                ModRoles::default()
            }
            Err(_) => match kept {
                Some(raw) => roles_from_text(&raw),
                None => ModRoles {
                    lyrics: true,
                    workshop: true,
                },
            },
        }
    }

    /// Validates and stores a moderator key, or clears it when `None` (`mod:setKey`).
    pub async fn set_moderator(&self, key: Option<&str>) -> Result<ModRoles, CoreError> {
        let Some(k) = key.map(str::trim).filter(|s| !s.is_empty()) else {
            self.set_secret(SECRET_MODERATOR_TOKEN, None).await?;
            self.set_secret(SECRET_MODERATOR_ROLES, None).await?;
            self.memory.lock().await.roles_checked = false;
            return Ok(ModRoles::default());
        };
        let roles = self.ask_roles(k, DEFAULT_TIMEOUT).await?;
        self.set_secret(SECRET_MODERATOR_TOKEN, Some(k)).await?;
        self.set_secret(SECRET_MODERATOR_ROLES, Some(&roles_to_text(roles)))
            .await?;
        self.memory.lock().await.roles_checked = true;
        Ok(roles)
    }

    // ---- Telegram Stars subscriptions (`sub:*`) -----------------------------------------------

    /// Queries the current Telegram Stars subscription status (`sub:status`).
    pub async fn sub_status(&self) -> SubscriptionStatus {
        let Some(_base) = self.base_url.as_deref() else {
            return inactive_subscription(false);
        };
        let has_token = self
            .get_secret(SECRET_SUBSCRIPTION_TOKEN)
            .await
            .ok()
            .flatten()
            .is_some_and(|s| !s.is_empty());
        let has_account = self
            .get_secret(SECRET_ACCOUNT_SESSION)
            .await
            .ok()
            .flatten()
            .is_some_and(|s| !s.is_empty());
        if !has_token && !has_account {
            return inactive_subscription(true);
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct SubStatusResp {
            active: bool,
            plan: Option<SubscriptionPlan>,
            max_devices: u64,
            used_devices: u64,
            expires_at: Option<u64>,
        }
        match self
            .api_json::<SubStatusResp>(
                Method::GET,
                "/v1/subscription/status",
                RequestOpts::default(),
            )
            .await
        {
            Ok(r) => SubscriptionStatus {
                available: true,
                active: r.active,
                plan: r.plan,
                max_devices: r.max_devices,
                used_devices: r.used_devices,
                expires_at: r.expires_at,
            },
            Err(_) => inactive_subscription(true),
        }
    }

    /// Activates a Telegram Stars subscription token on this device (`sub:activate`).
    pub async fn sub_activate(&self, token: &str) -> Result<SubscriptionStatus, CoreError> {
        let trimmed = token.trim();
        if trimmed.is_empty() {
            return Err(CoreError::Unauthorized("empty token".to_string()));
        }
        let instance = self.instance_tag();
        let dev_name: String = self.device_name.chars().take(40).collect();
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct SubActivateResp {
            active: bool,
            plan: Option<SubscriptionPlan>,
            max_devices: u64,
            used_devices: u64,
            expires_at: Option<u64>,
        }
        let resp: SubActivateResp = self
            .api_json(
                Method::POST,
                "/v1/subscription/activate",
                RequestOpts {
                    extra_headers: &[("x-sub-token", trimmed), ("x-sub-device", &instance)],
                    body: Some(serde_json::json!({ "deviceName": dev_name })),
                    ..RequestOpts::default()
                },
            )
            .await?;
        self.set_secret(SECRET_SUBSCRIPTION_TOKEN, Some(trimmed))
            .await?;
        Ok(SubscriptionStatus {
            available: true,
            active: resp.active,
            plan: resp.plan,
            max_devices: resp.max_devices,
            used_devices: resp.used_devices,
            expires_at: resp.expires_at,
        })
    }

    /// Deactivates the subscription on this device and removes the local token (`sub:disconnect`).
    pub async fn sub_disconnect(&self) -> SubscriptionStatus {
        let has_token = self
            .get_secret(SECRET_SUBSCRIPTION_TOKEN)
            .await
            .ok()
            .flatten()
            .is_some_and(|s| !s.is_empty());
        let has_account = self
            .get_secret(SECRET_ACCOUNT_SESSION)
            .await
            .ok()
            .flatten()
            .is_some_and(|s| !s.is_empty());
        if self.base_url.is_some() && (has_token || has_account) {
            let _ = self
                .api_empty(
                    Method::POST,
                    "/v1/subscription/deactivate",
                    RequestOpts::default(),
                )
                .await;
        }
        let _ = self.set_secret(SECRET_SUBSCRIPTION_TOKEN, None).await;
        inactive_subscription(self.base_url.is_some())
    }
}

// ---- helpers -----------------------------------------------------------------------------------

fn inactive_subscription(available: bool) -> SubscriptionStatus {
    SubscriptionStatus {
        available,
        active: false,
        plan: None,
        max_devices: 0,
        used_devices: 0,
        expires_at: None,
    }
}

fn theme_look_from_look(l: &Look) -> ThemeLook {
    let steam_workshop_id = if l.bg == BackgroundKind::File && l.bg_source == Some(BgSource::Steam)
    {
        l.steam_workshop_id.clone().unwrap_or_default()
    } else {
        String::new()
    };
    ThemeLook {
        design: l.design,
        bg: l.bg,
        bg_blur: l.bg_blur,
        bg_dim: l.bg_dim,
        bg_react: l.bg_react,
        panel_opacity: l.panel_opacity,
        panel_blur: l.panel_blur,
        accent: l.accent.clone(),
        surface: Some(l.surface.clone()),
        steam_workshop_id: Some(steam_workshop_id),
    }
}

fn background_ext_for_mime(mime: &str) -> Option<&'static str> {
    match mime {
        "image/png" => Some("png"),
        "image/jpeg" => Some("jpg"),
        "image/gif" => Some("gif"),
        "image/webp" => Some("webp"),
        "video/mp4" => Some("mp4"),
        "video/webm" => Some("webm"),
        _ => None,
    }
}

fn sniff_preview_mime(buf: &[u8]) -> &'static str {
    if buf.len() >= 8 && buf[0] == 0x89 && buf[1] == 0x50 && buf[2] == 0x4e && buf[3] == 0x47 {
        return "image/png";
    }
    if buf.len() >= 12 && &buf[0..4] == b"RIFF" && &buf[8..12] == b"WEBP" {
        return "image/webp";
    }
    "image/jpeg"
}

fn is_valid_instance_tag(tag: &str) -> bool {
    let len = tag.len();
    (16..=64).contains(&len)
        && tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn is_steam_workshop_id(id: &str) -> bool {
    let len = id.len();
    (5..=15).contains(&len) && id.bytes().all(|b| b.is_ascii_digit())
}

fn roles_to_text(roles: ModRoles) -> String {
    let mut parts = Vec::with_capacity(2);
    if roles.lyrics {
        parts.push("lyrics");
    }
    if roles.workshop {
        parts.push("workshop");
    }
    parts.join(",")
}

fn roles_from_text(raw: &str) -> ModRoles {
    let mut lyrics = false;
    let mut workshop = false;
    for part in raw.split(',') {
        match part {
            "lyrics" => lyrics = true,
            "workshop" => workshop = true,
            _ => {}
        }
    }
    ModRoles { lyrics, workshop }
}

fn parse_error_message(text: &str, content_type: &str, status: StatusCode) -> String {
    if !text.is_empty() && content_type.contains("json") {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(text) {
            if let Some(err) = val.get("error").and_then(|v| v.as_str()) {
                return err.to_string();
            }
        }
    }
    format!("HTTP {}", status.as_u16())
}

fn map_http_error(status: StatusCode, message: String) -> CoreError {
    match status {
        StatusCode::UNAUTHORIZED => CoreError::Unauthorized(message),
        StatusCode::PAYMENT_REQUIRED => CoreError::Subscription(message),
        StatusCode::CONFLICT if message == "device_limit_reached" => {
            CoreError::DeviceLimitReached(message)
        }
        StatusCode::TOO_MANY_REQUESTS => CoreError::RateLimited(message),
        StatusCode::NOT_FOUND => CoreError::NotFound(message),
        _ => CoreError::Other(message),
    }
}

fn insert_header(headers: &mut HeaderMap, name: HeaderName, value: &str) {
    if let Ok(val) = HeaderValue::from_str(value) {
        headers.insert(name, val);
    }
}

fn insert_header_name(headers: &mut HeaderMap, name: &str, value: &str) {
    if let (Ok(k), Ok(v)) = (
        HeaderName::from_bytes(name.as_bytes()),
        HeaderValue::from_str(value),
    ) {
        headers.insert(k, v);
    }
}

/// Percent-encodes a single URL path segment (RFC 3986 unreserved chars left verbatim).
pub(crate) fn encode_path_segment(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            use std::fmt::Write;
            let _ = write!(&mut out, "%{byte:02X}");
        }
    }
    out
}

/// Encodes `input` as standard RFC 4648 base64 with `=` padding.
fn encode_base64(input: &[u8]) -> String {
    encode_base64_alphabet(
        input,
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/",
        true,
    )
}

/// Encodes `input` as URL-safe RFC 4648 base64url without padding.
fn encode_base64url_no_pad(input: &[u8]) -> String {
    encode_base64_alphabet(
        input,
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_",
        false,
    )
}

fn encode_base64_alphabet(input: &[u8], alphabet: &[u8; 64], pad: bool) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 {
            u32::from(chunk[1])
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            u32::from(chunk[2])
        } else {
            0
        };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(alphabet[((triple >> 18) & 0x3f) as usize] as char);
        out.push(alphabet[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(alphabet[((triple >> 6) & 0x3f) as usize] as char);
        } else if pad {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(alphabet[(triple & 0x3f) as usize] as char);
        } else if pad {
            out.push('=');
        }
    }
    out
}

fn random_bytes_16() -> [u8; 16] {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = ENTROPY_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();

    let mut h1 = RandomState::new().build_hasher();
    h1.write_u128(nanos);
    h1.write_u64(seq);
    h1.write_u32(pid);
    let a = h1.finish().to_le_bytes();

    let mut h2 = RandomState::new().build_hasher();
    h2.write_u64(seq.wrapping_add(0x9e37_79b9_7f4a_7c15));
    h2.write_u128(nanos);
    h2.write_u32(pid);
    let b = h2.finish().to_le_bytes();

    let mut out = [0u8; 16];
    out[..8].copy_from_slice(&a);
    out[8..].copy_from_slice(&b);
    out
}

fn generate_uuid_v4() -> String {
    let mut bytes = random_bytes_16();
    // Set RFC 4122 version (4) and variant (10xx).
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15],
    )
}

pub(crate) fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// Formats the current UTC date as `YYYY-MM-DD`.
fn current_utc_date() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format_utc_date(secs)
}

/// Converts Unix timestamp `secs` into UTC `YYYY-MM-DD` via Howard Hinnant's civil-from-days.
fn format_utc_date(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02}")
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use tempfile::tempdir;
    use uniplayer_store::MemoryVault;

    use super::*;

    #[test]
    fn base64_and_base64url_match_rfc4648_vectors() {
        assert_eq!(encode_base64(b""), "");
        assert_eq!(encode_base64(b"f"), "Zg==");
        assert_eq!(encode_base64(b"fo"), "Zm8=");
        assert_eq!(encode_base64(b"foo"), "Zm9v");
        assert_eq!(encode_base64(b"foob"), "Zm9vYg==");
        assert_eq!(encode_base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(encode_base64url_no_pad(&[0xfb, 0xef, 0xbe]), "----");
        assert_eq!(encode_base64url_no_pad(&[0xfb, 0xff]), "-_8");
    }

    #[test]
    fn utc_date_handles_epoch_and_leap_day() {
        assert_eq!(format_utc_date(0), "1970-01-01");
        assert_eq!(format_utc_date(1_709_164_800), "2024-02-29");
        assert_eq!(format_utc_date(1_767_225_600), "2026-01-01");
    }

    #[test]
    fn mime_sniffing_and_validation_helpers() {
        assert_eq!(
            sniff_preview_mime(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
            "image/png"
        );
        assert_eq!(sniff_preview_mime(b"RIFF1234WEBP"), "image/webp");
        assert_eq!(sniff_preview_mime(b"\xff\xd8\xff\xe0"), "image/jpeg");

        assert!(is_steam_workshop_id("1234567890"));
        assert!(!is_steam_workshop_id("1234"));
        assert!(!is_steam_workshop_id("12345abc"));
        assert_eq!(encode_path_segment("SKY-AB/C?1"), "SKY-AB%2FC%3F1");
        assert_eq!(
            roles_from_text(&roles_to_text(ModRoles {
                lyrics: true,
                workshop: false,
            })),
            ModRoles {
                lyrics: true,
                workshop: false,
            }
        );
    }

    #[test]
    fn http_error_mapping_matches_ts_codes() {
        assert!(matches!(
            map_http_error(StatusCode::UNAUTHORIZED, "no".into()),
            CoreError::Unauthorized(_)
        ));
        assert!(matches!(
            map_http_error(StatusCode::PAYMENT_REQUIRED, "pay".into()),
            CoreError::Subscription(_)
        ));
        assert!(matches!(
            map_http_error(StatusCode::CONFLICT, "device_limit_reached".into()),
            CoreError::DeviceLimitReached(_)
        ));
        assert!(matches!(
            map_http_error(StatusCode::TOO_MANY_REQUESTS, "slow".into()),
            CoreError::RateLimited(_)
        ));
        assert!(matches!(
            map_http_error(StatusCode::NOT_FOUND, "missing".into()),
            CoreError::NotFound(_)
        ));
    }

    #[tokio::test]
    async fn client_without_server_initializes_ids_and_reports_unavailable() {
        let dir = tempdir().unwrap();
        let http = Arc::new(HttpClientFactory::new(None));
        let vault: Arc<dyn SecretVault> = Arc::new(MemoryVault::new());
        let client = SocialClient::new(
            SocialConfig::new(None, "4.0.0", "test-device"),
            http,
            vault,
            dir.path().join("social.json"),
        );

        let local = client.local_state();
        assert!(!local.install.is_empty());
        assert!(is_valid_instance_tag(&local.instance));
        assert_eq!(local.v, -1);

        let st = client.status().await.unwrap();
        assert!(!st.available);
        assert!(st.profile.is_none());
        assert!(!client.sub_status().await.available);
        assert!(client.recent().await.unwrap().is_empty());
        assert_eq!(client.approved_lyrics(123).await.unwrap(), None);
        assert_eq!(client.invite_link().await, "");
    }

    #[tokio::test]
    async fn ws_publish_rejects_non_steam_file_background() {
        let dir = tempdir().unwrap();
        let http = Arc::new(HttpClientFactory::new(None));
        let vault: Arc<dyn SecretVault> = Arc::new(MemoryVault::new());
        vault.set(SECRET_SOCIAL, "tok").await.unwrap();
        let client = SocialClient::new(
            SocialConfig::new(Some("http://127.0.0.1:1".into()), "4.0.0", "test"),
            http,
            vault,
            dir.path().join("social.json"),
        );
        let look = Look {
            bg: BackgroundKind::File,
            bg_source: Some(BgSource::Local),
            ..Look::default()
        };
        let err = client
            .ws_publish(PublishThemeRequest {
                name: "Test".into(),
                description: String::new(),
                look,
                with_background: true,
                background: Some(vec![1, 2, 3]),
                preview: Some(vec![1, 2, 3]),
            })
            .await
            .unwrap_err();
        assert!(err.to_string().contains("Steam Wallpaper Engine"));
    }
}
