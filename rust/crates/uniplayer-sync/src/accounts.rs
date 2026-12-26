//! UniPlayer account HTTP client mirroring `src/main/sync/accounts.ts`.
//!
//! Passwords run through local Argon2id and never leave the device. The server receives only the
//! HKDF-derived `authKey` and stores the DEK wrapped under the local `kek`.

use std::sync::{Arc, Mutex};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use reqwest::Method;
use serde_json::{Value, json};
use uniplayer_types::AccountDevice;
use zeroize::Zeroizing;

use crate::argon2_kdf::{Kdf, check_kdf_value};
use crate::crypto::{
    clean_code, code_keys, format_code, hex_decode_32, login_problem, new_code, normalize_login,
    password_keys_async, random_bytes, unwrap_dek, wrap_dek,
};
use crate::engine::{
    AccountInfo, Answer, RequestOptions, SECRET_ACCOUNT_SESSION, SECRET_BACKUP_KEY,
    SECRET_DEVICE_COOKIE, SECRET_VAULT_KEY, SyncEngine, encode_key_hex,
};
use crate::error::SyncError;

/// Response describing the recovery code shown during sign-up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignUpRecoveryCode {
    /// Formatted `XXXX-XXXX-...` recovery code.
    pub code: String,
    /// `true` when reusing this computer's existing transfer key.
    pub existing: bool,
}

fn device_descriptor() -> Value {
    #[cfg(target_os = "windows")]
    {
        json!({ "name": "Windows", "platform": "windows" })
    }
    #[cfg(target_os = "macos")]
    {
        json!({ "name": "macOS", "platform": "mac" })
    }
    #[cfg(target_os = "android")]
    {
        json!({ "name": "Android", "platform": "android" })
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "android")))]
    {
        json!({ "name": "Linux", "platform": "linux" })
    }
}

fn failed(answer: &Answer) -> SyncError {
    let msg = answer.error_message();
    if answer.status == 429 {
        let retry_after_secs = answer
            .body
            .as_ref()
            .and_then(|b| b.get("retryAfter"))
            .and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|f| f as u64)))
            .filter(|&n| n > 0)
            .unwrap_or(60);
        return SyncError::RateLimited {
            retry_after_secs,
            message: msg,
        };
    }
    if answer.status == 401 {
        return SyncError::Unauthorized(msg);
    }
    SyncError::Api {
        status: answer.status,
        message: msg,
    }
}

fn url_encode_query(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(b));
        } else {
            out.push('%');
            let hi = (b >> 4) & 0x0f;
            let lo = b & 0x0f;
            out.push(char::from(if hi < 10 { b'0' + hi } else { b'A' + hi - 10 }));
            out.push(char::from(if lo < 10 { b'0' + lo } else { b'A' + lo - 10 }));
        }
    }
    out
}

/// Account management client backed by [`SyncEngine`]'s `HttpClientFactory` and `SecretVault`.
pub struct AccountClient {
    engine: Arc<SyncEngine>,
    offered_code: Mutex<Option<Zeroizing<String>>>,
}

impl AccountClient {
    /// Creates a new [`AccountClient`] sharing state, HTTP factory, and secret vault with `engine`.
    #[must_use]
    pub fn new(engine: Arc<SyncEngine>) -> Self {
        Self {
            engine,
            offered_code: Mutex::new(None),
        }
    }

    /// Returns the recovery code to display on sign-up, reusing an existing transfer key when present.
    pub async fn recovery_code_for_sign_up(&self) -> SignUpRecoveryCode {
        if let Ok(Some(existing)) = self.engine.secrets().get(SECRET_BACKUP_KEY).await {
            if let Some(clean) = clean_code(&existing) {
                return SignUpRecoveryCode {
                    code: format_code(&clean),
                    existing: true,
                };
            }
        }
        let mut guard = match self.offered_code.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        let code = guard
            .get_or_insert_with(|| Zeroizing::new(format_code(&new_code())))
            .as_str()
            .to_string();
        SignUpRecoveryCode {
            code,
            existing: false,
        }
    }

