//! One-time, non-destructive data and secret migration from legacy Electron UniPlayer v3.x
//! (`UniPlayer/`) into Tauri v2 UniPlayer v4 (`com.younici.uniplayer/`).
//!
//! Legacy v3 files are only ever read; nothing in the v3 directory is modified or deleted.
//! Separate marker files guard file migration and secret migration so startup stays fast and
//! idempotent across launches.

#![cfg(not(any(target_os = "android", target_os = "ios")))]

use std::fs;
use std::io::ErrorKind;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};

use aes::Aes128;
use aes::cipher::{BlockDecrypt, KeyInit as _};
use aes_gcm::{Aes256Gcm, Nonce, aead::Aead};
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use serde_json::{Map, Value};
use uniplayer_store::{AtomicWriteOptions, SecretVault, write_file_atomic};
use zeroize::Zeroizing;

const FILES_MARKER: &str = ".migrated-from-v3-files";
const SECRETS_MARKER: &str = ".migrated-from-v3-secrets";

const OSCRYPT_SALT: &[u8] = b"saltysalt";
#[cfg_attr(target_os = "windows", allow(dead_code))]
const OSCRYPT_CBC_IV: [u8; 16] = [b' '; 16];
#[cfg(target_os = "macos")]
const MACOS_OSCRYPT_ITERATIONS: u32 = 1003;
#[cfg(target_os = "linux")]
const LINUX_OSCRYPT_ITERATIONS: u32 = 1;
const V10_GCM_NONCE_LEN: usize = 12;
const V10_GCM_TAG_LEN: usize = 16;
const V10_PREFIX_LEN: usize = 3;

const MIGRATED_JSON_FILES: &[&str] = &[
    "local-likes.json",
    "local-playlists.json",
    "local-themes.json",
    "local-tracks.json",
    "follows.json",
    "social.json",
    "room.json",
    "sync-state.json",
    "sc-import.json",
    "alternatives.json",
    "lyrics-picks.json",
    "lyrics-own.json",
    "lyrics-sync.json",
];

const MIGRATED_DIRS: &[&str] = &["backgrounds", "local-covers"];

const MIGRATED_SECRET_KEYS: &[&str] = &[
    "sessionToken",
    "accountSession",
    "vaultKey",
    "backupKey",
    "deviceCookie",
    "socialSecret",
    "subscriptionToken",
    "moderatorToken",
    "moderatorRoles",
    "proxyPassword",
];

/// Returns the legacy Electron UniPlayer v3.x user-data directory for the current desktop OS.
#[must_use]
pub fn legacy_v3_data_dir() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("APPDATA")
            .filter(|v| !v.is_empty())
            .map(|p| PathBuf::from(p).join("UniPlayer"))
    }
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(|p| PathBuf::from(p).join("Library/Application Support/UniPlayer"))
    }
    #[cfg(target_os = "linux")]
    {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(xdg).join("UniPlayer"));
        }
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(|p| PathBuf::from(p).join(".config/UniPlayer"))
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        None
    }
}

/// Returns `true` if `a` and `b` refer to the same filesystem path.
fn same_path(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

/// Atomically copies a file from `src` to `dest` without loading large media files into memory.
fn copy_file_atomic(src: &Path, dest: &Path) -> std::io::Result<()> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let pid = std::process::id();
    let mut tmp_name = dest.as_os_str().to_os_string();
    tmp_name.push(format!(".migrate-{pid}.tmp"));
    let tmp = PathBuf::from(tmp_name);

    let copy_res = (|| -> std::io::Result<()> {
        fs::copy(src, &tmp)?;
        let file = fs::File::open(&tmp)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, dest)?;
        Ok(())
    })();

    if copy_res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    copy_res
}

/// Returns `true` when `dir` does not exist or exists as an empty directory.
fn is_dir_missing_or_empty(dir: &Path) -> bool {
    if !dir.exists() {
        return true;
    }
    if !dir.is_dir() {
        return false;
    }
    match fs::read_dir(dir) {
        Ok(mut entries) => entries.next().is_none(),
        Err(_) => false,
    }
}

