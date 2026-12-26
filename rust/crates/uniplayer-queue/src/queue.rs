//! Pure, deterministic playback queue state machine mirroring `PlayerSnapshot`.

use serde::{Deserialize, Serialize};
use uniplayer_types::{PlayerSnapshot, QueueSource, RepeatMode, Track};

use crate::smart_shuffle::{artist_key, balanced_shuffle};

/// Pure playback queue state without audio engine, timers, or I/O side effects.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueState {
    /// Active playback queue in play order.
    pub queue: Vec<Track>,
    /// Unshuffled queue order while shuffle is enabled, or `None` when shuffle is off.
    pub original: Option<Vec<Track>>,
    /// Index of the current track inside `queue`, or `None` when nothing is loaded.
    pub index: Option<usize>,
    /// Origin of the active queue used for pagination.
    pub source: QueueSource,
    /// Active repeat mode.
    pub repeat: RepeatMode,
}

impl Default for QueueState {
    fn default() -> Self {
        Self::new()
    }
}

impl QueueState {
    /// Creates an empty static queue with repeat disabled.
    pub fn new() -> Self {
        Self {
            queue: Vec::new(),
            original: None,
            index: None,
            source: QueueSource::Static,
            repeat: RepeatMode::Off,
        }
    }

    /// Restores queue state from a persisted [`PlayerSnapshot`].
    ///
    /// Negative or out-of-range snapshot indexes normalize to `None`.
    pub fn from_snapshot(snapshot: PlayerSnapshot) -> Self {
        let index = usize::try_from(snapshot.index)
            .ok()
            .filter(|&i| i < snapshot.queue.len());
        Self {
            queue: snapshot.queue,
            original: snapshot.original,
            index,
            source: snapshot.source,
            repeat: snapshot.repeat,
        }
    }

    /// Serializes this queue alongside transport fields into a [`PlayerSnapshot`].
    pub fn to_snapshot(&self, position: f64, volume: f64, muted: bool) -> PlayerSnapshot {
        let index = match self.index {
            Some(i) => i64::try_from(i).unwrap_or(-1),
            None => -1,
        };
        PlayerSnapshot {
            queue: self.queue.clone(),
            original: self.original.clone(),
            index,
            source: self.source.clone(),
            position,
            volume: volume.clamp(0.0, 1.0),
            muted,
            repeat: self.repeat,
        }
    }

    /// Returns `true` when shuffle mode is active.
    pub fn is_shuffled(&self) -> bool {
        self.original.is_some()
    }

    /// Returns `true` when the queue holds no tracks.
    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    /// Returns the number of tracks currently in the queue.
    pub fn len(&self) -> usize {
        self.queue.len()
    }

    /// Returns the currently selected track, if any.
    pub fn current(&self) -> Option<&Track> {
        self.index.and_then(|i| self.queue.get(i))
    }

    /// Returns the next track that would automatically crossfade or play after the current one.
    ///
    /// Returns `None` under [`RepeatMode::One`] (matching `player.ts`) or at the end of the queue
    /// when repeat is [`RepeatMode::Off`].
    pub fn peek_next(&self) -> Option<&Track> {
        if self.repeat == RepeatMode::One || self.queue.is_empty() {
            return None;
        }
        let idx = self.index?;
        if let Some(track) = idx.checked_add(1).and_then(|next| self.queue.get(next)) {
            return Some(track);
        }
        if self.repeat == RepeatMode::All {
            return self.queue.first();
        }
        None
    }

    /// Replaces the queue with `tracks` starting at `start_index`.
    ///
    /// When `shuffle` is `true`, the starting track stays at index `0` while the remaining tracks
    /// are ordered via [`balanced_shuffle`] using `seed`. Does nothing if `start_index` is out of
    /// range.
    pub fn play_list(
        &mut self,
        tracks: Vec<Track>,
        start_index: usize,
        source: QueueSource,
        shuffle: bool,
        seed: u64,
    ) {
        if start_index >= tracks.len() {
            return;
        }
        self.source = source;
        if shuffle {
            let original = tracks.clone();
            let mut rest = tracks;
            let target = rest.remove(start_index);
            let shuffled_rest = balanced_shuffle(rest, artist_key, seed);
            let mut next_queue = Vec::with_capacity(shuffled_rest.len() + 1);
            next_queue.push(target);
            next_queue.extend(shuffled_rest);
            self.queue = next_queue;
            self.original = Some(original);
            self.index = Some(0);
        } else {
            self.queue = tracks;
            self.original = None;
            self.index = Some(start_index);
        }
    }

    /// Advances to the next track and returns it, or `None` when playback should stop.
    ///
    /// When `auto_end` is `true` and repeat is [`RepeatMode::One`], stays on the current track
    /// and returns it. Manual skips (`auto_end == false`) wrap to index `0` at the end of the
    /// queue even when repeat is [`RepeatMode::Off`], matching `player.ts`.
    pub fn advance_next(&mut self, auto_end: bool) -> Option<&Track> {
        let len = self.queue.len();
        if len == 0 {
            return None;
        }
        let idx = self.index?;
        if auto_end && self.repeat == RepeatMode::One {
            return self.queue.get(idx);
        }
        let next = if idx + 1 < len {
            idx + 1
        } else if self.repeat == RepeatMode::All || !auto_end {
            0
        } else {
            return None;
        };
        self.index = Some(next);
        self.queue.get(next)
    }

