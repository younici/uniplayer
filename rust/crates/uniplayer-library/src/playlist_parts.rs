//! Splits long track lists into SoundCloud-sized playlist parts.
//!
//! 1:1 port of `src/main/playlist-parts.ts`.

use std::collections::HashSet;

use crate::truncate_chars;

/// SoundCloud's own maximum number of tracks per playlist.
pub const MAX_PLAYLIST_PART: usize = 500;

/// One titled slice produced by [`split_playlist_parts`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaylistPart<T> {
    /// Playlist title for this part (`"Title (1/2)"` when split across multiple parts).
    pub title: String,
    /// Deduplicated items belonging to this part, preserving original order.
    pub items: Vec<T>,
}

/// Splits a list longer than `max` into ordered parts titled `"Title (1/2)"`, `"Title (2/2)"`.
///
/// Duplicates are dropped first using `id_fn` (the first occurrence is kept). When the list fits
/// into a single part, `title` is kept unchanged. When split, `title` is truncated to 92
/// characters so the `" (i/N)"` suffix stays within 100 characters. Passing `max == 0` is treated
/// as `1` to prevent division by zero.
pub fn split_playlist_parts<T, F>(
    title: &str,
    items: Vec<T>,
    max: usize,
    id_fn: F,
) -> Vec<PlaylistPart<T>>
where
    F: Fn(&T) -> u64,
{
    let step = max.max(1);
    let mut seen = HashSet::with_capacity(items.len());
    let mut unique = Vec::with_capacity(items.len());
    for item in items {
        if seen.insert(id_fn(&item)) {
            unique.push(item);
        }
    }

    let total_parts = if unique.is_empty() {
        1
    } else {
        unique.len().div_ceil(step)
    };

    if total_parts == 1 {
        return vec![PlaylistPart {
            title: title.to_string(),
            items: unique,
        }];
    }

    let base_title = truncate_chars(title, 92);
    let mut out = Vec::with_capacity(total_parts);
    for idx in 0..total_parts {
        let take = unique.len().min(step);
        let chunk: Vec<T> = unique.drain(..take).collect();
        out.push(PlaylistPart {
            title: format!("{base_title} ({}/{total_parts})", idx + 1),
            items: chunk,
        });
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn keeps_title_for_single_and_empty_parts() {
        let empty: Vec<u64> = Vec::new();
        let parts = split_playlist_parts("Favorites", empty, MAX_PLAYLIST_PART, |id| *id);
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].title, "Favorites");
        assert!(parts[0].items.is_empty());

        let exact: Vec<u64> = (1..=500).collect();
        let parts = split_playlist_parts("Exact 500", exact, MAX_PLAYLIST_PART, |id| *id);
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].title, "Exact 500");
        assert_eq!(parts[0].items.len(), 500);
    }

    #[test]
    fn deduplicates_before_splitting_and_truncates_long_titles() {
        let mut items: Vec<u64> = (1..=6).collect();
        items.extend([2, 4, 6]); // duplicates should be dropped first
        let parts = split_playlist_parts("Mix", items, 3, |id| *id);
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].title, "Mix (1/2)");
        assert_eq!(parts[0].items, vec![1, 2, 3]);
        assert_eq!(parts[1].title, "Mix (2/2)");
        assert_eq!(parts[1].items, vec![4, 5, 6]);

        let long_title = "a".repeat(120);
        let split = split_playlist_parts(&long_title, vec![1, 2, 3], 2, |id| *id);
        assert_eq!(split.len(), 2);
        assert!(split[0].title.len() <= 100);
        assert!(split[0].title.ends_with(" (1/2)"));
        assert!(split[1].title.ends_with(" (2/2)"));
    }

    #[test]
    fn zero_max_does_not_divide_by_zero() {
        let parts = split_playlist_parts("Solo", vec![10, 20], 0, |id| *id);
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].items, vec![10]);
        assert_eq!(parts[1].items, vec![20]);
    }
}
