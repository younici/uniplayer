//! Error types returned by UniPlayer account, crypto, CRDT, and sync operations.

use thiserror::Error;
use uniplayer_core::CoreError;
use uniplayer_store::StoreError;

/// Errors produced by `uniplayer-sync`.
#[derive(Debug, Error)]
pub enum SyncError {
    /// No sync server URL is configured in this build.
    #[error("no server in this build")]
    NoServer,
    /// The sync server could not be reached.
    #[error("{0}")]
    Offline(String),
    /// Authentication failed or no account session is active.
    #[error("{0}")]
    Unauthorized(String),
    /// The server rate-limited the request.
    #[error("retry:{retry_after_secs}")]
    RateLimited {
        /// Suggested delay before retrying, in seconds.
        retry_after_secs: u64,
        /// Server-provided error message, if any.
        message: String,
    },
    /// The requested account or resource was not found.
    #[error("{0}")]
    NotFound(String),
    /// The active transfer-key vault now belongs to a full account.
    #[error("vault_has_account")]
    VaultHasAccount {
        /// Account login that owns the vault.
        login: String,
    },
    /// The account session was revoked or superseded on the server.
    #[error("signed out")]
    SignedOut(String),
    /// Argon2id parameters were unrecognized or below OWASP's minimum floor.
    #[error("{0}")]
    InvalidKdf(String),
    /// A cryptographic derivation, seal, or open operation failed.
    #[error("{0}")]
    Crypto(String),
    /// A sealed document envelope or payload was malformed.
    #[error("{0}")]
    BadFormat(String),
    /// A deflated sync document exceeded the 32 MiB decompression limit.
    #[error("decompressed document exceeds maximum allowed size")]
    DecompressLimit,
    /// Caller-supplied input failed validation (login, code, salt, positions, etc.).
    #[error("{0}")]
    BadInput(String),
    /// Concurrent writers caused conflicts through all retry attempts.
    #[error("other devices keep writing: will try again")]
    ConflictRetryExhausted,
    /// An HTTP request failed with a non-success status code.
    #[error("{message}")]
    Api {
        /// HTTP status code.
        status: u16,
        /// Error message from the JSON body or status fallback.
        message: String,
    },
    /// A local persistence or secret vault operation failed.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// JSON serialization or deserialization failed.
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

impl From<SyncError> for CoreError {
    fn from(err: SyncError) -> Self {
        match err {
            SyncError::Offline(msg) => Self::Offline(msg),
            SyncError::NoServer => Self::Offline("no server in this build".to_string()),
            SyncError::Unauthorized(msg) | SyncError::SignedOut(msg) => Self::Unauthorized(msg),
            SyncError::RateLimited {
                retry_after_secs, ..
            } => Self::RateLimited(format!("retry:{retry_after_secs}")),
            SyncError::NotFound(msg) => Self::NotFound(msg),
            other => Self::Other(other.to_string()),
        }
    }
}
