//! Track visibility filtering, time/number formatting, and adaptive visual quality helpers.
//!
//! Direct ports of `src/renderer/src/lib/hidden.ts`, `format.ts`, and `quality.ts`.

use uniplayer_types::{BlockedArtist, QualityPref, Track};

/// Maximum adaptive quality degradation level (`0` = full, `1` = freeze loops, `2` = minimal).
pub const QUALITY_MAX_LEVEL: u8 = 2;
/// Grace period in milliseconds after launch or step-down before measuring frame times.
pub const QUALITY_SETTLE_MS: f64 = 1500.0;
/// Milliseconds after user input still counted as active scrolling/interaction.
pub const QUALITY_ACTIVE_TAIL_MS: f64 = 500.0;
/// Duration of one idle frame measurement window in milliseconds.
pub const QUALITY_IDLE_WINDOW_MS: f64 = 2000.0;
/// Number of frames collected per active batch before evaluating slowness.
pub const QUALITY_ACTIVE_BATCH: usize = 90;
/// Minimum acceptable average frame rate before a batch counts as slow.
pub const QUALITY_MIN_FPS: f64 = 45.0;
/// Fraction of dropped frames above which a batch counts as slow.
pub const QUALITY_DROP_SHARE: f64 = 0.25;
/// Frame delta threshold in milliseconds that counts as a hitch.
pub const QUALITY_HITCH_MS: f64 = 100.0;
/// Number of hitches in a single batch that flags it as slow.
pub const QUALITY_HITCHES: usize = 3;
/// Accumulated active slowness score needed to step quality down by one level.
pub const QUALITY_STEP_SCORE: f64 = 2.0;

/// Returns `true` when `track` matches a blocked artist ID or any non-empty case-insensitive
/// hidden keyword in its title, artist string, or uploader username.
pub fn is_track_hidden(
    track: &Track,
    blocked_artists: &[BlockedArtist],
    hidden_keywords: &[String],
) -> bool {
    if blocked_artists.iter().any(|a| a.id == track.user.id) {
        return true;
    }
    if hidden_keywords.is_empty() {
        return false;
    }
    let text = format!("{} {} {}", track.title, track.artist, track.user.username).to_lowercase();
    hidden_keywords
        .iter()
        .any(|k| !k.is_empty() && text.contains(&k.to_lowercase()))
}

/// Removes tracks matching `blocked_artists` or `hidden_keywords`, preserving original order.
pub fn filter_visible_tracks(
    tracks: Vec<Track>,
    blocked_artists: &[BlockedArtist],
    hidden_keywords: &[String],
) -> Vec<Track> {
    if blocked_artists.is_empty() && hidden_keywords.is_empty() {
        return tracks;
    }
    tracks
        .into_iter()
        .filter(|track| !is_track_hidden(track, blocked_artists, hidden_keywords))
        .collect()
}