    /// Checks whether a login name is valid and available for registration.
    pub async fn available(&self, login: &str) -> Result<bool, SyncError> {
        let normalized = normalize_login(login);
        if login_problem(&normalized).is_some() {
            return Ok(false);
        }
        let path = format!(
            "/v1/account/available?login={}",
            url_encode_query(&normalized)
        );
        let answer = self
            .engine
            .request(Method::GET, &path, RequestOptions::default())
            .await?;
        if answer.status != 200 {
            return Err(failed(&answer));
        }
        Ok(answer
            .body
            .as_ref()
            .and_then(|b| b.get("free"))
            .and_then(Value::as_bool)
            .unwrap_or(false))
    }

    /// Registers a new account and starts the initial sync.
    pub async fn register(&self, login: &str, password: &str, code: &str) -> Result<(), SyncError> {
        let normalized = normalize_login(login);
        if login_problem(&normalized).is_some() {
            return Err(SyncError::BadInput("bad login".to_string()));
        }
        let clean = clean_code(code).ok_or_else(|| SyncError::BadInput("bad code".to_string()))?;
        let keys = code_keys(&clean);
        let salt: [u8; 16] = random_bytes();
        let kdf = Kdf::v1();
        let pw_keys = password_keys_async(
            Zeroizing::new(password.to_string()),
            salt.to_vec(),
            kdf.clone(),
        )
        .await?;
        let wrapped = wrap_dek(&pw_keys.kek, &keys.dek, &keys.vault_id)?;

        let answer = self
            .engine
            .request(
                Method::POST,
                "/v1/account",
                RequestOptions {
                    json: Some(json!({
                        "login": normalized,
                        "kdf": kdf,
                        "salt": B64.encode(salt),
                        "authKey": B64.encode(*pw_keys.auth_key),
                        "wrappedKey": B64.encode(wrapped),
                        "vault": {
                            "id": keys.vault_id,
                            "writeToken": keys.write_token.as_str(),
                        },
                        "device": device_descriptor(),
                    })),
                    ..RequestOptions::default()
                },
            )
            .await?;
        if answer.status != 201 {
            return Err(failed(&answer));
        }

        match self.offered_code.lock() {
            Ok(mut g) => *g = None,
            Err(poisoned) => *poisoned.into_inner() = None,
        }

        let existing_key = self
            .engine
            .secrets()
            .get(SECRET_BACKUP_KEY)
            .await
            .ok()
            .flatten();
        let had_key =
            existing_key.as_deref().and_then(clean_code).as_deref() == Some(clean.as_str());
        if !had_key {
            let _ = self.engine.secrets().delete(SECRET_BACKUP_KEY).await;
        }

        let body = answer
            .body
            .as_ref()
            .ok_or_else(|| SyncError::BadFormat("missing register response body".to_string()))?;
        let session = body
            .get("session")
            .and_then(Value::as_str)
            .ok_or_else(|| SyncError::BadFormat("missing session".to_string()))?;
        let device_cookie = body
            .get("deviceCookie")
            .and_then(Value::as_str)
            .ok_or_else(|| SyncError::BadFormat("missing deviceCookie".to_string()))?;

        self.signed_in(
            normalized,
            keys.vault_id,
            session,
            device_cookie,
            &keys.dek,
            had_key,
        )
        .await?;
        Ok(())
    }

