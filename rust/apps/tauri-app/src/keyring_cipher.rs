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

/// Encrypts and decrypts `FileVault` entries using an OS-keyring-protected AES-256-GCM key,
/// optionally retaining fallback decryption keys for split-brain keyring recovery.
pub struct KeyringCipher {
    primary: Zeroizing<[u8; KEY_LEN]>,
    fallbacks: Vec<Zeroizing<[u8; KEY_LEN]>>,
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
                Ok(Self {
                    primary: key,
                    fallbacks: Vec::new(),
                })
            }
            Err(keyring::Error::NoEntry) => {
                let mut key = Zeroizing::new([0u8; KEY_LEN]);
                rand::rng().fill_bytes(&mut *key);
                let encoded = Zeroizing::new(B64.encode(*key));
                entry.set_password(&encoded).map_err(|err| {
                    StoreError::Cipher(format!("failed to persist OS keyring master key: {err}"))
                })?;
                Ok(Self {
                    primary: key,
                    fallbacks: Vec::new(),
                })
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
            Ok(mut cipher) => {
                if let Some(file_key) = Self::read_existing_file_key(data_dir) {
                    if *file_key != *cipher.primary {
                        cipher.fallbacks.push(file_key);
                    }
                }
                Ok(cipher)
            }
            Err(keyring_err) => {
                tracing::warn!(
                    error = %keyring_err,
                    "OS keyring unavailable; falling back to local AES-256-GCM vault key file"
                );
                Self::load_or_create_file(data_dir)
            }
        }
    }

    /// Passively reads `<data_dir>/.vault-key` if it already exists and contains a valid 32-byte
    /// key, without creating or modifying any files on disk.
    fn read_existing_file_key(data_dir: &Path) -> Option<Zeroizing<[u8; KEY_LEN]>> {
        let key_path = data_dir.join(".vault-key");
        let encoded = fs::read_to_string(&key_path).ok()?;
        let decoded = Zeroizing::new(B64.decode(encoded.trim()).ok()?);
        if decoded.len() != KEY_LEN {
            return None;
        }
        let mut key = Zeroizing::new([0u8; KEY_LEN]);
        key.copy_from_slice(&decoded);
        Some(key)
    }

    fn load_or_create_file(data_dir: &Path) -> Result<Self, StoreError> {
        let _ = fs::create_dir_all(data_dir);
        let key_path = data_dir.join(".vault-key");
        match fs::read_to_string(&key_path) {
            Ok(encoded) => match B64.decode(encoded.trim()) {
                Ok(raw) if raw.len() == KEY_LEN => {
                    let decoded = Zeroizing::new(raw);
                    let mut key = Zeroizing::new([0u8; KEY_LEN]);
                    key.copy_from_slice(&decoded);
                    return Ok(Self {
                        primary: key,
                        fallbacks: Vec::new(),
                    });
                }
                Ok(raw) => {
                    quarantine_corrupt_key(&key_path, &format!("unexpected length {}", raw.len()));
                }
                Err(err) => {
                    quarantine_corrupt_key(&key_path, &format!("invalid base64: {err}"));
                }
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "failed to read local vault key file; generating a fresh fallback key"
                );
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
        Ok(Self {
            primary: key,
            fallbacks: Vec::new(),
        })
    }
}

/// Renames a damaged `.vault-key` aside so it is never silently overwritten without a backup.
fn quarantine_corrupt_key(key_path: &Path, reason: &str) {
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let quarantine = key_path.with_file_name(format!(".vault-key.corrupt-{ts}"));
    let _ = fs::rename(key_path, &quarantine);
    tracing::warn!(
        reason,
        quarantine = %quarantine.display(),
        "quarantined corrupt local vault key and generating a replacement"
    );
}

