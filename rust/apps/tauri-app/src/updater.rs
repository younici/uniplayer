//! `UpdaterHost` implementation backed by `tauri-plugin-updater` on desktop and native signed
//! GitHub Releases APK verification + system installer handoff on Android.

use std::sync::Arc;

use async_trait::async_trait;
use serde::Deserialize;
use tauri::{AppHandle, Runtime};
use tokio::sync::broadcast;
use uniplayer_core::CoreError;
use uniplayer_runtime::UpdaterHost;
use uniplayer_types::UpdateStatus;

#[cfg(any(target_os = "android", test))]
use sha2::{Digest, Sha256};
#[cfg(target_os = "android")]
use std::path::PathBuf;
#[cfg(target_os = "android")]
use std::time::Duration;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
use tauri_plugin_updater::{Update, UpdaterExt};
#[cfg(not(target_os = "ios"))]
use tokio::sync::Mutex;

#[cfg(target_os = "android")]
use crate::android_bridge::AndroidMediaBridge;

/// Capacity of the broadcast channel emitting [`UpdateStatus`] transitions to the shell.
const UPDATE_STATUS_CAPACITY: usize = 32;

/// GitHub Releases manifest URL polled on Android for self-hosted APK updates.
#[cfg(target_os = "android")]
const ANDROID_MANIFEST_URL: &str =
    "https://github.com/younici/uniplayer/releases/latest/download/latest.json";

/// Maximum accepted Android APK download size (250 MiB).
#[cfg(target_os = "android")]
const MAX_ANDROID_APK_BYTES: u64 = 250 * 1024 * 1024;

/// Optional callback invoked right before restarting or handing off to an OS installer.
pub type BeforeRestartHook = Arc<dyn Fn() + Send + Sync>;

/// Android release asset entry embedded under the top-level `"android"` key of `latest.json`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct AndroidManifestAsset {
    pub url: String,
    pub sha256: String,
}

/// Subset of `latest.json` parsed by the Android in-app updater.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct AndroidReleaseManifest {
    pub version: String,
    #[serde(default)]
    pub android: Option<AndroidManifestAsset>,
}

/// Parses a `v?MAJOR.MINOR(.PATCH)?` string into a numeric `(major, minor, patch)` tuple, ignoring
/// any `-prerelease` or `+build` suffix.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub(crate) fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let trimmed = raw.trim().strip_prefix('v').unwrap_or(raw.trim());
    let core = trimmed.split(['-', '+']).next().unwrap_or("").trim();
    if core.is_empty() {
        return None;
    }
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// Returns `true` strictly when `candidate` is a higher SemVer release than `current`.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub(crate) fn is_newer_version(candidate: &str, current: &str) -> bool {
    match (parse_semver(candidate), parse_semver(current)) {
        (Some(c), Some(cur)) => c > cur,
        _ => false,
    }
}

/// Validates that an Android update URL uses HTTPS and points exclusively to GitHub release hosts.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub(crate) fn validate_android_apk_url(raw: &str) -> Result<url::Url, CoreError> {
    let parsed = url::Url::parse(raw.trim())
        .map_err(|err| CoreError::Other(format!("invalid Android update URL: {err}")))?;
    if parsed.scheme() != "https" {
        return Err(CoreError::Other(
            "Android update URL must use HTTPS".to_string(),
        ));
    }
    let host = parsed
        .host_str()
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    let allowed = matches!(
        host.as_str(),
        "github.com" | "objects.githubusercontent.com" | "release-assets.githubusercontent.com"
    );
    if !allowed {
        return Err(CoreError::Other(format!(
            "blocked untrusted Android update host: {host}"
        )));
    }
    if host == "github.com" && !parsed.path().starts_with("/younici/uniplayer/releases/") {
        return Err(CoreError::Other(
            "Android update URL on github.com must point to younici/uniplayer releases".to_string(),
        ));
    }
    Ok(parsed)
}

