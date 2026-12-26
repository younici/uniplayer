//! Atomic file writes (temp + fsync + rename), backups, and corrupt-file quarantine.

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::error::StoreError;

const RENAME_ATTEMPTS: u32 = 5;
const RENAME_BASE_DELAY_MS: u64 = 15;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Options controlling atomic file replacement and backup creation.
#[derive(Debug, Clone, Copy, Default)]
pub struct AtomicWriteOptions {
    /// File mode applied on creation and, on Unix platforms, enforced before rename.
    pub mode: Option<u32>,
    /// When true, preserves the existing file at `<path>.bak` before replacing it.
    pub backup: bool,
}

/// Appends `suffix` directly to a path without altering its existing extension.
pub(crate) fn append_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

fn unix_time_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

fn unique_tmp_path(path: &Path) -> PathBuf {
    let pid = std::process::id();
    let ts = unix_time_millis();
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    append_suffix(path, &format!(".tmp-{pid}-{ts}-{seq}"))
}

fn is_retryable_rename_error(err: &std::io::Error) -> bool {
    if err.kind() == ErrorKind::PermissionDenied {
        return true;
    }
    #[cfg(windows)]
    if matches!(err.raw_os_error(), Some(5 | 32 | 33)) {
        return true;
    }
    #[cfg(unix)]
    if matches!(err.raw_os_error(), Some(1 | 13 | 16)) {
        return true;
    }
    false
}

fn open_temp_file(tmp: &Path, mode: Option<u32>) -> Result<fs::File, std::io::Error> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    if let Some(m) = mode {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(m);
    }
    #[cfg(not(unix))]
    let _ = mode;
    options.open(tmp)
}

fn apply_unix_mode(tmp: &Path, mode: Option<u32>) -> Result<(), std::io::Error> {
    #[cfg(unix)]
    if let Some(m) = mode {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(tmp, fs::Permissions::from_mode(m))?;
    }
    #[cfg(not(unix))]
    let _ = (tmp, mode);
    Ok(())
}