/// Recursively copies regular files and subdirectories from `src` into `dest`, skipping symlinks.
fn copy_dir_recursive(src: &Path, dest: &Path) -> std::io::Result<usize> {
    fs::create_dir_all(dest)?;
    let mut copied = 0usize;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            continue;
        }
        let from = entry.path();
        let to = dest.join(entry.file_name());
        if file_type.is_dir() {
            copied += copy_dir_recursive(&from, &to)?;
        } else if file_type.is_file() && !to.exists() {
            copy_file_atomic(&from, &to)?;
            copied += 1;
        }
    }
    Ok(copied)
}

/// Writes the idempotency marker atomically inside `data_dir`.
fn write_marker(data_dir: &Path, name: &str) {
    let marker = data_dir.join(name);
    if let Err(err) = write_file_atomic(
        &marker,
        b"1\n",
        &AtomicWriteOptions {
            mode: None,
            backup: false,
        },
    ) {
        tracing::warn!(path = %marker.display(), error = %err, "failed to write v3 migration marker");
    }
}

/// Unwraps legacy v3 `settings.json` (`{ "clientId": ..., "renderer": { ... } }`) into the flat
/// v4 `RendererState` JSON object and writes it atomically to `dest`.
fn migrate_settings_file(src: &Path, dest: &Path) -> Result<bool, String> {
    let raw = fs::read(src).map_err(|err| format!("failed to read legacy settings.json: {err}"))?;
    let mut parsed: Value = serde_json::from_slice(&raw)
        .map_err(|err| format!("failed to parse legacy settings.json: {err}"))?;
    let target = match parsed.as_object_mut() {
        Some(obj) => match obj.remove("renderer") {
            Some(renderer @ Value::Object(_)) => renderer,
            _ => parsed,
        },
        None => return Err("legacy settings.json is not a JSON object".to_string()),
    };
    let encoded = serde_json::to_vec_pretty(&target)
        .map_err(|err| format!("failed to serialize migrated settings.json: {err}"))?;
    write_file_atomic(
        dest,
        &encoded,
        &AtomicWriteOptions {
            mode: None,
            backup: false,
        },
    )
    .map_err(|err| format!("failed to write migrated settings.json: {err}"))?;
    Ok(true)
}

/// Performs a one-time, non-destructive copy of legacy Electron v3 user data files into
/// `new_data_dir`.
///
/// Must be called before `UniPlayerRuntime::new` so JSON stores load migrated state on first boot.
pub fn migrate_v3_files(legacy_dir: &Path, new_data_dir: &Path) {
    let marker = new_data_dir.join(FILES_MARKER);
    if marker.exists() || !legacy_dir.is_dir() || same_path(legacy_dir, new_data_dir) {
        return;
    }

    if let Err(err) = fs::create_dir_all(new_data_dir) {
        tracing::warn!(
            path = %new_data_dir.display(),
            error = %err,
            "failed to create v4 data directory before v3 migration"
        );
        return;
    }

    let mut migrated_items = 0usize;

    let legacy_settings = legacy_dir.join("settings.json");
    let new_settings = new_data_dir.join("settings.json");
    if !new_settings.exists() && legacy_settings.is_file() {
        match migrate_settings_file(&legacy_settings, &new_settings) {
            Ok(true) => migrated_items += 1,
            Ok(false) => {}
            Err(err) => tracing::warn!(error = %err, "skipped migrating v3 settings.json"),
        }
    }

    let legacy_history = legacy_dir.join("local-history.json");
    let new_history = new_data_dir.join("history.json");
    if !new_history.exists() && legacy_history.is_file() {
        match copy_file_atomic(&legacy_history, &new_history) {
            Ok(()) => migrated_items += 1,
            Err(err) => {
                tracing::warn!(error = %err, "failed to migrate v3 local-history.json to history.json");
            }
        }
    }

    for filename in MIGRATED_JSON_FILES {
        let src = legacy_dir.join(filename);
        let dest = new_data_dir.join(filename);
        if !dest.exists() && src.is_file() {
            match copy_file_atomic(&src, &dest) {
                Ok(()) => migrated_items += 1,
                Err(err) => {
                    tracing::warn!(file = filename, error = %err, "failed to migrate v3 JSON file");
                }
            }
        }
    }

    for dir_name in MIGRATED_DIRS {
        let src = legacy_dir.join(dir_name);
        let dest = new_data_dir.join(dir_name);
        if src.is_dir() && is_dir_missing_or_empty(&dest) {
            match copy_dir_recursive(&src, &dest) {
                Ok(count) => migrated_items += count,
                Err(err) => {
                    tracing::warn!(dir = dir_name, error = %err, "failed to migrate v3 asset directory");
                }
            }
        }
    }

    write_marker(new_data_dir, FILES_MARKER);
    tracing::info!(
        legacy_dir = %legacy_dir.display(),
        migrated_items,
        "completed one-time v3 file migration"
    );
}