/// Parses and validates an Android release manifest JSON string.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub(crate) fn parse_android_manifest(raw: &str) -> Result<AndroidReleaseManifest, CoreError> {
    let manifest: AndroidReleaseManifest = serde_json::from_str(raw)
        .map_err(|err| CoreError::ApiChanged(format!("invalid update manifest JSON: {err}")))?;
    if parse_semver(&manifest.version).is_none() {
        return Err(CoreError::ApiChanged(format!(
            "update manifest has invalid version: {}",
            manifest.version
        )));
    }
    if let Some(ref asset) = manifest.android {
        let _ = validate_android_apk_url(&asset.url)?;
        let hex = asset.sha256.trim();
        if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(CoreError::ApiChanged(
                "update manifest has invalid android sha256 digest".to_string(),
            ));
        }
    }
    Ok(manifest)
}

/// Encodes a 32-byte SHA-256 digest as lowercase hexadecimal and compares against `expected_hex`.
#[cfg(any(target_os = "android", test))]
pub(crate) fn sha256_hex_matches(actual: &[u8; 32], expected_hex: &str) -> bool {
    let expected = expected_hex.trim();
    if expected.len() != 64 {
        return false;
    }
    let mut encoded = String::with_capacity(64);
    for byte in actual {
        let _ = std::fmt::Write::write_fmt(&mut encoded, format_args!("{byte:02x}"));
    }
    let mut diff = 0u8;
    for (a, b) in encoded
        .bytes()
        .zip(expected.bytes().map(|c| c.to_ascii_lowercase()))
    {
        diff |= a ^ b;
    }
    diff == 0
}

/// Cached downloaded desktop update archive waiting for [`TauriUpdaterHost::install`].
#[cfg(not(any(target_os = "android", target_os = "ios")))]
struct PendingUpdate {
    update: Update,
    bytes: Vec<u8>,
}

/// Cached downloaded Android APK waiting for [`TauriUpdaterHost::install`].
#[cfg(target_os = "android")]
struct PendingAndroidUpdate {
    version: String,
    apk_path: PathBuf,
}

/// Thin [`UpdaterHost`] adapter using `tauri-plugin-updater` on desktop and signed APK downloads +
/// `FileProvider` handoff on Android.
///
/// All [`UpdateStatus`] updates are emitted exclusively through [`Self::subscribe`] (`status_tx`)
/// so the shell forwarder remains the single broadcast source of truth.
pub struct TauriUpdaterHost<R: Runtime> {
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    app: AppHandle<R>,
    #[cfg(target_os = "android")]
    cache_dir: PathBuf,
    #[cfg(target_os = "android")]
    current_version: String,
    #[cfg(target_os = "android")]
    android_bridge: Option<Arc<AndroidMediaBridge<R>>>,
    #[cfg(target_os = "ios")]
    _app: std::marker::PhantomData<fn() -> R>,
    status_tx: broadcast::Sender<UpdateStatus>,
    #[cfg(not(target_os = "ios"))]
    status: Arc<Mutex<UpdateStatus>>,
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    pending: Arc<Mutex<Option<PendingUpdate>>>,
    #[cfg(target_os = "android")]
    pending: Arc<Mutex<Option<PendingAndroidUpdate>>>,
    #[cfg(not(target_os = "ios"))]
    before_restart: std::sync::Mutex<Option<BeforeRestartHook>>,
}

impl<R: Runtime> TauriUpdaterHost<R> {
    /// Creates a new updater host tied to the given Tauri [`AppHandle`].
    #[must_use]
    pub fn new(
        app: AppHandle<R>,
        #[cfg(target_os = "android")] cache_dir: PathBuf,
        #[cfg(target_os = "android")] android_bridge: Option<Arc<AndroidMediaBridge<R>>>,
    ) -> Self {
        let (status_tx, _) = broadcast::channel(UPDATE_STATUS_CAPACITY);
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        {
            Self {
                app,
                status_tx,
                status: Arc::new(Mutex::new(UpdateStatus::Idle)),
                pending: Arc::new(Mutex::new(None)),
                before_restart: std::sync::Mutex::new(None),
            }
        }
        #[cfg(target_os = "android")]
        {
            let _ = app;
            Self {
                cache_dir,
                current_version: env!("CARGO_PKG_VERSION").to_string(),
                android_bridge,
                status_tx,
                status: Arc::new(Mutex::new(UpdateStatus::Idle)),
                pending: Arc::new(Mutex::new(None)),
                before_restart: std::sync::Mutex::new(None),
            }
        }
        #[cfg(target_os = "ios")]
        {
            let _ = app;
            Self {
                _app: std::marker::PhantomData,
                status_tx,
            }
        }
    }