/// Formats a millisecond duration as `m:ss` (e.g. `3:07`) or `h:mm:ss` (e.g. `1:02:45`).
pub fn format_time(ms: u64) -> String {
    let total = (ms as f64 / 1000.0).round().max(0.0) as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// Formats a duration in seconds as `m:ss` or `h:mm:ss`, clamping non-finite or negative values
/// to `0:00`.
pub fn format_time_secs(seconds: f64) -> String {
    if !seconds.is_finite() || seconds <= 0.0 {
        return "0:00".to_string();
    }
    format_time((seconds * 1000.0).round() as u64)
}

/// Shortens a semver string for release labels (`"1.2.0"` → `"v1.2"`, `"2.0.0"` → `"v2"`,
/// `"1.2.3"` → `"v1.2.3"`).
pub fn short_version(semver: &str) -> String {
    let mut parts = semver.split('.');
    let major = parts.next().unwrap_or("0");
    let minor = parts.next().unwrap_or("0");
    let patch = parts.next().unwrap_or("0");
    if patch != "0" {
        format!("v{major}.{minor}.{patch}")
    } else if minor != "0" {
        format!("v{major}.{minor}")
    } else {
        format!("v{major}")
    }
}

/// Formats an integer count compactly with up to one decimal place (`999`, `1.2K`, `2.5M`, `1B`).
pub fn format_count(n: u64) -> String {
    let (divisor, suffix) = if n >= 1_000_000_000 {
        (1_000_000_000.0, "B")
    } else if n >= 1_000_000 {
        (1_000_000.0, "M")
    } else if n >= 1_000 {
        (1_000.0, "K")
    } else {
        return n.to_string();
    };
    let value = (n as f64 / divisor * 10.0).round() / 10.0;
    if (value - value.round()).abs() < f64::EPSILON {
        format!("{:.0}{suffix}", value)
    } else {
        format!("{value:.1}{suffix}")
    }
}

/// Resolves the initial visual quality level from a user preference and any remembered auto level.
pub fn resolve_quality_level(pref: QualityPref, remembered_level: u8) -> u8 {
    match pref {
        QualityPref::Auto => remembered_level.min(QUALITY_MAX_LEVEL),
        QualityPref::Q0 => 0,
        QualityPref::Q1 => 1,
        QualityPref::Q2 => 2,
    }
}

/// Pure state machine mirroring `QualityGovernor` from `quality.ts`.
#[derive(Debug, Clone)]
pub struct QualityGovernor {
    level: u8,
    auto: bool,
    refresh_ms: f64,
    settle_until: f64,
    recent: Vec<f64>,
    active: Vec<f64>,
    score: f64,
    idle: Vec<f64>,
    idle_start: f64,
    idle_bad: usize,
    idle_good: usize,
    idle_done: bool,
}

impl QualityGovernor {
    /// Creates a new governor starting at `resolve_quality_level(pref, remembered_level)`.
    pub fn new(pref: QualityPref, remembered_level: u8, now_ms: f64) -> Self {
        let level = resolve_quality_level(pref, remembered_level);
        Self {
            level,
            auto: pref == QualityPref::Auto,
            refresh_ms: 1000.0 / 60.0,
            settle_until: now_ms + QUALITY_SETTLE_MS,
            recent: Vec::new(),
            active: Vec::new(),
            score: 0.0,
            idle: Vec::new(),
            idle_start: now_ms,
            idle_bad: 0,
            idle_good: 0,
            idle_done: level >= QUALITY_MAX_LEVEL || pref != QualityPref::Auto,
        }
    }

    /// Returns the active quality degradation level (`0..=QUALITY_MAX_LEVEL`).
    pub fn level(&self) -> u8 {
        self.level
    }

    /// Returns `true` when adaptive stepping is enabled.
    pub fn is_auto(&self) -> bool {
        self.auto
    }

    /// Returns `true` once idle probing has finished or maximum degradation was reached.
    pub fn is_idle_done(&self) -> bool {
        self.idle_done
    }

    /// Evaluates whether a frame delta batch indicates poor frame pacing.
    pub fn is_batch_slow(deltas: &[f64], refresh_ms: f64) -> bool {
        if deltas.is_empty() {
            return false;
        }
        let total: f64 = deltas.iter().sum();
        if total <= 0.0 {
            return false;
        }
        let fps = (deltas.len() as f64 * 1000.0) / total;
        let drop_at = (refresh_ms * 1.7).max(25.0);
        let drops = deltas.iter().filter(|&&d| d > drop_at).count() as f64 / deltas.len() as f64;
        let hitches = deltas.iter().filter(|&&d| d > QUALITY_HITCH_MS).count();
        fps < QUALITY_MIN_FPS || drops > QUALITY_DROP_SHARE || hitches >= QUALITY_HITCHES
    }

    /// Feeds one frame delta into the governor and returns `Some(new_level)` when stepping down.
    pub fn record_frame(&mut self, delta_ms: f64, now_ms: f64, is_active: bool) -> Option<u8> {
        if !self.auto || self.level >= QUALITY_MAX_LEVEL || delta_ms <= 0.0 || delta_ms > 400.0 {
            return None;
        }
        if now_ms < self.settle_until {
            self.idle.clear();
            self.idle_start = now_ms;
            return None;
        }

        self.recent.push(delta_ms);
        if self.recent.len() > 120 {
            self.recent.remove(0);
        }
        if self.recent.len() >= 30 {
            let mut sorted = self.recent.clone();
            sorted.sort_by(f64::total_cmp);
            let p10_idx = (sorted.len() as f64 * 0.1).floor() as usize;
            if let Some(&p10) = sorted.get(p10_idx) {
                self.refresh_ms = self.refresh_ms.min(p10.max(1000.0 / 165.0));
            }
        }

        if is_active {
            self.active.push(delta_ms);
            self.idle.clear();
            self.idle_start = now_ms;
            if self.active.len() >= QUALITY_ACTIVE_BATCH {
                let slow = Self::is_batch_slow(&self.active, self.refresh_ms);
                self.score = if slow {
                    self.score + 1.0
                } else {
                    (self.score - 0.5).max(0.0)
                };
                self.active.clear();
                if self.score >= QUALITY_STEP_SCORE {
                    return Some(self.step_down(now_ms));
                }
            }
            return None;
        }

        if self.idle_done {
            return None;
        }
        self.idle.push(delta_ms);
        if now_ms - self.idle_start < QUALITY_IDLE_WINDOW_MS {
            return None;
        }
        let mut stepped = None;
        if self.idle.len() >= 20 {
            let bad = Self::is_batch_slow(&self.idle, self.refresh_ms);
            if bad {
                self.idle_bad += 1;
                self.idle_good = 0;
            } else {
                self.idle_bad = 0;
                self.idle_good += 1;
            }
            if self.idle_good >= 3 {
                self.idle_done = true;
            }
            if self.idle_bad >= 2 {
                stepped = Some(self.step_down(now_ms));
            }
        }
        self.idle.clear();
        self.idle_start = now_ms;
        stepped
    }

    fn step_down(&mut self, now_ms: f64) -> u8 {
        self.level = (self.level + 1).min(QUALITY_MAX_LEVEL);
        self.settle_until = now_ms + QUALITY_SETTLE_MS;
        self.active.clear();
        self.idle.clear();
        self.score = 0.0;
        self.idle_bad = 0;
        if self.level >= QUALITY_MAX_LEVEL {
            self.idle_done = true;
        }
        self.level
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use uniplayer_types::{Playability, UserRef};

    fn sample_track(id: u64, user_id: u64, artist: &str, username: &str, title: &str) -> Track {
        Track {
            id,
            title: title.to_string(),
            artist: artist.to_string(),
            user: UserRef {
                id: user_id,
                username: username.to_string(),
                permalink_url: format!("https://soundcloud.com/u{user_id}"),
            },
            duration_ms: 180_000,
            artwork_url: None,
            waveform_url: None,
            permalink_url: format!("https://soundcloud.com/u{user_id}/t{id}"),
            playability: Playability::Ok,
            genre: None,
            tags: None,
            plays: None,
            likes: None,
        }
    }

    #[test]
    fn hidden_filter_matches_blocked_artists_and_keywords() {
        let blocked = vec![BlockedArtist {
            id: 2,
            username: "Blocked".to_string(),
        }];
        let keywords = vec!["nightcore".to_string(), String::new()];
        let tracks = vec![
            sample_track(1, 1, "Good", "good", "Normal Song"),
            sample_track(2, 2, "Other", "other", "Any Song"),
            sample_track(3, 3, "DJ", "dj", "Song (Nightcore Edit)"),
            sample_track(4, 4, "Uploader", "nightcore_hub", "Plain Title"),
        ];
        let visible = filter_visible_tracks(tracks, &blocked, &keywords);
        let ids: Vec<u64> = visible.iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![1]);
    }

    #[test]
    fn format_helpers_match_expected_shapes() {
        assert_eq!(format_time(187_000), "3:07");
        assert_eq!(format_time(3_765_000), "1:02:45");
        assert_eq!(format_time_secs(-5.0), "0:00");
        assert_eq!(format_time_secs(92.6), "1:33");
        assert_eq!(short_version("1.2.0"), "v1.2");
        assert_eq!(short_version("2.0.0"), "v2");
        assert_eq!(short_version("1.2.3"), "v1.2.3");
        assert_eq!(format_count(999), "999");
        assert_eq!(format_count(1_000), "1K");
        assert_eq!(format_count(1_240), "1.2K");
        assert_eq!(format_count(2_500_000), "2.5M");
        assert_eq!(format_count(1_000_000_000), "1B");
    }

    #[test]
    fn quality_governor_steps_down_on_sustained_slow_frames() {
        assert_eq!(resolve_quality_level(QualityPref::Q1, 0), 1);
        assert_eq!(
            resolve_quality_level(QualityPref::Auto, 5),
            QUALITY_MAX_LEVEL
        );
        let mut gov = QualityGovernor::new(QualityPref::Auto, 0, 0.0);
        assert!(!gov.is_idle_done());
        let mut stepped = None;
        for i in 0..200 {
            let now = QUALITY_SETTLE_MS + (i as f64) * 35.0;
            if let Some(level) = gov.record_frame(35.0, now, true) {
                stepped = Some(level);
                break;
            }
        }
        assert_eq!(stepped, Some(1));
    }
}