/// Reads `secrets.bin` (falling back to `secrets.bin.bak`) as a JSON object map.
fn load_legacy_secrets_map(legacy_dir: &Path) -> Result<Option<Map<String, Value>>, String> {
    let primary = legacy_dir.join("secrets.bin");
    let backup = legacy_dir.join("secrets.bin.bak");
    for candidate in [&primary, &backup] {
        match fs::read(candidate) {
            Ok(bytes) => {
                if let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(&bytes) {
                    return Ok(Some(map));
                }
            }
            Err(err) if err.kind() == ErrorKind::NotFound => continue,
            Err(err) => {
                tracing::warn!(path = %candidate.display(), error = %err, "failed to read legacy secrets file");
            }
        }
    }
    if primary.exists() || backup.exists() {
        return Err("legacy secrets.bin and secrets.bin.bak could not be parsed".to_string());
    }
    Ok(None)
}

/// Collects the primary ciphertext and any `<key>~old` backup entries for `key`.
fn secret_candidates(map: &Map<String, Value>, key: &str) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(primary) = map.get(key).and_then(Value::as_str) {
        if !primary.is_empty() {
            out.push(primary.to_string());
        }
    }
    let old_key = format!("{key}~old");
    if let Some(entries) = map.get(&old_key).and_then(Value::as_array) {
        for entry in entries {
            if let Some(s) = entry.as_str() {
                if !s.is_empty() && !out.iter().any(|existing| existing == s) {
                    out.push(s.to_string());
                }
            }
        }
    }
    out
}

/// Derives a 16-byte Chromium OSCrypt AES-128 key via PBKDF2-HMAC-SHA1.
#[cfg_attr(target_os = "windows", allow(dead_code))]
pub(crate) fn derive_oscrypt_key(password: &[u8], iterations: NonZeroU32) -> Zeroizing<[u8; 16]> {
    let mut key = Zeroizing::new([0u8; 16]);
    ring::pbkdf2::derive(
        ring::pbkdf2::PBKDF2_HMAC_SHA1,
        iterations,
        OSCRYPT_SALT,
        password,
        &mut *key,
    );
    key
}

