//! Platform-agnostic auto-updater boundary with one-click download, verify, and install support.

use async_trait::async_trait;
use uniplayer_core::CoreError;
use uniplayer_types::UpdateStatus;

/// Host-provided updater implementation driving update checks, downloads, and installation.
///
/// Desktop shells wire this to their native updater (for example signed GitHub Releases), while
/// mobile stores or test harnesses supply [`NoopUpdaterHost`].
#[async_trait]
pub trait UpdaterHost: Send + Sync {
    /// Checks whether a newer release is available.
    async fn check(&self) -> Result<UpdateStatus, CoreError>;

    /// Downloads the currently available update archive in the background.
    async fn download(&self) -> Result<(), CoreError>;

    /// Installs an already-downloaded update and relaunches the application.
    async fn install(&self) -> Result<(), CoreError>;

    /// Performs a one-click automatic check/download, verification, install, and relaunch.
    ///
    /// Implementations report intermediate [`UpdateStatus`] progress updates via `on_progress`
    /// and return the final status reached.
    async fn install_now(
        &self,
        on_progress: Box<dyn Fn(UpdateStatus) + Send + Sync>,
    ) -> Result<UpdateStatus, CoreError>;
}

/// Default no-op [`UpdaterHost`] used in tests, dev builds, and store-managed targets.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopUpdaterHost;

impl NoopUpdaterHost {
    /// Creates a new no-op updater host.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

#[async_trait]
impl UpdaterHost for NoopUpdaterHost {
    async fn check(&self) -> Result<UpdateStatus, CoreError> {
        Ok(UpdateStatus::None)
    }

    async fn download(&self) -> Result<(), CoreError> {
        Ok(())
    }

    async fn install(&self) -> Result<(), CoreError> {
        Ok(())
    }

    async fn install_now(
        &self,
        on_progress: Box<dyn Fn(UpdateStatus) + Send + Sync>,
    ) -> Result<UpdateStatus, CoreError> {
        let status = UpdateStatus::None;
        on_progress(status.clone());
        Ok(status)
    }
}
