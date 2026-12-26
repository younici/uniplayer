//! Deterministic balanced shuffle and batch spacing to keep identical artists apart.
//!
//! Direct port of `src/renderer/src/lib/smart-shuffle.ts`.

use std::collections::{HashMap, HashSet};

use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use uniplayer_types::Track;

/// Normalizes an artist string for grouping and cooldown checks, falling back to `u:{user_id}`
/// when blank so anonymous uploads by the same account still space apart.
pub fn artist_key_parts(artist: &str, user_id: u64) -> String {
    let normalized = artist.trim().to_lowercase();
    if !normalized.is_empty() {
        return normalized;
    }
    format!("u:{user_id}")
}

/// Normalizes a [`Track`]'s artist key for grouping and cooldown checks.
pub fn artist_key(track: &Track) -> String {
    artist_key_parts(&track.artist, track.user.id)
}

/// Eliminates adjacent identical keys in place with a single-pass nearest-valid swap so the
/// evenly spaced order stays intact as much as possible.
fn separate_adjacent_keys<T, K>(items: &mut [T], key_of: &K, locked_first_key: Option<&str>)
where
    K: Fn(&T) -> String,
{
    if items.len() <= 1 {
        return;
    }
    let mut keys: Vec<String> = items.iter().map(key_of).collect();
    let mut suffix_counts: HashMap<String, usize> = HashMap::new();
    for k in &keys {
        *suffix_counts.entry(k.clone()).or_insert(0) += 1;
    }
    if suffix_counts.len() <= 1 {
        return;
    }

    let can_swap = |keys: &[String], i: usize, j: usize| -> bool {
        let (Some(ki), Some(kj)) = (keys.get(i), keys.get(j)) else {
            return false;
        };
        if ki == kj {
            return false;
        }

        // Check placing kj at i.
        let left_i = if i > 0 {
            keys.get(i - 1).map(String::as_str)
        } else {
            locked_first_key
        };
        if let Some(left) = left_i {
            if kj == left {
                return false;
            }
        }
        if j == i + 1 {
            if let Some(next_after) = keys.get(i + 2) {
                if ki == next_after {
                    return false;
                }
            }
        } else if let Some(right_i) = keys.get(i + 1) {
            if kj == right_i {
                return false;
            }
        }

        // Check placing ki at j.
        let left_j = if j > 0 {
            keys.get(j - 1).map(String::as_str)
        } else {
            locked_first_key
        };
        if let Some(left) = left_j {
            if ki == left {
                return false;
            }
        }
        if let Some(right_j) = keys.get(j + 1) {
            if ki == right_j {
                return false;
            }
        }
        true
    };

    let mut unswappable_backward: HashSet<String> = HashSet::new();
    let len = items.len();

    for i in 0..len {
        let ki = match keys.get(i) {
            Some(k) => k.clone(),
            None => continue,
        };
        if let Some(c) = suffix_counts.get_mut(&ki) {
            *c = c.saturating_sub(1);
        }

        let prev_key = if i == 0 {
            locked_first_key
        } else {
            keys.get(i - 1).map(String::as_str)
        };
        if prev_key != Some(ki.as_str()) {
            continue;
        }

        let mut swapped = false;
        let has_other_ahead =
            suffix_counts.get(&ki).copied().unwrap_or(0) < len.saturating_sub(1 + i);
        if has_other_ahead {
            for j in (i + 1)..len {
                if can_swap(&keys, i, j) {
                    if let (Some(kj), Some(ki_cur)) = (keys.get(j).cloned(), keys.get(i).cloned()) {
                        if let Some(c) = suffix_counts.get_mut(&kj) {
                            *c = c.saturating_sub(1);
                        }
                        *suffix_counts.entry(ki_cur).or_insert(0) += 1;
                    }
                    items.swap(i, j);
                    keys.swap(i, j);
                    unswappable_backward.clear();
                    swapped = true;
                    break;
                }
            }
        }
        if !swapped && !unswappable_backward.contains(&ki) && i >= 2 {
            for j in (0..=(i - 2)).rev() {
                if can_swap(&keys, i, j) {
                    items.swap(i, j);
                    keys.swap(i, j);
                    unswappable_backward.clear();
                    swapped = true;
                    break;
                }
            }
            if !swapped {
                // Fallback: try relocating `items[i]` into an earlier gap `pos` without creating
                // a new adjacency (handles e.g. `[b, c, a, a]` -> `[b, a, c, a]`).
                for pos in 0..i {
                    let left = if pos == 0 {
                        locked_first_key
                    } else {
                        keys.get(pos - 1).map(String::as_str)
                    };
                    let right = keys.get(pos).map(String::as_str);
                    if left != Some(ki.as_str()) && right != Some(ki.as_str()) {
                        if let Some(slice) = items.get_mut(pos..=i) {
                            slice.rotate_right(1);
                        }
                        if let Some(kslice) = keys.get_mut(pos..=i) {
                            kslice.rotate_right(1);
                        }
                        unswappable_backward.clear();
                        swapped = true;
                        break;
                    }
                }
            }
            if !swapped {
                unswappable_backward.insert(ki);
            }
        }
    }
}

/// Shuffles items deterministically like Spotify's balanced shuffle: groups by `key_of`,
/// shuffles within each group, spreads each group across `[0, 1)` with random offset and jitter,
/// and then separates any remaining adjacent duplicate keys.
pub fn balanced_shuffle<T, K>(items: Vec<T>, key_of: K, seed: u64) -> Vec<T>
where
    K: Fn(&T) -> String,
{
    let empty: HashSet<u64> = HashSet::new();
    balanced_shuffle_with_recent(items, key_of, |_| 0, &empty, seed)
}

