//! Pure playback synchronization math for listening rooms.
//!
//! Direct port of `src/shared/roomSync.ts`: computes where the room's track is according to the
//! server's clock and decides whether to hold steady, nudge playback speed within ±5% (preserving
//! pitch), or seek slightly ahead of the target to compensate for decoder startup latency.

use uniplayer_types::Room;

/// Within this difference (in seconds) the room is considered synchronized.
pub const NEAR: f64 = 0.08;
/// Beyond this difference (in seconds) playback jumps with a seek instead of a speed nudge.
pub const FAR: f64 = 1.5;
/// Maximum relative speed adjustment (±5%) so nudges are not heard as pitch/tempo changes.
pub const MAX_RATE: f64 = 0.05;
/// A seek lands slightly late while the decoder restarts, so targets aim this far ahead (seconds).
pub const SEEK_LEAD: f64 = 0.12;
/// Smaller seek threshold (seconds) right after a track loads or resumes from pause.
pub const SETTLING_FAR: f64 = 0.3;

/// Playback clock snapshot reported by the room server.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RoomClock {
    /// Track position in seconds at server timestamp `at`.
    pub position: f64,
    /// Server timestamp in milliseconds since Unix epoch.
    pub at: f64,
    /// `true` when playback is actively advancing.
    pub playing: bool,
}

impl RoomClock {
    /// Extracts the clock snapshot from a full [`Room`] state.
    #[must_use]
    pub fn from_room(room: &Room) -> Self {
        Self {
            position: room.position,
            at: room.at as f64,
            playing: room.playing,
        }
    }
}

/// Playback correction to bring local audio back into alignment with the room.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Correction {
    /// When `Some`, seek immediately to this position (in seconds).
    pub seek: Option<f64>,
    /// Playback speed multiplier to apply until the next synchronization check.
    pub rate: f64,
}

/// Returns where the room's track is, in seconds, at server timestamp `server_now` (ms).
#[must_use]
pub fn room_position(clock: &RoomClock, server_now: f64) -> f64 {
    if clock.playing {
        clock.position + (server_now - clock.at) / 1000.0
    } else {
        clock.position
    }
}

/// Computes the correction from `local` to `target` using the default [`FAR`] seek threshold.
#[must_use]
pub fn correction(local: f64, target: f64) -> Correction {
    correction_with_far(local, target, FAR)
}

/// Computes the correction from `local` to `target` using an explicit seek threshold `far`.
///
/// Pass [`SETTLING_FAR`] immediately after loading a track or resuming playback so loading lag
/// closes with a quick seek instead of drifting slowly.
#[must_use]
pub fn correction_with_far(local: f64, target: f64, far: f64) -> Correction {
    let behind = target - local;
    if behind.abs() > far {
        return Correction {
            seek: Some(target + SEEK_LEAD),
            rate: 1.0,
        };
    }
    if behind.abs() <= NEAR {
        return Correction {
            seek: None,
            rate: 1.0,
        };
    }
    // Make up the difference over roughly three seconds, clamped to ±MAX_RATE.
    let nudge = (behind / 3.0).clamp(-MAX_RATE, MAX_RATE);
    Correction {
        seek: None,
        rate: 1.0 + nudge,
    }
}

/// Computes the median clock offset (`server_now - local_midpoint`) from round-trip samples.
#[must_use]
pub fn clock_offset_median(samples: &[i64]) -> Option<i64> {
    if samples.is_empty() {
        return None;
    }
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    Some(sorted[sorted.len() / 2])
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn approx_eq(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-12
    }

    #[test]
    fn room_position_advances_while_playing_and_holds_while_paused() {
        let playing = RoomClock {
            position: 10.0,
            at: 1000.0,
            playing: true,
        };
        let paused = RoomClock {
            position: 10.0,
            at: 1000.0,
            playing: false,
        };
        assert!(approx_eq(room_position(&playing, 4000.0), 13.0));
        assert!(approx_eq(room_position(&paused, 4000.0), 10.0));
    }

    #[test]
    fn close_enough_does_nothing() {
        assert_eq!(
            correction(30.05, 30.0),
            Correction {
                seek: None,
                rate: 1.0,
            }
        );
    }

    #[test]
    fn small_drift_nudges_speed_within_five_percent() {
        let behind = correction(29.7, 30.0);
        assert!(behind.seek.is_none());
        assert!(behind.rate > 1.0);

        let ahead = correction(30.3, 30.0);
        assert!(ahead.seek.is_none());
        assert!(ahead.rate < 1.0);

        assert!(approx_eq(correction(29.0, 30.0).rate, 1.05));
        assert!(approx_eq(correction(31.0, 30.0).rate, 0.95));
    }

    #[test]
    fn settling_uses_smaller_seek_threshold() {
        assert!(correction(29.2, 30.0).seek.is_none());
        assert_eq!(
            correction_with_far(29.2, 30.0, SETTLING_FAR),
            Correction {
                seek: Some(30.0 + SEEK_LEAD),
                rate: 1.0,
            }
        );
    }

    #[test]
    fn far_off_seeks_slightly_ahead() {
        assert_eq!(
            correction(20.0, 30.0),
            Correction {
                seek: Some(30.0 + SEEK_LEAD),
                rate: 1.0,
            }
        );
        assert_eq!(
            correction(40.0, 30.0),
            Correction {
                seek: Some(30.0 + SEEK_LEAD),
                rate: 1.0,
            }
        );
    }

    #[test]
    fn clock_offset_median_picks_middle_sample() {
        assert_eq!(clock_offset_median(&[]), None);
        assert_eq!(clock_offset_median(&[42]), Some(42));
        assert_eq!(clock_offset_median(&[100, -5, 12, 18, 9]), Some(12));
    }
}
