//! Pure playback queue management, Autopilot ranking, balanced shuffling, and track filtering.

pub mod autopilot;
pub mod filter;
pub mod queue;
pub mod smart_shuffle;

pub use autopilot::{
    AUTOPILOT_REJECTED_TTL_MS, AutopilotScoreBreakdown, AutopilotScoringVersion, GenreFamily,
    OrderBatchOptions, RankAutopilotOptions, RankedAutopilotCandidate,
    SOFT_ARTIST_PENALTY_DURATION, SOFT_ARTIST_PENALTY_WEIGHT, TrackScript,
    WeightedAutopilotSeedOptions, WeightedSeed, active_rejected_ids, apply_soft_artist_penalty,
    are_adjacent_genre_families, classify_genre_family, classify_track_genre_family,
    decay_soft_artist_penalties, detect_track_script, is_altered_version, is_artist_match,
    is_non_music_noise, normalize_track_key, order_batch_coherently, order_batch_coherently_with,
    pick_autopilot_seeds, pick_weighted_autopilot_seeds, primary_artist_key,
    primary_artist_key_parts, rank_autopilot_candidates, rank_autopilot_candidates_detailed,
    rank_autopilot_candidates_detailed_with, rank_autopilot_candidates_with,
    rank_fallback_candidates, rank_fallback_candidates_detailed,
    rank_fallback_candidates_detailed_with, rank_fallback_candidates_with, resolve_station_user_id,
    revert_soft_artist_penalty,
};
pub use filter::{
    QUALITY_ACTIVE_BATCH, QUALITY_ACTIVE_TAIL_MS, QUALITY_DROP_SHARE, QUALITY_HITCH_MS,
    QUALITY_HITCHES, QUALITY_IDLE_WINDOW_MS, QUALITY_MAX_LEVEL, QUALITY_MIN_FPS, QUALITY_SETTLE_MS,
    QUALITY_STEP_SCORE, QualityGovernor, filter_visible_tracks, format_count, format_time,
    format_time_secs, is_track_hidden, resolve_quality_level, short_version,
};
pub use queue::QueueState;
pub use smart_shuffle::{
    artist_key, artist_key_parts, balanced_shuffle, balanced_shuffle_with_recent, space_batch,
};