/// Same as [`balanced_shuffle`], additionally biasing IDs present in `recent_ids` toward the
/// second half (`[0.55, 1.0)`) of the resulting order.
pub fn balanced_shuffle_with_recent<T, K, I>(
    items: Vec<T>,
    key_of: K,
    id_of: I,
    recent_ids: &HashSet<u64>,
    seed: u64,
) -> Vec<T>
where
    K: Fn(&T) -> String,
    I: Fn(&T) -> u64,
{
    if items.len() <= 1 {
        return items;
    }

    let mut rng = StdRng::seed_from_u64(seed);
    let mut group_indices: HashMap<String, usize> = HashMap::new();
    let mut groups: Vec<Vec<T>> = Vec::new();

    for item in items {
        let key = key_of(&item);
        if let Some(&idx) = group_indices.get(&key) {
            if let Some(group) = groups.get_mut(idx) {
                group.push(item);
            }
        } else {
            let idx = groups.len();
            group_indices.insert(key, idx);
            groups.push(vec![item]);
        }
    }

    let group_count = groups.len();
    let mut placed: Vec<(T, f64)> = Vec::new();
    for mut group in groups {
        let len = group.len();
        for i in (1..len).rev() {
            let j = rng.random_range(0..=i);
            group.swap(i, j);
        }

        let offset: f64 = rng.random();
        let len_f = len as f64;
        for (i, item) in group.into_iter().enumerate() {
            let jitter: f64 = rng.random();
            let raw = (i as f64 + jitter * 0.65) / len_f + offset;
            let mut pos = raw.rem_euclid(1.0);
            if !recent_ids.is_empty() && recent_ids.contains(&id_of(&item)) {
                pos = 0.55 + pos * 0.45;
            }
            placed.push((item, pos));
        }
    }

    placed.sort_by(|a, b| a.1.total_cmp(&b.1));
    let mut result: Vec<T> = placed.into_iter().map(|(item, _)| item).collect();
    if group_count > 1 {
        separate_adjacent_keys(&mut result, &key_of, None);
    }
    result
}

/// Reorders a batch so it avoids colliding with the tail artist keys already in the queue and
/// minimizes adjacent duplicate keys inside the batch.
pub fn space_batch<T, K>(items: Vec<T>, prev_keys: &[String], key_of: K) -> Vec<T>
where
    K: Fn(&T) -> String,
{
    if items.len() <= 1 {
        return items;
    }

    let mut remaining = items;
    let mut recent: Vec<String> = prev_keys.to_vec();
    let mut out: Vec<T> = Vec::with_capacity(remaining.len());

    while !remaining.is_empty() {
        let last1 = recent.last().map(String::as_str);
        let window_start = recent.len().saturating_sub(3);
        let window3 = recent.get(window_start..).unwrap_or(&[]);

        let mut pick_idx = remaining.iter().position(|item| {
            let k = key_of(item);
            !window3.iter().any(|w| w == &k)
        });
        if pick_idx.is_none() {
            pick_idx = remaining
                .iter()
                .position(|item| Some(key_of(item).as_str()) != last1);
        }

        let idx = pick_idx.unwrap_or(0);
        let picked = remaining.remove(idx);
        recent.push(key_of(&picked));
        out.push(picked);
    }

    let locked_first = prev_keys.last().map(String::as_str);
    separate_adjacent_keys(&mut out, &key_of, locked_first);
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn balanced_shuffle_is_deterministic_and_spaces_artists() {
        let items = vec![
            ("a", 1),
            ("a", 2),
            ("a", 3),
            ("b", 4),
            ("b", 5),
            ("c", 6),
            ("d", 7),
        ];
        let run1 = balanced_shuffle(items.clone(), |it| it.0.to_string(), 42);
        let run2 = balanced_shuffle(items, |it| it.0.to_string(), 42);
        assert_eq!(run1, run2);
        for pair in run1.windows(2) {
            assert_ne!(pair[0].0, pair[1].0, "no adjacent identical artist keys");
        }
    }

    #[test]
    fn balanced_shuffle_with_recent_biases_recent_items_later() {
        let items: Vec<(&str, u64)> = (1..=12).map(|i| ("k", i)).collect();
        let recent: HashSet<u64> = [1, 2, 3].into_iter().collect();
        let out = balanced_shuffle_with_recent(
            items,
            |it| format!("artist-{}", it.1),
            |it| it.1,
            &recent,
            7,
        );
        let avg_recent_pos: f64 = out
            .iter()
            .enumerate()
            .filter(|(_, it)| recent.contains(&it.1))
            .map(|(idx, _)| idx as f64)
            .sum::<f64>()
            / recent.len() as f64;
        assert!(avg_recent_pos >= 5.0);
    }

    #[test]
    fn space_batch_avoids_tail_collision() {
        let batch = vec![("a", 1), ("a", 2), ("b", 3), ("c", 4)];
        let prev = vec!["a".to_string()];
        let out = space_batch(batch, &prev, |it| it.0.to_string());
        assert_ne!(out[0].0, "a");
        for pair in out.windows(2) {
            assert_ne!(pair[0].0, pair[1].0);
        }
    }

    #[test]
    fn space_batch_relocates_trailing_duplicate_matching_ts_parity() {
        let batch = vec![("a", 1), ("a", 2), ("b", 3), ("c", 4)];
        let prev = vec!["a".to_string()];
        let out = space_batch(batch, &prev, |it| it.0.to_string());
        assert_eq!(out, vec![("b", 3), ("a", 2), ("c", 4), ("a", 1)]);
    }

    #[test]
    fn artist_key_falls_back_to_user_id() {
        assert_eq!(artist_key_parts("  DJ Test ", 5), "dj test");
        assert_eq!(artist_key_parts("", 5), "u:5");
    }
}