    /// Moves to the previous track when `current_position_sec <= 3.0` and a previous track exists.
    ///
    /// Returns `None` when the caller should seek the current track back to `0.0` instead.
    pub fn go_prev(&mut self, current_position_sec: f64) -> Option<&Track> {
        if current_position_sec > 3.0 {
            return None;
        }
        let idx = self.index?;
        if idx == 0 {
            return None;
        }
        let prev = idx - 1;
        self.index = Some(prev);
        self.queue.get(prev)
    }

    /// Toggles shuffle on or off while keeping the current track and already-played history intact.
    ///
    /// Turning shuffle on snapshots the current queue into `original` and shuffles upcoming tracks
    /// with [`balanced_shuffle`]. Turning shuffle off restores the original order starting after
    /// the current track.
    pub fn toggle_shuffle(&mut self, seed: u64) {
        if let Some(original) = self.original.take() {
            if let Some(idx) = self.index {
                let current_id = self.queue.get(idx).map(|t| t.id);
                let mut next_queue = if self.queue.is_empty() {
                    Vec::new()
                } else {
                    let end = idx.min(self.queue.len() - 1);
                    self.queue.drain(..=end).collect::<Vec<_>>()
                };
                if let Some(cur_id) = current_id {
                    if let Some(pos) = original.iter().position(|t| t.id == cur_id) {
                        if let Some(tail) = original.get((pos + 1)..) {
                            next_queue.extend(tail.iter().cloned());
                        }
                    }
                }
                self.queue = next_queue;
            } else {
                self.queue = original;
            }
            return;
        }

        let original = self.queue.clone();
        if let Some(idx) = self.index {
            if idx < self.queue.len() {
                let upcoming = self.queue.split_off(idx + 1);
                let shuffled_upcoming = balanced_shuffle(upcoming, artist_key, seed);
                self.queue.extend(shuffled_upcoming);
            }
        } else {
            let taken = std::mem::take(&mut self.queue);
            self.queue = balanced_shuffle(taken, artist_key, seed);
        }
        self.original = Some(original);
    }

    /// Sets the repeat mode.
    pub fn set_repeat(&mut self, repeat: RepeatMode) {
        self.repeat = repeat;
    }

    /// Inserts `track` immediately after the current track (or starts a new queue if empty).
    pub fn add_next(&mut self, track: Track) {
        let Some(idx) = self.index else {
            self.queue = vec![track];
            self.original = None;
            self.index = Some(0);
            self.source = QueueSource::Static;
            return;
        };
        let insert_at = (idx + 1).min(self.queue.len());
        self.queue.insert(insert_at, track);
    }

    /// Appends `track` to the end of the queue (or starts a new queue if empty).
    pub fn add_last(&mut self, track: Track) {
        if self.index.is_none() {
            self.queue = vec![track];
            self.original = None;
            self.index = Some(0);
            self.source = QueueSource::Static;
            return;
        }
        self.queue.push(track);
    }

    /// Appends a paginated batch of tracks and updates the continuation cursor on `self.source`.
    pub fn append_page(&mut self, tracks: Vec<Track>, next_cursor: Option<String>) {
        if let Some(orig) = &mut self.original {
            orig.extend(tracks.iter().cloned());
        }
        self.queue.extend(tracks);
        match &mut self.source {
            QueueSource::Likes { cursor, .. }
            | QueueSource::UserTracks { cursor, .. }
            | QueueSource::Playlist { cursor, .. }
            | QueueSource::Search { cursor, .. }
            | QueueSource::Feed { cursor } => {
                *cursor = next_cursor;
            }
            QueueSource::Static | QueueSource::Station { .. } => {}
        }
    }

    /// Removes the track at `idx` unless it is out of bounds or currently playing, shifting
    /// `index` left when removing an earlier item.
    pub fn remove_at(&mut self, idx: usize) -> Option<Track> {
        if idx >= self.queue.len() || self.index == Some(idx) {
            return None;
        }
        let removed = self.queue.remove(idx);
        if let Some(cur) = self.index {
            if idx < cur {
                self.index = Some(cur - 1);
            }
        }
        Some(removed)
    }

    /// Moves an upcoming track from `from` to `to` without disturbing the current track or history.
    ///
    /// Returns `true` when the move succeeded.
    pub fn move_item(&mut self, from: usize, to: usize) -> bool {
        let len = self.queue.len();
        if from == to || from >= len || to >= len {
            return false;
        }
        if let Some(cur) = self.index {
            if from == cur || to <= cur {
                return false;
            }
        }
        let item = self.queue.remove(from);
        self.queue.insert(to, item);
        true
    }

