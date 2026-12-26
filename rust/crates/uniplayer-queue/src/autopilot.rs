//! Autopilot seed selection, duplicate normalization, noise detection, and multi-seed RRF ranking.
//!
//! Direct port of `src/renderer/src/lib/autopilot.ts`.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use regex::Regex;
use unicode_normalization::UnicodeNormalization;
use uniplayer_types::{AutopilotMode, AutopilotRejected, Playability, Track};

/// How long explicitly rejected or dismissed autopilot tracks stay suppressed (14 days).
pub const AUTOPILOT_REJECTED_TTL_MS: u64 = 14 * 24 * 60 * 60 * 1000;

const ALTERED_PATTERN: &str = r"(?i)\b(?:slowed|slowedreverb|sped\s*up|speed\s*up|spedup|nightcore|daycore|8d|reverb|bass\s*boost(?:ed)?|tik\s*tok\s+version|pitched|chopped\s*(?:&|and|n)\s*screwed|karaoke|instrumental|a\s*capp?ella|acapella|cover|live\s+(?:at|version))\b|(?:замедлен|ускорен|реверб|бас{1,2}\s*буст|караоке|минус|акапел+а)";

const NON_MUSIC_NOISE_PATTERN: &str = r"(?i)\b(?:podcast|interview|full\s+album|type\s+beat|snippet|teaser|audiobook|audio\s+book|radio\s+episode)\b|(?:подкаст|интервью|сниппет|аудиокниг)";

const SPOKEN_GENRE_PATTERN: &str =
    r"(?i)\b(?:spoken(?:\s*word)?|podcast|audiobook|audio\s+book|speech|news)\b";

const BRACKET_NOISE_PATTERN: &str = r"(?i)\b(?:slowed|slow|sped\s*up|speed\s*up|spedup|nightcore|daycore|reverb|remix|rmx|8d|feat|ft|featuring|prod|official|audio|video|lyrics?|edit|vip|bootleg|flip|mashup|instrumental|acoustic|live|explicit|clean|hq|hd|version|ver|bass\s*boost(?:ed)?|remaster(?:ed)?|original|mix|tik\s*tok|pitched|chopped|screwed|karaoke|a\s*capp?ella|acapella|cover)\b|(?:замедлен|ускорен|реверб|бас{1,2}\s*буст|караоке|минус|акапел+а)";

const TRAILING_NOISE_PATTERN: &str = r"(?i)(?:^|[\s\-–—|/]+)(?:\b(?:slowed(?:\s*(?:\+|&|and)?\s*reverb)?|sped\s*up|speed\s*up|spedup|nightcore|daycore|reverb|remix|rmx|8d(?:\s*audio)?|bass\s*boost(?:ed)?|tik\s*tok\s+version|pitched(?:\s*(?:up|down))?|chopped\s*(?:&|and|n)\s*screwed|karaoke|a\s*capp?ella|acapella)\b|(?:замедлен|ускорен|реверб|бас{1,2}\s*буст|караоке|минус|акапел+а)).*$";

const FEAT_NOISE_PATTERN: &str =
    r"(?i)\b(?:feat|ft|featuring|prod(?:\.\s*by|\s+by)?)\b\.?[^()\[\]{}]*";

const BRACKETS_PATTERN: &str = r"\([^()]*\)|\[[^\[\]]*\]|\{[^{}]*\}";

const COLLAPSE_NON_WORD_PATTERN: &str = r"[^\p{L}\p{N}]+";

const ARTIST_FEAT_TAIL_PATTERN: &str =
    r"(?i)(?:\s*[\[\({]\s*|\s+)(?:(?:feat|ft|featuring)\b\.?|prod\.?\s+by|prod\.)(?:\s|$).*$";

const ARTIST_COLLAB_TAIL_PATTERN: &str = r"(?i)\s+(?:x|&|vs\.?|with)\s+.*$";

const ARTIST_SEP_TAIL_PATTERN: &str = r"(?:\s*[,;]\s*|\s+/\s+).*$";

const ARTIST_TOPIC_TAIL_PATTERN: &str = r"(?i)\s*[-–—]\s*topic\s*$";

fn altered_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(ALTERED_PATTERN).ok()).as_ref()
}

fn non_music_noise_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(NON_MUSIC_NOISE_PATTERN).ok())
        .as_ref()
}

fn spoken_genre_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(SPOKEN_GENRE_PATTERN).ok())
        .as_ref()
}

fn bracket_noise_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(BRACKET_NOISE_PATTERN).ok())
        .as_ref()
}

fn trailing_noise_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(TRAILING_NOISE_PATTERN).ok())
        .as_ref()
}

fn feat_noise_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(FEAT_NOISE_PATTERN).ok())
        .as_ref()
}

