//! `UpdaterHost` implementation backed by `tauri-plugin-updater` for one-click desktop updates.

use std::sync::Arc;

use async_trait::async_trait;
use tauri::{AppHandle, Runtime};
use tokio::sync::broadcast;
use uniplayer_core::CoreError;
use uniplayer_runtime::UpdaterHost;
use uniplayer_types::UpdateStatus;

#[cfg(not(any(target_os = "android", target_os = "ios")))]
use tauri_plugin_updater::{Update, UpdaterExt};
#[cfg(not(any(target_os = "android", target_os = "ios")))]
use tokio::sync::Mutex;

/// Capacity of the broadcast channel emitting [`UpdateStatus`] transitions to the shell.
const UPDATE_STATUS_CAPACITY: usize = 32;

/// Optional callback invoked right before restarting into an installed update.
pub type BeforeRestartHook = Arc<dyn Fn() + Send + Sync>;

/// Cached downloaded update archive waiting for [`TauriUpdaterHost::install`] or [`TauriUpdaterHost::install_now`].
#[cfg(not(any(target_os = "android", target_os = "ios")))]
struct PendingUpdate {
    update: Update,
    bytes: Vec<u8>,
}

/// Thin [`UpdaterHost`] adapter using `tauri-plugin-updater` on desktop and no-op on mobile.
///
/// All [`UpdateStatus`] updates are emitted exclusively through [`Self::subscribe`] (`status_tx`)
/// so the shell forwarder remains the single broadcast source of truth.
pub struct TauriUpdaterHost<R: Runtime> {
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    app: AppHandle<R>,
    #[cfg(any(target_os = "android", target_os = "ios"))]
    _app: std::marker::PhantomData<fn() -> R>,
    status_tx: broadcast::Sender<UpdateStatus>,
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    status: Arc<Mutex<UpdateStatus>>,
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    pending: Arc<Mutex<Option<PendingUpdate>>>,
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    before_restart: std::sync::Mutex<Option<BeforeRestartHook>>,
}

impl<R: Runtime> TauriUpdaterHost<R> {
    /// Creates a new updater host tied to the given Tauri [`AppHandle`].
    #[must_use]
    pub fn new(app: AppHandle<R>) -> Self {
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
        #[cfg(any(target_os = "android", target_os = "ios"))]
        {
            let _ = app;
            Self {
                _app: std::marker::PhantomData,
                status_tx,
            }
        }
    }

    /// Registers an optional flush hook executed immediately before restarting after an update.
    pub fn set_before_restart(&self, hook: BeforeRestartHook) {
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        {
            let mut guard = match self.before_restart.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            *guard = Some(hook);
        }
        #[cfg(any(target_os = "android", target_os = "ios"))]
        {
            let _ = hook;
        }
    }

    /// Subscribes to live [`UpdateStatus`] transitions emitted during check and download.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<UpdateStatus> {
        self.status_tx.subscribe()
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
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

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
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
        #[cfg(any(target_os = "android", target_os = "ios"))]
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
        #[cfg(any(target_os = "android", target_os = "ios"))]
        {
            Err(CoreError::Unavailable(
                "in-app updates are managed by the OS on mobile".into(),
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
        #[cfg(any(target_os = "android", target_os = "ios"))]
        {
            Err(CoreError::Unavailable(
                "in-app updates are managed by the OS on mobile".into(),
            ))
        }
    }

    /// True one-click update: checks and downloads with streaming `%` progress if needed, installs, and restarts.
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
        #[cfg(any(target_os = "android", target_os = "ios"))]
        {
            let status = UpdateStatus::None;
            let _ = self.status_tx.send(status.clone());
            Ok(status)
        }
    }
}