/// Decrypts an AES-128-CBC ciphertext and validates/strips PKCS#7 padding.
#[cfg_attr(target_os = "windows", allow(dead_code))]
pub(crate) fn decrypt_aes128_cbc_pkcs7(
    key: &[u8; 16],
    iv: &[u8; 16],
    ciphertext: &[u8],
) -> Option<Zeroizing<Vec<u8>>> {
    if ciphertext.is_empty() || ciphertext.len() % 16 != 0 {
        return None;
    }
    let cipher = Aes128::new_from_slice(key).ok()?;
    let mut out = Zeroizing::new(Vec::with_capacity(ciphertext.len()));
    let mut prev = *iv;
    for chunk in ciphertext.chunks_exact(16) {
        let mut ct_block = [0u8; 16];
        ct_block.copy_from_slice(chunk);
        let mut block = ct_block.into();
        cipher.decrypt_block(&mut block);
        let decrypted = block.as_slice();
        for i in 0..16 {
            out.push(decrypted[i] ^ prev[i]);
        }
        prev = ct_block;
    }
    let pad = *out.last()? as usize;
    if pad == 0 || pad > 16 || pad > out.len() {
        return None;
    }
    let start = out.len() - pad;
    if out[start..].iter().any(|&b| b as usize != pad) {
        return None;
    }
    out.truncate(start);
    Some(out)
}

/// Decrypts a Windows Chromium OSCrypt `v10`/`v11` AES-256-GCM envelope.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn decrypt_v10_aes256_gcm(
    key: &[u8; 32],
    ciphertext: &[u8],
) -> Option<Zeroizing<Vec<u8>>> {
    if ciphertext.len() <= V10_PREFIX_LEN + V10_GCM_NONCE_LEN + V10_GCM_TAG_LEN {
        return None;
    }
    if !(ciphertext.starts_with(b"v10") || ciphertext.starts_with(b"v11")) {
        return None;
    }
    let nonce = Nonce::from_slice(&ciphertext[V10_PREFIX_LEN..V10_PREFIX_LEN + V10_GCM_NONCE_LEN]);
    let body = &ciphertext[V10_PREFIX_LEN + V10_GCM_NONCE_LEN..];
    let cipher = Aes256Gcm::new_from_slice(key).ok()?;
    cipher.decrypt(nonce, body).ok().map(Zeroizing::new)
}

/// Per-migration decryption context that caches OS-derived keys across secret entries.
struct DecryptContext {
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    legacy_dir: PathBuf,
    #[cfg(target_os = "windows")]
    win_aes_key: Option<Option<Zeroizing<[u8; 32]>>>,
    #[cfg(target_os = "macos")]
    mac_v10_key: Option<Option<Zeroizing<[u8; 16]>>>,
    #[cfg(target_os = "linux")]
    linux_v11_key: Option<Option<Zeroizing<[u8; 16]>>>,
}

impl DecryptContext {
    fn new(legacy_dir: &Path) -> Self {
        Self {
            legacy_dir: legacy_dir.to_path_buf(),
            #[cfg(target_os = "windows")]
            win_aes_key: None,
            #[cfg(target_os = "macos")]
            mac_v10_key: None,
            #[cfg(target_os = "linux")]
            linux_v11_key: None,
        }
    }

    fn decrypt(&mut self, ciphertext: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
        #[cfg(target_os = "windows")]
        {
            self.decrypt_windows(ciphertext)
        }
        #[cfg(target_os = "macos")]
        {
            self.decrypt_macos(ciphertext)
        }
        #[cfg(target_os = "linux")]
        {
            self.decrypt_linux(ciphertext)
        }
        #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
        {
            let _ = ciphertext;
            None
        }
    }

    #[cfg(target_os = "windows")]
    fn load_windows_aes_key(&mut self) -> Option<&[u8; 32]> {
        if self.win_aes_key.is_none() {
            let loaded = (|| -> Option<Zeroizing<[u8; 32]>> {
                let raw = fs::read(self.legacy_dir.join("Local State")).ok()?;
                let val: Value = serde_json::from_slice(&raw).ok()?;
                let encoded = val.get("os_crypt")?.get("encrypted_key")?.as_str()?;
                let decoded = B64.decode(encoded.trim()).ok()?;
                let dpapi_blob = decoded.strip_prefix(b"DPAPI")?;
                let key_bytes = dpapi_unprotect(dpapi_blob)?;
                if key_bytes.len() != 32 {
                    return None;
                }
                let mut key = Zeroizing::new([0u8; 32]);
                key.copy_from_slice(&key_bytes);
                Some(key)
            })();
            self.win_aes_key = Some(loaded);
        }
        self.win_aes_key
            .as_ref()
            .and_then(Option::as_ref)
            .map(|k| &**k)
    }

