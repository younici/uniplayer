//! Error types returned by storage and secret vault operations.

use std::path::PathBuf;

/// Errors produced by atomic writes, JSON persistence, and secret vaults.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// An underlying filesystem I/O operation failed.
    #[error("I/O error at {path}: {source}")]
    Io {
        /// Path associated with the failed operation.
        path: PathBuf,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },

    /// Parsing a JSON document from disk failed.
    #[error("JSON error at {path}: {source}")]
    Json {
        /// Path of the malformed JSON document.
        path: PathBuf,
        /// Underlying `serde_json` error.
        #[source]
        source: serde_json::Error,
    },

    /// A JSON document parsed cleanly but its root value was not an object.
    #[error("expected a JSON object at {path}")]
    NotObject {
        /// Path of the document whose root was not an object.
        path: PathBuf,
    },

    /// Serializing or converting an in-memory value failed.
    #[error("serialization error: {0}")]
    Serialize(#[from] serde_json::Error),

    /// A background blocking filesystem task failed to join.
    #[error("background task failed: {0}")]
    TaskJoin(#[from] tokio::task::JoinError),

    /// A secret vault backend failed.
    #[error("secret vault error: {0}")]
    Vault(String),

    /// A secret cipher failed to encrypt or decrypt a value.
    #[error("secret cipher error: {0}")]
    Cipher(String),

    /// A corrupt vault file could not be quarantined, so writes are refused to avoid data loss.
    #[error("refusing to overwrite unquarantined corrupt file at {path}")]
    CorruptUnrecovered {
        /// Path of the unquarantined corrupt file.
        path: PathBuf,
    },
}

impl StoreError {
    /// Builds an [`StoreError::Io`] carrying the path that failed.
    pub fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }

    /// Builds a [`StoreError::Json`] carrying the path that failed to parse.
    pub fn json(path: impl Into<PathBuf>, source: serde_json::Error) -> Self {
        Self::Json {
            path: path.into(),
            source,
        }
    }
}