    /// Registers an optional flush hook executed immediately before restarting or handing off to
    /// the OS installer.
    pub fn set_before_restart(&self, hook: BeforeRestartHook) {
        #[cfg(not(target_os = "ios"))]
        {
            let mut guard = match self.before_restart.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            *guard = Some(hook);
        }
        #[cfg(target_os = "ios")]
        {
            let _ = hook;
        }
    }

    /// Subscribes to live [`UpdateStatus`] transitions emitted during check and download.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<UpdateStatus> {
        self.status_tx.subscribe()
    }

    #[cfg(not(target_os = "ios"))]
    fn flush_before_restart(&self) {
        let hook = {
            let guard = match self.before_restart.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            guard.clone()
        };
        if let Some(cb) = hook {
            cb();
        }
    }

    #[cfg(not(target_os = "ios"))]
    async fn set_status(&self, next: UpdateStatus) {
        {
            let mut guard = self.status.lock().await;
            *guard = next.clone();
        }
        let _ = self.status_tx.send(next);
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    async fn download_update(&self, update: Update) -> Result<PendingUpdate, CoreError> {
        let version = update.version.clone();
        self.set_status(UpdateStatus::Downloading {
            version: version.clone(),
            percent: 0.0,
        })
        .await;

        let tx = self.status_tx.clone();
        let status = Arc::clone(&self.status);
        let version_progress = version.clone();
        let downloaded = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let downloaded_cb = Arc::clone(&downloaded);
        let last_pct = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let last_pct_cb = Arc::clone(&last_pct);

        let bytes = match update
            .download(
                move |chunk_len, content_len| {
                    let total_done = downloaded_cb
                        .fetch_add(chunk_len as u64, std::sync::atomic::Ordering::Relaxed)
                        .saturating_add(chunk_len as u64);
                    let pct = match content_len {
                        Some(total) if total > 0 => {
                            ((total_done as f64 / total as f64) * 100.0).clamp(0.0, 100.0)
                        }
                        _ => 0.0,
                    };
                    let rounded = pct.round() as u64;
                    let prev = last_pct_cb.swap(rounded, std::sync::atomic::Ordering::Relaxed);
                    if rounded != prev {
                        let next = UpdateStatus::Downloading {
                            version: version_progress.clone(),
                            percent: pct,
                        };
                        if let Ok(mut guard) = status.try_lock() {
                            *guard = next.clone();
                        }
                        let _ = tx.send(next);
                    }
                },
                || {},
            )
            .await
        {
            Ok(bytes) => bytes,
            Err(err) => {
                let message = format!("update download failed: {err}");
                self.set_status(UpdateStatus::Error {
                    message: message.clone(),
                })
                .await;
                return Err(CoreError::Other(message));
            }
        };

        self.set_status(UpdateStatus::Ready { version }).await;
        Ok(PendingUpdate { update, bytes })
    }

    #[cfg(target_os = "android")]
    fn android_http_client(&self) -> Result<reqwest::Client, CoreError> {
        let redirect_policy = reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 10 {
                return attempt.error("too many redirects");
            }
            match validate_android_apk_url(attempt.url().as_str()) {
                Ok(_) => attempt.follow(),
                Err(err) => attempt.error(err.to_string()),
            }
        });
        reqwest::Client::builder()
            .user_agent(format!("UniPlayer/{} (Android)", self.current_version))
            .connect_timeout(Duration::from_secs(15))
            .redirect(redirect_policy)
            .build()
            .map_err(|err| CoreError::Other(format!("failed to build update HTTP client: {err}")))
    }

    #[cfg(target_os = "android")]
    async fn fetch_android_manifest(&self) -> Result<AndroidReleaseManifest, CoreError> {
        let client = self.android_http_client()?;
        let res = client
            .get(ANDROID_MANIFEST_URL)
            .timeout(Duration::from_secs(20))
            .send()
            .await
            .map_err(|err| CoreError::Offline(format!("update check failed: {err}")))?
            .error_for_status()
            .map_err(|err| CoreError::Other(format!("update manifest HTTP error: {err}")))?;
        let text = res
            .text()
            .await
            .map_err(|err| CoreError::Offline(format!("failed to read update manifest: {err}")))?;
        parse_android_manifest(&text)
    }

    #[cfg(target_os = "android")]
    async fn download_android_apk(
        &self,
        version: String,
        asset: &AndroidManifestAsset,
    ) -> Result<PendingAndroidUpdate, CoreError> {
        use tokio::io::AsyncWriteExt;

        let validated = validate_android_apk_url(&asset.url)?;
        self.set_status(UpdateStatus::Downloading {
            version: version.clone(),
            percent: 0.0,
        })
        .await;

        let updates_dir = self.cache_dir.join("updates");
        tokio::fs::create_dir_all(&updates_dir)
            .await
            .map_err(|err| CoreError::Other(format!("failed to prepare updates cache: {err}")))?;

        let safe_ver: String = version
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
            .collect();
        let final_name = format!("UniPlayer-{safe_ver}-android-arm64.apk");
        let final_path = updates_dir.join(&final_name);
        let part_path = updates_dir.join(format!("{final_name}.part"));

        let client = self.android_http_client()?;
        let mut res = match client.get(validated).send().await {
            Ok(r) => match r.error_for_status() {
                Ok(ok) => ok,
                Err(err) => {
                    let message = format!("APK download HTTP error: {err}");
                    self.set_status(UpdateStatus::Error {
                        message: message.clone(),
                    })
                    .await;
                    return Err(CoreError::Other(message));
                }
            },
            Err(err) => {
                let message = format!("APK download failed: {err}");
                self.set_status(UpdateStatus::Error {
                    message: message.clone(),
                })
                .await;
                return Err(CoreError::Offline(message));
            }
        };

        let content_len = res.content_length();
        if let Some(len) = content_len {
            if len > MAX_ANDROID_APK_BYTES {
                let message = "APK exceeds maximum allowed size".to_string();
                self.set_status(UpdateStatus::Error {
                    message: message.clone(),
                })
                .await;
                return Err(CoreError::Other(message));
            }
        }

        let mut file = tokio::fs::File::create(&part_path)
            .await
            .map_err(|err| CoreError::Other(format!("failed to create APK temp file: {err}")))?;
        let mut hasher = Sha256::new();
        let mut total_done: u64 = 0;
        let mut last_pct: u64 = 0;

        let stream_res: Result<(), CoreError> = async {
            while let Some(chunk) = res
                .chunk()
                .await
                .map_err(|err| CoreError::Offline(format!("APK stream failed: {err}")))?
            {
                total_done = total_done.saturating_add(chunk.len() as u64);
                if total_done > MAX_ANDROID_APK_BYTES {
                    return Err(CoreError::Other(
                        "APK exceeds maximum allowed size".to_string(),
                    ));
                }
                hasher.update(&chunk);
                file.write_all(&chunk)
                    .await
                    .map_err(|err| CoreError::Other(format!("APK write failed: {err}")))?;

                if let Some(total) = content_len.filter(|&t| t > 0) {
                    let pct = ((total_done as f64 / total as f64) * 100.0).clamp(0.0, 100.0);
                    let rounded = pct.round() as u64;
                    if rounded != last_pct {
                        last_pct = rounded;
                        self.set_status(UpdateStatus::Downloading {
                            version: version.clone(),
                            percent: pct,
                        })
                        .await;
                    }
                }
            }
            file.flush()
                .await
                .map_err(|err| CoreError::Other(format!("APK flush failed: {err}")))?;
            file.sync_all()
                .await
                .map_err(|err| CoreError::Other(format!("APK fsync failed: {err}")))?;
            Ok(())
        }
        .await;

        drop(file);
        if let Err(err) = stream_res {
            let _ = tokio::fs::remove_file(&part_path).await;
            self.set_status(UpdateStatus::Error {
                message: err.to_string(),
            })
            .await;
            return Err(err);
        }

        let digest: [u8; 32] = hasher.finalize().into();
        if !sha256_hex_matches(&digest, &asset.sha256) {
            let _ = tokio::fs::remove_file(&part_path).await;
            let message = "downloaded APK SHA-256 verification failed".to_string();
            self.set_status(UpdateStatus::Error {
                message: message.clone(),
            })
            .await;
            return Err(CoreError::Other(message));
        }

        if let Err(err) = tokio::fs::rename(&part_path, &final_path).await {
            let _ = tokio::fs::remove_file(&part_path).await;
            let message = format!("failed to finalize downloaded APK: {err}");
            self.set_status(UpdateStatus::Error {
                message: message.clone(),
            })
            .await;
            return Err(CoreError::Other(message));
        }

        // Remove older cached APKs so updates/ never accumulates stale installers.
        if let Ok(mut rd) = tokio::fs::read_dir(&updates_dir).await {
            while let Ok(Some(entry)) = rd.next_entry().await {
                let p = entry.path();
                if p != final_path {
                    let _ = tokio::fs::remove_file(p).await;
                }
            }
        }

        self.set_status(UpdateStatus::Ready {
            version: version.clone(),
        })
        .await;
        Ok(PendingAndroidUpdate {
            version,
            apk_path: final_path,
        })
    }
}