    /// Signs into an existing account on this device and starts the initial additive sync.
    pub async fn sign_in(&self, login: &str, password: &str) -> Result<(), SyncError> {
        let normalized = normalize_login(login);
        if login_problem(&normalized).is_some() {
            return Err(SyncError::Unauthorized("wrong".to_string()));
        }
        let (salt, kdf) = self.prelogin(&normalized).await?;
        let pw_keys = password_keys_async(Zeroizing::new(password.to_string()), salt, kdf).await?;
        let device_cookie_opt = self
            .engine
            .secrets()
            .get(SECRET_DEVICE_COOKIE)
            .await
            .ok()
            .flatten();

        let mut payload = json!({
            "login": normalized,
            "authKey": B64.encode(*pw_keys.auth_key),
            "device": device_descriptor(),
        });
        if let (Some(obj), Some(cookie)) = (payload.as_object_mut(), device_cookie_opt) {
            obj.insert("deviceCookie".to_string(), Value::String(cookie));
        }

        let answer = self
            .engine
            .request(
                Method::POST,
                "/v1/account/login",
                RequestOptions {
                    json: Some(payload),
                    ..RequestOptions::default()
                },
            )
            .await?;
        if answer.status != 200 {
            return Err(failed(&answer));
        }
        let body = answer
            .body
            .as_ref()
            .ok_or_else(|| SyncError::BadFormat("missing login response body".to_string()))?;
        let vault = body
            .get("vaultId")
            .and_then(Value::as_str)
            .ok_or_else(|| SyncError::BadFormat("missing vaultId".to_string()))?;
        let wrapped_b64 = body
            .get("wrappedKey")
            .and_then(Value::as_str)
            .ok_or_else(|| SyncError::BadFormat("missing wrappedKey".to_string()))?;
        let wrapped = B64
            .decode(wrapped_b64)
            .map_err(|_| SyncError::BadFormat("invalid wrappedKey base64".to_string()))?;
        let dek = unwrap_dek(&pw_keys.kek, &wrapped, vault)
            .ok_or_else(|| SyncError::Crypto("the account's key didn't open".to_string()))?;

        let session = body
            .get("session")
            .and_then(Value::as_str)
            .ok_or_else(|| SyncError::BadFormat("missing session".to_string()))?;
        let device_cookie = body
            .get("deviceCookie")
            .and_then(Value::as_str)
            .ok_or_else(|| SyncError::BadFormat("missing deviceCookie".to_string()))?;
        let had_backup_key = self
            .engine
            .secrets()
            .get(SECRET_BACKUP_KEY)
            .await
            .ok()
            .flatten()
            .is_some();

        self.signed_in(
            normalized,
            vault.to_string(),
            session,
            device_cookie,
            &dek,
            had_backup_key,
        )
        .await?;
        Ok(())
    }

    /// Resets the account password using the recovery code and returns the account login.
    pub async fn recover(&self, code: &str, new_password: &str) -> Result<String, SyncError> {
        let clean = clean_code(code).ok_or_else(|| SyncError::BadInput("bad code".to_string()))?;
        let keys = code_keys(&clean);
        let salt: [u8; 16] = random_bytes();
        let kdf = Kdf::v1();
        let pw_keys = password_keys_async(
            Zeroizing::new(new_password.to_string()),
            salt.to_vec(),
            kdf.clone(),
        )
        .await?;
        let wrapped = wrap_dek(&pw_keys.kek, &keys.dek, &keys.vault_id)?;

        let answer = self
            .engine
            .request(
                Method::POST,
                "/v1/account/recover",
                RequestOptions {
                    json: Some(json!({
                        "vaultId": keys.vault_id,
                        "writeToken": keys.write_token.as_str(),
                        "kdf": kdf,
                        "salt": B64.encode(salt),
                        "authKey": B64.encode(*pw_keys.auth_key),
                        "wrappedKey": B64.encode(wrapped),
                        "device": device_descriptor(),
                    })),
                    ..RequestOptions::default()
                },
            )
            .await?;
        if answer.status == 404 {
            return Err(SyncError::NotFound("no_account".to_string()));
        }
        if answer.status != 200 {
            return Err(failed(&answer));
        }

        let body = answer
            .body
            .as_ref()
            .ok_or_else(|| SyncError::BadFormat("missing recover response body".to_string()))?;
        let login = body
            .get("login")
            .and_then(Value::as_str)
            .ok_or_else(|| SyncError::BadFormat("missing login".to_string()))?
            .to_string();
        let session = body
            .get("session")
            .and_then(Value::as_str)
            .ok_or_else(|| SyncError::BadFormat("missing session".to_string()))?;
        let device_cookie = body
            .get("deviceCookie")
            .and_then(Value::as_str)
            .ok_or_else(|| SyncError::BadFormat("missing deviceCookie".to_string()))?;
        let had_backup_key = self
            .engine
            .secrets()
            .get(SECRET_BACKUP_KEY)
            .await
            .ok()
            .flatten()
            .is_some();

        self.signed_in(
            login.clone(),
            keys.vault_id,
            session,
            device_cookie,
            &keys.dek,
            had_backup_key,
        )
        .await?;
        Ok(login)
    }

