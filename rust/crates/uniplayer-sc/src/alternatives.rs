//! Persistent cache of playable substitute uploads for DRM and preview-only tracks.
//!
//! Port of `src/main/soundcloud/alternatives.ts`. Found substitutes are remembered for 30 days,
//! empty results for 24 hours, invalidated automatically when `tolerance` or [`MATCH_VERSION`]
//! changes.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use uniplayer_match::MATCH_VERSION;
use uniplayer_store::JsonFile;

const FOUND_TTL_MS: u64 = 30 * 24 * 3600 * 1000;
const NONE_TTL_MS: u64 = 24 * 3600 * 1000;
const LIMIT: usize = 5000;

/// One cached substitute-search result for a track.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AlternativeEntry {
    /// Unix timestamp in milliseconds when the search ran.
    pub at: u64,
    /// Ordered substitute track IDs (empty when nothing matched).
    pub ids: Vec<u64>,
    /// Duration tolerance in seconds used during matching.
    pub tolerance: f64,
    /// [`MATCH_VERSION`] active when this entry was recorded.
    #[serde(default)]
    pub v: Option<u32>,
}

/// On-disk JSON document backing [`AlternativesCache`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AlternativesStore {
    /// Cached substitute results keyed by decimal track ID.
    pub entries: BTreeMap<String, AlternativeEntry>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// Debounced disk-backed cache of track substitute lookups.
#[derive(Clone)]
pub struct AlternativesCache {
    file: JsonFile<AlternativesStore>,
}

impl AlternativesCache {
    /// Opens or initializes the alternatives cache file at `path`.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            file: JsonFile::new(path, AlternativesStore::default()),
        }
    }

    /// Returns remembered substitute IDs for `track_id` when fresh and matching `tolerance` and
    /// [`MATCH_VERSION`].
    #[must_use]
    pub fn get(&self, track_id: u64, tolerance: f64) -> Option<Vec<u64>> {
        let key = track_id.to_string();
        let store = self.file.get();
        let entry = store.entries.get(&key)?;
        if (entry.tolerance - tolerance).abs() > f64::EPSILON || entry.v != Some(MATCH_VERSION) {
            return None;
        }
        let ttl = if entry.ids.is_empty() {
            NONE_TTL_MS
        } else {
            FOUND_TTL_MS
        };
        if now_ms().saturating_sub(entry.at) < ttl {
            Some(entry.ids.clone())
        } else {
            None
        }
    }

    /// Records `ids` as the substitute result for `track_id`, trimming the oldest entries beyond
    /// 5,000 stored lookups.
    pub fn remember(&self, track_id: u64, tolerance: f64, ids: Vec<u64>) {
        let key = track_id.to_string();
        let at = now_ms();
        self.file.update(|store| {
            store.entries.insert(
                key,
                AlternativeEntry {
                    at,
                    ids,
                    tolerance,
                    v: Some(MATCH_VERSION),
                },
            );
            if store.entries.len() > LIMIT {
                let mut by_age: Vec<(String, u64)> = store
                    .entries
                    .iter()
                    .map(|(k, v)| (k.clone(), v.at))
                    .collect();
                by_age.sort_by_key(|(_, ts)| *ts);
                let drop_count = store.entries.len().saturating_sub(LIMIT);
                for (old_key, _) in by_age.into_iter().take(drop_count) {
                    store.entries.remove(&old_key);
                }
            }
        });
    }

    /// Flushes any pending debounced writes synchronously to disk.
    pub fn flush(&self) {
        self.file.flush();
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use tempfile::tempdir;

    use super::*;

    #[test]
    fn remembers_and_invalidates_by_tolerance() {
        let dir = tempdir().unwrap();
        let cache = AlternativesCache::new(dir.path().join("alternatives.json"));

        assert_eq!(cache.get(42, 3.0), None);
        cache.remember(42, 3.0, vec![101, 202]);
        assert_eq!(cache.get(42, 3.0), Some(vec![101, 202]));
        assert_eq!(cache.get(42, 5.0), None);

        cache.remember(43, 3.0, vec![]);
        assert_eq!(cache.get(43, 3.0), Some(vec![]));
        cache.flush();

        let reloaded = AlternativesCache::new(dir.path().join("alternatives.json"));
        assert_eq!(reloaded.get(42, 3.0), Some(vec![101, 202]));
    }
}