fn brackets_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(BRACKETS_PATTERN).ok())
        .as_ref()
}

fn collapse_non_word_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(COLLAPSE_NON_WORD_PATTERN).ok())
        .as_ref()
}

fn artist_feat_tail_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(ARTIST_FEAT_TAIL_PATTERN).ok())
        .as_ref()
}

fn artist_collab_tail_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(ARTIST_COLLAB_TAIL_PATTERN).ok())
        .as_ref()
}

fn artist_sep_tail_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(ARTIST_SEP_TAIL_PATTERN).ok())
        .as_ref()
}

fn artist_topic_tail_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(ARTIST_TOPIC_TAIL_PATTERN).ok())
        .as_ref()
}

fn playability_rank(playability: Playability) -> u8 {
    match playability {
        Playability::Ok => 3,
        Playability::Drm => 2,
        Playability::Preview => 1,
        Playability::Blocked => 0,
    }
}

fn playability_score(playability: Playability) -> f64 {
    match playability {
        Playability::Ok => 2.0,
        Playability::Preview => -2.5,
        Playability::Drm => -1.5,
        Playability::Blocked => -5.0,
    }
}

fn strip_combining_marks(value: &str) -> String {
    value
        .to_lowercase()
        .nfkd()
        .filter(|ch| !('\u{0300}'..='\u{036f}').contains(ch))
        .collect()
}

fn strip_diacritics(value: &str) -> String {
    value
        .to_lowercase()
        .nfkd()
        .filter(|ch| {
            !('\u{0300}'..='\u{036f}').contains(ch) && !matches!(ch, '\'' | '’' | '‘' | '`' | '´')
        })
        .collect()
}

fn strip_noise_brackets(value: &str) -> String {
    let (Some(brackets), Some(noise)) = (brackets_re(), bracket_noise_re()) else {
        return value.to_string();
    };
    brackets
        .replace_all(value, |caps: &regex::Captures<'_>| {
            let segment = caps.get(0).map_or("", |m| m.as_str());
            if noise.is_match(segment) {
                " ".to_string()
            } else {
                segment.to_string()
            }
        })
        .into_owned()
}

fn collapse_words(value: &str) -> String {
    let replaced = match collapse_non_word_re() {
        Some(re) => re.replace_all(value, " ").into_owned(),
        None => value.to_string(),
    };
    replaced.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn replace_if_some(input: String, re: Option<&Regex>, rep: &str) -> String {
    match re {
        Some(compiled) => compiled.replace_all(&input, rep).into_owned(),
        None => input,
    }
}

/// Extracts the primary artist key by lowercasing, stripping combining diacritics, and dropping
/// collaboration tails and `- Topic` suffixes so collaborations and topic uploads share state.
pub fn primary_artist_key_parts(artist: &str, user_id: u64) -> String {
    let raw = artist.trim().to_lowercase();
    let mut normalized = strip_combining_marks(&raw);
    normalized = replace_if_some(normalized, artist_feat_tail_re(), "");
    normalized = replace_if_some(normalized, artist_collab_tail_re(), "");
    normalized = replace_if_some(normalized, artist_sep_tail_re(), "");
    normalized = replace_if_some(normalized, artist_topic_tail_re(), "");
    let normalized = normalized.split_whitespace().collect::<Vec<_>>().join(" ");

    if !normalized.is_empty() {
        return normalized;
    }
    if !raw.is_empty() {
        return raw;
    }
    format!("u:{user_id}")
}

/// Extracts the primary artist key for a [`Track`].
pub fn primary_artist_key(track: &Track) -> String {
    primary_artist_key_parts(&track.artist, track.user.id)
}

/// Returns `true` when a title indicates an altered-speed, spatial, or derivative edit (slowed,
/// sped up, nightcore, 8D, reverb, bass boosted, karaoke, instrumental, acapella, cover, live,
/// or Russian equivalents).
pub fn is_altered_version(title: &str) -> bool {
    altered_re().is_some_and(|re| re.is_match(&strip_diacritics(title)))
}

/// Returns `true` when a track looks like non-music noise (podcasts, interviews, full albums,
/// type beats, snippets, teasers, audiobooks, radio episodes, or tracks shorter than 30 seconds).
pub fn is_non_music_noise(title: &str, duration_ms: Option<u64>) -> bool {
    if let Some(ms) = duration_ms {
        if ms > 0 && ms < 30_000 {
            return true;
        }
    }
    non_music_noise_re().is_some_and(|re| re.is_match(&strip_diacritics(title)))
}

/// Produces a canonical `artist::title` key by lowercasing, stripping bracketed and trailing
/// edit tags, and removing punctuation so duplicate uploads collapse cleanly.
pub fn normalize_track_key(artist: &str, title: &str) -> String {
    let norm_artist = collapse_words(&replace_if_some(
        strip_diacritics(artist),
        feat_noise_re(),
        " ",
    ));
    let clean_title = strip_diacritics(title);
    let stripped_title = replace_if_some(
        replace_if_some(strip_noise_brackets(&clean_title), feat_noise_re(), " "),
        trailing_noise_re(),
        " ",
    );
    // Fall back to raw words when a title is purely a noise word (e.g. "(Remix)") so distinct
    // tracks do not collapse together.
    let collapsed = collapse_words(&stripped_title);
    let norm_title = if collapsed.is_empty() {
        collapse_words(&clean_title)
    } else {
        collapsed
    };
    if norm_title.is_empty() {
        return String::new();
    }
    format!("{norm_artist}::{norm_title}")
}

fn is_valid_track_id(id: Option<u64>) -> Option<u64> {
    id.filter(|&v| v > 0)
}

/// Selects up to 3 unique positive track IDs to seed related-track discovery: the session
/// anchor, the most recent genuinely completed track, and the tail track of the queue.
pub fn pick_autopilot_seeds(
    anchor_id: Option<u64>,
    completed_ids: &[u64],
    last_id: Option<u64>,
) -> Vec<u64> {
    let mut seeds = Vec::with_capacity(3);
    let push_valid = |seeds: &mut Vec<u64>, id: Option<u64>| {
        if let Some(v) = is_valid_track_id(id) {
            if !seeds.contains(&v) {
                seeds.push(v);
            }
        }
    };

    push_valid(&mut seeds, anchor_id);

    for &id in completed_ids.iter().rev() {
        if id > 0 && !seeds.contains(&id) {
            seeds.push(id);
            break;
        }
    }

    push_valid(&mut seeds, last_id);
    seeds.truncate(3);
    seeds
}

/// A seed track ID paired with its relative influence weight for Reciprocal Rank Fusion.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WeightedSeed {
    /// Positive track identifier.
    pub id: u64,
    /// Relative RRF influence weight.
    pub weight: f64,
}

