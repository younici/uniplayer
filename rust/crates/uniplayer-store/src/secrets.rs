//! Secret vault abstraction with an in-memory backend and an atomic `0o600` file-backed vault.

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use serde_json::{Map, Value};
use tokio::sync::Mutex;

use crate::atomic::{
    AtomicWriteOptions, append_suffix, quarantine_corrupt_file, write_file_atomic,
};
use crate::error::StoreError;
use crate::json_file::{ErrorCallback, read_json_object};

const SECRET_FILE_MODE: u32 = 0o600;

/// Async key-value store for sensitive credentials and tokens.
#[async_trait]
pub trait SecretVault: Send + Sync {
    /// Reads the decrypted secret stored under `key`, or `None` if absent.
    async fn get(&self, key: &str) -> Result<Option<String>, StoreError>;
    /// Encrypts and persists `value` under `key`.
    async fn set(&self, key: &str, value: &str) -> Result<(), StoreError>;
    /// Removes the secret stored under `key`, if present.
    async fn delete(&self, key: &str) -> Result<(), StoreError>;
    /// Lists the keys currently stored in the vault.
    async fn keys(&self) -> Result<Vec<String>, StoreError>;
}

/// Thread-safe in-memory [`SecretVault`] for unit and integration tests.
#[derive(Debug, Default, Clone)]
pub struct MemoryVault {
    entries: Arc<RwLock<BTreeMap<String, String>>>,
}

impl MemoryVault {
    /// Creates an empty in-memory vault.
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait]
impl SecretVault for MemoryVault {
    async fn get(&self, key: &str) -> Result<Option<String>, StoreError> {
        let guard = match self.entries.read() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        Ok(guard.get(key).cloned())
    }

    async fn set(&self, key: &str, value: &str) -> Result<(), StoreError> {
        let mut guard = match self.entries.write() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.insert(key.to_string(), value.to_string());
        Ok(())
    }

    async fn delete(&self, key: &str) -> Result<(), StoreError> {
        let mut guard = match self.entries.write() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.remove(key);
        Ok(())
    }

    async fn keys(&self) -> Result<Vec<String>, StoreError> {
        let guard = match self.entries.read() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        Ok(guard.keys().cloned().collect())
    }
}

/// Pluggable encryption backend used by [`FileVault`].
///
/// Platform hosts supply an OS Keyring, DPAPI, or Android Keystore cipher.
pub trait Cipher: Send + Sync {
    /// Encrypts a plaintext UTF-8 secret into a serialized representation safe to store in JSON.
    fn seal(&self, plaintext: &str) -> Result<String, StoreError>;
    /// Decrypts a sealed representation back into plaintext UTF-8.
    fn open(&self, sealed: &str) -> Result<String, StoreError>;
}

/// No-op [`Cipher`] intended only for local development and automated tests.
#[derive(Debug, Default, Clone, Copy)]
pub struct PlaintextCipher;

impl Cipher for PlaintextCipher {
    fn seal(&self, plaintext: &str) -> Result<String, StoreError> {
        Ok(plaintext.to_string())
    }

    fn open(&self, sealed: &str) -> Result<String, StoreError> {
        Ok(sealed.to_string())
    }
}

struct FileVaultState {
    path: PathBuf,
    corrupt_unrecovered: bool,
    on_error: ErrorCallback,
}

impl FileVaultState {
    fn load_map(&mut self) -> Result<BTreeMap<String, String>, StoreError> {
        let raw = match read_json_object(&self.path) {
            Ok(map) => {
                self.corrupt_unrecovered = false;
                map
            }
            Err(StoreError::Io { source, .. }) if source.kind() == ErrorKind::NotFound => {
                return Ok(BTreeMap::new());
            }
            Err(err @ StoreError::Io { .. }) => {
                // Transient filesystem error (e.g. antivirus lock or permission hiccup): never
                // quarantine a potentially intact file or return an empty map that looks signed out.
                (self.on_error)(format!(
                    "secrets: could not read {} ({err})",
                    self.path.display()
                ));
                return Err(err);
            }
            Err(err) => {
                let quarantined = quarantine_corrupt_file(&self.path);
                if quarantined.is_none() {
                    self.corrupt_unrecovered = true;
                }
                let moved = match &quarantined {
                    Some(dest) => format!(" (moved to {})", dest.display()),
                    None => " (could not quarantine)".to_string(),
                };
                let backup_path = append_suffix(&self.path, ".bak");
                match read_json_object(&backup_path) {
                    Ok(recovered) => {
                        (self.on_error)(format!(
                            "secrets: corrupt file {}{}; recovered from {}",
                            self.path.display(),
                            moved,
                            backup_path.display()
                        ));
                        // Restore immediately with 0o600 so subsequent reads do not hit NotFound and drop keys.
                        if quarantined.is_some() {
                            if let Ok(bytes) = serde_json::to_vec(&recovered) {
                                if let Err(restore_err) = write_file_atomic(
                                    &self.path,
                                    &bytes,
                                    &AtomicWriteOptions {
                                        mode: Some(SECRET_FILE_MODE),
                                        backup: false,
                                    },
                                ) {
                                    (self.on_error)(format!(
                                        "secrets: could not restore {} from backup ({restore_err})",
                                        self.path.display()
                                    ));
                                }
                            }
                        }
                        recovered
                    }
                    Err(_) => {
                        (self.on_error)(format!(
                            "secrets: corrupt file {}{} ({err}); starting empty",
                            self.path.display(),
                            moved
                        ));
                        return Ok(BTreeMap::new());
                    }
                }
            }
        };

        Ok(raw
            .into_iter()
            .filter_map(|(k, v)| match v {
                Value::String(s) => Some((k, s)),
                _ => None,
            })
            .collect())
    }