    #[cfg(target_os = "windows")]
    fn decrypt_windows(&mut self, ciphertext: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
        if ciphertext.starts_with(b"v10") || ciphertext.starts_with(b"v11") {
            let key = *self.load_windows_aes_key()?;
            return decrypt_v10_aes256_gcm(&key, ciphertext);
        }
        dpapi_unprotect(ciphertext)
    }

    #[cfg(target_os = "macos")]
    fn load_macos_v10_key(&mut self) -> Option<&[u8; 16]> {
        if self.mac_v10_key.is_none() {
            let loaded = (|| -> Option<Zeroizing<[u8; 16]>> {
                let entry = keyring::Entry::new("UniPlayer Safe Storage", "UniPlayer").ok()?;
                let password = Zeroizing::new(entry.get_password().ok()?);
                let iterations = NonZeroU32::new(MACOS_OSCRYPT_ITERATIONS)?;
                Some(derive_oscrypt_key(password.as_bytes(), iterations))
            })();
            self.mac_v10_key = Some(loaded);
        }
        self.mac_v10_key
            .as_ref()
            .and_then(Option::as_ref)
            .map(|k| &**k)
    }

    #[cfg(target_os = "macos")]
    fn decrypt_macos(&mut self, ciphertext: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
        let body = ciphertext.strip_prefix(b"v10")?;
        let key = *self.load_macos_v10_key()?;
        decrypt_aes128_cbc_pkcs7(&key, &OSCRYPT_CBC_IV, body)
    }