/// Inputs for [`pick_weighted_autopilot_seeds`].
#[derive(Debug, Clone, Copy)]
pub struct WeightedAutopilotSeedOptions<'a> {
    /// Track ID that started the current listening session.
    pub anchor_id: Option<u64>,
    /// Marks the session anchor as aged so newer signals take precedence.
    pub anchor_stale: bool,
    /// Track IDs liked during the current session, oldest to newest.
    pub liked_session_ids: &'a [u64],
    /// Track IDs genuinely completed during the current session, oldest to newest.
    pub completed_ids: &'a [u64],
    /// Fallback track ID used only when fewer than two seeds were collected.
    pub fallback_id: Option<u64>,
    /// Maximum number of seeds to return.
    pub max_seeds: usize,
}

impl Default for WeightedAutopilotSeedOptions<'_> {
    fn default() -> Self {
        Self {
            anchor_id: None,
            anchor_stale: false,
            liked_session_ids: &[],
            completed_ids: &[],
            fallback_id: None,
            max_seeds: 3,
        }
    }
}

/// Selects prioritized, weighted seed tracks for Autopilot v2: most recent session like (1.35),
/// up to two recent unique completed tracks (1.2, 1.0), the anchor (1.1 or 0.65 when stale and
/// skipped if 2+ seeds exist), and a fallback only when fewer than 2 seeds were collected.
pub fn pick_weighted_autopilot_seeds(opts: &WeightedAutopilotSeedOptions<'_>) -> Vec<WeightedSeed> {
    if opts.max_seeds == 0 {
        return Vec::new();
    }

    let mut weights: HashMap<u64, f64> = HashMap::new();
    let mut order: Vec<u64> = Vec::new();

    let add_seed =
        |weights: &mut HashMap<u64, f64>, order: &mut Vec<u64>, id: Option<u64>, weight: f64| {
            let Some(v) = is_valid_track_id(id) else {
                return;
            };
            if let Some(prev) = weights.get_mut(&v) {
                if weight > *prev {
                    *prev = weight;
                }
            } else {
                weights.insert(v, weight);
                order.push(v);
            }
        };

    for &id in opts.liked_session_ids.iter().rev() {
        if id > 0 {
            add_seed(&mut weights, &mut order, Some(id), 1.35);
            break;
        }
    }

    let mut seen_completed: HashSet<u64> = HashSet::new();
    for &id in opts.completed_ids.iter().rev() {
        if seen_completed.len() >= 2 {
            break;
        }
        if id == 0 || !seen_completed.insert(id) {
            continue;
        }
        let slot_weight = if seen_completed.len() == 1 { 1.2 } else { 1.0 };
        add_seed(&mut weights, &mut order, Some(id), slot_weight);
    }

    if let Some(anchor) = is_valid_track_id(opts.anchor_id) {
        if !(opts.anchor_stale && order.len() >= 2) {
            let weight = if opts.anchor_stale { 0.65 } else { 1.1 };
            add_seed(&mut weights, &mut order, Some(anchor), weight);
        }
    }

    if order.len() < 2 {
        add_seed(&mut weights, &mut order, opts.fallback_id, 0.9);
    }

    order
        .into_iter()
        .take(opts.max_seeds)
        .filter_map(|id| {
            weights
                .get(&id)
                .copied()
                .map(|weight| WeightedSeed { id, weight })
        })
        .collect()
}