    fn save_map(&self, map: &BTreeMap<String, String>) -> Result<(), StoreError> {
        if self.corrupt_unrecovered {
            (self.on_error)(format!(
                "secrets: refusing to overwrite unquarantined corrupt file {}",
                self.path.display()
            ));
            return Err(StoreError::CorruptUnrecovered {
                path: self.path.clone(),
            });
        }
        let mut obj = Map::with_capacity(map.len());
        for (k, v) in map {
            obj.insert(k.clone(), Value::String(v.clone()));
        }
        let bytes = serde_json::to_vec(&Value::Object(obj))?;
        write_file_atomic(
            &self.path,
            &bytes,
            &AtomicWriteOptions {
                mode: Some(SECRET_FILE_MODE),
                backup: true,
            },
        )
    }
}

/// Atomic `0o600` JSON-backed [`SecretVault`] with corrupt-file quarantine and a pluggable [`Cipher`].
///
/// Secret values are never written to logs or error messages.
pub struct FileVault {
    state: Arc<Mutex<FileVaultState>>,
    cipher: Arc<dyn Cipher>,
}

impl FileVault {
    /// Creates a file-backed vault at `path` encrypted by `cipher`, logging recovery events via `tracing`.
    pub fn new(path: impl Into<PathBuf>, cipher: impl Cipher + 'static) -> Self {
        let on_error: ErrorCallback = Arc::new(|msg| tracing::warn!("{msg}"));
        Self::with_options(path, cipher, move |msg| on_error(msg))
    }

    /// Creates a file-backed vault with a custom error callback (for tests or host diagnostics).
    pub fn with_options<E>(
        path: impl Into<PathBuf>,
        cipher: impl Cipher + 'static,
        on_error: E,
    ) -> Self
    where
        E: Fn(String) + Send + Sync + 'static,
    {
        Self {
            state: Arc::new(Mutex::new(FileVaultState {
                path: path.into(),
                corrupt_unrecovered: false,
                on_error: Arc::new(on_error),
            })),
            cipher: Arc::new(cipher),
        }
    }

    /// Creates a plaintext file-backed vault suitable only for local development or tests.
    pub fn with_plaintext(path: impl Into<PathBuf>) -> Self {
        Self::new(path, PlaintextCipher)
    }

    /// Returns the path backing this vault.
    pub async fn path(&self) -> PathBuf {
        self.state.lock().await.path.clone()
    }
}

#[async_trait]
impl SecretVault for FileVault {
    async fn get(&self, key: &str) -> Result<Option<String>, StoreError> {
        let state = self.state.clone();
        let key_owned = key.to_string();
        let sealed = tokio::task::spawn_blocking(move || {
            let mut guard = state.blocking_lock();
            Ok::<_, StoreError>(guard.load_map()?.remove(&key_owned))
        })
        .await??;

        match sealed {
            Some(s) if !s.is_empty() => Ok(Some(self.cipher.open(&s)?)),
            _ => Ok(None),
        }
    }

    async fn set(&self, key: &str, value: &str) -> Result<(), StoreError> {
        let sealed = self.cipher.seal(value)?;
        let state = self.state.clone();
        let key_owned = key.to_string();
        tokio::task::spawn_blocking(move || {
            let mut guard = state.blocking_lock();
            let mut map = guard.load_map()?;
            map.insert(key_owned, sealed);
            guard.save_map(&map)
        })
        .await?
    }

    async fn delete(&self, key: &str) -> Result<(), StoreError> {
        let state = self.state.clone();
        let key_owned = key.to_string();
        tokio::task::spawn_blocking(move || {
            let mut guard = state.blocking_lock();
            let mut map = guard.load_map()?;
            map.remove(&key_owned);
            guard.save_map(&map)
        })
        .await?
    }

