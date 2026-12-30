//! Error types shared across `uniplayer-core` traits and implementations.

use thiserror::Error;
use uniplayer_store::StoreError;
use uniplayer_types::{AppErrorInfo, ErrorCode};

/// Unified error type returned by core providers, audio backends, and platform hosts.
#[derive(Debug, Error)]
pub enum CoreError {
    /// Network connectivity is unavailable.
    #[error("{0}")]
    Offline(String),
    /// The current session or token is missing, expired, or rejected.
    #[error("{0}")]
    Unauthorized(String),
    /// The remote service rate-limited the request.
    #[error("{0}")]
    RateLimited(String),
    /// An upstream API response did not match the expected contract.
    #[error("{0}")]
    ApiChanged(String),
    /// The requested track, playlist, user, or resource does not exist.
    #[error("{0}")]
    NotFound(String),
    /// The resource exists but cannot currently be played or fetched.
    #[error("{0}")]
    Unavailable(String),
    /// SoundCloud's bot protection requested interactive user verification.
    #[error("{0}")]
    Verify(String),
    /// The action requires an active subscription.
    #[error("{0}")]
    Subscription(String),
    /// The account reached its maximum number of signed-in devices.
    #[error("{0}")]
    DeviceLimitReached(String),
    /// The local audio output device failed, disconnected, or could not be opened.
    #[error("{0}")]
    AudioDevice(String),
    /// A local persistence operation failed.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// Any other uncategorized failure.
    #[error("{0}")]
    Other(String),
}

impl CoreError {
    /// Maps this error to the shared wire-level [`ErrorCode`].
    #[must_use]
    pub fn code(&self) -> ErrorCode {
        match self {
            Self::Offline(_) => ErrorCode::Offline,
            Self::Unauthorized(_) => ErrorCode::Unauthorized,
            Self::RateLimited(_) => ErrorCode::RateLimited,
            Self::ApiChanged(_) => ErrorCode::ApiChanged,
            Self::NotFound(_) => ErrorCode::NotFound,
            Self::Unavailable(_) => ErrorCode::Unavailable,
            Self::Verify(_) => ErrorCode::Verify,
            Self::Subscription(_) => ErrorCode::Subscription,
            Self::DeviceLimitReached(_) => ErrorCode::DeviceLimitReached,
            Self::AudioDevice(_) => ErrorCode::AudioDevice,
            Self::Store(_) | Self::Other(_) => ErrorCode::Unknown,
        }
    }
}

impl From<&CoreError> for AppErrorInfo {
    fn from(error: &CoreError) -> Self {
        Self {
            code: error.code(),
            message: error.to_string(),
        }
    }
}