/// Returns the set of rejected track IDs whose timestamps remain within
/// [`AUTOPILOT_REJECTED_TTL_MS`] of `now_ms`.
pub fn active_rejected_ids(rejected: &[AutopilotRejected], now_ms: u64) -> HashSet<u64> {
    let cutoff = now_ms.saturating_sub(AUTOPILOT_REJECTED_TTL_MS);
    rejected
        .iter()
        .filter(|entry| entry.at >= cutoff)
        .map(|entry| entry.id)
        .collect()
}

/// Configuration for [`rank_autopilot_candidates`] and [`rank_autopilot_candidates_with`].
#[derive(Debug, Clone)]
pub struct RankAutopilotOptions {
    /// Recently played track IDs excluded from candidate results.
    pub recent_ids: HashSet<u64>,
    /// Canonical `artist::title` keys of recently played tracks.
    pub recent_title_keys: HashSet<String>,
    /// Artist keys already at the tail of the queue for cooldown spacing.
    pub tail_artists: Vec<String>,
    /// Artist keys penalized for early skips in this session.
    pub skipped_artists: HashMap<String, f64>,
    /// Duration of the session anchor track in milliseconds.
    pub anchor_duration_ms: Option<u64>,
    /// When `true`, derivative/altered edits are allowed as candidates.
    pub anchor_altered: bool,
    /// Maximum number of ranked tracks to return.
    pub limit: usize,
    /// Optional deterministic seed for ranking jitter.
    pub seed: Option<u64>,
    /// Relative RRF weights aligned with each list in `seed_lists`.
    pub seed_weights: Vec<f64>,
    /// Seed track metadata used for median duration, genre, and tag affinity.
    pub seed_tracks: Vec<Track>,
    /// Artist keys boosted from session likes or completions.
    pub boosted_artists: HashMap<String, f64>,
    /// Track IDs known to be liked by the user.
    pub liked_ids: HashSet<u64>,
    /// Familiar artist keys (`Some(set)` enables mode affinity checks against the set).
    pub familiar_artists: Option<HashSet<String>>,
    /// Immediately suppressed track IDs (e.g. rerolled this session).
    pub rejected_ids: HashSet<u64>,
    /// Persisted timestamped rejections filtered by [`AUTOPILOT_REJECTED_TTL_MS`] when `now_ms`
    /// is provided.
    pub autopilot_rejected: Vec<AutopilotRejected>,
    /// Current epoch timestamp in milliseconds used to decay `autopilot_rejected`.
    pub now_ms: Option<u64>,
    /// Ranking strategy.
    pub mode: AutopilotMode,
    /// When `true`, full playable streams are scored above previews, DRM, and blocked tracks.
    pub prefer_full_playable: bool,
    /// Soft cap on tracks from the same artist per batch before relaxing.
    pub max_per_artist: usize,
    /// Number of preceding artists checked for cooldown spacing.
    pub cooldown_window: usize,
}

impl Default for RankAutopilotOptions {
    fn default() -> Self {
        Self {
            recent_ids: HashSet::new(),
            recent_title_keys: HashSet::new(),
            tail_artists: Vec::new(),
            skipped_artists: HashMap::new(),
            anchor_duration_ms: None,
            anchor_altered: false,
            limit: 8,
            seed: None,
            seed_weights: Vec::new(),
            seed_tracks: Vec::new(),
            boosted_artists: HashMap::new(),
            liked_ids: HashSet::new(),
            familiar_artists: None,
            rejected_ids: HashSet::new(),
            autopilot_rejected: Vec::new(),
            now_ms: None,
            mode: AutopilotMode::Similar,
            prefer_full_playable: true,
            max_per_artist: 1,
            cooldown_window: 4,
        }
    }
}

