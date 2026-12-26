//! Cached followed artists stored locally for sync and offline shells.
//!
//! Mirrors `src/main/local-follows.ts`.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use uniplayer_store::JsonFile;

use crate::{ChangeCallback, lock_unpoison, notify_change};

/// Minimal followed artist profile stored in `follows.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FollowUser {
    /// Numeric SoundCloud user identifier.
    pub id: u64,
    /// Display name.
    pub username: String,
    /// Canonical profile URL.
    pub permalink_url: String,
    /// Avatar image URL, if present.
    pub avatar_url: Option<String>,
}

/// One followed artist entry keyed by stringified user ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FollowShape {
    /// Cached artist profile metadata.
    pub user: FollowUser,
    /// Timestamp (ms since epoch) when the follow was recorded.
    pub at: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct FollowsFile {
    #[serde(default)]
    users: HashMap<String, FollowShape>,
}

/// Persistent store of followed artist profiles and IDs.
#[derive(Clone)]
pub struct LocalFollowsStore {
    file: JsonFile<FollowsFile>,
    on_change: Arc<Mutex<Option<ChangeCallback>>>,
}

impl LocalFollowsStore {
    /// Opens or creates the cached follows store at `path` (1s write debounce matching TS).
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            file: JsonFile::with_options(
                path,
                FollowsFile::default(),
                Duration::from_millis(1000),
                |msg| tracing::warn!("{msg}"),
            ),
            on_change: Arc::new(Mutex::new(None)),
        }
    }

    /// Registers a callback invoked after local mutations.
    pub fn on_change<F>(&self, cb: F)
    where
        F: Fn() + Send + Sync + 'static,
    {
        *lock_unpoison(&self.on_change) = Some(Arc::new(cb));
    }

    /// Returns a cloned snapshot of all cached follow entries.
    pub fn data(&self) -> HashMap<String, FollowShape> {
        self.file.get().users
    }

    /// Returns the set of cached followed user IDs.
    pub fn user_ids(&self) -> HashSet<u64> {
        self.file.get().users.values().map(|f| f.user.id).collect()
    }

    /// Returns `true` when `user_id` is in the cached follows list.
    pub fn is_following(&self, user_id: u64) -> bool {
        self.file.get().users.contains_key(&user_id.to_string())
    }

    /// Adds newly discovered followed users (newest first in `users`), preserving existing entries.
    ///
    /// Returns how many new entries were added.
    pub fn add_follows(&self, users: &[FollowUser], now: u64) -> usize {
        let mut added = 0usize;
        self.file.update(|state| {
            for (idx, user) in users.iter().enumerate() {
                let key = user.id.to_string();
                if state.users.contains_key(&key) {
                    continue;
                }
                let offset = u64::try_from(idx).unwrap_or(u64::MAX);
                state.users.insert(
                    key,
                    FollowShape {
                        user: user.clone(),
                        at: now.saturating_sub(offset),
                    },
                );
                added += 1;
            }
        });
        if added > 0 {
            notify_change(&self.on_change);
        }
        added
    }

    /// Replaces cached follows with a synced snapshot without firing the change callback.
    pub fn apply(&self, users: HashMap<String, FollowShape>) {
        self.file.update(|state| {
            state.users = users;
        });
    }

    /// Flushes pending writes to disk immediately.
    pub fn flush(&self) {
        self.file.flush();
    }
}