    /// Empties the queue and resets shuffle, index, and source to their defaults.
    pub fn clear(&mut self) {
        self.queue.clear();
        self.original = None;
        self.index = None;
        self.source = QueueSource::Static;
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use uniplayer_types::{Playability, UserIdOrMe, UserRef};

    fn make_track(id: u64, artist: &str) -> Track {
        Track {
            id,
            title: format!("Track {id}"),
            artist: artist.to_string(),
            user: UserRef {
                id,
                username: artist.to_string(),
                permalink_url: format!("https://soundcloud.com/u{id}"),
            },
            duration_ms: 180_000,
            artwork_url: None,
            waveform_url: None,
            permalink_url: format!("https://soundcloud.com/u{id}/t{id}"),
            playability: Playability::Ok,
            genre: None,
            tags: None,
            plays: None,
            likes: None,
        }
    }

    fn ids(q: &QueueState) -> Vec<u64> {
        q.queue.iter().map(|t| t.id).collect()
    }

    #[test]
    fn play_list_shuffle_toggle_restores_original_order() {
        let tracks = vec![
            make_track(1, "A"),
            make_track(2, "B"),
            make_track(3, "C"),
            make_track(4, "D"),
            make_track(5, "E"),
        ];
        let mut q = QueueState::new();
        q.play_list(tracks, 1, QueueSource::Static, false, 7);
        assert_eq!(q.current().unwrap().id, 2);
        assert!(!q.is_shuffled());

        q.toggle_shuffle(99);
        assert!(q.is_shuffled());
        assert_eq!(ids(&q)[..=1], [1, 2]);
        assert_eq!(q.len(), 5);

        q.toggle_shuffle(99);
        assert!(!q.is_shuffled());
        assert_eq!(ids(&q), vec![1, 2, 3, 4, 5]);
        assert_eq!(q.index, Some(1));
    }

    #[test]
    fn repeat_modes_and_advance_behave_consistently() {
        let tracks = vec![make_track(1, "A"), make_track(2, "B")];
        let mut q = QueueState::new();
        q.play_list(tracks, 1, QueueSource::Static, false, 0);

        // Repeat::Off stops on auto_end, wraps on manual next.
        assert!(q.peek_next().is_none());
        assert!(q.advance_next(true).is_none());
        assert_eq!(q.index, Some(1));
        assert_eq!(q.advance_next(false).unwrap().id, 1);

        // Repeat::All wraps on auto_end and exposes peek_next.
        q.set_repeat(RepeatMode::All);
        q.index = Some(1);
        assert_eq!(q.peek_next().unwrap().id, 1);
        assert_eq!(q.advance_next(true).unwrap().id, 1);

        // Repeat::One replays current track on auto_end and hides peek_next.
        q.set_repeat(RepeatMode::One);
        assert!(q.peek_next().is_none());
        assert_eq!(q.advance_next(true).unwrap().id, 1);
        assert_eq!(q.advance_next(false).unwrap().id, 2);
    }

    #[test]
    fn go_prev_respects_three_second_threshold() {
        let mut q = QueueState::new();
        q.play_list(
            vec![make_track(1, "A"), make_track(2, "B")],
            1,
            QueueSource::Static,
            false,
            0,
        );
        assert!(q.go_prev(3.1).is_none());
        assert_eq!(q.index, Some(1));
        assert_eq!(q.go_prev(2.5).unwrap().id, 1);
        assert_eq!(q.index, Some(0));
        assert!(q.go_prev(0.0).is_none());
    }

    #[test]
    fn remove_move_append_and_snapshot_roundtrip() {
        let mut q = QueueState::new();
        q.play_list(
            vec![make_track(1, "A"), make_track(2, "B"), make_track(3, "C")],
            1,
            QueueSource::Likes {
                user_id: UserIdOrMe::Me,
                cursor: Some("c1".to_string()),
            },
            false,
            0,
        );

        // Cannot remove current track.
        assert!(q.remove_at(1).is_none());
        // Removing earlier track adjusts current index.
        assert_eq!(q.remove_at(0).unwrap().id, 1);
        assert_eq!(q.index, Some(0));
        assert_eq!(q.current().unwrap().id, 2);

        q.add_next(make_track(4, "D"));
        q.add_last(make_track(5, "E"));
        assert_eq!(ids(&q), vec![2, 4, 3, 5]);
        assert!(q.move_item(3, 1));
        assert!(!q.move_item(0, 2));
        assert_eq!(ids(&q), vec![2, 5, 4, 3]);

        q.append_page(vec![make_track(6, "F")], Some("c2".to_string()));
        assert_eq!(ids(&q), vec![2, 5, 4, 3, 6]);
        assert_eq!(
            q.source,
            QueueSource::Likes {
                user_id: UserIdOrMe::Me,
                cursor: Some("c2".to_string()),
            }
        );

        let snap = q.to_snapshot(12.5, 0.7, false);
        assert_eq!(snap.index, 0);
        let restored = QueueState::from_snapshot(snap);
        assert_eq!(restored, q);

        q.clear();
        assert!(q.is_empty());
        assert_eq!(q.index, None);
    }
}
