//! Atomic JSON persistence and secret vault abstractions for UniPlayer.

pub mod atomic;
pub mod error;
pub mod json_file;
pub mod secrets;

pub use atomic::{
    AtomicWriteOptions, quarantine_corrupt_file, write_file_atomic, write_file_atomic_async,
};
pub use error::StoreError;
pub use json_file::{ErrorCallback, JsonFile};
pub use secrets::{Cipher, FileVault, MemoryVault, PlaintextCipher, SecretVault};
