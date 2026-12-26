//! Desktop OS Keyring-backed AES-256-GCM [`uniplayer_store::Cipher`].
//!
//! Stores a single random 32-byte master key in the operating system's credential store
//! (macOS Keychain, Windows Credential Manager, or Linux Secret Service) and encrypts every
//! secret value in `secrets.json` with AES-256-GCM and a fresh 96-bit random nonce.

#![cfg(not(any(target_os = "android", target_os = "ios")))]

use std::fs;
use std::path::Path;

use aes_gcm::{
    Aes256Gcm, Nonce,
    aead::{Aead, KeyInit},
};
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use keyring::Entry;
use rand::RngCore;
use uniplayer_store::{Cipher, StoreError};
use zeroize::Zeroizing;

const KEYRING_SERVICE: &str = "com.younici.uniplayer";
const KEYRING_ENTRY: &str = "vault-master-key-v1";
const ENVELOPE_PREFIX: &str = "v1:";
const NONCE_LEN: usize = 12;
const KEY_LEN: usize = 32;

/// Encrypts and decrypts `FileVault` entries using an OS-keyring-protected AES-256-GCM key.
pub struct KeyringCipher {
    key: Zeroizing<[u8; KEY_LEN]>,
}

impl KeyringCipher {
    /// Loads the existing 32-byte master key from the OS keyring, or generates and persists a new
    /// random key on first launch. Fails closed if the OS keyring is unavailable.
    pub fn load_or_create() -> Result<Self, StoreError> {
        let entry = Entry::new(KEYRING_SERVICE, KEYRING_ENTRY)
            .map_err(|err| StoreError::Cipher(format!("failed to open OS keyring entry: {err}")))?;

        match entry.get_password() {
            Ok(encoded) => {
                let decoded = Zeroizing::new(B64.decode(encoded.trim()).map_err(|err| {
                    StoreError::Cipher(format!("corrupt OS keyring master key encoding: {err}"))
                })?);
                if decoded.len() != KEY_LEN {
                    return Err(StoreError::Cipher(format!(
                        "invalid OS keyring master key length: expected {KEY_LEN}, got {}",
                        decoded.len()
                    )));
                }
                let mut key = Zeroizing::new([0u8; KEY_LEN]);
                key.copy_from_slice(&decoded);
                Ok(Self { key })
            }
            Err(keyring::Error::NoEntry) => {
                let mut key = Zeroizing::new([0u8; KEY_LEN]);
                rand::rng().fill_bytes(&mut *key);
                let encoded = Zeroizing::new(B64.encode(*key));
                entry.set_password(&encoded).map_err(|err| {
                    StoreError::Cipher(format!("failed to persist OS keyring master key: {err}"))
                })?;
                Ok(Self { key })
            }
            Err(err) => Err(StoreError::Cipher(format!(
                "failed to read OS keyring master key: {err}"
            ))),
        }
    }
    /// Loads or creates the master key in the OS keyring, falling back to an owner-only local key
    /// file (`<data_dir>/.vault-key`) when the OS credential store is unavailable (for example on
    /// headless Linux or restricted Windows profiles) so the app never fails to launch.
    pub fn load_or_create_with_fallback(data_dir: &Path) -> Result<Self, StoreError> {
        match Self::load_or_create() {
            Ok(cipher) => Ok(cipher),
            Err(keyring_err) => {
                tracing::warn!(
                    error = %keyring_err,
                    "OS keyring unavailable; falling back to local AES-256-GCM vault key file"
                );
                Self::load_or_create_file(data_dir)
            }
        }
    }

    fn load_or_create_file(data_dir: &Path) -> Result<Self, StoreError> {
        let _ = fs::create_dir_all(data_dir);
        let key_path = data_dir.join(".vault-key");
        if let Ok(encoded) = fs::read_to_string(&key_path) {
            let decoded = Zeroizing::new(B64.decode(encoded.trim()).map_err(|err| {
                StoreError::Cipher(format!("corrupt local vault key encoding: {err}"))
            })?);
            if decoded.len() == KEY_LEN {
                let mut key = Zeroizing::new([0u8; KEY_LEN]);
                key.copy_from_slice(&decoded);
                return Ok(Self { key });
            }
        }
        let mut key = Zeroizing::new([0u8; KEY_LEN]);
        rand::rng().fill_bytes(&mut *key);
        let encoded = Zeroizing::new(B64.encode(*key));
        uniplayer_store::write_file_atomic(
            &key_path,
            encoded.as_bytes(),
            &uniplayer_store::AtomicWriteOptions {
                mode: Some(0o600),
                backup: false,
            },
        )?;
        Ok(Self { key })
    }
}

impl Cipher for KeyringCipher {
    fn seal(&self, plaintext: &str) -> Result<String, StoreError> {
        let cipher = Aes256Gcm::new_from_slice(&*self.key)
            .map_err(|err| StoreError::Cipher(format!("invalid AES-256-GCM key: {err}")))?;
        let mut nonce_bytes = [0u8; NONCE_LEN];
        rand::rng().fill_bytes(&mut nonce_bytes);
        let ciphertext = cipher
            .encrypt(Nonce::from_slice(&nonce_bytes), plaintext.as_bytes())
            .map_err(|err| StoreError::Cipher(format!("secret encryption failed: {err}")))?;

        let mut combined = Vec::with_capacity(NONCE_LEN + ciphertext.len());
        combined.extend_from_slice(&nonce_bytes);
        combined.extend_from_slice(&ciphertext);
        Ok(format!("{ENVELOPE_PREFIX}{}", B64.encode(&combined)))
    }

    fn open(&self, ciphertext: &str) -> Result<String, StoreError> {
        let encoded = ciphertext.strip_prefix(ENVELOPE_PREFIX).ok_or_else(|| {
            StoreError::Cipher("unsupported or unencrypted secret envelope".to_string())
        })?;
        let combined = B64
            .decode(encoded)
            .map_err(|err| StoreError::Cipher(format!("invalid base64 secret envelope: {err}")))?;
        if combined.len() <= NONCE_LEN {
            return Err(StoreError::Cipher("truncated secret envelope".to_string()));
        }
        let (nonce_bytes, body) = combined.split_at(NONCE_LEN);
        let cipher = Aes256Gcm::new_from_slice(&*self.key)
            .map_err(|err| StoreError::Cipher(format!("invalid AES-256-GCM key: {err}")))?;
        let plain = Zeroizing::new(
            cipher
                .decrypt(Nonce::from_slice(nonce_bytes), body)
                .map_err(|_| StoreError::Cipher("secret authentication failed".to_string()))?,
        );
        String::from_utf8(plain.to_vec())
            .map_err(|err| StoreError::Cipher(format!("decrypted secret is not UTF-8: {err}")))
    }
}