    #[cfg(target_os = "linux")]
    fn load_linux_v11_key(&mut self) -> Option<&[u8; 16]> {
        if self.linux_v11_key.is_none() {
            let iterations = NonZeroU32::new(LINUX_OSCRYPT_ITERATIONS)?;
            // Chromium/Electron's libsecret KeyStorage stores the Safe Storage password under
            // the `application` attribute (schema `chrome_libsecret_os_crypt_password_v2`),
            // which does not carry keyring's `service`/`username` attributes. Query via
            // `secret-tool` first, then fall back to `keyring::Entry`.
            let from_secret_tool = ["UniPlayer", "UniPlayer Safe Storage", "chromium", "chrome"]
                .into_iter()
                .find_map(|app| {
                    let output = std::process::Command::new("secret-tool")
                        .args(["lookup", "application", app])
                        .stdin(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .output()
                        .ok()?;
                    if !output.status.success() {
                        return None;
                    }
                    let text = std::str::from_utf8(&output.stdout)
                        .ok()?
                        .trim_end_matches(['\r', '\n']);
                    if text.is_empty() {
                        return None;
                    }
                    let password = Zeroizing::new(text.to_string());
                    Some(derive_oscrypt_key(password.as_bytes(), iterations))
                });

            let loaded = from_secret_tool.or_else(|| {
                [
                    ("UniPlayer Safe Storage", "UniPlayer"),
                    ("Chrome Safe Storage", "Chrome"),
                ]
                .into_iter()
                .find_map(|(service, user)| {
                    let entry = keyring::Entry::new(service, user).ok()?;
                    let password = Zeroizing::new(entry.get_password().ok()?);
                    Some(derive_oscrypt_key(password.as_bytes(), iterations))
                })
            });
            self.linux_v11_key = Some(loaded);
        }
        self.linux_v11_key
            .as_ref()
            .and_then(Option::as_ref)
            .map(|k| &**k)
    }

    #[cfg(target_os = "linux")]
    fn decrypt_linux(&mut self, ciphertext: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
        if let Some(body) = ciphertext.strip_prefix(b"v10") {
            let iterations = NonZeroU32::new(LINUX_OSCRYPT_ITERATIONS)?;
            let key = derive_oscrypt_key(b"peanuts", iterations);
            return decrypt_aes128_cbc_pkcs7(&key, &OSCRYPT_CBC_IV, body);
        }
        if let Some(body) = ciphertext.strip_prefix(b"v11") {
            let key = *self.load_linux_v11_key()?;
            return decrypt_aes128_cbc_pkcs7(&key, &OSCRYPT_CBC_IV, body);
        }
        // Linux `basic_text` fallback stores raw UTF-8 bytes directly inside safeStorage.
        if let Ok(text) = std::str::from_utf8(ciphertext) {
            if !text.is_empty() && !text.chars().any(char::is_control) {
                return Some(Zeroizing::new(ciphertext.to_vec()));
            }
        }
        None
    }
}

/// Unprotects a Windows DPAPI blob via PowerShell `ProtectedData::Unprotect` without `unsafe`.
///
/// Ciphertext is passed over stdin as base64 rather than through command-line arguments so it
/// never appears in process listings.
#[cfg(target_os = "windows")]
fn dpapi_unprotect(bytes: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    use std::io::Write as _;
    use std::os::windows::process::CommandExt as _;
    use std::process::{Command, Stdio};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const PS_SCRIPT: &str = "\
$ErrorActionPreference='Stop'; \
Add-Type -AssemblyName System.Security; \
$b=[Convert]::FromBase64String([Console]::In.ReadToEnd().Trim()); \
$o=[System.Security.Cryptography.ProtectedData]::Unprotect($b,$null,[System.Security.Cryptography.DataProtectionScope]::CurrentUser); \
[Convert]::ToBase64String($o)";

    let encoded = B64.encode(bytes);
    let mut child = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", PS_SCRIPT])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .ok()?;

    if let Some(mut stdin) = child.stdin.take() {
        if stdin.write_all(encoded.as_bytes()).is_err() {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
    }

    let output = child.wait_with_output().ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = std::str::from_utf8(&output.stdout).ok()?.trim();
    B64.decode(stdout).ok().map(Zeroizing::new)
}

/// Performs a one-time migration of encrypted secrets from legacy Electron v3 `secrets.bin`
/// into the v4 [`SecretVault`].
///
/// Existing non-empty entries in `vault` are never overwritten. Must run before
/// `auth.restore()`, `refresh_social_credentials()`, and background sync startup.
pub async fn migrate_v3_secrets(legacy_dir: &Path, new_data_dir: &Path, vault: &dyn SecretVault) {
    let marker = new_data_dir.join(SECRETS_MARKER);
    if marker.exists() || !legacy_dir.is_dir() || same_path(legacy_dir, new_data_dir) {
        return;
    }

    let map = match load_legacy_secrets_map(legacy_dir) {
        Ok(Some(map)) => map,
        Ok(None) => {
            write_marker(new_data_dir, SECRETS_MARKER);
            return;
        }
        Err(err) => {
            tracing::warn!(error = %err, "failed to load legacy v3 secrets file");
            write_marker(new_data_dir, SECRETS_MARKER);
            return;
        }
    };

    let mut pending: Vec<(&'static str, Vec<String>)> = Vec::new();
    for &key in MIGRATED_SECRET_KEYS {
        match vault.get(key).await {
            Ok(Some(existing)) if !existing.is_empty() => continue,
            Ok(_) => {}
            Err(err) => {
                tracing::warn!(key, error = %err, "failed to check existing v4 secret before migration");
                continue;
            }
        }
        let candidates = secret_candidates(&map, key);
        if !candidates.is_empty() {
            pending.push((key, candidates));
        }
    }

    if pending.is_empty() {
        write_marker(new_data_dir, SECRETS_MARKER);
        return;
    }

    let total_keys = pending.len();
    let legacy_owned = legacy_dir.to_path_buf();
    let decrypted = tokio::task::spawn_blocking(move || {
        let mut ctx = DecryptContext::new(&legacy_owned);
        let mut results: Vec<(&'static str, Zeroizing<String>)> = Vec::new();
        for (key, candidates) in pending {
            for encoded in candidates {
                let Ok(raw) = B64.decode(encoded.trim()) else {
                    continue;
                };
                let Some(plain_bytes) = ctx.decrypt(&raw) else {
                    continue;
                };
                let Ok(plain_str) = String::from_utf8(plain_bytes.to_vec()) else {
                    continue;
                };
                if !plain_str.is_empty() {
                    results.push((key, Zeroizing::new(plain_str)));
                    break;
                }
            }
        }
        results
    })
    .await
    .unwrap_or_else(|err| {
        tracing::warn!(error = %err, "v3 secret migration worker task failed");
        Vec::new()
    });

    let mut migrated_count = 0usize;
    for (key, value) in decrypted {
        match vault.set(key, &value).await {
            Ok(()) => migrated_count += 1,
            Err(err) => tracing::warn!(key, error = %err, "failed to persist migrated v3 secret"),
        }
    }

    if migrated_count == 0 {
        tracing::warn!(
            attempted_keys = total_keys,
            "legacy v3 secrets.bin was present but no keys could be decrypted"
        );
    } else {
        tracing::info!(
            migrated_keys = migrated_count,
            attempted_keys = total_keys,
            "completed one-time v3 secret migration"
        );
    }

    write_marker(new_data_dir, SECRETS_MARKER);
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    use std::time::{SystemTime, UNIX_EPOCH};

    use aes::cipher::BlockEncrypt;

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "uniplayer-migration-test-{label}-{}-{nanos}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn encrypt_aes128_cbc_pkcs7(key: &[u8; 16], iv: &[u8; 16], plaintext: &[u8]) -> Vec<u8> {
        let cipher = Aes128::new_from_slice(key).expect("valid key");
        let pad_len = 16 - (plaintext.len() % 16);
        let mut padded = plaintext.to_vec();
        padded.resize(plaintext.len() + pad_len, pad_len as u8);

        let mut out = Vec::with_capacity(padded.len());
        let mut prev = *iv;
        for chunk in padded.chunks_exact(16) {
            let mut xored = [0u8; 16];
            for i in 0..16 {
                xored[i] = chunk[i] ^ prev[i];
            }
            let mut block = xored.into();
            cipher.encrypt_block(&mut block);
            prev.copy_from_slice(block.as_slice());
            out.extend_from_slice(&prev);
        }
        out
    }

    #[test]
    fn migrate_v3_files_unwraps_settings_renames_history_copies_assets_and_is_idempotent() {
        let root = temp_dir("files");
        let legacy = root.join("UniPlayer");
        let new_dir = root.join("com.younici.uniplayer");
        fs::create_dir_all(legacy.join("backgrounds")).expect("create legacy backgrounds");
        fs::create_dir_all(legacy.join("local-covers")).expect("create legacy covers");
        fs::create_dir_all(&new_dir).expect("create new dir");

        let legacy_settings = serde_json::json!({
            "clientId": "legacy-client-id",
            "renderer": {
                "theme": "obsidian",
                "volume": 0.75
            }
        });
        fs::write(
            legacy.join("settings.json"),
            serde_json::to_vec(&legacy_settings).expect("encode settings"),
        )
        .expect("write legacy settings");
        fs::write(legacy.join("local-history.json"), b"{\"tracks\":[1]}").expect("write history");
        fs::write(legacy.join("local-likes.json"), b"{\"tracks\":[2]}").expect("write likes");
        fs::write(legacy.join("backgrounds/wall.jpg"), b"bg-bytes").expect("write bg");
        fs::write(legacy.join("local-covers/c1.jpg"), b"cover-bytes").expect("write cover");
        // Existing v4 file must never be overwritten.
        fs::write(new_dir.join("follows.json"), b"{\"existing\":true}").expect("write follows");
        fs::write(legacy.join("follows.json"), b"{\"existing\":false}").expect("write v3 follows");

        migrate_v3_files(&legacy, &new_dir);

        let migrated_settings: Value = serde_json::from_slice(
            &fs::read(new_dir.join("settings.json")).expect("read settings"),
        )
        .expect("parse settings");
        assert_eq!(
            migrated_settings,
            serde_json::json!({ "theme": "obsidian", "volume": 0.75 })
        );
        assert_eq!(
            fs::read_to_string(new_dir.join("history.json")).expect("read history"),
            "{\"tracks\":[1]}"
        );
        assert_eq!(
            fs::read_to_string(new_dir.join("local-likes.json")).expect("read likes"),
            "{\"tracks\":[2]}"
        );
        assert_eq!(
            fs::read_to_string(new_dir.join("follows.json")).expect("read follows"),
            "{\"existing\":true}"
        );
        assert_eq!(
            fs::read(new_dir.join("backgrounds/wall.jpg")).expect("read bg"),
            b"bg-bytes"
        );
        assert_eq!(
            fs::read(new_dir.join("local-covers/c1.jpg")).expect("read cover"),
            b"cover-bytes"
        );
        assert!(new_dir.join(FILES_MARKER).exists());

        // Legacy data remains intact.
        assert!(legacy.join("settings.json").exists());
        assert!(legacy.join("local-history.json").exists());

        // Second run is a no-op because the marker exists.
        fs::write(legacy.join("local-playlists.json"), b"{\"items\":[9]}")
            .expect("write late playlist");
        migrate_v3_files(&legacy, &new_dir);
        assert!(!new_dir.join("local-playlists.json").exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn decrypt_aes128_cbc_pkcs7_round_trips_chromium_v10_oscrypt() {
        let iterations = NonZeroU32::new(1003).expect("non-zero");
        let key = derive_oscrypt_key(b"test-safe-storage-password", iterations);
        let plaintext = b"oauth-token-12345-super-secret";
        let ciphertext = encrypt_aes128_cbc_pkcs7(&key, &OSCRYPT_CBC_IV, plaintext);

        let decrypted =
            decrypt_aes128_cbc_pkcs7(&key, &OSCRYPT_CBC_IV, &ciphertext).expect("decrypt ok");
        assert_eq!(decrypted.as_slice(), plaintext);

        // Corrupt padding must be rejected cleanly.
        let mut tampered = ciphertext;
        if let Some(last) = tampered.last_mut() {
            *last ^= 0x01;
        }
        assert!(decrypt_aes128_cbc_pkcs7(&key, &OSCRYPT_CBC_IV, &tampered).is_none());
    }

    #[test]
    fn decrypt_v10_aes256_gcm_round_trips_windows_oscrypt() {
        let key = [0x42u8; 32];
        let nonce_bytes = [0x11u8; V10_GCM_NONCE_LEN];
        let plaintext = b"session-token-win-oscrypt";
        let cipher = Aes256Gcm::new_from_slice(&key).expect("valid key");
        let ct = cipher
            .encrypt(Nonce::from_slice(&nonce_bytes), plaintext.as_slice())
            .expect("encrypt ok");

        let mut blob = Vec::with_capacity(V10_PREFIX_LEN + V10_GCM_NONCE_LEN + ct.len());
        blob.extend_from_slice(b"v10");
        blob.extend_from_slice(&nonce_bytes);
        blob.extend_from_slice(&ct);

        let decrypted = decrypt_v10_aes256_gcm(&key, &blob).expect("decrypt ok");
        assert_eq!(decrypted.as_slice(), plaintext);

        // Wrong key or wrong prefix fails cleanly.
        assert!(decrypt_v10_aes256_gcm(&[0x99u8; 32], &blob).is_none());
        blob[0] = b'x';
        assert!(decrypt_v10_aes256_gcm(&key, &blob).is_none());
    }
}