    async fn keys(&self) -> Result<Vec<String>, StoreError> {
        let state = self.state.clone();
        let keys = tokio::task::spawn_blocking(move || {
            let mut guard = state.blocking_lock();
            Ok::<_, StoreError>(guard.load_map()?.into_keys().collect::<Vec<_>>())
        })
        .await??;
        Ok(keys)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::fs;
    use std::sync::{Arc, Mutex};

    use tempfile::tempdir;

    use super::*;

    struct PrefixCipher;

    impl Cipher for PrefixCipher {
        fn seal(&self, plaintext: &str) -> Result<String, StoreError> {
            let reversed: String = plaintext.chars().rev().collect();
            Ok(format!("sealed:{reversed}"))
        }

        fn open(&self, sealed: &str) -> Result<String, StoreError> {
            let body = sealed
                .strip_prefix("sealed:")
                .ok_or_else(|| StoreError::Cipher("missing prefix".to_string()))?;
            Ok(body.chars().rev().collect())
        }
    }

    #[tokio::test]
    async fn memory_vault_crud() {
        let vault = MemoryVault::new();
        assert_eq!(vault.get("a").await.unwrap(), None);
        assert!(vault.keys().await.unwrap().is_empty());

        vault.set("b", "two").await.unwrap();
        vault.set("a", "one").await.unwrap();
        assert_eq!(vault.get("a").await.unwrap(), Some("one".to_string()));
        assert_eq!(vault.keys().await.unwrap(), vec!["a", "b"]);

        vault.set("a", "updated").await.unwrap();
        assert_eq!(vault.get("a").await.unwrap(), Some("updated".to_string()));

        vault.delete("a").await.unwrap();
        assert_eq!(vault.get("a").await.unwrap(), None);
        assert_eq!(vault.keys().await.unwrap(), vec!["b"]);
    }

    #[tokio::test]
    async fn file_vault_persists_with_cipher_and_0600_mode() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("secrets.bin");
        let vault = FileVault::new(&path, PrefixCipher);

        vault
            .set("sessionToken", "super-secret-value")
            .await
            .unwrap();
        vault.set("backupKey", "another-secret").await.unwrap();

        let disk = fs::read_to_string(&path).unwrap();
        assert!(!disk.contains("super-secret-value"));
        assert!(!disk.contains("another-secret"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
            let bak_mode = fs::metadata(append_suffix(&path, ".bak"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(bak_mode, 0o600);
        }

        let reloaded = FileVault::new(&path, PrefixCipher);
        assert_eq!(
            reloaded.get("sessionToken").await.unwrap(),
            Some("super-secret-value".to_string())
        );
        assert_eq!(
            reloaded.keys().await.unwrap(),
            vec!["backupKey", "sessionToken"]
        );

        reloaded.delete("backupKey").await.unwrap();
        assert_eq!(reloaded.get("backupKey").await.unwrap(), None);
    }

    #[tokio::test]
    async fn file_vault_quarantines_corrupt_file_without_leaking_secrets() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("secrets.bin");
        let leaked_token = "DO_NOT_LOG_THIS_TOKEN_12345";
        fs::write(&path, format!("{{\"sessionToken\":\"{leaked_token}")).unwrap();

        let errors: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let errors_cb = Arc::clone(&errors);
        let vault = FileVault::with_options(&path, PlaintextCipher, move |msg| {
            errors_cb.lock().unwrap().push(msg);
        });

        assert_eq!(vault.get("sessionToken").await.unwrap(), None);
        assert!(!path.exists());

        let entries: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            entries
                .iter()
                .filter(|n| n.starts_with("secrets.bin.corrupt-"))
                .count(),
            1
        );

        let msgs = errors.lock().unwrap();
        assert_eq!(msgs.len(), 1);
        assert!(!msgs[0].contains(leaked_token));
    }

    #[tokio::test]
    async fn file_vault_recovers_from_backup_and_restores_primary_with_0600() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("secrets.bin");
        let bak = append_suffix(&path, ".bak");
        let secret = "recovered-secret-token";
        fs::write(&path, "{broken json").unwrap();
        fs::write(&bak, serde_json::json!({ "sessionToken": format!("sealed:{}", secret.chars().rev().collect::<String>()) }).to_string()).unwrap();

        let errors: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let errors_cb = Arc::clone(&errors);
        let vault = FileVault::with_options(&path, PrefixCipher, move |msg| {
            errors_cb.lock().unwrap().push(msg);
        });

        assert_eq!(
            vault.get("sessionToken").await.unwrap(),
            Some(secret.to_string())
        );
        assert!(path.exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let msgs = errors.lock().unwrap();
        assert_eq!(msgs.len(), 1);
        assert!(!msgs[0].contains(secret));
        assert!(msgs[0].contains("recovered"));
    }
}