/// Writes `data` to a unique temp file next to `path`, syncs it, and enforces `mode` before rename.
pub(crate) fn write_temp_and_sync(
    path: &Path,
    data: &[u8],
    mode: Option<u32>,
) -> Result<PathBuf, StoreError> {
    let tmp = unique_tmp_path(path);
    let write_res = (|| -> Result<(), std::io::Error> {
        let mut file = open_temp_file(&tmp, mode)?;
        file.write_all(data)?;
        file.sync_all()?;
        drop(file);
        apply_unix_mode(&tmp, mode)?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(StoreError::io(&tmp, err));
    }

    Ok(tmp)
}

/// Retries `fs::rename` briefly for transient lock errors (antivirus, indexers, sharing violations).
pub(crate) fn rename_with_retry(src: &Path, dest: &Path) -> Result<(), StoreError> {
    for i in 0..RENAME_ATTEMPTS {
        match fs::rename(src, dest) {
            Ok(()) => return Ok(()),
            Err(err) if is_retryable_rename_error(&err) && i + 1 < RENAME_ATTEMPTS => {
                std::thread::sleep(Duration::from_millis(RENAME_BASE_DELAY_MS * (1_u64 << i)));
            }
            Err(err) => return Err(StoreError::io(dest, err)),
        }
    }
    Ok(())
}

async fn rename_with_retry_async<F>(
    src: &Path,
    dest: &Path,
    is_stale: &F,
) -> Result<bool, StoreError>
where
    F: Fn() -> bool + Send + Sync,
{
    for i in 0..RENAME_ATTEMPTS {
        if is_stale() {
            let _ = tokio::fs::remove_file(src).await;
            return Ok(false);
        }
        match tokio::fs::rename(src, dest).await {
            Ok(()) => return Ok(true),
            Err(err) if is_retryable_rename_error(&err) && i + 1 < RENAME_ATTEMPTS => {
                tokio::time::sleep(Duration::from_millis(RENAME_BASE_DELAY_MS * (1_u64 << i)))
                    .await;
            }
            Err(err) => return Err(StoreError::io(dest, err)),
        }
    }
    Ok(true)
}

/// Copies or atomically backs up `path` to `<path>.bak`, ignoring missing source files.
pub(crate) fn backup_existing(path: &Path, mode: Option<u32>) -> Result<(), StoreError> {
    let backup_path = append_suffix(path, ".bak");
    if let Some(m) = mode {
        match fs::read(path) {
            Ok(existing) => {
                // Write sensitive backups atomically with the target mode so they never briefly inherit a looser umask.
                write_file_atomic(
                    &backup_path,
                    &existing,
                    &AtomicWriteOptions {
                        mode: Some(m),
                        backup: false,
                    },
                )?;
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => return Err(StoreError::io(path, err)),
        }
    } else {
        match fs::copy(path, &backup_path) {
            Ok(_) => {}
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => return Err(StoreError::io(&backup_path, err)),
        }
    }
    Ok(())
}

/// Writes `data` to a unique temporary file beside `path`, calls `sync_all`, and atomically renames it over `path`.
///
/// # Errors
///
/// Returns [`StoreError::Io`] if creating parent directories, backing up, writing, syncing,
/// applying Unix permissions, or renaming fails. Any created temporary file is removed on failure.
pub fn write_file_atomic(
    path: &Path,
    data: &[u8],
    opts: &AtomicWriteOptions,
) -> Result<(), StoreError> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|err| StoreError::io(parent, err))?;
        }
    }

    if opts.backup {
        backup_existing(path, opts.mode)?;
    }

    let tmp = write_temp_and_sync(path, data, opts.mode)?;
    if let Err(err) = rename_with_retry(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

async fn write_single_atomic_async<F>(
    path: &Path,
    data: &[u8],
    mode: Option<u32>,
    is_stale: &F,
) -> Result<(), StoreError>
where
    F: Fn() -> bool + Send + Sync,
{
    if is_stale() {
        return Ok(());
    }

    let path_owned = path.to_path_buf();
    let data_owned = data.to_vec();
    let tmp =
        tokio::task::spawn_blocking(move || write_temp_and_sync(&path_owned, &data_owned, mode))
            .await??;

    if is_stale() {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Ok(());
    }

    if let Err(err) = rename_with_retry_async(&tmp, path, is_stale).await {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(err);
    }
    Ok(())
}

/// Asynchronously writes `data` atomically beside `path`, aborting without overwriting if `is_stale` returns true.
///
/// `is_stale` is checked before backing up, before writing the temporary file, and before final rename.
///
/// # Errors
///
/// Returns [`StoreError::Io`] on filesystem failures or [`StoreError::TaskJoin`] if the blocking write task fails.
pub async fn write_file_atomic_async<F>(
    path: &Path,
    data: &[u8],
    opts: &AtomicWriteOptions,
    is_stale: F,
) -> Result<(), StoreError>
where
    F: Fn() -> bool + Send + Sync,
{
    if is_stale() {
        return Ok(());
    }

    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|err| StoreError::io(parent, err))?;
        }
    }

    if is_stale() {
        return Ok(());
    }

    if opts.backup {
        let backup_path = append_suffix(path, ".bak");
        if let Some(mode) = opts.mode {
            match tokio::fs::read(path).await {
                Ok(existing) => {
                    if is_stale() {
                        return Ok(());
                    }
                    // Write sensitive backups atomically with the target mode so they never briefly inherit a looser umask.
                    write_single_atomic_async(&backup_path, &existing, Some(mode), &is_stale)
                        .await?;
                }
                Err(err) if err.kind() == ErrorKind::NotFound => {}
                Err(err) => return Err(StoreError::io(path, err)),
            }
        } else {
            match tokio::fs::copy(path, &backup_path).await {
                Ok(_) => {}
                Err(err) if err.kind() == ErrorKind::NotFound => {}
                Err(err) => return Err(StoreError::io(&backup_path, err)),
            }
        }
    }

    write_single_atomic_async(path, data, opts.mode, &is_stale).await
}

/// Moves a corrupt or unparseable file aside to `<path>.corrupt-<unix_ms>`.
///
/// Returns the quarantined destination path on success, or `None` if the rename fails.
pub fn quarantine_corrupt_file(path: &Path) -> Option<PathBuf> {
    let dest = append_suffix(path, &format!(".corrupt-{}", unix_time_millis()));
    match rename_with_retry(path, &dest) {
        Ok(()) => Some(dest),
        Err(_) => None,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use tempfile::tempdir;

    use super::*;

    #[tokio::test]
    async fn async_write_aborts_when_stale_without_touching_disk() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("stale.json");
        write_file_atomic_async(
            &path,
            br#"{"stale":true}"#,
            &AtomicWriteOptions {
                mode: None,
                backup: true,
            },
            || true,
        )
        .await
        .unwrap();

        assert!(!path.exists());
        assert!(fs::read_dir(dir.path()).unwrap().next().is_none());
    }

    #[tokio::test]
    async fn async_write_sets_mode_and_backup() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("secret.json");
        let opts = AtomicWriteOptions {
            mode: Some(0o600),
            backup: true,
        };

        write_file_atomic_async(&path, b"v1", &opts, || false)
            .await
            .unwrap();
        write_file_atomic_async(&path, b"v2", &opts, || false)
            .await
            .unwrap();

        assert_eq!(fs::read(&path).unwrap(), b"v2");
        let bak = append_suffix(&path, ".bak");
        assert_eq!(fs::read(&bak).unwrap(), b"v1");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
            assert_eq!(
                fs::metadata(&bak).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }
}