fn median_duration(seed_tracks: &[Track], anchor_duration_ms: Option<u64>) -> Option<f64> {
    let mut durations: Vec<u64> = seed_tracks
        .iter()
        .map(|t| t.duration_ms)
        .filter(|&d| d > 0)
        .collect();
    durations.sort_unstable();

    if durations.is_empty() {
        return anchor_duration_ms.filter(|&d| d > 0).map(|d| d as f64);
    }

    let mid = durations.len() / 2;
    if durations.len() % 2 == 1 {
        durations.get(mid).map(|&d| d as f64)
    } else {
        let a = durations.get(mid.saturating_sub(1)).copied()? as f64;
        let b = durations.get(mid).copied()? as f64;
        Some((a + b) / 2.0)
    }
}

fn lookup_artist_map(map: &HashMap<String, f64>, artist: &str, raw_artist: &str) -> f64 {
    if let Some(&v) = map.get(artist) {
        return v;
    }
    if raw_artist != artist {
        return map.get(raw_artist).copied().unwrap_or(0.0);
    }
    0.0
}

fn has_artist(set: Option<&HashSet<String>>, artist: &str, raw_artist: &str) -> bool {
    let Some(set) = set else {
        return false;
    };
    set.contains(artist) || (raw_artist != artist && set.contains(raw_artist))
}

/// Ranks related-track candidates using [`primary_artist_key`] and jitter seeded from
/// `opts.seed` (or an OS-seeded PRNG when `opts.seed` is `None`).
pub fn rank_autopilot_candidates(
    seed_lists: &[Vec<Track>],
    opts: &RankAutopilotOptions,
) -> Vec<Track> {
    let mut rng = match opts.seed {
        Some(seed) => StdRng::seed_from_u64(seed),
        None => StdRng::from_rng(&mut rand::rng()),
    };
    rank_autopilot_candidates_with(seed_lists, opts, primary_artist_key, || rng.random::<f64>())
}

