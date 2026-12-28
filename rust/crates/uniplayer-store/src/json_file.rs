//! Debounced, atomically persisted JSON document with corrupt-file quarantine and backup recovery.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};
use tokio::task::AbortHandle;

use crate::atomic::{
    AtomicWriteOptions, append_suffix, backup_existing, quarantine_corrupt_file, rename_with_retry,
    write_file_atomic, write_temp_and_sync,
};
use crate::error::StoreError;

const DEFAULT_DEBOUNCE: Duration = Duration::from_millis(400);
const MAX_FLUSH_RETRIES: u32 = 5;

/// Callback invoked when [`JsonFile`] encounters a load recovery or persistence failure.
pub type ErrorCallback = Arc<dyn Fn(String) + Send + Sync>;

fn lock_unpoison<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

pub(crate) fn read_json_object(path: &Path) -> Result<Map<String, Value>, StoreError> {
    let bytes = fs::read(path).map_err(|err| StoreError::io(path, err))?;
    let value: Value = serde_json::from_slice(&bytes).map_err(|err| StoreError::json(path, err))?;
    match value {
        Value::Object(map) => Ok(map),
        _ => Err(StoreError::NotObject {
            path: path.to_path_buf(),
        }),
    }
}

fn overlay_object(base: &mut Map<String, Value>, overlay: Map<String, Value>) {
    for (key, value) in overlay {
        base.insert(key, value);
    }
}

fn load_with_recovery<T: Serialize + DeserializeOwned + Clone>(
    path: &Path,
    defaults: &T,
    on_error: &ErrorCallback,
) -> T {
    let default_map = match serde_json::to_value(defaults) {
        Ok(Value::Object(map)) => Some(map),
        Ok(_) | Err(_) => None,
    };

    let stored = match read_json_object(path) {
        Ok(map) => Some(map),
        Err(StoreError::Io { source, .. }) if source.kind() == ErrorKind::NotFound => None,
        Err(err) => {
            let quarantined = quarantine_corrupt_file(path);
            let moved = match &quarantined {
                Some(dest) => format!(" (moved to {})", dest.display()),
                None => " (could not quarantine)".to_string(),
            };
            let backup_path = append_suffix(path, ".bak");
            match read_json_object(&backup_path) {
                Ok(backup_map) => {
                    on_error(format!(
                        "JsonFile: corrupt file {}{}; recovered from backup {}",
                        path.display(),
                        moved,
                        backup_path.display()
                    ));
                    // Restore the primary file immediately so a subsequent startup without a write does not hit ENOENT.
                    if quarantined.is_some() {
                        match serde_json::to_vec(&backup_map) {
                            Ok(bytes) => {
                                if let Err(restore_err) =
                                    write_file_atomic(path, &bytes, &AtomicWriteOptions::default())
                                {
                                    on_error(format!(
                                        "JsonFile: could not restore {} from backup ({restore_err})",
                                        path.display()
                                    ));
                                }
                            }
                            Err(ser_err) => {
                                on_error(format!(
                                    "JsonFile: could not serialize backup for {} ({ser_err})",
                                    path.display()
                                ));
                            }
                        }
                    }
                    Some(backup_map)
                }
                Err(_) => {
                    on_error(format!(
                        "JsonFile: corrupt file {}{} ({err}); falling back to defaults",
                        path.display(),
                        moved
                    ));
                    None
                }
            }
        }
    };

    match (default_map, stored) {
        (Some(mut merged), Some(overlay)) => {
            overlay_object(&mut merged, overlay);
            match serde_json::from_value(Value::Object(merged)) {
                Ok(value) => value,
                Err(err) => {
                    on_error(format!(
                        "JsonFile: could not deserialize merged data from {} ({err}); falling back to defaults",
                        path.display()
                    ));
                    defaults.clone()
                }
            }
        }
        (None, Some(overlay)) => {
            serde_json::from_value(Value::Object(overlay)).unwrap_or_else(|_| defaults.clone())
        }
        (_, None) => defaults.clone(),
    }
}

struct State<T> {
    data: T,
    retries: u32,
    writing: bool,
    pending_write: bool,
    debounce_task: Option<AbortHandle>,
}