    /// Re-wraps the existing DEK under a new password without touching synced documents.
    pub async fn change_password(
        &self,
        old_password: &str,
        new_password: &str,
        sign_out_others: bool,
    ) -> Result<(), SyncError> {
        let acc = self
            .engine
            .account_info()
            .ok_or_else(|| SyncError::Unauthorized("not signed in".to_string()))?;
        let dek_hex = self
            .engine
            .secrets()
            .get(SECRET_VAULT_KEY)
            .await?
            .ok_or_else(|| SyncError::Unauthorized("not signed in".to_string()))?;
        let dek = hex_decode_32(&dek_hex)
            .ok_or_else(|| SyncError::Crypto("invalid stored vault key".to_string()))?;
        let headers = self.session_headers().await?;

        let (old_salt, old_kdf) = self.prelogin(&acc.login).await?;
        let proof =
            password_keys_async(Zeroizing::new(old_password.to_string()), old_salt, old_kdf)
                .await?;

        let new_salt: [u8; 16] = random_bytes();
        let new_kdf = Kdf::v1();
        let next = password_keys_async(
            Zeroizing::new(new_password.to_string()),
            new_salt.to_vec(),
            new_kdf.clone(),
        )
        .await?;
        let wrapped = wrap_dek(&next.kek, &dek, &acc.vault)?;

        let answer = self
            .engine
            .request(
                Method::POST,
                "/v1/account/password",
                RequestOptions {
                    headers,
                    json: Some(json!({
                        "proof": { "authKey": B64.encode(*proof.auth_key) },
                        "kdf": new_kdf,
                        "salt": B64.encode(new_salt),
                        "authKey": B64.encode(*next.auth_key),
                        "wrappedKey": B64.encode(wrapped),
                        "signOutOthers": sign_out_others,
                    })),
                    ..RequestOptions::default()
                },
            )
            .await?;
        if answer.status != 204 {
            return Err(failed(&answer));
        }
        Ok(())
    }

    /// Lists devices currently signed into this UniPlayer account.
    pub async fn devices(&self) -> Result<Vec<AccountDevice>, SyncError> {
        let headers = self.session_headers().await?;
        let answer = self
            .engine
            .request(
                Method::GET,
                "/v1/account",
                RequestOptions {
                    headers,
                    ..RequestOptions::default()
                },
            )
            .await?;
        if answer.status != 200 {
            return Err(failed(&answer));
        }
        let sessions = answer
            .body
            .and_then(|mut b| b.remove("sessions"))
            .unwrap_or_else(|| Value::Array(Vec::new()));
        Ok(serde_json::from_value(sessions)?)
    }

    /// Signs out one device session, or all sessions except this device when `id` is `None`.
    pub async fn revoke(&self, id: Option<u64>) -> Result<(), SyncError> {
        let headers = self.session_headers().await?;
        let path = match id {
            Some(session_id) => format!("/v1/account/sessions/{session_id}"),
            None => "/v1/account/sessions".to_string(),
        };
        let answer = self
            .engine
            .request(
                Method::DELETE,
                &path,
                RequestOptions {
                    headers,
                    ..RequestOptions::default()
                },
            )
            .await?;
        if answer.status != 204 {
            return Err(failed(&answer));
        }
        Ok(())
    }