impl Cipher for KeyringCipher {
    fn seal(&self, plaintext: &str) -> Result<String, StoreError> {
        let cipher = Aes256Gcm::new_from_slice(&*self.primary)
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
        for key in std::iter::once(&self.primary).chain(self.fallbacks.iter()) {
            let cipher = Aes256Gcm::new_from_slice(&**key)
                .map_err(|err| StoreError::Cipher(format!("invalid AES-256-GCM key: {err}")))?;
            if let Ok(plain_bytes) = cipher.decrypt(Nonce::from_slice(nonce_bytes), body) {
                let plain = Zeroizing::new(plain_bytes);
                return String::from_utf8(plain.to_vec()).map_err(|err| {
                    StoreError::Cipher(format!("decrypted secret is not UTF-8: {err}"))
                });
            }
        }
        Err(StoreError::Cipher(
            "secret authentication failed".to_string(),
        ))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "uniplayer-cipher-test-{label}-{}-{nanos}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn seal_open_roundtrip_and_tamper_rejection() {
        let dir = temp_dir("roundtrip");
        let cipher = KeyringCipher::load_or_create_file(&dir).expect("create file cipher");
        let sealed = cipher.seal("secret-token-value").expect("seal");
        assert!(sealed.starts_with(ENVELOPE_PREFIX));
        assert_eq!(cipher.open(&sealed).expect("open"), "secret-token-value");

        // Reloading from the same data_dir uses the persisted `.vault-key`.
        let reloaded = KeyringCipher::load_or_create_file(&dir).expect("reload file cipher");
        assert_eq!(
            reloaded.open(&sealed).expect("open after reload"),
            "secret-token-value"
        );

        // Flipping the last character must fail AES-GCM authentication.
        let mut tampered = sealed.clone();
        let last = tampered.pop().unwrap();
        tampered.push(if last == 'A' { 'B' } else { 'A' });
        assert!(reloaded.open(&tampered).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_and_wrong_length_vault_key_are_quarantined() {
        let dir = temp_dir("corrupt");
        let key_path = dir.join(".vault-key");

        // Case 1: invalid base64
        fs::write(&key_path, "!!!not-base64!!!").expect("write invalid base64");
        let c1 = KeyringCipher::load_or_create_file(&dir).expect("recover from invalid base64");
        assert_eq!(c1.open(&c1.seal("ok").unwrap()).unwrap(), "ok");

        // Case 2: valid base64 with wrong byte length
        fs::write(&key_path, B64.encode([1u8; 8])).expect("write short key");
        let c2 = KeyringCipher::load_or_create_file(&dir).expect("recover from wrong length");
        assert_eq!(c2.open(&c2.seal("ok2").unwrap()).unwrap(), "ok2");

        let quarantined = fs::read_dir(&dir).unwrap().filter_map(Result::ok).any(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with(".vault-key.corrupt-")
        });
        assert!(quarantined, "corrupt key backup should exist");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn fallback_key_opens_split_brain_ciphertexts_and_rejects_tampering() {
        let dir = temp_dir("fallback");
        assert!(KeyringCipher::read_existing_file_key(&dir).is_none());
        assert!(!dir.join(".vault-key").exists());

        let primary_key = Zeroizing::new([0x11_u8; KEY_LEN]);
        let fallback_key = Zeroizing::new([0x22_u8; KEY_LEN]);

        let only_primary = KeyringCipher {
            primary: primary_key.clone(),
            fallbacks: Vec::new(),
        };
        let only_fallback = KeyringCipher {
            primary: fallback_key.clone(),
            fallbacks: Vec::new(),
        };
        let combined = KeyringCipher {
            primary: primary_key,
            fallbacks: vec![fallback_key],
        };

        let sealed_by_primary = only_primary.seal("primary-secret").unwrap();
        let sealed_by_fallback = only_fallback.seal("fallback-secret").unwrap();
        let sealed_by_combined = combined.seal("combined-secret").unwrap();

        assert_eq!(combined.open(&sealed_by_primary).unwrap(), "primary-secret");
        assert_eq!(
            combined.open(&sealed_by_fallback).unwrap(),
            "fallback-secret"
        );
        // Sealing always uses primary, never the fallback key.
        assert_eq!(
            only_primary.open(&sealed_by_combined).unwrap(),
            "combined-secret"
        );
        assert!(only_fallback.open(&sealed_by_combined).is_err());

        // Tampered ciphertext must still be rejected across all keys.
        let mut tampered = sealed_by_fallback;
        let last = tampered.pop().unwrap();
        tampered.push(if last == 'A' { 'B' } else { 'A' });
        assert!(combined.open(&tampered).is_err());

        let _ = fs::remove_dir_all(&dir);
    }
}