struct Inner<T> {
    path: PathBuf,
    delay: Duration,
    on_error: ErrorCallback,
    state: Mutex<State<T>>,
    /// Serializes backup+rename commits so a stale async write can never land after a newer sync flush.
    commit_lock: Mutex<()>,
    sync_gen: AtomicU64,
}

impl<T> Inner<T>
where
    T: Serialize + DeserializeOwned + Clone + Send + Sync + 'static,
{
    fn schedule_debounce(self: &Arc<Self>) {
        let delay = self.delay;
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };

        let inner = Arc::clone(self);
        let task = handle.spawn(async move {
            tokio::time::sleep(delay).await;
            inner.flush_async_from_timer().await;
        });

        let mut state = lock_unpoison(&self.state);
        if let Some(prev) = state.debounce_task.replace(task.abort_handle()) {
            prev.abort();
        }
    }

    async fn flush_async_from_timer(self: &Arc<Self>) {
        {
            let mut state = lock_unpoison(&self.state);
            state.debounce_task = None;
            if state.writing {
                state.pending_write = true;
                return;
            }
            state.writing = true;
        }

        loop {
            let (generation, snapshot) = {
                let mut state = lock_unpoison(&self.state);
                state.pending_write = false;
                let generation = self.sync_gen.load(Ordering::SeqCst);
                let snapshot = serde_json::to_vec(&state.data);
                (generation, snapshot)
            };

            let bytes = match snapshot {
                Ok(b) => b,
                Err(err) => {
                    let should_retry = {
                        let state = lock_unpoison(&self.state);
                        generation == self.sync_gen.load(Ordering::SeqCst) && !state.pending_write
                    };
                    if should_retry {
                        self.schedule_retry(&err.to_string(), generation);
                        break;
                    }
                    continue;
                }
            };

            let write_result = self.write_async_if_current(bytes, generation).await;
            match write_result {
                Ok(()) => {
                    if generation == self.sync_gen.load(Ordering::SeqCst) {
                        let mut state = lock_unpoison(&self.state);
                        state.retries = 0;
                    }
                }
                Err(err) => {
                    let should_retry = {
                        let state = lock_unpoison(&self.state);
                        generation == self.sync_gen.load(Ordering::SeqCst) && !state.pending_write
                    };
                    if should_retry {
                        self.schedule_retry(&err.to_string(), generation);
                        break;
                    }
                }
            }

            let mut state = lock_unpoison(&self.state);
            if !state.pending_write {
                state.writing = false;
                return;
            }
        }

        let mut state = lock_unpoison(&self.state);
        state.writing = false;
    }

    async fn write_async_if_current(
        self: &Arc<Self>,
        bytes: Vec<u8>,
        generation: u64,
    ) -> Result<(), StoreError> {
        if generation != self.sync_gen.load(Ordering::SeqCst) {
            return Ok(());
        }

        if let Some(parent) = self.path.parent() {
            if !parent.as_os_str().is_empty() {
                tokio::fs::create_dir_all(parent)
                    .await
                    .map_err(|err| StoreError::io(parent, err))?;
            }
        }

        if generation != self.sync_gen.load(Ordering::SeqCst) {
            return Ok(());
        }

        // Write and fsync the temp file outside commit_lock so slow disk flushes don't block sync flush().
        let path_for_tmp = self.path.clone();
        let tmp =
            tokio::task::spawn_blocking(move || write_temp_and_sync(&path_for_tmp, &bytes, None))
                .await??;

        let inner = Arc::clone(self);
        tokio::task::spawn_blocking(move || {
            let _guard = lock_unpoison(&inner.commit_lock);
            if generation != inner.sync_gen.load(Ordering::SeqCst) {
                let _ = fs::remove_file(&tmp);
                return Ok(());
            }
            if let Err(err) = backup_existing(&inner.path, None) {
                let _ = fs::remove_file(&tmp);
                return Err(err);
            }
            if generation != inner.sync_gen.load(Ordering::SeqCst) {
                let _ = fs::remove_file(&tmp);
                return Ok(());
            }
            if let Err(err) = rename_with_retry(&tmp, &inner.path) {
                let _ = fs::remove_file(&tmp);
                return Err(err);
            }
            Ok(())
        })
        .await?
    }

    fn schedule_retry(self: &Arc<Self>, reason: &str, generation: u64) {
        if generation != self.sync_gen.load(Ordering::SeqCst) {
            return;
        }

        let retry_info = {
            let mut state = lock_unpoison(&self.state);
            if let Some(prev) = state.debounce_task.take() {
                prev.abort();
            }
            if state.retries < MAX_FLUSH_RETRIES {
                let base_ms = u64::try_from(self.delay.as_millis())
                    .unwrap_or(u64::MAX)
                    .max(1_000);
                let backoff_ms = 30_000_u64.min(base_ms.saturating_mul(1_u64 << state.retries));
                state.retries += 1;
                Some((state.retries, backoff_ms))
            } else {
                None
            }
        };

        match retry_info {
            Some((attempt, backoff_ms)) => {
                (self.on_error)(format!(
                    "JsonFile: failed to write {} ({reason}); retrying in {backoff_ms}ms ({attempt}/{MAX_FLUSH_RETRIES})",
                    self.path.display()
                ));
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    let inner = Arc::clone(self);
                    let task = handle.spawn(async move {
                        tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                        if generation == inner.sync_gen.load(Ordering::SeqCst) {
                            inner.flush_async_from_timer().await;
                        }
                    });
                    let mut state = lock_unpoison(&self.state);
                    if generation == self.sync_gen.load(Ordering::SeqCst) {
                        if let Some(prev) = state.debounce_task.replace(task.abort_handle()) {
                            prev.abort();
                        }
                    } else {
                        task.abort();
                    }
                }
            }
            None => {
                (self.on_error)(format!(
                    "JsonFile: failed to write {} ({reason}); giving up after {MAX_FLUSH_RETRIES} retries",
                    self.path.display()
                ));
            }
        }
    }
}