    /// Signs out this device; local likes and playlists remain on disk.
    pub async fn sign_out(&self) {
        if let Ok(headers) = self.session_headers().await {
            let _ = self
                .engine
                .request(
                    Method::POST,
                    "/v1/account/logout",
                    RequestOptions {
                        headers,
                        ..RequestOptions::default()
                    },
                )
                .await;
        }
        let _ = self.engine.secrets().delete(SECRET_VAULT_KEY).await;
        self.engine.set_account(None, true, false).await;
    }

    /// Deletes the account and all server-side data after proving the password.
    pub async fn delete_account(&self, password: &str) -> Result<(), SyncError> {
        let acc = self
            .engine
            .account_info()
            .ok_or_else(|| SyncError::Unauthorized("not signed in".to_string()))?;
        let headers = self.session_headers().await?;
        let (salt, kdf) = self.prelogin(&acc.login).await?;
        let proof = password_keys_async(Zeroizing::new(password.to_string()), salt, kdf).await?;
        let answer = self
            .engine
            .request(
                Method::DELETE,
                "/v1/account",
                RequestOptions {
                    headers,
                    json: Some(json!({
                        "proof": { "authKey": B64.encode(*proof.auth_key) },
                    })),
                    ..RequestOptions::default()
                },
            )
            .await?;
        if answer.status != 204 {
            return Err(failed(&answer));
        }
        let _ = self.engine.secrets().delete(SECRET_VAULT_KEY).await;
        self.engine.set_account(None, true, false).await;
        Ok(())
    }

    async fn prelogin(&self, login: &str) -> Result<(Vec<u8>, Kdf), SyncError> {
        let answer = self
            .engine
            .request(
                Method::POST,
                "/v1/account/prelogin",
                RequestOptions {
                    json: Some(json!({ "login": login })),
                    ..RequestOptions::default()
                },
            )
            .await?;
        if answer.status != 200 {
            return Err(failed(&answer));
        }
        let body = answer
            .body
            .as_ref()
            .ok_or_else(|| SyncError::BadFormat("missing prelogin response body".to_string()))?;
        let salt_b64 = body
            .get("salt")
            .and_then(Value::as_str)
            .ok_or_else(|| SyncError::BadFormat("missing prelogin salt".to_string()))?;
        let salt = B64
            .decode(salt_b64)
            .map_err(|_| SyncError::BadFormat("invalid prelogin salt base64".to_string()))?;
        let kdf_val = body
            .get("kdf")
            .ok_or_else(|| SyncError::InvalidKdf("unknown key parameters".to_string()))?;
        let kdf = check_kdf_value(kdf_val)?;
        Ok((salt, kdf))
    }

    async fn session_headers(&self) -> Result<Vec<(String, String)>, SyncError> {
        if self.engine.account_info().is_none() {
            return Err(SyncError::Unauthorized("not signed in".to_string()));
        }
        let session = self
            .engine
            .secrets()
            .get(SECRET_ACCOUNT_SESSION)
            .await?
            .filter(|s| !s.is_empty())
            .ok_or_else(|| SyncError::Unauthorized("not signed in".to_string()))?;
        Ok(vec![("x-account-session".to_string(), session)])
    }

    async fn signed_in(
        &self,
        login: String,
        vault: String,
        session: &str,
        device_cookie: &str,
        dek: &[u8; 32],
        drop_key: bool,
    ) -> Result<(), SyncError> {
        let dek_hex = encode_key_hex(dek);
        self.engine
            .secrets()
            .set(SECRET_VAULT_KEY, &dek_hex)
            .await?;
        self.engine
            .secrets()
            .set(SECRET_ACCOUNT_SESSION, session)
            .await?;
        self.engine
            .secrets()
            .set(SECRET_DEVICE_COOKIE, device_cookie)
            .await?;
        self.engine
            .set_account(Some(AccountInfo { login, vault }), false, drop_key)
            .await;
        let engine = Arc::clone(&self.engine);
        tokio::spawn(async move {
            engine.sync_now().await;
        });
        Ok(())
    }
}