#[async_trait]
impl<R: Runtime + 'static> UpdaterHost for TauriUpdaterHost<R> {
    async fn check(&self) -> Result<UpdateStatus, CoreError> {
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        {
            self.set_status(UpdateStatus::Checking).await;
            let updater = match self.app.updater() {
                Ok(u) => u,
                Err(err) => {
                    let status = UpdateStatus::Error {
                        message: format!("updater unavailable: {err}"),
                    };
                    self.set_status(status.clone()).await;
                    return Ok(status);
                }
            };

            match updater.check().await {
                Ok(Some(update)) => {
                    let status = UpdateStatus::Available {
                        version: update.version.clone(),
                        portable: false,
                    };
                    self.set_status(status.clone()).await;
                    Ok(status)
                }
                Ok(None) => {
                    let status = UpdateStatus::None;
                    self.set_status(status.clone()).await;
                    Ok(status)
                }
                Err(err) => {
                    let status = UpdateStatus::Error {
                        message: format!("update check failed: {err}"),
                    };
                    self.set_status(status.clone()).await;
                    Ok(status)
                }
            }
        }
        #[cfg(target_os = "android")]
        {
            self.set_status(UpdateStatus::Checking).await;
            match self.fetch_android_manifest().await {
                Ok(manifest) => {
                    let status = if is_newer_version(&manifest.version, &self.current_version) {
                        UpdateStatus::Available {
                            version: manifest.version,
                            portable: manifest.android.is_none(),
                        }
                    } else {
                        UpdateStatus::None
                    };
                    self.set_status(status.clone()).await;
                    Ok(status)
                }
                Err(err) => {
                    let status = UpdateStatus::Error {
                        message: err.to_string(),
                    };
                    self.set_status(status.clone()).await;
                    Ok(status)
                }
            }
        }
        #[cfg(target_os = "ios")]
        {
            let _ = self.status_tx.send(UpdateStatus::None);
            Ok(UpdateStatus::None)
        }
    }

    async fn download(&self) -> Result<(), CoreError> {
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        {
            let updater = self
                .app
                .updater()
                .map_err(|err| CoreError::Unavailable(format!("updater unavailable: {err}")))?;
            let Some(update) = updater
                .check()
                .await
                .map_err(|err| CoreError::Other(format!("update check failed: {err}")))?
            else {
                self.set_status(UpdateStatus::None).await;
                return Ok(());
            };

            let pending = self.download_update(update).await?;
            let mut slot = self.pending.lock().await;
            *slot = Some(pending);
            Ok(())
        }
        #[cfg(target_os = "android")]
        {
            let manifest = self.fetch_android_manifest().await?;
            if !is_newer_version(&manifest.version, &self.current_version) {
                self.set_status(UpdateStatus::None).await;
                return Ok(());
            }
            let asset = manifest.android.ok_or_else(|| {
                CoreError::Unavailable("release manifest does not include an Android APK".into())
            })?;
            let pending = self.download_android_apk(manifest.version, &asset).await?;
            let mut slot = self.pending.lock().await;
            *slot = Some(pending);
            Ok(())
        }
        #[cfg(target_os = "ios")]
        {
            Err(CoreError::Unavailable(
                "in-app updates are managed by the OS on iOS".into(),
            ))
        }
    }

    async fn install(&self) -> Result<(), CoreError> {
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        {
            let PendingUpdate { update, bytes } = {
                let mut slot = self.pending.lock().await;
                slot.take()
            }
            .ok_or_else(|| {
                CoreError::Unavailable("no downloaded update is ready to install".into())
            })?;

            if let Err(err) = update.install(bytes.clone()) {
                // Preserve the downloaded archive so the user can retry without re-downloading.
                let mut slot = self.pending.lock().await;
                *slot = Some(PendingUpdate { update, bytes });
                let message = format!("failed to install update: {err}");
                self.set_status(UpdateStatus::Error {
                    message: message.clone(),
                })
                .await;
                return Err(CoreError::Other(message));
            }

            self.flush_before_restart();
            self.app.restart();
        }
        #[cfg(target_os = "android")]
        {
            let pending = {
                let mut slot = self.pending.lock().await;
                slot.take()
            }
            .ok_or_else(|| {
                CoreError::Unavailable("no downloaded APK is ready to install".into())
            })?;
            let Some(ref bridge) = self.android_bridge else {
                let mut slot = self.pending.lock().await;
                *slot = Some(pending);
                return Err(CoreError::Unavailable(
                    "Android installer bridge is unavailable".into(),
                ));
            };
            self.flush_before_restart();
            let path_str = pending.apk_path.to_string_lossy().to_string();
            if let Err(err) = bridge.install_apk(&path_str) {
                let mut slot = self.pending.lock().await;
                *slot = Some(pending);
                self.set_status(UpdateStatus::Error {
                    message: err.to_string(),
                })
                .await;
                return Err(err);
            }
            // Keep pending cached so the user can re-trigger installation if they dismiss the OS dialog.
            let mut slot = self.pending.lock().await;
            *slot = Some(pending);
            Ok(())
        }
        #[cfg(target_os = "ios")]
        {
            Err(CoreError::Unavailable(
                "in-app updates are managed by the OS on iOS".into(),
            ))
        }
    }

    /// True one-click update: checks and downloads with streaming `%` progress if needed, verifies,
    /// and installs / hands off to the system installer.
    async fn install_now(
        &self,
        _on_progress: Box<dyn Fn(UpdateStatus) + Send + Sync>,
    ) -> Result<UpdateStatus, CoreError> {
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        {
            let existing = {
                let mut slot = self.pending.lock().await;
                slot.take()
            };

            let pending = match existing {
                Some(ready) => ready,
                None => {
                    self.set_status(UpdateStatus::Checking).await;

                    let updater = match self.app.updater() {
                        Ok(u) => u,
                        Err(err) => {
                            let message = format!("updater unavailable: {err}");
                            self.set_status(UpdateStatus::Error {
                                message: message.clone(),
                            })
                            .await;
                            return Err(CoreError::Unavailable(message));
                        }
                    };
                    let update = match updater.check().await {
                        Ok(Some(update)) => update,
                        Ok(None) => {
                            let none = UpdateStatus::None;
                            self.set_status(none.clone()).await;
                            return Ok(none);
                        }
                        Err(err) => {
                            let message = format!("update check failed: {err}");
                            self.set_status(UpdateStatus::Error {
                                message: message.clone(),
                            })
                            .await;
                            return Err(CoreError::Other(message));
                        }
                    };
                    self.download_update(update).await?
                }
            };

            let PendingUpdate { update, bytes } = pending;
            if let Err(err) = update.install(bytes.clone()) {
                // Preserve the downloaded archive so the user can retry without re-downloading.
                let mut slot = self.pending.lock().await;
                *slot = Some(PendingUpdate { update, bytes });
                let message = format!("failed to install update: {err}");
                self.set_status(UpdateStatus::Error {
                    message: message.clone(),
                })
                .await;
                return Err(CoreError::Other(message));
            }

            self.flush_before_restart();
            self.app.restart();
        }
        #[cfg(target_os = "android")]
        {
            let existing = {
                let mut slot = self.pending.lock().await;
                slot.take()
            };

            let pending = match existing {
                Some(ready) if tokio::fs::metadata(&ready.apk_path).await.is_ok() => ready,
                _ => {
                    self.set_status(UpdateStatus::Checking).await;
                    let manifest = match self.fetch_android_manifest().await {
                        Ok(m) => m,
                        Err(err) => {
                            self.set_status(UpdateStatus::Error {
                                message: err.to_string(),
                            })
                            .await;
                            return Err(err);
                        }
                    };
                    if !is_newer_version(&manifest.version, &self.current_version) {
                        let none = UpdateStatus::None;
                        self.set_status(none.clone()).await;
                        return Ok(none);
                    }
                    let Some(asset) = manifest.android else {
                        let avail = UpdateStatus::Available {
                            version: manifest.version,
                            portable: true,
                        };
                        self.set_status(avail.clone()).await;
                        return Ok(avail);
                    };
                    self.download_android_apk(manifest.version, &asset).await?
                }
            };

            let Some(ref bridge) = self.android_bridge else {
                let mut slot = self.pending.lock().await;
                *slot = Some(pending);
                return Err(CoreError::Unavailable(
                    "Android installer bridge is unavailable".into(),
                ));
            };

            self.flush_before_restart();
            let version = pending.version.clone();
            let path_str = pending.apk_path.to_string_lossy().to_string();
            let install_res = bridge.install_apk(&path_str);
            {
                let mut slot = self.pending.lock().await;
                *slot = Some(pending);
            }
            if let Err(err) = install_res {
                self.set_status(UpdateStatus::Error {
                    message: err.to_string(),
                })
                .await;
                return Err(err);
            }

            let ready = UpdateStatus::Ready { version };
            self.set_status(ready.clone()).await;
            Ok(ready)
        }
        #[cfg(target_os = "ios")]
        {
            let status = UpdateStatus::None;
            let _ = self.status_tx.send(status.clone());
            Ok(status)
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn semver_parsing_and_comparison_handles_prefixes_and_short_versions() {
        assert_eq!(parse_semver("4.3.0"), Some((4, 3, 0)));
        assert_eq!(parse_semver("v4.3"), Some((4, 3, 0)));
        assert_eq!(parse_semver("4.3.1-beta.1"), Some((4, 3, 1)));
        assert_eq!(parse_semver("invalid"), None);

        assert!(is_newer_version("4.3.1", "4.3.0"));
        assert!(is_newer_version("4.4.0", "4.3.9"));
        assert!(is_newer_version("5.0.0", "4.9.9"));
        assert!(!is_newer_version("4.3.0", "4.3.0"));
        assert!(!is_newer_version("4.2.9", "4.3.0"));
    }

    #[test]
    fn android_url_validation_allows_only_official_github_https_origins() {
        assert!(
            validate_android_apk_url(
                "https://github.com/younici/uniplayer/releases/download/v4.3.1/UniPlayer-4.3.1-android-arm64.apk"
            )
            .is_ok()
        );
        assert!(
            validate_android_apk_url(
                "https://objects.githubusercontent.com/github-production-release-asset/123"
            )
            .is_ok()
        );
        assert!(
            validate_android_apk_url(
                "http://github.com/younici/uniplayer/releases/download/v4.3.1/app.apk"
            )
            .is_err()
        );
        assert!(
            validate_android_apk_url(
                "https://github.com/attacker/evil/releases/download/v1/app.apk"
            )
            .is_err()
        );
        assert!(validate_android_apk_url("https://evil.example.com/app.apk").is_err());
    }

    #[test]
    fn android_manifest_parsing_and_sha256_verification_work() {
        let digest: [u8; 32] = Sha256::digest(b"fake-apk-bytes").into();
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        let raw = serde_json::json!({
            "version": "4.3.1",
            "notes": "UniPlayer v4.3.1",
            "platforms": {},
            "android": {
                "url": "https://github.com/younici/uniplayer/releases/download/v4.3.1/UniPlayer-4.3.1-android-arm64.apk",
                "sha256": hex.to_uppercase(),
            }
        })
        .to_string();

        let parsed = parse_android_manifest(&raw).expect("manifest should parse");
        assert_eq!(parsed.version, "4.3.1");
        let asset = parsed.android.expect("android asset present");
        assert!(sha256_hex_matches(&digest, &asset.sha256));
        assert!(!sha256_hex_matches(&[0u8; 32], &asset.sha256));

        let bad_hash = serde_json::json!({
            "version": "4.3.1",
            "android": {
                "url": "https://github.com/younici/uniplayer/releases/download/v4.3.1/UniPlayer-4.3.1-android-arm64.apk",
                "sha256": "not-a-valid-sha256"
            }
        })
        .to_string();
        assert!(parse_android_manifest(&bad_hash).is_err());
    }
}