/// A small JSON document on disk: read once with default merging, written atomically with backups, and debounced.
#[derive(Clone)]
pub struct JsonFile<T> {
    inner: Arc<Inner<T>>,
}

impl<T> JsonFile<T>
where
    T: Serialize + DeserializeOwned + Clone + Send + Sync + 'static,
{
    /// Opens or initializes a JSON document at `path` using the default 400ms debounce and `tracing` error logging.
    pub fn new(path: impl Into<PathBuf>, defaults: T) -> Self {
        let on_error: ErrorCallback = Arc::new(|msg| tracing::warn!("{msg}"));
        Self::with_options(path, defaults, DEFAULT_DEBOUNCE, move |msg| on_error(msg))
    }

    /// Opens or initializes a JSON document with a custom debounce duration and error callback.
    pub fn with_options<E>(
        path: impl Into<PathBuf>,
        defaults: T,
        debounce: Duration,
        on_error: E,
    ) -> Self
    where
        E: Fn(String) + Send + Sync + 'static,
    {
        let path = path.into();
        let on_error: ErrorCallback = Arc::new(on_error);
        let data = load_with_recovery(&path, &defaults, &on_error);
        Self {
            inner: Arc::new(Inner {
                path,
                delay: debounce,
                on_error,
                state: Mutex::new(State {
                    data,
                    retries: 0,
                    writing: false,
                    pending_write: false,
                    debounce_task: None,
                }),
                commit_lock: Mutex::new(()),
                sync_gen: AtomicU64::new(0),
            }),
        }
    }

    /// Returns a cloned snapshot of the current in-memory document.
    pub fn get(&self) -> T {
        lock_unpoison(&self.inner.state).data.clone()
    }

    /// Reads a small part of the current document without cloning a potentially large index.
    /// The callback runs under the document lock and must not re-enter the file.
    pub fn read<R>(&self, f: impl FnOnce(&T) -> R) -> R {
        f(&lock_unpoison(&self.inner.state).data)
    }

    /// Returns the filesystem path backing this document.
    pub fn path(&self) -> &Path {
        &self.inner.path
    }

    /// Mutates the in-memory document with `f` and schedules a debounced asynchronous flush.
    pub fn update<F>(&self, f: F)
    where
        F: FnOnce(&mut T),
    {
        {
            let mut state = lock_unpoison(&self.inner.state);
            f(&mut state.data);
            state.retries = 0;
        }
        self.inner.schedule_debounce();
    }

    /// Overlays the fields of a JSON object `patch` onto the current document and schedules a debounced flush.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::NotObject`] if `patch` is not a JSON object, or [`StoreError::Serialize`]
    /// if the merged object cannot be deserialized back into `T`.
    pub fn patch_value(&self, patch: Value) -> Result<(), StoreError> {
        let Value::Object(patch_map) = patch else {
            return Err(StoreError::NotObject {
                path: self.inner.path.clone(),
            });
        };

        {
            let mut state = lock_unpoison(&self.inner.state);
            let mut current = match serde_json::to_value(&state.data)? {
                Value::Object(map) => map,
                _ => {
                    return Err(StoreError::NotObject {
                        path: self.inner.path.clone(),
                    });
                }
            };
            overlay_object(&mut current, patch_map);
            let next: T = serde_json::from_value(Value::Object(current))?;
            state.data = next;
            state.retries = 0;
        }
        self.inner.schedule_debounce();
        Ok(())
    }

    /// Cancels any pending debounced write, supersedes in-flight async writes, and writes atomically now.
    ///
    /// Never panics on write failure; failures are reported through the error callback and scheduled for backoff retry.
    pub fn flush(&self) {
        let generation = self.inner.sync_gen.fetch_add(1, Ordering::SeqCst) + 1;
        let snapshot = {
            let mut state = lock_unpoison(&self.inner.state);
            if let Some(prev) = state.debounce_task.take() {
                prev.abort();
            }
            state.pending_write = false;
            serde_json::to_vec(&state.data)
        };

        let bytes = match snapshot {
            Ok(b) => b,
            Err(err) => {
                self.inner.schedule_retry(&err.to_string(), generation);
                return;
            }
        };

        let result = {
            let _guard = lock_unpoison(&self.inner.commit_lock);
            write_file_atomic(
                &self.inner.path,
                &bytes,
                &AtomicWriteOptions {
                    mode: None,
                    backup: true,
                },
            )
        };

        match result {
            Ok(()) => {
                let mut state = lock_unpoison(&self.inner.state);
                if generation == self.inner.sync_gen.load(Ordering::SeqCst) {
                    state.retries = 0;
                }
            }
            Err(err) => {
                self.inner.schedule_retry(&err.to_string(), generation);
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::time::Instant;

    use serde::{Deserialize, Serialize};
    use tempfile::tempdir;

    use super::*;

    fn dir_names(dir: &Path) -> Vec<String> {
        fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect()
    }

    fn record_errors() -> (
        Arc<Mutex<Vec<String>>>,
        impl Fn(String) + Send + Sync + 'static,
    ) {
        let log: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let cloned = Arc::clone(&log);
        (log, move |msg| {
            cloned.lock().unwrap().push(msg);
        })
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    struct Settings {
        theme: String,
        count: u32,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    struct LikesDoc {
        liked: Vec<u32>,
        label: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    struct OkDoc {
        ok: bool,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    struct PlaylistsDoc {
        lists: Vec<String>,
        version: u32,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    struct StateDoc {
        count: u32,
        name: String,
    }

    #[test]
    fn missing_file_starts_from_defaults_without_corrupt_files() {
        let dir = tempdir().unwrap();
        let file_path = dir.path().join("settings.json");
        let (errors, on_error) = record_errors();
        let defaults = Settings {
            theme: "dark".to_string(),
            count: 0,
        };
        let store = JsonFile::with_options(
            &file_path,
            defaults.clone(),
            Duration::from_millis(50),
            on_error,
        );

        assert_eq!(store.get(), defaults);
        assert!(errors.lock().unwrap().is_empty());
        assert!(dir_names(dir.path()).is_empty());
    }

    #[test]
    fn corrupt_json_is_quarantined_and_falls_back_to_defaults() {
        let dir = tempdir().unwrap();
        let file_path = dir.path().join("likes.json");
        let corrupt = r#"{"liked":[1,2,3"#;
        fs::write(&file_path, corrupt).unwrap();
        let (errors, on_error) = record_errors();
        let defaults = LikesDoc {
            liked: Vec::new(),
            label: "default".to_string(),
        };

        let store = JsonFile::with_options(
            &file_path,
            defaults.clone(),
            Duration::from_millis(50),
            on_error,
        );

        assert_eq!(store.get(), defaults);
        let files = dir_names(dir.path());
        let corrupt_files: Vec<_> = files
            .iter()
            .filter(|f| f.starts_with("likes.json.corrupt-"))
            .collect();
        assert_eq!(corrupt_files.len(), 1);
        assert_eq!(
            fs::read_to_string(dir.path().join(corrupt_files[0])).unwrap(),
            corrupt
        );
        assert!(!files.contains(&"likes.json".to_string()));
        assert_eq!(errors.lock().unwrap().len(), 1);
    }

    #[test]
    fn non_object_json_is_quarantined_and_falls_back_to_defaults() {
        for raw in ["null", "[1,2,3]", "\"hello\""] {
            let dir = tempdir().unwrap();
            let file_path = dir.path().join("doc.json");
            fs::write(&file_path, raw).unwrap();
            let (errors, on_error) = record_errors();
            let defaults = OkDoc { ok: true };

            let store = JsonFile::with_options(
                &file_path,
                defaults.clone(),
                Duration::from_millis(50),
                on_error,
            );

            assert_eq!(store.get(), defaults);
            let files = dir_names(dir.path());
            let corrupt_files: Vec<_> = files
                .iter()
                .filter(|f| f.starts_with("doc.json.corrupt-"))
                .collect();
            assert_eq!(corrupt_files.len(), 1);
            assert_eq!(
                fs::read_to_string(dir.path().join(corrupt_files[0])).unwrap(),
                raw
            );
            assert_eq!(errors.lock().unwrap().len(), 1);
        }
    }

    #[test]
    fn corrupt_primary_with_valid_bak_recovers_and_restores_primary() {
        let dir = tempdir().unwrap();
        let file_path = dir.path().join("playlists.json");
        let corrupt = "{not valid json";
        fs::write(&file_path, corrupt).unwrap();
        fs::write(
            append_suffix(&file_path, ".bak"),
            serde_json::json!({ "lists": ["Chill", "Focus"] }).to_string(),
        )
        .unwrap();

        let (errors, on_error) = record_errors();
        let defaults = PlaylistsDoc {
            lists: Vec::new(),
            version: 2,
        };
        let store = JsonFile::with_options(
            &file_path,
            defaults.clone(),
            Duration::from_millis(50),
            on_error,
        );

        let expected = PlaylistsDoc {
            lists: vec!["Chill".to_string(), "Focus".to_string()],
            version: 2,
        };
        assert_eq!(store.get(), expected);

        let files = dir_names(dir.path());
        let corrupt_files: Vec<_> = files
            .iter()
            .filter(|f| f.starts_with("playlists.json.corrupt-"))
            .collect();
        assert_eq!(corrupt_files.len(), 1);
        assert_eq!(
            fs::read_to_string(dir.path().join(corrupt_files[0])).unwrap(),
            corrupt
        );

        let err_list = errors.lock().unwrap();
        assert_eq!(err_list.len(), 1);
        assert!(err_list[0].contains("recovered") && err_list[0].contains(".bak"));
        drop(err_list);

        // Verify the primary file was restored on disk so a subsequent startup without flush() recovers cleanly.
        let (reloaded_errors, reloaded_cb) = record_errors();
        let reloaded =
            JsonFile::with_options(&file_path, defaults, Duration::from_millis(50), reloaded_cb);
        assert_eq!(reloaded.get(), expected);
        assert!(reloaded_errors.lock().unwrap().is_empty());
    }

    #[test]
    fn patch_and_flush_writes_atomically_updates_bak_and_leaves_no_tmp() {
        let dir = tempdir().unwrap();
        let nested = dir.path().join("nested");
        let file_path = nested.join("state.json");
        let store = JsonFile::new(
            &file_path,
            StateDoc {
                count: 0,
                name: "a".to_string(),
            },
        );

        store
            .patch_value(serde_json::json!({ "count": 1, "name": "first" }))
            .unwrap();
        store.flush();
        let first: StateDoc = serde_json::from_slice(&fs::read(&file_path).unwrap()).unwrap();
        assert_eq!(
            first,
            StateDoc {
                count: 1,
                name: "first".to_string(),
            }
        );
        assert!(!dir_names(&nested).iter().any(|f| f.contains(".tmp-")));

        store
            .patch_value(serde_json::json!({ "count": 2, "name": "second" }))
            .unwrap();
        store.flush();
        let second: StateDoc = serde_json::from_slice(&fs::read(&file_path).unwrap()).unwrap();
        let bak: StateDoc =
            serde_json::from_slice(&fs::read(append_suffix(&file_path, ".bak")).unwrap()).unwrap();
        assert_eq!(
            second,
            StateDoc {
                count: 2,
                name: "second".to_string(),
            }
        );
        assert_eq!(bak, first);
        assert!(!dir_names(&nested).iter().any(|f| f.contains(".tmp")));

        assert!(matches!(
            store.patch_value(serde_json::json!(["not", "an", "object"])),
            Err(StoreError::NotObject { .. })
        ));
    }

    #[test]
    fn flush_does_not_panic_when_target_is_non_empty_directory() {
        let dir = tempdir().unwrap();
        let target_dir = dir.path().join("blocked.json");
        let (errors, on_error) = record_errors();

        let store = JsonFile::with_options(
            &target_dir,
            serde_json::json!({ "count": 0 }),
            Duration::from_millis(50),
            on_error,
        );
        // Create the blocking directory after load so it is not quarantined during construction.
        fs::create_dir_all(&target_dir).unwrap();
        fs::write(target_dir.join("keep.txt"), "data").unwrap();
        store.update(|v| {
            *v = serde_json::json!({ "count": 42 });
        });

        store.flush();
        assert!(!errors.lock().unwrap().is_empty());
        assert!(!dir_names(dir.path()).iter().any(|f| f.contains(".tmp")));
    }

    #[tokio::test]
    async fn debounced_update_writes_async_updates_bak_and_leaves_no_tmp() {
        let dir = tempdir().unwrap();
        let async_dir = dir.path().join("async");
        let file_path = async_dir.join("state.json");
        let (errors, on_error) = record_errors();
        let store = JsonFile::with_options(
            &file_path,
            StateDoc {
                count: 0,
                name: "a".to_string(),
            },
            Duration::from_millis(20),
            on_error,
        );

        let wait_for = async |expected: StateDoc| {
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline {
                if let Ok(bytes) = fs::read(&file_path) {
                    if let Ok(doc) = serde_json::from_slice::<StateDoc>(&bytes) {
                        if doc == expected {
                            return;
                        }
                    }
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let current = fs::read_to_string(&file_path).ok();
            assert_eq!(current, Some(serde_json::to_string(&expected).unwrap()));
        };

        store.update(|doc| {
            doc.count = 1;
            doc.name = "first".to_string();
        });
        wait_for(StateDoc {
            count: 1,
            name: "first".to_string(),
        })
        .await;
        assert!(errors.lock().unwrap().is_empty());
        assert!(!dir_names(&async_dir).iter().any(|f| f.contains(".tmp-")));

        store.update(|doc| {
            doc.count = 2;
            doc.name = "second".to_string();
        });
        wait_for(StateDoc {
            count: 2,
            name: "second".to_string(),
        })
        .await;
        let bak: StateDoc =
            serde_json::from_slice(&fs::read(append_suffix(&file_path, ".bak")).unwrap()).unwrap();
        assert_eq!(
            bak,
            StateDoc {
                count: 1,
                name: "first".to_string(),
            }
        );
        assert!(errors.lock().unwrap().is_empty());
        assert!(!dir_names(&async_dir).iter().any(|f| f.contains(".tmp")));
    }

    #[tokio::test]
    async fn sync_flush_supersedes_inflight_debounced_write() {
        let dir = tempdir().unwrap();
        let file_path = dir.path().join("race.json");
        let (errors, on_error) = record_errors();
        let store = JsonFile::with_options(
            &file_path,
            serde_json::json!({ "count": 0 }),
            Duration::from_millis(10),
            on_error,
        );

        store.update(|v| {
            *v = serde_json::json!({ "count": 1 });
        });
        // Wait just past the debounce timer so the async write is starting/in-flight, then supersede synchronously.
        tokio::time::sleep(Duration::from_millis(11)).await;
        store.update(|v| {
            *v = serde_json::json!({ "count": 2 });
        });
        store.flush();

        tokio::time::sleep(Duration::from_millis(100)).await;
        let final_val: Value = serde_json::from_slice(&fs::read(&file_path).unwrap()).unwrap();
        assert_eq!(final_val, serde_json::json!({ "count": 2 }));
        assert!(errors.lock().unwrap().is_empty());
        assert!(!dir_names(dir.path()).iter().any(|f| f.contains(".tmp")));
    }
}