/// Deduplicates, filters, scores (RRF + co-occurrence, playability, genre/tag coherence, duration
/// proximity, engagement, mode, and user feedback), and orders related-track candidates while
/// enforcing artist caps and cooldown windows.
pub fn rank_autopilot_candidates_with<K, R>(
    seed_lists: &[Vec<Track>],
    opts: &RankAutopilotOptions,
    key_of: K,
    mut rng: R,
) -> Vec<Track>
where
    K: Fn(&Track) -> String,
    R: FnMut() -> f64,
{
    if opts.limit == 0 || seed_lists.is_empty() {
        return Vec::new();
    }

    let allow_altered = opts.anchor_altered;
    let allow_noise = opts
        .seed_tracks
        .iter()
        .any(|t| is_non_music_noise(&t.title, Some(t.duration_ms)));
    let max_per_artist = opts.max_per_artist.max(1);
    let target_duration_ms = median_duration(&opts.seed_tracks, opts.anchor_duration_ms);
    let long_anchor = opts.anchor_duration_ms.unwrap_or(0) > 600_000
        || target_duration_ms.is_some_and(|d| d > 600_000.0);

    let mut effective_rejected = opts.rejected_ids.clone();
    if let Some(now_ms) = opts.now_ms {
        effective_rejected.extend(active_rejected_ids(&opts.autopilot_rejected, now_ms));
    }

    let mut seed_genres: HashSet<String> = HashSet::new();
    let mut seed_tags: HashSet<String> = HashSet::new();
    let mut seed_is_spoken = false;
    for st in &opts.seed_tracks {
        if let Some(genre) = &st.genre {
            let g = collapse_words(&strip_diacritics(genre));
            if !g.is_empty() {
                if spoken_genre_re().is_some_and(|re| re.is_match(&g)) {
                    seed_is_spoken = true;
                }
                seed_genres.insert(g);
            }
        }
        if let Some(tags) = &st.tags {
            for tag in tags {
                let norm = collapse_words(&strip_diacritics(tag));
                if !norm.is_empty() {
                    seed_tags.insert(norm);
                }
            }
        }
    }

    struct Entry {
        track: Track,
        artist: String,
        raw_artist: String,
        is_liked: bool,
        seed_ranks: HashMap<usize, usize>,
    }

    let mut by_id: HashMap<u64, usize> = HashMap::new();
    let mut by_title: HashMap<String, usize> = HashMap::new();
    let mut entries: Vec<Entry> = Vec::new();

    for (seed_index, list) in seed_lists.iter().enumerate() {
        for (rank, track) in list.iter().enumerate() {
            if opts.recent_ids.contains(&track.id) {
                continue;
            }
            if effective_rejected.contains(&track.id) {
                continue;
            }
            if !allow_altered && is_altered_version(&track.title) {
                continue;
            }
            if !allow_noise && is_non_music_noise(&track.title, Some(track.duration_ms)) {
                continue;
            }

            let title_key = normalize_track_key(&track.artist, &track.title);
            if !title_key.is_empty() && opts.recent_title_keys.contains(&title_key) {
                continue;
            }

            let is_liked = opts.liked_ids.contains(&track.id);
            let existing_idx = by_id.get(&track.id).copied().or_else(|| {
                if title_key.is_empty() {
                    None
                } else {
                    by_title.get(&title_key).copied()
                }
            });

            if let Some(idx) = existing_idx {
                if let Some(existing) = entries.get_mut(idx) {
                    if playability_rank(track.playability)
                        > playability_rank(existing.track.playability)
                    {
                        existing.track = track.clone();
                        existing.artist = key_of(track);
                        existing.raw_artist = track.artist.trim().to_lowercase();
                    }
                    if is_liked {
                        existing.is_liked = true;
                    }
                    existing
                        .seed_ranks
                        .entry(seed_index)
                        .and_modify(|prev| {
                            if rank < *prev {
                                *prev = rank;
                            }
                        })
                        .or_insert(rank);
                }
                continue;
            }

            let idx = entries.len();
            let mut seed_ranks = HashMap::new();
            seed_ranks.insert(seed_index, rank);
            by_id.insert(track.id, idx);
            if !title_key.is_empty() {
                by_title.insert(title_key, idx);
            }
            entries.push(Entry {
                track: track.clone(),
                artist: key_of(track),
                raw_artist: track.artist.trim().to_lowercase(),
                is_liked,
                seed_ranks,
            });
        }
    }

    let candidate_entries: Vec<Entry> =
        if opts.mode == AutopilotMode::Discovery && !opts.liked_ids.is_empty() {
            let non_liked_count = entries.iter().filter(|entry| !entry.is_liked).count();
            if non_liked_count >= opts.limit {
                entries
                    .into_iter()
                    .filter(|entry| !entry.is_liked)
                    .collect()
            } else {
                entries
            }
        } else {
            entries
        };

    let mut scored: Vec<(Entry, f64)> = candidate_entries
        .into_iter()
        .map(|entry| {
            let track = &entry.track;

            let mut rrf = 0.0;
            for (&seed_index, &rank) in &entry.seed_ranks {
                let weight = opts.seed_weights.get(seed_index).copied().unwrap_or(1.0);
                rrf += weight * (12.0 / (12.0 + rank as f64));
            }
            let co_occurrence = (entry.seed_ranks.len().saturating_sub(1) as f64) * 2.5;

            let playability_bonus = if opts.prefer_full_playable {
                playability_score(track.playability)
            } else {
                0.0
            };

            let mut genre_tag_score = 0.0;
            if let Some(genre) = &track.genre {
                let cand_genre = collapse_words(&strip_diacritics(genre));
                if !cand_genre.is_empty() {
                    if seed_genres.contains(&cand_genre) {
                        genre_tag_score += 1.2;
                    }
                    if !seed_is_spoken
                        && spoken_genre_re().is_some_and(|re| re.is_match(&cand_genre))
                    {
                        genre_tag_score -= 2.0;
                    }
                }
            }
            if !seed_tags.is_empty() {
                if let Some(tags) = &track.tags {
                    let mut seen_cand_tags: HashSet<String> = HashSet::new();
                    let mut matches = 0usize;
                    for tag in tags {
                        let norm = collapse_words(&strip_diacritics(tag));
                        if !norm.is_empty()
                            && seed_tags.contains(&norm)
                            && seen_cand_tags.insert(norm)
                        {
                            matches += 1;
                        }
                    }
                    genre_tag_score += (matches as f64 * 0.4).min(0.8);
                }
            }

            let dur = track.duration_ms;
            let mut duration_score = 0.0;
            if !long_anchor && (60_000..=600_000).contains(&dur) {
                duration_score += 1.0;
            }
            if let Some(target) = target_duration_ms {
                let dur_f = dur as f64;
                if dur_f >= target * 0.5 && dur_f <= target * 1.8 {
                    duration_score += 0.4;
                }
            }
            if (dur > 0 && dur < 45_000) || (!long_anchor && dur > 720_000) {
                duration_score -= 2.0;
            }

            let mut engagement_score = 0.0;
            if let Some(plays) = track.plays {
                if plays < 50 {
                    engagement_score -= 0.8;
                } else {
                    engagement_score += ((plays as f64 + 1.0).log10() * 0.07).min(0.4);
                    if let Some(likes) = track.likes {
                        if plays > 0 {
                            let ratio = ((likes as f64 / plays as f64) * 5.0).clamp(0.0, 0.25);
                            engagement_score += ratio;
                        }
                    }
                }
            }

            let mut mode_bonus = 0.0;
            match opts.mode {
                AutopilotMode::Discovery => {
                    if opts.familiar_artists.is_some()
                        && !has_artist(
                            opts.familiar_artists.as_ref(),
                            &entry.artist,
                            &entry.raw_artist,
                        )
                    {
                        mode_bonus += 0.6;
                    }
                    if entry.is_liked {
                        mode_bonus -= 1.5;
                    }
                }
                AutopilotMode::Familiar => {
                    if has_artist(
                        opts.familiar_artists.as_ref(),
                        &entry.artist,
                        &entry.raw_artist,
                    ) || entry.is_liked
                    {
                        mode_bonus += 1.4;
                    }
                }
                AutopilotMode::Similar => {}
            }

            let skip_penalty =
                -4.0 * lookup_artist_map(&opts.skipped_artists, &entry.artist, &entry.raw_artist);
            let artist_boost = 2.2
                * lookup_artist_map(&opts.boosted_artists, &entry.artist, &entry.raw_artist)
                    .min(3.0);
            let jitter = rng()
                * if opts.mode == AutopilotMode::Discovery {
                    1.5
                } else {
                    1.0
                };

            let score = rrf
                + co_occurrence
                + playability_bonus
                + genre_tag_score
                + duration_score
                + engagement_score
                + mode_bonus
                + skip_penalty
                + artist_boost
                + jitter;

            (entry, score)
        })
        .collect();

    scored.sort_by(|a, b| b.1.total_cmp(&a.1));

    let mut selected: Vec<Track> = Vec::with_capacity(opts.limit.min(scored.len()));
    let mut recent_artists: Vec<String> = opts.tail_artists.clone();
    let mut artist_counts: HashMap<String, usize> = HashMap::new();
    let mut pool: Vec<Entry> = scored.into_iter().map(|(entry, _)| entry).collect();

    while selected.len() < opts.limit && !pool.is_empty() {
        let cooldown_start = recent_artists.len().saturating_sub(opts.cooldown_window);
        let cooldown_window = if opts.cooldown_window > 0 {
            recent_artists.get(cooldown_start..).unwrap_or(&[])
        } else {
            &[]
        };

        let mut pick_idx = pool.iter().position(|candidate| {
            if candidate.artist.is_empty() {
                return true;
            }
            let in_cooldown = cooldown_window.iter().any(|a| a == &candidate.artist);
            let at_cap =
                artist_counts.get(&candidate.artist).copied().unwrap_or(0) >= max_per_artist;
            !in_cooldown && !at_cap
        });

        // Relax max_per_artist first while keeping the cooldown window intact.
        if pick_idx.is_none() {
            pick_idx = pool.iter().position(|candidate| {
                candidate.artist.is_empty()
                    || !cooldown_window.iter().any(|a| a == &candidate.artist)
            });
        }

        // Relax the artist cooldown only when every remaining candidate is inside the window.
        let idx = pick_idx.unwrap_or(0);
        let picked = pool.remove(idx);
        if !picked.artist.is_empty() {
            *artist_counts.entry(picked.artist.clone()).or_insert(0) += 1;
        }
        recent_artists.push(picked.artist);
        selected.push(picked.track);
    }

    selected
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use uniplayer_types::UserRef;

    fn make_track(id: u64, artist: &str, title: &str) -> Track {
        Track {
            id,
            title: title.to_string(),
            artist: artist.to_string(),
            user: UserRef {
                id: id * 10,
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
            plays: Some(10_000),
            likes: Some(500),
        }
    }

    #[test]
    fn all_regexes_compile() {
        assert!(altered_re().is_some());
        assert!(non_music_noise_re().is_some());
        assert!(spoken_genre_re().is_some());
        assert!(bracket_noise_re().is_some());
        assert!(trailing_noise_re().is_some());
        assert!(feat_noise_re().is_some());
        assert!(brackets_re().is_some());
        assert!(collapse_non_word_re().is_some());
        assert!(artist_feat_tail_re().is_some());
        assert!(artist_collab_tail_re().is_some());
        assert!(artist_sep_tail_re().is_some());
        assert!(artist_topic_tail_re().is_some());
    }

    #[test]
    fn artist_and_title_normalization_helpers() {
        assert_eq!(
            primary_artist_key_parts("Beyoncé feat. Jay-Z - Topic", 42),
            "beyonce"
        );
        assert_eq!(primary_artist_key_parts("   ", 99), "u:99");
        assert!(is_altered_version("Midnight City (Slowed + Reverb)"));
        assert!(is_altered_version("Трек (замедленная версия)"));
        assert!(!is_altered_version("Midnight City"));
        assert!(is_non_music_noise("Episode 12 Podcast", None));
        assert!(is_non_music_noise("Short Clip", Some(15_000)));
        assert!(!is_non_music_noise("Full Song", Some(180_000)));
        assert_eq!(
            normalize_track_key("Artist feat. Guest", "My Song (Slowed + Reverb) [HQ]"),
            "artist::my song"
        );
        assert_eq!(normalize_track_key("Artist", "(Remix)"), "artist::remix");
    }

    #[test]
    fn seed_picking_prioritizes_weighted_signals() {
        assert_eq!(
            pick_autopilot_seeds(Some(1), &[2, 3, 1], Some(4)),
            vec![1, 3, 4]
        );
        let weighted = pick_weighted_autopilot_seeds(&WeightedAutopilotSeedOptions {
            anchor_id: Some(10),
            anchor_stale: true,
            liked_session_ids: &[20],
            completed_ids: &[30, 40, 50],
            fallback_id: Some(99),
            max_seeds: 3,
        });
        assert_eq!(
            weighted,
            vec![
                WeightedSeed {
                    id: 20,
                    weight: 1.35
                },
                WeightedSeed {
                    id: 50,
                    weight: 1.2
                },
                WeightedSeed {
                    id: 40,
                    weight: 1.0
                },
            ]
        );
    }

    #[test]
    fn rrf_ranking_prefers_cooccurrence_and_respects_decaying_rejections() {
        let mut t1 = make_track(1, "Artist A", "Track One");
        t1.genre = Some("Electronic".to_string());
        let t2 = make_track(2, "Artist B", "Track Two");
        let t3 = make_track(3, "Artist C", "Rejected Recently");
        let t4 = make_track(4, "Artist D", "Old Rejection");
        let mut seed_track = make_track(100, "Seed", "Seed Song");
        seed_track.genre = Some("Electronic".to_string());

        let now = 2_000_000_000_000_u64;
        let opts = RankAutopilotOptions {
            seed_tracks: vec![seed_track],
            autopilot_rejected: vec![
                AutopilotRejected {
                    id: 3,
                    at: now - 1_000,
                },
                AutopilotRejected {
                    id: 4,
                    at: now - AUTOPILOT_REJECTED_TTL_MS - 1_000,
                },
            ],
            now_ms: Some(now),
            limit: 4,
            ..Default::default()
        };

        let seed_lists = vec![
            vec![t2.clone(), t1.clone(), t3.clone()],
            vec![t1.clone(), t4.clone()],
        ];
        let ranked = rank_autopilot_candidates_with(&seed_lists, &opts, primary_artist_key, || 0.0);
        let ids: Vec<u64> = ranked.iter().map(|t| t.id).collect();
        assert_eq!(ids[0], 1, "co-occurring genre-matched track ranks first");
        assert!(!ids.contains(&3), "recently rejected track is suppressed");
        assert!(ids.contains(&4), "expired rejection is allowed again");
    }

    #[test]
    fn discovery_and_familiar_modes_shift_ranking() {
        let liked = make_track(1, "Familiar Artist", "Liked Song");
        let fresh = make_track(2, "New Artist", "Fresh Song");
        let mut liked_ids = HashSet::new();
        liked_ids.insert(1);
        let mut familiar = HashSet::new();
        familiar.insert("familiar artist".to_string());

        let discovery_opts = RankAutopilotOptions {
            liked_ids: liked_ids.clone(),
            familiar_artists: Some(familiar.clone()),
            mode: AutopilotMode::Discovery,
            limit: 1,
            ..Default::default()
        };
        let discovery = rank_autopilot_candidates_with(
            &[vec![liked.clone(), fresh.clone()]],
            &discovery_opts,
            primary_artist_key,
            || 0.0,
        );
        assert_eq!(discovery[0].id, 2);

        let familiar_opts = RankAutopilotOptions {
            liked_ids,
            familiar_artists: Some(familiar),
            mode: AutopilotMode::Familiar,
            limit: 1,
            ..Default::default()
        };
        let familiar_res = rank_autopilot_candidates_with(
            &[vec![fresh, liked]],
            &familiar_opts,
            primary_artist_key,
            || 0.0,
        );
        assert_eq!(familiar_res[0].id, 1);
    }

    #[test]
    fn artist_cooldown_spaces_same_artist_apart() {
        let a1 = make_track(1, "Same", "Song One");
        let a2 = make_track(2, "Same", "Song Two");
        let b1 = make_track(3, "Other", "Song Three");
        let opts = RankAutopilotOptions {
            limit: 3,
            max_per_artist: 1,
            cooldown_window: 4,
            ..Default::default()
        };
        let ranked =
            rank_autopilot_candidates_with(&[vec![a1, a2, b1]], &opts, primary_artist_key, || 0.0);
        let keys: Vec<String> = ranked.iter().map(primary_artist_key).collect();
        assert_eq!(keys, vec!["same", "other", "same"]);
    }
}
