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

/// Default number of new recommendations over which a "Less like this" soft artist penalty decays.
pub const SOFT_ARTIST_PENALTY_DURATION: u32 = 5;

/// Maximum score penalty applied to a soft-penalized artist at full remaining duration (`5/5`).
pub const SOFT_ARTIST_PENALTY_WEIGHT: f64 = 2.5;

/// Scoring algorithm version used by Autopilot ranking (`V2` legacy baseline vs `V3` rebalanced).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum AutopilotScoringVersion {
    /// Legacy v2 scoring weights and additive jitter.
    V2,
    /// Rebalanced v3 scoring weights, genre families, hard preview filter, and softmax sampling.
    #[default]
    V3,
}

/// Canonical high-level genre families mapped from SoundCloud's free-text genre strings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GenreFamily {
    /// Hip-hop, rap, trap, drill, phonk.
    Hiphop,
    /// House, techno, EDM, drum & bass, dubstep, trance, garage.
    Electronic,
    /// Rock, punk, indie, alternative, grunge, shoegaze.
    Rock,
    /// Pop, synthpop, hyperpop, k-pop, dance pop.
    Pop,
    /// R&B, soul, funk.
    Rnb,
    /// Ambient, lo-fi, chillhop, downtempo, instrumental.
    Chill,
    /// Jazz, blues, bossa nova.
    Jazz,
    /// Classical, orchestral, piano, symphonic.
    Classical,
    /// Metal, metalcore, deathcore, hardcore.
    Metal,
    /// Latin, reggaeton, salsa, baile funk.
    Latin,
    /// Country, americana, folk, bluegrass.
    Country,
    /// Reggae, dub, dancehall, ska.
    Reggae,
    /// Soundtrack, OST, score, game/anime music.
    Soundtrack,
}

impl GenreFamily {
    /// Canonical lowercase identifier matching the TypeScript `GenreFamily` union.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hiphop => "hiphop",
            Self::Electronic => "electronic",
            Self::Rock => "rock",
            Self::Pop => "pop",
            Self::Rnb => "rnb",
            Self::Chill => "chill",
            Self::Jazz => "jazz",
            Self::Classical => "classical",
            Self::Metal => "metal",
            Self::Latin => "latin",
            Self::Country => "country",
            Self::Reggae => "reggae",
            Self::Soundtrack => "soundtrack",
        }
    }
}

/// Canonical Unicode script family detected from a track's title (or artist fallback).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TrackScript {
    /// Predominantly Cyrillic script.
    Cyrillic,
    /// Predominantly Latin script.
    Latin,
    /// Predominantly Han, Hiragana, Katakana, or Hangul script.
    Cjk,
    /// Mixed scripts (2+ scripts >= 25%), other scripts, or no letters; always strictly neutral.
    Mixed,
}

impl TrackScript {
    /// Canonical lowercase identifier matching the TypeScript `TrackScript` union.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cyrillic => "cyrillic",
            Self::Latin => "latin",
            Self::Cjk => "cjk",
            Self::Mixed => "mixed",
        }
    }
}

/// Component-level score breakdown captured when an Autopilot candidate is selected.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AutopilotScoreBreakdown {
    /// Weighted Reciprocal Rank Fusion contribution.
    pub rrf: f64,
    /// Multi-seed co-occurrence bonus.
    pub co_occurrence: f64,
    /// Stream playability adjustment.
    pub playability: f64,
    /// Genre family and tag coherence contribution.
    pub genre_tag: f64,
    /// Duration proximity and extreme-length adjustment.
    pub duration: f64,
    /// Play count and like-ratio engagement adjustment.
    pub engagement: f64,
    /// Autopilot mode (`similar` / `discovery` / `familiar`) bonus.
    pub mode_bonus: f64,
    /// Script mismatch penalty.
    pub script_penalty: f64,
    /// Popularity gap penalty.
    pub popularity_penalty: f64,
    /// Early-skip penalty for the artist.
    pub skip_penalty: f64,
    /// Soft decaying "Less like this" session penalty for the artist.
    pub soft_artist_penalty: f64,
    /// In-session artist like boost.
    pub artist_boost: f64,
    /// Total candidate score (including v2 jitter when scoring in v2 mode).
    pub total: f64,
}

/// Detailed ranking result returned by [`rank_autopilot_candidates_detailed`].
#[derive(Debug, Clone, PartialEq)]
pub struct RankedAutopilotCandidate {
    /// Selected track.
    pub track: Track,
    /// Provenance seed track IDs that suggested this candidate.
    pub seed_ids: Vec<u64>,
    /// Classified genre family of the selected track, or `None` when neutral.
    pub genre_family: Option<GenreFamily>,
    /// Component-level score breakdown.
    pub breakdown: AutopilotScoreBreakdown,
    /// Optional reason when station pacing deviated from the primary artist (e.g. `"primary_catalog_exhausted"`).
    pub station_deviation_reason: Option<String>,
}

const ALTERED_PATTERN: &str = r"(?i)\b(?:slowed|slowedreverb|sped\s*up|speed\s*up|spedup|nightcore|daycore|8d|reverb|bass\s*boost(?:ed)?|tik\s*tok\s+version|pitched|chopped\s*(?:&|and|n)\s*screwed|karaoke|instrumental|a\s*capp?ella|acapella|cover|live\s+(?:at|version))\b|(?:замедлен|ускорен|реверб|бас{1,2}\s*буст|караоке|минус|акапел+а)";

const NON_MUSIC_NOISE_PATTERN: &str = r"(?i)\b(?:podcast|interview|full\s+album|type\s+beat|snippet|teaser|audiobook|audio\s+book|radio\s+episode)\b|(?:подкаст|интервью|сниппет|аудиокниг)";

const SPOKEN_GENRE_PATTERN: &str =
    r"(?i)\b(?:spoken(?:\s*word)?|podcast|audiobook|audio\s*book|speech|news)\b";

const NEUTRAL_GENRE_PATTERN: &str = r"^(?:other|none|unknown|misc|various|другое|разное)$";

const GENRE_FAMILY_PATTERNS: &[(GenreFamily, &str)] = &[
    (
        GenreFamily::Metal,
        r" (?:metal|metalcore|deathcore|hardcore|heavy metal|black metal|death metal|thrash|doom|djent|nu metal|grindcore|метал) ",
    ),
    (
        GenreFamily::Chill,
        r" (?:ambient|lofi|lo fi|chill|chillout|chillwave|chillhop|downtempo|instrumental|study|sleep|meditation|лаунж|эмбиент|лоу фай|чилл?) ",
    ),
    (
        GenreFamily::Hiphop,
        r" (?:hip ?hop|rap|trap|drill|phonk|boom ?bap|cloud rap|mumble|grime|gangsta|underground rap|plugg|rage|emo rap|рэп|хип хоп|трэп|фонк|дрилл?|кальян|андеграунд рэп) ",
    ),
    (
        GenreFamily::Rnb,
        r" (?:r ?b|rnb|rhythm and blues|soul|neo soul|funk|motown|соул|фанк) ",
    ),
    (
        GenreFamily::Pop,
        r" (?:synth ?pop|hyper ?pop|electro ?pop|dance ?pop|indie ?pop|dream ?pop|k ?pop|j ?pop|c ?pop|europop|glitchcore|digicore|pop|поп|попса|гиперпоп) ",
    ),
    (
        GenreFamily::Electronic,
        r" (?:electronic|edm|house|tech house|deep house|future house|techno|dnb|drum (?:and )?bass|jungle|trance|psytrance|dubstep|riddim|electro|garage|uk garage|ukg|idm|breakbeat|breaks|hardstyle|synthwave|retrowave|vaporwave|future bass|bass music|witch house|darkwave|coldwave|club|dance|электрон\p{L}*|хаус|техно|транс|дабстеп|драм н бэйс|вичуха|дарквейв) ",
    ),
    (
        GenreFamily::Rock,
        r" (?:rock|punk|pop punk|post punk|indie|alternative|alt rock|grunge|shoegaze|emo|britpop|classic rock|hard rock|psychedelic|garage rock|math rock|рок|панк|пост панк|постпанк|инди|альтернатив\p{L}*|шугейз|эмо) ",
    ),
    (
        GenreFamily::Jazz,
        r" (?:jazz|bebop|swing|bossa nova|fusion|blues|джаз|блюз) ",
    ),
    (
        GenreFamily::Classical,
        r" (?:classical|orchestra\p{L}*|symphon\p{L}*|piano|opera|baroque|chamber|классик\p{L}*) ",
    ),
    (
        GenreFamily::Latin,
        r" (?:latin|reggaeton|salsa|bachata|cumbia|baile funk|brazilian|latin pop|urbano|латино|реггетон) ",
    ),
    (
        GenreFamily::Country,
        r" (?:country|americana|bluegrass|folk|singer songwriter|acoustic|кантри|фолк) ",
    ),
    (
        GenreFamily::Reggae,
        r" (?:reggae|dub|dancehall|ska|ragga|регги|даб) ",
    ),
    (
        GenreFamily::Soundtrack,
        r" (?:soundtrack|ost|score|film|movie|anime|game|video game|vgm|саундтрек) ",
    ),
];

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

const ARTIST_COLLAB_SPLIT_PATTERN: &str = r"(?i)(?:\s*[,;/+]\s*|\s+(?:x|&|vs\.?|with|(?:feat|ft|featuring|prod(?:\.\s*by|\s+by)?)\b\.?)\s*|\s*[\[\({]\s*(?:feat|ft|featuring|prod(?:\.\s*by|\s+by)?)\b\.?\s*)";

const TITLE_FEAT_SEGMENT_PATTERN: &str =
    r"(?i)(?:^|[\s\[\({])(?:feat|ft|featuring)\b\.?\s+([^()\[\]{}]+)";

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

fn neutral_genre_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(NEUTRAL_GENRE_PATTERN).ok())
        .as_ref()
}

fn genre_family_res() -> &'static [(GenreFamily, Option<Regex>)] {
    static RULES: OnceLock<Vec<(GenreFamily, Option<Regex>)>> = OnceLock::new();
    RULES.get_or_init(|| {
        GENRE_FAMILY_PATTERNS
            .iter()
            .map(|&(family, pat)| (family, Regex::new(pat).ok()))
            .collect()
    })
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

fn artist_collab_split_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(ARTIST_COLLAB_SPLIT_PATTERN).ok())
        .as_ref()
}

fn title_feat_segment_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(TITLE_FEAT_SEGMENT_PATTERN).ok())
        .as_ref()
}

fn letter_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\p{L}").ok()).as_ref()
}

fn cyrillic_char_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\p{Cyrillic}").ok()).as_ref()
}

fn latin_char_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\p{Latin}").ok()).as_ref()
}

fn cjk_char_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[\p{Han}\p{Hiragana}\p{Katakana}\p{Hangul}]").ok())
        .as_ref()
}

fn detect_script_from_text(text: &str) -> Option<TrackScript> {
    let letter = letter_re()?;
    let cyr_re = cyrillic_char_re()?;
    let lat_re = latin_char_re()?;
    let cjk_re = cjk_char_re()?;

    let mut cyrillic = 0usize;
    let mut latin = 0usize;
    let mut cjk = 0usize;
    let mut other = 0usize;
    let mut total = 0usize;

    for m in letter.find_iter(text) {
        total += 1;
        let ch = m.as_str();
        if cyr_re.is_match(ch) {
            cyrillic += 1;
        } else if lat_re.is_match(ch) {
            latin += 1;
        } else if cjk_re.is_match(ch) {
            cjk += 1;
        } else {
            other += 1;
        }
    }

    if total == 0 {
        return None;
    }

    let major_count = usize::from(cyrillic * 4 >= total)
        + usize::from(latin * 4 >= total)
        + usize::from(cjk * 4 >= total)
        + usize::from(other * 4 >= total);
    if major_count >= 2 {
        return Some(TrackScript::Mixed);
    }
    if cyrillic * 4 >= total {
        return Some(TrackScript::Cyrillic);
    }
    if latin * 4 >= total {
        return Some(TrackScript::Latin);
    }
    if cjk * 4 >= total {
        return Some(TrackScript::Cjk);
    }
    Some(TrackScript::Mixed)
}

/// Detects the primary Unicode script of a track by inspecting title letters first and falling
/// back to `artist` only when `title` contains no letters. Returns [`TrackScript::Mixed`] when
/// two or more scripts reach 25% of letters or no recognized script dominates.
pub fn detect_track_script(title: &str, artist: &str) -> TrackScript {
    detect_script_from_text(title)
        .or_else(|| detect_script_from_text(artist))
        .unwrap_or(TrackScript::Mixed)
}

fn resolve_dominant_seed_script(seed_tracks: &[Track]) -> Option<TrackScript> {
    let mut cyrillic = 0usize;
    let mut latin = 0usize;
    let mut cjk = 0usize;
    let mut non_mixed = 0usize;

    for st in seed_tracks {
        match detect_track_script(&st.title, &st.artist) {
            TrackScript::Mixed => {}
            TrackScript::Cyrillic => {
                cyrillic += 1;
                non_mixed += 1;
            }
            TrackScript::Latin => {
                latin += 1;
                non_mixed += 1;
            }
            TrackScript::Cjk => {
                cjk += 1;
                non_mixed += 1;
            }
        }
    }

    if non_mixed == 0 {
        return None;
    }
    if cyrillic * 10 >= non_mixed * 7 {
        return Some(TrackScript::Cyrillic);
    }
    if latin * 10 >= non_mixed * 7 {
        return Some(TrackScript::Latin);
    }
    if cjk * 10 >= non_mixed * 7 {
        return Some(TrackScript::Cjk);
    }
    None
}

fn median_seed_log_plays(seed_tracks: &[Track]) -> Option<f64> {
    let mut logs: Vec<f64> = seed_tracks
        .iter()
        .filter_map(|t| t.plays.filter(|&p| p > 0))
        .map(|p| (p as f64 + 1.0).log10())
        .collect();
    if logs.is_empty() {
        return None;
    }
    logs.sort_by(f64::total_cmp);
    let mid = logs.len() / 2;
    if logs.len() % 2 == 1 {
        logs.get(mid).copied()
    } else {
        let a = logs.get(mid.saturating_sub(1)).copied()?;
        let b = logs.get(mid).copied()?;
        Some((a + b) / 2.0)
    }
}

fn playability_rank(playability: Playability) -> u8 {
    match playability {
        Playability::Ok => 3,
        Playability::Drm => 2,
        Playability::Preview => 1,
        Playability::Blocked => 0,
    }
}

fn playability_score(playability: Playability, version: AutopilotScoringVersion) -> f64 {
    match (version, playability) {
        (AutopilotScoringVersion::V3, Playability::Ok) => 1.2,
        (AutopilotScoringVersion::V2, Playability::Ok) => 2.0,
        (_, Playability::Preview) => -2.5,
        (_, Playability::Drm) => -1.5,
        (_, Playability::Blocked) => -5.0,
    }
}

fn default_temperature(mode: AutopilotMode) -> f64 {
    match mode {
        AutopilotMode::Similar => 0.38,
        AutopilotMode::Familiar => 0.32,
        AutopilotMode::Discovery => 1.0,
    }
}

fn softmax_top_k(mode: AutopilotMode) -> usize {
    match mode {
        AutopilotMode::Similar => 6,
        AutopilotMode::Familiar => 5,
        AutopilotMode::Discovery => 12,
    }
}

/// Returns `true` when two distinct genre families are soft-adjacent (e.g. `electronic` and `pop`,
/// or `rnb` and `hiphop`) so cross-overs incur only a gentle penalty rather than a hard vibe clash.
pub const fn are_adjacent_genre_families(a: GenreFamily, b: GenreFamily) -> bool {
    matches!(
        (a, b),
        (GenreFamily::Electronic, GenreFamily::Pop)
            | (GenreFamily::Pop, GenreFamily::Electronic)
            | (GenreFamily::Electronic, GenreFamily::Chill)
            | (GenreFamily::Chill, GenreFamily::Electronic)
            | (GenreFamily::Rock, GenreFamily::Pop)
            | (GenreFamily::Pop, GenreFamily::Rock)
            | (GenreFamily::Rock, GenreFamily::Metal)
            | (GenreFamily::Metal, GenreFamily::Rock)
            | (GenreFamily::Rnb, GenreFamily::Pop)
            | (GenreFamily::Pop, GenreFamily::Rnb)
            | (GenreFamily::Rnb, GenreFamily::Hiphop)
            | (GenreFamily::Hiphop, GenreFamily::Rnb)
            | (GenreFamily::Jazz, GenreFamily::Chill)
            | (GenreFamily::Chill, GenreFamily::Jazz)
            | (GenreFamily::Jazz, GenreFamily::Rnb)
            | (GenreFamily::Rnb, GenreFamily::Jazz)
            | (GenreFamily::Pop, GenreFamily::Latin)
            | (GenreFamily::Latin, GenreFamily::Pop)
            | (GenreFamily::Rock, GenreFamily::Country)
            | (GenreFamily::Country, GenreFamily::Rock)
    )
}

/// Classifies a free-text SoundCloud genre string into a canonical genre family, returning `None`
/// for empty, `"Other"`, `"None"`, `"Unknown"`, spoken, or unrecognized labels so they stay neutral.
pub fn classify_genre_family(genre: Option<&str>) -> Option<GenreFamily> {
    let raw = genre?;
    let normalized = collapse_words(&strip_diacritics(raw));
    if normalized.is_empty()
        || neutral_genre_re().is_some_and(|re| re.is_match(&normalized))
        || spoken_genre_re().is_some_and(|re| re.is_match(&normalized))
    {
        return None;
    }
    let padded = format!(" {normalized} ");
    for (family, re) in genre_family_res() {
        if re
            .as_ref()
            .is_some_and(|compiled| compiled.is_match(&padded))
        {
            return Some(*family);
        }
    }
    None
}

/// Classifies a track into a canonical genre family by checking its `genre` string first and
/// falling back to its normalized `tags` when `genre` is empty, neutral, or unrecognized.
pub fn classify_track_genre_family(
    genre: Option<&str>,
    tags: Option<&[String]>,
) -> Option<GenreFamily> {
    if let Some(raw) = genre {
        let normalized = collapse_words(&strip_diacritics(raw));
        if !normalized.is_empty() && spoken_genre_re().is_some_and(|re| re.is_match(&normalized)) {
            return None;
        }
    }
    if let Some(fam) = classify_genre_family(genre) {
        return Some(fam);
    }
    let raw_tags = tags?;
    for tag in raw_tags {
        if let Some(fam) = classify_genre_family(Some(tag.as_str())) {
            return Some(fam);
        }
    }
    None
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

fn normalize_single_artist_token(token: &str) -> String {
    let cleaned = token.trim().trim_end_matches([']', ')', '}']).trim();
    let cleaned = replace_if_some(cleaned.to_string(), artist_topic_tail_re(), "");
    let cleaned = cleaned.trim();
    if cleaned.is_empty() {
        return String::new();
    }
    primary_artist_key_parts(cleaned, 0)
}

/// Returns `Some(seed.user.id)` ONLY when the uploader's username matches `station_artist_key`
/// (confirming the account belongs to the artist rather than a label, distributor, or repost channel).
pub fn resolve_station_user_id(seed: &Track, station_artist_key: Option<&str>) -> Option<u64> {
    if seed.user.id == 0 {
        return None;
    }
    let target = match station_artist_key {
        Some(key) => normalize_single_artist_token(key),
        None => primary_artist_key(seed),
    };
    if target.is_empty() {
        return None;
    }
    let uploader_key = normalize_single_artist_token(&seed.user.username);
    if !uploader_key.is_empty() && uploader_key == target {
        Some(seed.user.id)
    } else {
        None
    }
}

/// Returns `true` when `track` belongs to `station_artist_key` via primary artist, credited
/// collaborations in `artist` or `feat.`/`ft.` credits in `title`, or a confirmed artist
/// `user.id` whose uploader name agrees with `track.artist` (never matching label uploads to
/// unrelated credited artists).
pub fn is_artist_match(
    track: &Track,
    station_artist_key: Option<&str>,
    confirmed_user_id: Option<u64>,
) -> bool {
    let Some(raw_key) = station_artist_key else {
        return false;
    };
    let target_key = normalize_single_artist_token(raw_key);
    if target_key.is_empty() {
        return false;
    }

    if primary_artist_key(track) == target_key {
        return true;
    }

    if !track.artist.is_empty() {
        if let Some(split_re) = artist_collab_split_re() {
            for part in split_re.split(&track.artist) {
                if normalize_single_artist_token(part) == target_key {
                    return true;
                }
            }
        }
    }

    if !track.title.is_empty() {
        if let Some(feat_re) = title_feat_segment_re() {
            for caps in feat_re.captures_iter(&track.title) {
                let raw_seg = caps.get(1).map_or("", |m| m.as_str());
                let seg = replace_if_some(raw_seg.to_string(), trailing_noise_re(), " ");
                let seg = seg.trim();
                if seg.is_empty() {
                    continue;
                }
                if let Some(split_re) = artist_collab_split_re() {
                    for part in split_re.split(seg) {
                        if normalize_single_artist_token(part) == target_key {
                            return true;
                        }
                    }
                } else if normalize_single_artist_token(seg) == target_key {
                    return true;
                }
            }
        }
    }

    if let Some(uid) = confirmed_user_id {
        if uid > 0 && track.user.id == uid {
            let uploader_key = normalize_single_artist_token(&track.user.username);
            let track_artist_norm = if track.artist.trim().is_empty() {
                uploader_key.clone()
            } else {
                primary_artist_key(track)
            };
            if !uploader_key.is_empty() && track_artist_norm == uploader_key {
                return true;
            }
        }
    }

    false
}

fn normalize_penalty_artist_key(artist_key: &str) -> String {
    artist_key.trim().to_lowercase()
}

/// Sets or refreshes a soft decaying session penalty for `artist_key` (default 5 new recommendations).
pub fn apply_soft_artist_penalty(map: &mut HashMap<String, u32>, artist_key: &str, duration: u32) {
    let key = normalize_penalty_artist_key(artist_key);
    if key.is_empty() || duration == 0 {
        return;
    }
    let count = duration.clamp(1, SOFT_ARTIST_PENALTY_DURATION);
    map.entry(key)
        .and_modify(|prev| *prev = (*prev).max(count))
        .or_insert(count);
}

/// Restores an artist's soft penalty count to `previous_remaining` (or removes it when `0`).
pub fn revert_soft_artist_penalty(
    map: &mut HashMap<String, u32>,
    artist_key: &str,
    previous_remaining: u32,
) {
    let key = normalize_penalty_artist_key(artist_key);
    if key.is_empty() {
        return;
    }
    if previous_remaining == 0 {
        map.remove(&key);
    } else {
        map.insert(key, previous_remaining.min(SOFT_ARTIST_PENALTY_DURATION));
    }
}

/// Decrements every active soft artist penalty by `picked_count` after new recommendations are
/// emitted, removing entries that reach 0 so the artist becomes fully available again.
pub fn decay_soft_artist_penalties(map: &mut HashMap<String, u32>, picked_count: u32) {
    if picked_count == 0 || map.is_empty() {
        return;
    }
    map.retain(|_, remaining| {
        if *remaining <= picked_count {
            false
        } else {
            *remaining -= picked_count;
            true
        }
    });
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
    /// Marks the session anchor as aged so newer signals take precedence in legacy mode.
    pub anchor_stale: bool,
    /// Number of tracks played since session start for smooth anchor decay.
    pub tracks_played_since_start: Option<usize>,
    /// When `true`, the anchor is a station seed that stays pinned first at weight `1.1`.
    pub is_station: bool,
    /// Representative track IDs from the originating context profile (oldest to newest).
    pub profile_ids: Option<&'a [u64]>,
    /// Track IDs liked during the current session, oldest to newest.
    pub liked_session_ids: &'a [u64],
    /// Non-autopilot track IDs genuinely completed during the current session, oldest to newest.
    pub completed_ids: &'a [u64],
    /// Autopilot-zone track IDs completed with a strong signal (enter at `0.75×` weight).
    pub autopilot_completed_ids: Option<&'a [u64]>,
    /// Fallback track ID used only when fewer than two seeds were collected.
    pub fallback_id: Option<u64>,
    /// Optional per-seed session weight multipliers clamped to `[0.2, 1.6]`.
    pub seed_multipliers: Option<&'a HashMap<u64, f64>>,
    /// Maximum number of seeds to return.
    pub max_seeds: usize,
}

impl Default for WeightedAutopilotSeedOptions<'_> {
    fn default() -> Self {
        Self {
            anchor_id: None,
            anchor_stale: false,
            tracks_played_since_start: None,
            is_station: false,
            profile_ids: None,
            liked_session_ids: &[],
            completed_ids: &[],
            autopilot_completed_ids: None,
            fallback_id: None,
            seed_multipliers: None,
            max_seeds: 3,
        }
    }
}

fn clamp_seed_multiplier(mult: Option<f64>) -> f64 {
    match mult {
        Some(v) if v.is_finite() => v.clamp(0.2, 1.6),
        _ => 1.0,
    }
}

/// Selects prioritized, weighted seed tracks for Autopilot: preserves legacy behavior when only
/// legacy fields are supplied, and otherwise mixes stable context profile seeds (smoothly decaying
/// the non-station anchor down to a 0.5 floor, or keeping station seeds pinned at 1.1, plus up to
/// 2 distinct profile tracks at 0.95 / 0.85 when `max_seeds > 3`) with fresh signals (session like
/// at 1.35, recent completions at 1.2 / 1.0, or 0.75× autopilot completions).
pub fn pick_weighted_autopilot_seeds(opts: &WeightedAutopilotSeedOptions<'_>) -> Vec<WeightedSeed> {
    if opts.max_seeds == 0 {
        return Vec::new();
    }

    let enhanced_mode = opts.is_station
        || opts.tracks_played_since_start.is_some()
        || opts.profile_ids.is_some()
        || opts.autopilot_completed_ids.is_some();

    let mult_of = |id: u64| -> f64 {
        clamp_seed_multiplier(opts.seed_multipliers.and_then(|m| m.get(&id).copied()))
    };

    if !enhanced_mode {
        let mut weights: HashMap<u64, f64> = HashMap::new();
        let mut order: Vec<u64> = Vec::new();

        let add_seed = |weights: &mut HashMap<u64, f64>,
                        order: &mut Vec<u64>,
                        id: Option<u64>,
                        weight: f64| {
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
        let mut extra_completed: Vec<(u64, f64)> = Vec::new();
        for &id in opts.completed_ids.iter().rev() {
            if id == 0 || !seen_completed.insert(id) {
                continue;
            }
            if seen_completed.len() <= 2 {
                let slot_weight = if seen_completed.len() == 1 { 1.2 } else { 1.0 };
                add_seed(&mut weights, &mut order, Some(id), slot_weight);
            } else if opts.max_seeds > 3 {
                let w = (1.0 - 0.15 * ((seen_completed.len() - 2) as f64)).max(0.5);
                extra_completed.push((id, w));
            } else {
                break;
            }
        }

        if let Some(anchor) = is_valid_track_id(opts.anchor_id) {
            if !(opts.anchor_stale && order.len() >= 2) {
                let weight = if opts.anchor_stale { 0.65 } else { 1.1 };
                add_seed(&mut weights, &mut order, Some(anchor), weight);
            }
        }

        for (id, weight) in extra_completed {
            if order.len() >= opts.max_seeds {
                break;
            }
            add_seed(&mut weights, &mut order, Some(id), weight);
        }

        if order.len() < 2 {
            add_seed(&mut weights, &mut order, opts.fallback_id, 0.9);
        }

        return order
            .into_iter()
            .take(opts.max_seeds)
            .filter_map(|id| {
                weights.get(&id).copied().map(|weight| WeightedSeed {
                    id,
                    weight: weight * mult_of(id),
                })
            })
            .collect();
    }

    let anchor_id = is_valid_track_id(opts.anchor_id);
    let anchor_weight = if opts.is_station {
        1.1
    } else if let Some(played) = opts.tracks_played_since_start {
        (1.1 - 0.04 * (played.saturating_sub(2) as f64)).max(0.5)
    } else if opts.anchor_stale {
        0.65
    } else {
        1.1
    };

    let mut profile_pool: Vec<(u64, f64)> = Vec::new();
    let mut extra_profile_pool: Vec<(u64, f64)> = Vec::new();
    let mut profile_seen: HashSet<u64> = HashSet::new();
    if let Some(anchor) = anchor_id {
        profile_seen.insert(anchor);
        profile_pool.push((anchor, anchor_weight));
    }
    if let Some(profile_ids) = opts.profile_ids {
        let mut distinct_profile_idx: usize = 0;
        for &id in profile_ids.iter().rev() {
            if id == 0 || !profile_seen.insert(id) {
                continue;
            }
            if opts.max_seeds > 3 {
                if distinct_profile_idx == 0 {
                    profile_pool.push((id, 0.95));
                } else if distinct_profile_idx == 1 {
                    profile_pool.push((id, 0.85));
                } else {
                    let extra_weight = (0.85 - 0.1 * ((distinct_profile_idx - 1) as f64)).max(0.5);
                    extra_profile_pool.push((id, extra_weight));
                }
                distinct_profile_idx += 1;
            } else {
                profile_pool.push((id, 1.0));
            }
        }
    }

    let mut fresh_pool: Vec<(u64, f64)> = Vec::new();
    let mut fresh_weights: HashMap<u64, f64> = HashMap::new();
    let mut push_fresh = |id: Option<u64>, weight: f64| {
        let Some(v) = is_valid_track_id(id) else {
            return;
        };
        if let Some(prev) = fresh_weights.get_mut(&v) {
            if weight > *prev {
                *prev = weight;
                if let Some(entry) = fresh_pool.iter_mut().find(|(eid, _)| *eid == v) {
                    entry.1 = weight;
                }
            }
        } else {
            fresh_weights.insert(v, weight);
            fresh_pool.push((v, weight));
        }
    };

    for &id in opts.liked_session_ids.iter().rev() {
        if id > 0 {
            push_fresh(Some(id), 1.35);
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
        push_fresh(Some(id), if seen_completed.len() == 1 { 1.2 } else { 1.0 });
    }

    if let Some(ap_completed) = opts.autopilot_completed_ids {
        let mut seen_ap: HashSet<u64> = HashSet::new();
        for &id in ap_completed.iter().rev() {
            if seen_ap.len() >= 2 {
                break;
            }
            if id == 0 || !seen_ap.insert(id) {
                continue;
            }
            let base = if seen_ap.len() == 1 { 1.2 } else { 1.0 };
            push_fresh(Some(id), base * 0.75);
        }
    }

    let mut weights: HashMap<u64, f64> = HashMap::new();
    let mut order: Vec<u64> = Vec::new();
    let add_selected =
        |weights: &mut HashMap<u64, f64>, order: &mut Vec<u64>, id: u64, weight: f64| {
            if let Some(prev) = weights.get_mut(&id) {
                if weight > *prev {
                    *prev = weight;
                }
            } else {
                weights.insert(id, weight);
                order.push(id);
            }
        };

    let has_distinct_fresh = fresh_pool.iter().any(|&(id, _)| Some(id) != anchor_id);
    let reserve_fresh = usize::from(opts.max_seeds >= 2 && has_distinct_fresh);
    let profile_target = 2.min(opts.max_seeds.saturating_sub(reserve_fresh));

    for &(id, weight) in &profile_pool {
        if order.len() >= profile_target {
            break;
        }
        let effective = fresh_weights
            .get(&id)
            .copied()
            .filter(|&w| w > weight)
            .unwrap_or(weight);
        add_selected(&mut weights, &mut order, id, effective);
    }

    if order.len() < opts.max_seeds {
        for &(id, weight) in &fresh_pool {
            if weights.contains_key(&id) {
                add_selected(&mut weights, &mut order, id, weight);
            } else {
                add_selected(&mut weights, &mut order, id, weight);
                break;
            }
        }
    }

    for &(id, weight) in &profile_pool {
        if order.len() >= opts.max_seeds {
            break;
        }
        let effective = fresh_weights
            .get(&id)
            .copied()
            .filter(|&w| w > weight)
            .unwrap_or(weight);
        add_selected(&mut weights, &mut order, id, effective);
    }
    for &(id, weight) in &fresh_pool {
        if order.len() >= opts.max_seeds {
            break;
        }
        add_selected(&mut weights, &mut order, id, weight);
    }
    for &(id, weight) in &extra_profile_pool {
        if order.len() >= opts.max_seeds {
            break;
        }
        let effective = fresh_weights
            .get(&id)
            .copied()
            .filter(|&w| w > weight)
            .unwrap_or(weight);
        add_selected(&mut weights, &mut order, id, effective);
    }
    if order.len() < 2 {
        if let Some(fb) = is_valid_track_id(opts.fallback_id) {
            add_selected(&mut weights, &mut order, fb, 0.9);
        }
    }

    order
        .into_iter()
        .take(opts.max_seeds)
        .filter_map(|id| {
            weights.get(&id).copied().map(|weight| WeightedSeed {
                id,
                weight: weight * mult_of(id),
            })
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
    /// Soft decaying "Less like this" per-artist remaining recommendation counts (`0..=5`).
    pub soft_penalized_artists: HashMap<String, u32>,
    /// Genre families gently penalized after fast skips or dislikes in the current session.
    pub penalized_genre_families: HashMap<String, f64>,
    /// Tags gently penalized after fast skips or dislikes in the current session.
    pub penalized_tags: HashMap<String, f64>,
    /// Duration of the session anchor track in milliseconds.
    pub anchor_duration_ms: Option<u64>,
    /// When `true`, derivative/altered edits are allowed as candidates.
    pub anchor_altered: bool,
    /// Maximum number of ranked tracks to return.
    pub limit: usize,
    /// Optional deterministic seed for ranking sampling/jitter.
    pub seed: Option<u64>,
    /// Explicit seed track IDs aligned with `seed_lists` (falls back to `seed_tracks[i].id`).
    pub seed_ids: Vec<u64>,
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
    /// Scoring algorithm version (`V3` by default; `V2` keeps legacy weights for A/B comparison).
    pub scoring_version: AutopilotScoringVersion,
    /// Optional softmax sampling temperature override (`<= 0.0` picks greedily).
    pub temperature: Option<f64>,
    /// Lowers softmax temperature by half for the first batch at a playlist/list junction.
    pub is_first_batch: bool,
    /// When `true`, full playable streams are preferred (and exclude previews in v3 when enough exist).
    pub prefer_full_playable: bool,
    /// Soft cap on tracks from the same artist per batch before relaxing.
    pub max_per_artist: usize,
    /// Number of preceding artists checked for cooldown spacing.
    pub cooldown_window: usize,
    /// Normalized primary artist key locking an artist-centered station (`None` for normal autopilot).
    pub station_artist_key: Option<String>,
    /// Uploader user ID only when confirmed to belong to the station artist (never a label).
    pub station_user_id: Option<u64>,
    /// Total automatic station recommendations already emitted before this batch.
    pub station_auto_count: usize,
    /// Total primary-artist automatic recommendations already emitted before this batch.
    pub station_primary_count: usize,
    /// Whether the immediately preceding automatic station recommendation was a guest artist.
    pub last_picked_was_guest: bool,
    /// Global zero-based slot index of the most recent automatic guest track (`None` when none or unknown).
    pub station_last_guest_slot: Option<usize>,
}

impl Default for RankAutopilotOptions {
    fn default() -> Self {
        Self {
            recent_ids: HashSet::new(),
            recent_title_keys: HashSet::new(),
            tail_artists: Vec::new(),
            skipped_artists: HashMap::new(),
            soft_penalized_artists: HashMap::new(),
            penalized_genre_families: HashMap::new(),
            penalized_tags: HashMap::new(),
            anchor_duration_ms: None,
            anchor_altered: false,
            limit: 8,
            seed: None,
            seed_ids: Vec::new(),
            seed_weights: Vec::new(),
            seed_tracks: Vec::new(),
            boosted_artists: HashMap::new(),
            liked_ids: HashSet::new(),
            familiar_artists: None,
            rejected_ids: HashSet::new(),
            autopilot_rejected: Vec::new(),
            now_ms: None,
            mode: AutopilotMode::Similar,
            scoring_version: AutopilotScoringVersion::V3,
            temperature: None,
            is_first_batch: false,
            prefer_full_playable: true,
            max_per_artist: 1,
            cooldown_window: 4,
            station_artist_key: None,
            station_user_id: None,
            station_auto_count: 0,
            station_primary_count: 0,
            last_picked_was_guest: false,
            station_last_guest_slot: None,
        }
    }
}

/// Configuration for [`order_batch_coherently`] and [`order_batch_coherently_with`].
#[derive(Debug, Clone)]
pub struct OrderBatchOptions {
    /// Artist keys already at the tail of the queue for cooldown spacing.
    pub tail_artists: Vec<String>,
    /// Number of preceding artists checked for cooldown spacing.
    pub cooldown_window: usize,
}

impl Default for OrderBatchOptions {
    fn default() -> Self {
        Self {
            tail_artists: Vec::new(),
            cooldown_window: 4,
        }
    }
}

struct CoherentFeatures {
    artist: String,
    family: Option<GenreFamily>,
    tags: HashSet<String>,
    script: TrackScript,
    log_plays: Option<f64>,
    duration_ms: u64,
}

fn transition_similarity(prev: &CoherentFeatures, cand: &CoherentFeatures) -> f64 {
    let mut sim = 0.0;
    if let (Some(pf), Some(cf)) = (prev.family, cand.family) {
        if pf == cf {
            sim += 1.5;
        }
    }
    if !prev.tags.is_empty() && !cand.tags.is_empty() {
        let shared = cand.tags.iter().filter(|t| prev.tags.contains(*t)).count();
        sim += (shared as f64 * 0.5).min(1.0);
    }
    if prev.script != TrackScript::Mixed && prev.script == cand.script {
        sim += 0.8;
    }
    if let (Some(pp), Some(cp)) = (prev.log_plays, cand.log_plays) {
        if (pp - cp).abs() <= 1.0 {
            sim += 0.6;
        }
    }
    if prev.duration_ms > 0 && cand.duration_ms > 0 {
        let ratio = cand.duration_ms as f64 / prev.duration_ms as f64;
        if (0.65..=1.5).contains(&ratio) {
            sim += 0.4;
        }
    }
    sim
}

fn order_coherent_indices<K>(tracks: &[Track], opts: &OrderBatchOptions, key_of: &K) -> Vec<usize>
where
    K: Fn(&Track) -> String,
{
    if tracks.len() <= 2 {
        return (0..tracks.len()).collect();
    }

    let features: Vec<CoherentFeatures> = tracks
        .iter()
        .map(|track| {
            let mut tags = HashSet::new();
            if let Some(raw_tags) = &track.tags {
                for tag in raw_tags {
                    let norm = collapse_words(&strip_diacritics(tag));
                    if !norm.is_empty() {
                        tags.insert(norm);
                    }
                }
            }
            let log_plays = track.plays.map(|p| (p as f64 + 1.0).log10());
            CoherentFeatures {
                artist: key_of(track),
                family: classify_track_genre_family(track.genre.as_deref(), track.tags.as_deref()),
                tags,
                script: detect_track_script(&track.title, &track.artist),
                log_plays,
                duration_ms: track.duration_ms,
            }
        })
        .collect();

    let mut ordered_indices = Vec::with_capacity(tracks.len());
    ordered_indices.push(0);
    let mut remaining: Vec<usize> = (1..tracks.len()).collect();
    let mut recent_artists = opts.tail_artists.clone();
    if let Some(first) = features.first() {
        recent_artists.push(first.artist.clone());
    }

    while !remaining.is_empty() {
        let Some(prev_feature) = ordered_indices.last().and_then(|&idx| features.get(idx)) else {
            break;
        };
        let cooldown_start = recent_artists.len().saturating_sub(opts.cooldown_window);
        let cooldown_window = if opts.cooldown_window > 0 {
            recent_artists.get(cooldown_start..).unwrap_or(&[])
        } else {
            &[]
        };

        let mut eligible_pos: Vec<usize> = remaining
            .iter()
            .enumerate()
            .filter_map(|(pos, &idx)| {
                let artist = features.get(idx).map(|f| f.artist.as_str()).unwrap_or("");
                (artist.is_empty() || !cooldown_window.iter().any(|a| a == artist)).then_some(pos)
            })
            .collect();
        if eligible_pos.is_empty() {
            eligible_pos = (0..remaining.len()).collect();
        }

        let mut best_pos = eligible_pos.first().copied().unwrap_or(0);
        let mut best_sim = f64::NEG_INFINITY;
        for &pos in &eligible_pos {
            if let Some(cand_feature) = remaining.get(pos).and_then(|&idx| features.get(idx)) {
                let sim = transition_similarity(prev_feature, cand_feature);
                if sim > best_sim {
                    best_sim = sim;
                    best_pos = pos;
                }
            }
        }

        let chosen_idx = remaining.remove(best_pos);
        ordered_indices.push(chosen_idx);
        if let Some(chosen_feature) = features.get(chosen_idx) {
            recent_artists.push(chosen_feature.artist.clone());
        }
    }

    ordered_indices
}

/// Keeps `tracks[0]` anchored first and greedily chains the remaining tracks to maximize smooth
/// transition similarity (genre family, shared tags, script, play count, and duration) while
/// preserving the artist cooldown window whenever possible.
pub fn order_batch_coherently(tracks: &[Track], opts: &OrderBatchOptions) -> Vec<Track> {
    order_batch_coherently_with(tracks, opts, primary_artist_key)
}

/// Same as [`order_batch_coherently`] with an injected artist-key function.
pub fn order_batch_coherently_with<K>(
    tracks: &[Track],
    opts: &OrderBatchOptions,
    key_of: K,
) -> Vec<Track>
where
    K: Fn(&Track) -> String,
{
    order_coherent_indices(tracks, opts, &key_of)
        .into_iter()
        .filter_map(|idx| tracks.get(idx).cloned())
        .collect()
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

fn lookup_artist_u32_map(map: &HashMap<String, u32>, artist: &str, raw_artist: &str) -> u32 {
    if let Some(&v) = map.get(artist) {
        return v;
    }
    if raw_artist != artist {
        return map.get(raw_artist).copied().unwrap_or(0);
    }
    0
}

fn has_artist(set: Option<&HashSet<String>>, artist: &str, raw_artist: &str) -> bool {
    let Some(set) = set else {
        return false;
    };
    set.contains(artist) || (raw_artist != artist && set.contains(raw_artist))
}

fn sample_softmax_index<R: FnMut() -> f64>(
    eligible_indices: &[usize],
    scores: &[f64],
    temperature: f64,
    top_k: usize,
    rng: &mut R,
) -> usize {
    let Some(&first) = eligible_indices.first() else {
        return 0;
    };
    if temperature <= 0.0 || eligible_indices.len() <= 1 {
        return first;
    }
    let top_len = eligible_indices.len().min(top_k);
    let top = &eligible_indices[..top_len];
    if top.len() <= 1 {
        return first;
    }
    let max_score = scores.get(first).copied().unwrap_or(0.0);
    let mut weights = Vec::with_capacity(top.len());
    let mut sum_weights = 0.0;
    for &pool_idx in top {
        let s = scores.get(pool_idx).copied().unwrap_or(max_score);
        let w = ((s - max_score) / temperature).exp();
        weights.push(w);
        sum_weights += w;
    }
    if sum_weights <= 0.0 || !sum_weights.is_finite() {
        return first;
    }
    let raw_rng = rng();
    let u = if raw_rng.is_finite() {
        raw_rng.clamp(0.0, 0.9999999999999999)
    } else {
        0.0
    };
    let target = u * sum_weights;
    let mut acc = 0.0;
    for (i, &w) in weights.iter().enumerate() {
        acc += w;
        if target < acc {
            return top.get(i).copied().unwrap_or(first);
        }
    }
    top.last().copied().unwrap_or(first)
}

/// Ranks related-track candidates using [`primary_artist_key`] and sampling seeded from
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

/// Ranks related-track candidates and returns full telemetry metadata (seed IDs, genre family,
/// and score breakdown) for each pick.
pub fn rank_autopilot_candidates_detailed(
    seed_lists: &[Vec<Track>],
    opts: &RankAutopilotOptions,
) -> Vec<RankedAutopilotCandidate> {
    let mut rng = match opts.seed {
        Some(seed) => StdRng::seed_from_u64(seed),
        None => StdRng::from_rng(&mut rand::rng()),
    };
    rank_autopilot_candidates_detailed_with(seed_lists, opts, primary_artist_key, || {
        rng.random::<f64>()
    })
}

/// Deduplicates, filters, scores, and orders related-track candidates with injected artist-key
/// and RNG functions.
pub fn rank_autopilot_candidates_with<K, R>(
    seed_lists: &[Vec<Track>],
    opts: &RankAutopilotOptions,
    key_of: K,
    rng: R,
) -> Vec<Track>
where
    K: Fn(&Track) -> String,
    R: FnMut() -> f64,
{
    rank_autopilot_candidates_detailed_with(seed_lists, opts, key_of, rng)
        .into_iter()
        .map(|item| item.track)
        .collect()
}

/// Deduplicates, filters, scores (RRF + co-occurrence, playability, genre/tag coherence, duration
/// proximity, engagement, mode, and user feedback), and returns selected tracks with provenance
/// seed IDs, classified genre family, and component score breakdown.
pub fn rank_autopilot_candidates_detailed_with<K, R>(
    seed_lists: &[Vec<Track>],
    opts: &RankAutopilotOptions,
    key_of: K,
    mut rng: R,
) -> Vec<RankedAutopilotCandidate>
where
    K: Fn(&Track) -> String,
    R: FnMut() -> f64,
{
    if opts.limit == 0 || seed_lists.is_empty() {
        return Vec::new();
    }

    let is_v3 = opts.scoring_version == AutopilotScoringVersion::V3;
    let allow_altered = opts.anchor_altered;
    let allow_noise = opts
        .seed_tracks
        .iter()
        .any(|t| is_non_music_noise(&t.title, Some(t.duration_ms)));
    let max_per_artist = opts.max_per_artist.max(1);
    let target_duration_ms = median_duration(&opts.seed_tracks, opts.anchor_duration_ms);
    let long_anchor = opts.anchor_duration_ms.unwrap_or(0) > 600_000
        || target_duration_ms.is_some_and(|d| d > 600_000.0);
    let base_temperature = opts
        .temperature
        .unwrap_or_else(|| default_temperature(opts.mode));
    let temperature = if is_v3 && opts.is_first_batch {
        base_temperature * 0.5
    } else {
        base_temperature
    };

    let mut effective_rejected = opts.rejected_ids.clone();
    if let Some(now_ms) = opts.now_ms {
        effective_rejected.extend(active_rejected_ids(&opts.autopilot_rejected, now_ms));
    }

    let mut seed_genres: HashSet<String> = HashSet::new();
    let mut seed_families: HashSet<GenreFamily> = HashSet::new();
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
        let fam = if is_v3 {
            classify_track_genre_family(st.genre.as_deref(), st.tags.as_deref())
        } else {
            classify_genre_family(st.genre.as_deref())
        };
        if let Some(fam) = fam {
            seed_families.insert(fam);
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

    let station_key = opts
        .station_artist_key
        .as_deref()
        .map(normalize_single_artist_token)
        .unwrap_or_default();
    let is_station_mode = !station_key.is_empty();

    let mut candidate_entries: Vec<Entry> =
        if opts.mode == AutopilotMode::Discovery && !opts.liked_ids.is_empty() {
            if is_station_mode {
                let mut primary_entries = Vec::new();
                let mut guest_entries = Vec::new();
                for entry in entries {
                    if is_artist_match(&entry.track, Some(&station_key), opts.station_user_id) {
                        primary_entries.push(entry);
                    } else {
                        guest_entries.push(entry);
                    }
                }
                let primary_threshold = (opts.limit * 9).div_ceil(10);
                let unliked_primary_count = primary_entries.iter().filter(|e| !e.is_liked).count();
                let keep_primary: Vec<Entry> = if unliked_primary_count >= primary_threshold {
                    primary_entries
                        .into_iter()
                        .filter(|e| !e.is_liked)
                        .collect()
                } else {
                    primary_entries
                };
                let guest_threshold = opts.limit.div_ceil(10).max(1);
                let unliked_guest_count = guest_entries.iter().filter(|e| !e.is_liked).count();
                let keep_guests: Vec<Entry> = if unliked_guest_count >= guest_threshold {
                    guest_entries.into_iter().filter(|e| !e.is_liked).collect()
                } else {
                    guest_entries
                };
                let mut combined = keep_primary;
                combined.extend(keep_guests);
                combined
            } else {
                let non_liked_count = entries.iter().filter(|entry| !entry.is_liked).count();
                if non_liked_count >= opts.limit {
                    entries
                        .into_iter()
                        .filter(|entry| !entry.is_liked)
                        .collect()
                } else {
                    entries
                }
            }
        } else {
            entries
        };

    if is_v3 && opts.prefer_full_playable {
        if is_station_mode {
            let mut primary_entries = Vec::new();
            let mut guest_entries = Vec::new();
            for entry in candidate_entries {
                if is_artist_match(&entry.track, Some(&station_key), opts.station_user_id) {
                    primary_entries.push(entry);
                } else {
                    guest_entries.push(entry);
                }
            }
            let primary_threshold = (opts.limit * 9).div_ceil(10).max(1);
            let primary_ok_count = primary_entries
                .iter()
                .filter(|entry| entry.track.playability == Playability::Ok)
                .count();
            let keep_primary: Vec<Entry> = if primary_ok_count >= primary_threshold {
                primary_entries
                    .into_iter()
                    .filter(|entry| entry.track.playability == Playability::Ok)
                    .collect()
            } else {
                primary_entries
            };
            let guest_threshold = opts.limit.div_ceil(10).max(1);
            let guest_ok_count = guest_entries
                .iter()
                .filter(|entry| entry.track.playability == Playability::Ok)
                .count();
            let keep_guests: Vec<Entry> = if guest_ok_count >= guest_threshold {
                guest_entries
                    .into_iter()
                    .filter(|entry| entry.track.playability == Playability::Ok)
                    .collect()
            } else {
                guest_entries
            };
            let mut combined = keep_primary;
            combined.extend(keep_guests);
            candidate_entries = combined;
        } else {
            let ok_count = candidate_entries
                .iter()
                .filter(|entry| entry.track.playability == Playability::Ok)
                .count();
            if ok_count >= opts.limit {
                candidate_entries.retain(|entry| entry.track.playability == Playability::Ok);
            }
        }
    }

    let dominant_seed_script = if is_v3 {
        resolve_dominant_seed_script(&opts.seed_tracks)
    } else {
        None
    };
    let seed_median_log_plays = if is_v3 {
        median_seed_log_plays(&opts.seed_tracks)
    } else {
        None
    };
    let mut penalized_tags: HashMap<String, f64> = HashMap::new();
    if is_v3 {
        for (raw_tag, &w) in &opts.penalized_tags {
            if !w.is_finite() || w <= 0.0 {
                continue;
            }
            let norm = collapse_words(&strip_diacritics(raw_tag));
            if !norm.is_empty() {
                *penalized_tags.entry(norm).or_insert(0.0) += w;
            }
        }
    }
    let mut local_soft_penalties: HashMap<String, u32> = HashMap::new();
    for (raw_key, &raw_remaining) in &opts.soft_penalized_artists {
        if raw_remaining == 0 {
            continue;
        }
        let norm = normalize_penalty_artist_key(raw_key);
        if norm.is_empty() {
            continue;
        }
        let clamped = raw_remaining.min(SOFT_ARTIST_PENALTY_DURATION);
        local_soft_penalties
            .entry(norm)
            .and_modify(|prev| *prev = (*prev).max(clamped))
            .or_insert(clamped);
    }

    let count_tag_matches = |track: &Track| -> usize {
        if seed_tags.is_empty() {
            return 0;
        }
        let Some(tags) = &track.tags else {
            return 0;
        };
        let mut seen_cand_tags: HashSet<String> = HashSet::new();
        let mut matches = 0usize;
        for tag in tags {
            let norm = collapse_words(&strip_diacritics(tag));
            if !norm.is_empty() && seed_tags.contains(&norm) && seen_cand_tags.insert(norm) {
                matches += 1;
            }
        }
        matches
    };

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    enum SeedKey {
        TrackId(u64),
        ListIndex(usize),
    }

    struct SeedGroupStats {
        best_rank: usize,
        best_weighted_rrf: f64,
        list_count: usize,
    }

    let canonical_seed_key = |seed_index: usize| -> SeedKey {
        let explicit_id = opts.seed_ids.get(seed_index).copied();
        if let Some(id) = is_valid_track_id(explicit_id) {
            return SeedKey::TrackId(id);
        }
        let track_id = opts.seed_tracks.get(seed_index).map(|t| t.id);
        if let Some(id) = is_valid_track_id(track_id) {
            return SeedKey::TrackId(id);
        }
        SeedKey::ListIndex(seed_index)
    };

    struct PreparedEntry {
        entry: Entry,
        cand_family: Option<GenreFamily>,
        has_family_match: bool,
        is_adjacent_family: bool,
        hard_genre_mismatch: bool,
        seed_groups: HashMap<SeedKey, SeedGroupStats>,
        tag_matches: usize,
        script_mismatch: bool,
        is_station_primary: bool,
        is_outlier: bool,
    }

    let mut prepared: Vec<PreparedEntry> = candidate_entries
        .into_iter()
        .map(|entry| {
            let cand_family = if is_v3 {
                classify_track_genre_family(
                    entry.track.genre.as_deref(),
                    entry.track.tags.as_deref(),
                )
            } else {
                classify_genre_family(entry.track.genre.as_deref())
            };
            let tag_matches = count_tag_matches(&entry.track);
            let cand_script = detect_track_script(&entry.track.title, &entry.track.artist);
            let script_mismatch = dominant_seed_script.is_some_and(|seed_script| {
                cand_script != TrackScript::Mixed && cand_script != seed_script
            });
            let has_family_match = cand_family.is_some_and(|fam| seed_families.contains(&fam));
            let is_adjacent_family = !has_family_match
                && cand_family.is_some_and(|fam| {
                    !seed_families.is_empty()
                        && seed_families
                            .iter()
                            .any(|&sf| are_adjacent_genre_families(fam, sf))
                });
            let hard_genre_mismatch = is_v3
                && cand_family.is_some()
                && !seed_families.is_empty()
                && !has_family_match
                && !is_adjacent_family;

            let mut seed_groups: HashMap<SeedKey, SeedGroupStats> = HashMap::new();
            if is_v3 {
                for (&seed_index, &rank) in &entry.seed_ranks {
                    let key = canonical_seed_key(seed_index);
                    let weight = opts.seed_weights.get(seed_index).copied().unwrap_or(1.0);
                    let weighted_rrf = weight * (42.0 / (12.0 + rank as f64));
                    seed_groups
                        .entry(key)
                        .and_modify(|group| {
                            if rank < group.best_rank {
                                group.best_rank = rank;
                            }
                            if weighted_rrf > group.best_weighted_rrf {
                                group.best_weighted_rrf = weighted_rrf;
                            }
                            group.list_count += 1;
                        })
                        .or_insert(SeedGroupStats {
                            best_rank: rank,
                            best_weighted_rrf: weighted_rrf,
                            list_count: 1,
                        });
                }
            }

            let is_station_primary = is_station_mode
                && is_artist_match(&entry.track, Some(&station_key), opts.station_user_id);

            let single_unique_seed_low_rank = is_v3
                && seed_groups.len() == 1
                && seed_groups.values().any(|group| group.best_rank >= 18);
            let is_outlier = is_v3
                && !is_station_primary
                && single_unique_seed_low_rank
                && !has_family_match
                && tag_matches == 0
                && (script_mismatch || hard_genre_mismatch);
            PreparedEntry {
                entry,
                cand_family,
                has_family_match,
                is_adjacent_family,
                hard_genre_mismatch,
                seed_groups,
                tag_matches,
                script_mismatch,
                is_station_primary,
                is_outlier,
            }
        })
        .collect();

    if is_v3 && prepared.iter().any(|item| !item.is_outlier) {
        prepared.retain(|item| !item.is_outlier);
    }

    struct ScoredEntry {
        entry: Entry,
        seed_ids: Vec<u64>,
        genre_family: Option<GenreFamily>,
        is_station_primary: bool,
        is_worthy_guest: bool,
        breakdown: AutopilotScoreBreakdown,
        score: f64,
    }

    let mut scored: Vec<ScoredEntry> = prepared
        .into_iter()
        .map(|item| {
            let PreparedEntry {
                entry,
                cand_family,
                has_family_match,
                is_adjacent_family,
                hard_genre_mismatch,
                seed_groups,
                tag_matches,
                script_mismatch,
                is_station_primary,
                ..
            } = item;
            let track = &entry.track;
            let cand_genre = track
                .genre
                .as_deref()
                .map(|g| collapse_words(&strip_diacritics(g)))
                .unwrap_or_default();

            let mut rrf = 0.0;
            let co_occurrence = if is_v3 {
                for group in seed_groups.values() {
                    rrf += group.best_weighted_rrf;
                    if group.list_count >= 2 {
                        rrf += 0.35;
                    }
                }
                (seed_groups.len().saturating_sub(1) as f64) * 1.8
            } else {
                for (&seed_index, &rank) in &entry.seed_ranks {
                    let weight = opts.seed_weights.get(seed_index).copied().unwrap_or(1.0);
                    rrf += weight * (12.0 / (12.0 + rank as f64));
                }
                (entry.seed_ranks.len().saturating_sub(1) as f64) * 2.5
            };

            let playability_bonus = if opts.prefer_full_playable {
                playability_score(track.playability, opts.scoring_version)
            } else {
                0.0
            };

            let mut genre_tag_score = 0.0;
            if is_v3 {
                if has_family_match {
                    genre_tag_score += 0.8;
                } else if is_adjacent_family {
                    genre_tag_score -= 0.5;
                } else if hard_genre_mismatch {
                    genre_tag_score -= 2.2;
                }
                if let Some(fam) = cand_family {
                    if let Some(&w) = opts.penalized_genre_families.get(fam.as_str()) {
                        if w.is_finite() && w > 0.0 {
                            genre_tag_score -= (w * 0.6).min(1.5);
                        }
                    }
                }
                if !cand_genre.is_empty()
                    && !seed_is_spoken
                    && spoken_genre_re().is_some_and(|re| re.is_match(&cand_genre))
                {
                    genre_tag_score -= 2.0;
                }
                if !penalized_tags.is_empty() {
                    if let Some(tags) = &track.tags {
                        let mut seen_penalized: HashSet<String> = HashSet::new();
                        let mut sum_w = 0.0;
                        for tag in tags {
                            let norm = collapse_words(&strip_diacritics(tag));
                            if !norm.is_empty() && seen_penalized.insert(norm.clone()) {
                                if let Some(&w) = penalized_tags.get(&norm) {
                                    sum_w += w;
                                }
                            }
                        }
                        if sum_w > 0.0 {
                            genre_tag_score -= (sum_w * 0.35).min(1.0);
                        }
                    }
                }
            } else if !cand_genre.is_empty() {
                if seed_genres.contains(&cand_genre) {
                    genre_tag_score += 1.2;
                }
                if !seed_is_spoken && spoken_genre_re().is_some_and(|re| re.is_match(&cand_genre)) {
                    genre_tag_score -= 2.0;
                }
            }

            if tag_matches > 0 {
                genre_tag_score += if is_v3 {
                    (tag_matches as f64 * 0.4).min(1.2)
                } else {
                    (tag_matches as f64 * 0.4).min(0.8)
                };
            }

            let dur = track.duration_ms;
            let mut duration_score = 0.0;
            if !long_anchor && (60_000..=600_000).contains(&dur) {
                duration_score += if is_v3 { 0.4 } else { 1.0 };
            }
            if let Some(target) = target_duration_ms {
                let dur_f = dur as f64;
                if dur_f >= target * 0.5 && dur_f <= target * 1.8 {
                    duration_score += if is_v3 { 0.3 } else { 0.4 };
                }
            }
            if (dur > 0 && dur < 45_000) || (!long_anchor && dur > 720_000) {
                duration_score -= 2.0;
            }

            let mut engagement_score = 0.0;
            if let Some(plays) = track.plays {
                if plays < 50 {
                    engagement_score -= if is_v3 { 0.6 } else { 0.8 };
                } else {
                    engagement_score += if is_v3 {
                        ((plays as f64 + 1.0).log10() * 0.05).min(0.3)
                    } else {
                        ((plays as f64 + 1.0).log10() * 0.07).min(0.4)
                    };
                    if let Some(likes) = track.likes {
                        if plays > 0 {
                            let ratio = if is_v3 {
                                ((likes as f64 / plays as f64) * 4.0).clamp(0.0, 0.2)
                            } else {
                                ((likes as f64 / plays as f64) * 5.0).clamp(0.0, 0.25)
                            };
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
                        mode_bonus += if is_v3 { 0.5 } else { 0.6 };
                    }
                    if entry.is_liked {
                        mode_bonus -= if is_v3 { 1.2 } else { 1.5 };
                    }
                }
                AutopilotMode::Familiar => {
                    if has_artist(
                        opts.familiar_artists.as_ref(),
                        &entry.artist,
                        &entry.raw_artist,
                    ) || entry.is_liked
                    {
                        mode_bonus += if is_v3 { 1.0 } else { 1.4 };
                    }
                }
                AutopilotMode::Similar => {}
            }

            let skip_penalty = (if is_v3 { -4.5 } else { -4.0 })
                * lookup_artist_map(&opts.skipped_artists, &entry.artist, &entry.raw_artist);
            let artist_boost = if is_v3 {
                1.2 * lookup_artist_map(&opts.boosted_artists, &entry.artist, &entry.raw_artist)
                    .min(2.0)
            } else {
                2.2 * lookup_artist_map(&opts.boosted_artists, &entry.artist, &entry.raw_artist)
                    .min(3.0)
            };
            let script_penalty = if is_v3 && script_mismatch { -1.5 } else { 0.0 };
            let mut popularity_penalty = 0.0;
            if is_v3 {
                if let (Some(seed_med), Some(plays)) = (seed_median_log_plays, track.plays) {
                    let diff = (plays as f64 + 1.0).log10() - seed_med;
                    if diff > 1.3 {
                        popularity_penalty = -((diff - 1.3) * 0.9).min(2.0);
                    } else if diff < -2.0 {
                        popularity_penalty = -((-diff - 2.0) * 0.75).min(1.5);
                    }
                }
            }
            let jitter = if is_v3 {
                0.0
            } else {
                rng()
                    * if opts.mode == AutopilotMode::Discovery {
                        1.5
                    } else {
                        1.0
                    }
            };

            let score = rrf
                + co_occurrence
                + playability_bonus
                + genre_tag_score
                + duration_score
                + engagement_score
                + mode_bonus
                + script_penalty
                + popularity_penalty
                + skip_penalty
                + artist_boost
                + jitter;

            let mut seed_ids = Vec::new();
            for seed_index in 0..seed_lists.len() {
                if !entry.seed_ranks.contains_key(&seed_index) {
                    continue;
                }
                let id = opts
                    .seed_ids
                    .get(seed_index)
                    .copied()
                    .or_else(|| opts.seed_tracks.get(seed_index).map(|t| t.id));
                if let Some(valid_id) = is_valid_track_id(id) {
                    if !seed_ids.contains(&valid_id) {
                        seed_ids.push(valid_id);
                    }
                }
            }

            let breakdown = AutopilotScoreBreakdown {
                rrf,
                co_occurrence,
                playability: playability_bonus,
                genre_tag: genre_tag_score,
                duration: duration_score,
                engagement: engagement_score,
                mode_bonus,
                script_penalty,
                popularity_penalty,
                skip_penalty,
                soft_artist_penalty: 0.0,
                artist_boost,
                total: score,
            };

            let is_worthy_guest = !is_station_primary
                && skip_penalty >= 0.0
                && script_penalty >= 0.0
                && !hard_genre_mismatch
                && playability_bonus >= 0.0
                && score > 0.0;

            ScoredEntry {
                entry,
                seed_ids,
                genre_family: cand_family,
                is_station_primary,
                is_worthy_guest,
                breakdown,
                score,
            }
        })
        .collect();

    scored.sort_by(|a, b| b.score.total_cmp(&a.score));

    let mut selected: Vec<RankedAutopilotCandidate> =
        Vec::with_capacity(opts.limit.min(scored.len()));
    let mut recent_artists: Vec<String> = opts.tail_artists.clone();
    let mut artist_counts: HashMap<String, usize> = HashMap::new();
    let mut pool = scored;

    let mut station_auto_count = opts.station_auto_count;
    let mut station_primary_count = opts.station_primary_count.min(station_auto_count);
    let mut prev_was_guest = opts.last_picked_was_guest;
    let mut last_guest_global_slot: Option<usize> = match opts.station_last_guest_slot {
        Some(slot) if slot < station_auto_count => Some(slot),
        _ if prev_was_guest && station_auto_count > 0 => Some(station_auto_count - 1),
        _ => None,
    };
    let mut guests_in_block: HashMap<usize, usize> = HashMap::new();
    if let Some(guest_slot) = last_guest_global_slot {
        guests_in_block.insert(guest_slot / 10, 1);
    }

    while selected.len() < opts.limit && !pool.is_empty() {
        let cooldown_start = recent_artists.len().saturating_sub(opts.cooldown_window);
        let cooldown_window = if opts.cooldown_window > 0 {
            recent_artists.get(cooldown_start..).unwrap_or(&[])
        } else {
            &[]
        };

        let soft_penalties: Option<Vec<f64>> = if local_soft_penalties.is_empty() {
            None
        } else {
            Some(
                pool.iter()
                    .map(|c| {
                        let rem = lookup_artist_u32_map(
                            &local_soft_penalties,
                            &c.entry.artist,
                            &c.entry.raw_artist,
                        );
                        if rem == 0 {
                            0.0
                        } else {
                            -SOFT_ARTIST_PENALTY_WEIGHT
                                * (f64::from(rem.min(SOFT_ARTIST_PENALTY_DURATION))
                                    / f64::from(SOFT_ARTIST_PENALTY_DURATION))
                        }
                    })
                    .collect(),
            )
        };

        let guest_fits_cap_and_cooldown = |candidate: &ScoredEntry| -> bool {
            if candidate.entry.artist.is_empty() {
                return true;
            }
            let in_cooldown = cooldown_window.iter().any(|a| a == &candidate.entry.artist);
            let at_cap = artist_counts
                .get(&candidate.entry.artist)
                .copied()
                .unwrap_or(0)
                >= max_per_artist;
            !in_cooldown && !at_cap
        };

        let mut deviation_reason: Option<String> = None;
        let mut eligible: Vec<usize>;

        if is_station_mode {
            let global_slot = station_auto_count;
            let current_block = global_slot / 10;
            let guests_so_far = station_auto_count.saturating_sub(station_primary_count);
            let max_guests_so_far = current_block + 1;
            let primary_indices: Vec<usize> = pool
                .iter()
                .enumerate()
                .filter_map(|(i, c)| c.is_station_primary.then_some(i))
                .collect();

            if !primary_indices.is_empty() {
                let guest_allowed_now = global_slot >= 3
                    && !prev_was_guest
                    && guests_so_far < max_guests_so_far
                    && guests_in_block.get(&current_block).copied().unwrap_or(0) == 0
                    && last_guest_global_slot
                        .is_none_or(|prev_slot| global_slot.saturating_sub(prev_slot) >= 6);

                if guest_allowed_now {
                    eligible = pool
                        .iter()
                        .enumerate()
                        .filter_map(|(i, c)| {
                            if c.is_station_primary {
                                return Some(i);
                            }
                            let soft = soft_penalties
                                .as_ref()
                                .and_then(|v| v.get(i).copied())
                                .unwrap_or(0.0);
                            (c.is_worthy_guest && soft == 0.0 && guest_fits_cap_and_cooldown(c))
                                .then_some(i)
                        })
                        .collect();
                } else {
                    eligible = primary_indices;
                }
            } else {
                deviation_reason = Some("primary_catalog_exhausted".to_string());
                eligible = pool
                    .iter()
                    .enumerate()
                    .filter_map(|(i, c)| {
                        let soft = soft_penalties
                            .as_ref()
                            .and_then(|v| v.get(i).copied())
                            .unwrap_or(0.0);
                        (c.is_worthy_guest && soft == 0.0 && guest_fits_cap_and_cooldown(c))
                            .then_some(i)
                    })
                    .collect();
                if eligible.is_empty() {
                    eligible = pool
                        .iter()
                        .enumerate()
                        .filter_map(|(i, c)| guest_fits_cap_and_cooldown(c).then_some(i))
                        .collect();
                }
                if eligible.is_empty() {
                    eligible = pool
                        .iter()
                        .enumerate()
                        .filter_map(|(i, c)| {
                            (c.entry.artist.is_empty()
                                || !cooldown_window.iter().any(|a| a == &c.entry.artist))
                            .then_some(i)
                        })
                        .collect();
                }
                if eligible.is_empty() {
                    eligible = (0..pool.len()).collect();
                }
            }
        } else {
            eligible = pool
                .iter()
                .enumerate()
                .filter_map(|(i, c)| guest_fits_cap_and_cooldown(c).then_some(i))
                .collect();

            // Relax max_per_artist first while keeping the cooldown window intact.
            if eligible.is_empty() {
                eligible = pool
                    .iter()
                    .enumerate()
                    .filter_map(|(i, candidate)| {
                        (candidate.entry.artist.is_empty()
                            || !cooldown_window.iter().any(|a| a == &candidate.entry.artist))
                        .then_some(i)
                    })
                    .collect();
            }

            // Relax the artist cooldown only when every remaining candidate is inside the window.
            if eligible.is_empty() {
                eligible = (0..pool.len()).collect();
            }
        }

        let effective_scores: Option<Vec<f64>> = soft_penalties.as_ref().map(|penalties| {
            pool.iter()
                .zip(penalties.iter())
                .map(|(c, &p)| c.score + p)
                .collect()
        });

        if let Some(ref eff) = effective_scores {
            eligible.sort_by(|&a, &b| {
                let sa = eff.get(a).copied().unwrap_or(f64::NEG_INFINITY);
                let sb = eff.get(b).copied().unwrap_or(f64::NEG_INFINITY);
                sb.total_cmp(&sa).then_with(|| a.cmp(&b))
            });
        }

        let idx = if is_v3 {
            let scores: Vec<f64> = match effective_scores {
                Some(eff) => eff,
                None => pool.iter().map(|c| c.score).collect(),
            };
            sample_softmax_index(
                &eligible,
                &scores,
                temperature,
                softmax_top_k(opts.mode),
                &mut rng,
            )
        } else {
            eligible.first().copied().unwrap_or(0)
        };

        let picked_soft_penalty = soft_penalties
            .as_ref()
            .and_then(|v| v.get(idx).copied())
            .unwrap_or(0.0);
        let mut picked = pool.remove(idx);
        picked.breakdown.soft_artist_penalty = picked_soft_penalty;
        picked.breakdown.total = picked.score + picked_soft_penalty;

        if !picked.entry.artist.is_empty() && (!is_station_mode || !picked.is_station_primary) {
            *artist_counts
                .entry(picked.entry.artist.clone())
                .or_insert(0) += 1;
        }
        recent_artists.push(picked.entry.artist);
        if is_station_mode {
            let picked_is_primary = picked.is_station_primary;
            let picked_slot = station_auto_count;
            station_auto_count += 1;
            if picked_is_primary {
                station_primary_count += 1;
            } else {
                last_guest_global_slot = Some(picked_slot);
                let picked_block = picked_slot / 10;
                *guests_in_block.entry(picked_block).or_insert(0) += 1;
            }
            prev_was_guest = !picked_is_primary;
        }
        if !local_soft_penalties.is_empty() {
            decay_soft_artist_penalties(&mut local_soft_penalties, 1);
        }
        selected.push(RankedAutopilotCandidate {
            track: picked.entry.track,
            seed_ids: picked.seed_ids,
            genre_family: picked.genre_family,
            breakdown: picked.breakdown,
            station_deviation_reason: deviation_reason,
        });
    }

    if is_v3 && !is_station_mode && selected.len() > 2 {
        let batch_tracks: Vec<Track> = selected.iter().map(|s| s.track.clone()).collect();
        let batch_opts = OrderBatchOptions {
            tail_artists: opts.tail_artists.clone(),
            cooldown_window: opts.cooldown_window,
        };
        let order = order_coherent_indices(&batch_tracks, &batch_opts, &key_of);
        let reordered: Vec<RankedAutopilotCandidate> = order
            .into_iter()
            .filter_map(|idx| selected.get(idx).cloned())
            .collect();
        if reordered.len() == selected.len() {
            return reordered;
        }
    }

    selected
}

/// Ranks a single fallback candidate pool (such as shuffled user likes or downloaded offline tracks)
/// using zero RRF weight so arbitrary storage/page order does not override playability, genre vibe,
/// `rejected_ids`, `soft_penalized_artists`, or station pacing rules.
pub fn rank_fallback_candidates_detailed(
    tracks: &[Track],
    opts: &RankAutopilotOptions,
) -> Vec<RankedAutopilotCandidate> {
    let mut rng = match opts.seed {
        Some(seed) => StdRng::seed_from_u64(seed),
        None => StdRng::from_rng(&mut rand::rng()),
    };
    rank_fallback_candidates_detailed_with(tracks, opts, primary_artist_key, || rng.random::<f64>())
}

/// Same as [`rank_fallback_candidates_detailed`] with injected artist-key and RNG functions.
pub fn rank_fallback_candidates_detailed_with<K, R>(
    tracks: &[Track],
    opts: &RankAutopilotOptions,
    key_of: K,
    rng: R,
) -> Vec<RankedAutopilotCandidate>
where
    K: Fn(&Track) -> String,
    R: FnMut() -> f64,
{
    if tracks.is_empty() {
        return Vec::new();
    }
    let mut fallback_opts = opts.clone();
    if fallback_opts.seed_weights.is_empty() {
        fallback_opts.seed_weights = vec![0.0];
    }
    rank_autopilot_candidates_detailed_with(
        std::slice::from_ref(&tracks.to_vec()),
        &fallback_opts,
        key_of,
        rng,
    )
}

/// Ranks a single fallback candidate pool (`likes`, `offline`, etc.) while enforcing
/// `rejected_ids`, `soft_penalized_artists`, and station pacing rules.
pub fn rank_fallback_candidates(tracks: &[Track], opts: &RankAutopilotOptions) -> Vec<Track> {
    rank_fallback_candidates_detailed(tracks, opts)
        .into_iter()
        .map(|item| item.track)
        .collect()
}

/// Same as [`rank_fallback_candidates`] with injected artist-key and RNG functions.
pub fn rank_fallback_candidates_with<K, R>(
    tracks: &[Track],
    opts: &RankAutopilotOptions,
    key_of: K,
    rng: R,
) -> Vec<Track>
where
    K: Fn(&Track) -> String,
    R: FnMut() -> f64,
{
    rank_fallback_candidates_detailed_with(tracks, opts, key_of, rng)
        .into_iter()
        .map(|item| item.track)
        .collect()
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
        assert!(artist_collab_split_re().is_some());
        assert!(title_feat_segment_re().is_some());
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
            ..Default::default()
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

    fn make_lcg(mut state: u32) -> impl FnMut() -> f64 {
        move || {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            f64::from(state) / 4294967296.0
        }
    }

    #[test]
    fn classify_genre_family_matches_ts_parity() {
        assert_eq!(classify_genre_family(None), None);
        assert_eq!(classify_genre_family(Some("")), None);
        assert_eq!(classify_genre_family(Some("Other")), None);
        assert_eq!(classify_genre_family(Some("none")), None);
        assert_eq!(classify_genre_family(Some("Unknown")), None);
        assert_eq!(classify_genre_family(Some("Podcast")), None);

        assert_eq!(
            classify_genre_family(Some("Hip-Hop & Rap")),
            Some(GenreFamily::Hiphop)
        );
        assert_eq!(
            classify_genre_family(Some("Phonk")),
            Some(GenreFamily::Hiphop)
        );
        assert_eq!(
            classify_genre_family(Some("Рэп")),
            Some(GenreFamily::Hiphop)
        );
        assert_eq!(
            classify_genre_family(Some("Drum & Bass")),
            Some(GenreFamily::Electronic)
        );
        assert_eq!(
            classify_genre_family(Some("Deep House")),
            Some(GenreFamily::Electronic)
        );
        assert_eq!(
            classify_genre_family(Some("UK Garage")),
            Some(GenreFamily::Electronic)
        );
        assert_eq!(
            classify_genre_family(Some("Indie Rock")),
            Some(GenreFamily::Rock)
        );
        assert_eq!(
            classify_genre_family(Some("Shoegaze")),
            Some(GenreFamily::Rock)
        );
        assert_eq!(
            classify_genre_family(Some("Metalcore")),
            Some(GenreFamily::Metal)
        );
        assert_eq!(
            classify_genre_family(Some("Synthpop")),
            Some(GenreFamily::Pop)
        );
        assert_eq!(classify_genre_family(Some("K-Pop")), Some(GenreFamily::Pop));
        assert_eq!(
            classify_genre_family(Some("Dance Pop")),
            Some(GenreFamily::Pop)
        );
        assert_eq!(
            classify_genre_family(Some("R&B & Soul")),
            Some(GenreFamily::Rnb)
        );
        assert_eq!(
            classify_genre_family(Some("Lo-Fi")),
            Some(GenreFamily::Chill)
        );
        assert_eq!(
            classify_genre_family(Some("Chillhop")),
            Some(GenreFamily::Chill)
        );
        assert_eq!(
            classify_genre_family(Some("Ambient")),
            Some(GenreFamily::Chill)
        );
        assert_eq!(
            classify_genre_family(Some("Bossa Nova")),
            Some(GenreFamily::Jazz)
        );
        assert_eq!(
            classify_genre_family(Some("Symphonic")),
            Some(GenreFamily::Classical)
        );
        assert_eq!(
            classify_genre_family(Some("Reggaeton")),
            Some(GenreFamily::Latin)
        );
        assert_eq!(
            classify_genre_family(Some("Americana")),
            Some(GenreFamily::Country)
        );
        assert_eq!(
            classify_genre_family(Some("Dancehall")),
            Some(GenreFamily::Reggae)
        );
        assert_eq!(
            classify_genre_family(Some("Anime OST")),
            Some(GenreFamily::Soundtrack)
        );
    }

    #[test]
    fn v3_calibration_prevents_secondary_signal_from_overtaking_top3() {
        let mut seed = make_track(1, "Seed Artist", "Seed Song");
        seed.genre = Some("Hip-Hop".to_string());
        seed.tags = Some(vec!["trap".to_string(), "dark".to_string()]);
        seed.plays = Some(50_000);
        seed.likes = Some(2_500);

        let mut top3_plain = make_track(101, "Top3 Artist", "Top3 Song");
        top3_plain.genre = Some("Other".to_string());
        top3_plain.duration_ms = 650_000;
        top3_plain.plays = None;
        top3_plain.likes = None;

        let fillers: Vec<Track> = (0..34)
            .map(|i| {
                let mut f =
                    make_track(200 + i, &format!("Filler {i}"), &format!("Filler Song {i}"));
                f.genre = Some("Other".to_string());
                f.duration_ms = 650_000;
                f.plays = None;
                f.likes = None;
                f
            })
            .collect();

        let mut rank35_genre_only = make_track(103, "GenreOnly Artist", "Rank35 GenreOnly");
        rank35_genre_only.genre = Some("Trap".to_string());
        rank35_genre_only.duration_ms = 650_000;
        rank35_genre_only.plays = None;
        rank35_genre_only.likes = None;

        let mut rank35_dur_only = make_track(104, "Dur Artist", "Rank35 Dur");
        rank35_dur_only.genre = Some("Other".to_string());
        rank35_dur_only.duration_ms = 180_000;
        rank35_dur_only.plays = None;
        rank35_dur_only.likes = None;

        let mut rank35_eng_only = make_track(105, "Eng Artist", "Rank35 Eng");
        rank35_eng_only.genre = Some("Other".to_string());
        rank35_eng_only.duration_ms = 650_000;
        rank35_eng_only.plays = Some(10_000_000);
        rank35_eng_only.likes = Some(1_000_000);

        let mut list = vec![fillers[0].clone(), fillers[1].clone(), top3_plain];
        list.extend(fillers[2..].iter().cloned());
        list.push(rank35_genre_only);
        list.push(rank35_dur_only);
        list.push(rank35_eng_only);

        let opts = RankAutopilotOptions {
            seed_tracks: vec![seed],
            temperature: Some(0.0),
            limit: 40,
            ..Default::default()
        };
        let ranked = rank_autopilot_candidates(&[list], &opts);
        let ids: Vec<u64> = ranked.iter().map(|t| t.id).collect();
        let top3_idx = ids.iter().position(|&id| id == 101).unwrap();
        assert!(top3_idx < ids.iter().position(|&id| id == 103).unwrap());
        assert!(top3_idx < ids.iter().position(|&id| id == 104).unwrap());
        assert!(top3_idx < ids.iter().position(|&id| id == 105).unwrap());
    }

    #[test]
    fn v3_skip_penalty_and_hard_preview_filter() {
        let skipped_top = make_track(11, "Skipped Artist", "Top Hit");
        let good_second = make_track(12, "Good Artist", "Solid Track");
        let filler = make_track(13, "Filler Artist", "Filler Track");
        let mut skipped_artists = HashMap::new();
        skipped_artists.insert("skipped artist".to_string(), 1.0);
        let skip_opts = RankAutopilotOptions {
            skipped_artists,
            temperature: Some(0.0),
            limit: 3,
            ..Default::default()
        };
        let ranked =
            rank_autopilot_candidates(&[vec![skipped_top, filler, good_second]], &skip_opts);
        let ids: Vec<u64> = ranked.iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![13, 12, 11]);

        let ok1 = make_track(1, "Artist 1", "OK 1");
        let ok2 = make_track(2, "Artist 2", "OK 2");
        let mut preview_top = make_track(3, "Artist 3", "Preview Hit");
        preview_top.playability = Playability::Preview;
        let mut drm_top = make_track(4, "Artist 4", "DRM Hit");
        drm_top.playability = Playability::Drm;
        let mut blocked_top = make_track(5, "Artist 5", "Blocked Hit");
        blocked_top.playability = Playability::Blocked;

        let strict_opts = RankAutopilotOptions {
            prefer_full_playable: true,
            temperature: Some(0.0),
            limit: 2,
            ..Default::default()
        };
        let strict = rank_autopilot_candidates(
            &[vec![
                preview_top.clone(),
                drm_top.clone(),
                blocked_top.clone(),
                ok1.clone(),
                ok2.clone(),
            ]],
            &strict_opts,
        );
        assert_eq!(strict.iter().map(|t| t.id).collect::<Vec<_>>(), vec![1, 2]);

        let fallback_opts = RankAutopilotOptions {
            prefer_full_playable: true,
            temperature: Some(0.0),
            limit: 4,
            ..Default::default()
        };
        let fallback = rank_autopilot_candidates(
            &[vec![blocked_top, preview_top, drm_top, ok1, ok2]],
            &fallback_opts,
        );
        assert_eq!(
            fallback.iter().map(|t| t.id).collect::<Vec<_>>(),
            vec![1, 2, 4, 3]
        );
    }

    #[test]
    fn v3_golden_parity_vectors_match_ts() {
        let mut seed1 = make_track(100, "Seed One", "Seed Track");
        seed1.genre = Some("Trap".to_string());
        seed1.tags = Some(vec!["dark".to_string(), "808".to_string()]);
        let mut seed2 = make_track(101, "Seed Two", "Second Seed");
        seed2.genre = Some("Hip-Hop".to_string());
        seed2.tags = Some(vec!["808".to_string()]);

        let with_meta = |id: u64, artist: &str, title: &str, genre: &str, tags: &[&str]| {
            let mut t = make_track(id, artist, title);
            t.genre = Some(genre.to_string());
            if !tags.is_empty() {
                t.tags = Some(tags.iter().map(|s| (*s).to_string()).collect());
            }
            t
        };

        let candidates1 = vec![
            with_meta(1, "Artist A", "Track 1", "Phonk", &["dark"]),
            with_meta(2, "Artist B", "Track 2", "Trap", &["808"]),
            with_meta(3, "Artist C", "Track 3", "Electronic", &["edm"]),
            with_meta(4, "Artist D", "Track 4", "Other", &[]),
            with_meta(5, "Artist E", "Track 5", "Rap", &["dark", "808"]),
            with_meta(6, "Artist F", "Track 6", "Hip Hop", &[]),
        ];
        let candidates2 = vec![
            with_meta(4, "Artist D", "Track 4", "Other", &[]),
            with_meta(5, "Artist E", "Track 5", "Rap", &["dark", "808"]),
            with_meta(7, "Artist G", "Track 7", "Rock", &[]),
            with_meta(8, "Artist H", "Track 8", "Hip-Hop", &[]),
        ];

        let mut boosted = HashMap::new();
        boosted.insert("artist c".to_string(), 5.0);

        let greedy_opts = RankAutopilotOptions {
            boosted_artists: boosted.clone(),
            seed_tracks: vec![seed1.clone(), seed2.clone()],
            seed_weights: vec![1.2, 1.0],
            temperature: Some(0.0),
            limit: 6,
            ..Default::default()
        };
        let greedy = rank_autopilot_candidates_detailed(
            &[candidates1.clone(), candidates2.clone()],
            &greedy_opts,
        );
        assert_eq!(
            greedy.iter().map(|r| r.track.id).collect::<Vec<_>>(),
            vec![5, 1, 2, 6, 4, 3]
        );
        let item3 = greedy.iter().find(|r| r.track.id == 3).unwrap();
        assert_eq!(item3.genre_family, Some(GenreFamily::Electronic));
        assert_eq!(item3.seed_ids, vec![100]);
        assert!((item3.breakdown.artist_boost - 2.4).abs() < 1e-9);
        assert!((item3.breakdown.rrf - 1.2 * (42.0 / 14.0)).abs() < 1e-9);

        let item5 = greedy.iter().find(|r| r.track.id == 5).unwrap();
        assert_eq!(item5.genre_family, Some(GenreFamily::Hiphop));
        assert_eq!(item5.seed_ids, vec![100, 101]);
        assert!((item5.breakdown.co_occurrence - 1.8).abs() < 1e-9);

        let sampled_opts = RankAutopilotOptions {
            boosted_artists: boosted.clone(),
            seed_tracks: vec![seed1.clone(), seed2.clone()],
            seed_weights: vec![1.2, 1.0],
            limit: 6,
            ..Default::default()
        };
        let sampled = rank_autopilot_candidates_with(
            &[candidates1.clone(), candidates2.clone()],
            &sampled_opts,
            primary_artist_key,
            make_lcg(424242),
        );
        assert_eq!(
            sampled.iter().map(|t| t.id).collect::<Vec<_>>(),
            vec![5, 2, 1, 8, 4, 3]
        );

        let legacy_opts = RankAutopilotOptions {
            boosted_artists: boosted,
            seed_tracks: vec![seed1, seed2],
            seed_weights: vec![1.2, 1.0],
            scoring_version: AutopilotScoringVersion::V2,
            limit: 6,
            ..Default::default()
        };
        let legacy = rank_autopilot_candidates_detailed_with(
            &[candidates1, candidates2],
            &legacy_opts,
            primary_artist_key,
            || 0.0,
        );
        assert_eq!(
            legacy.iter().map(|r| r.track.id).collect::<Vec<_>>(),
            vec![3, 5, 4, 2, 6, 8]
        );
        assert!((legacy[0].breakdown.artist_boost - 6.6).abs() < 1e-9);
    }

    #[test]
    fn detect_track_script_matches_ts_parity() {
        assert_eq!(
            detect_track_script("Дико например", "PHARAOH"),
            TrackScript::Cyrillic
        );
        assert_eq!(detect_track_script("1999", "PHARAOH"), TrackScript::Latin);
        assert_eq!(detect_track_script("???", "Кино"), TrackScript::Cyrillic);
        assert_eq!(detect_track_script("2026", "123"), TrackScript::Mixed);
        assert_eq!(
            detect_track_script("Ночь (Remix)", "Artist"),
            TrackScript::Mixed
        );
        assert_eq!(
            detect_track_script("Очень длинное русское название x", "PHARAOH"),
            TrackScript::Cyrillic
        );
        assert_eq!(
            detect_track_script("東京ナイト", "Artist"),
            TrackScript::Cjk
        );
        assert_eq!(detect_track_script("밤편지", "IU"), TrackScript::Cjk);
        assert_eq!(detect_track_script("Ελλάδα", "Artist"), TrackScript::Mixed);
    }

    #[test]
    fn v3_script_popularity_and_outlier_gate_match_ts_parity() {
        let with_full_meta =
            |id: u64, artist: &str, title: &str, genre: &str, tags: &[&str], plays: Option<u64>| {
                let mut t = make_track(id, artist, title);
                t.genre = Some(genre.to_string());
                if !tags.is_empty() {
                    t.tags = Some(tags.iter().map(|s| (*s).to_string()).collect());
                }
                t.plays = plays;
                t
            };

        let cyr_seed1 = with_full_meta(
            100,
            "PHARAOH",
            "Дико например",
            "Trap",
            &["cloud"],
            Some(1_000_000),
        );
        let cyr_seed2 = with_full_meta(
            101,
            "Скриптонит",
            "Положение",
            "Hip-Hop",
            &[],
            Some(1_000_000),
        );
        let cyr_seed3 = with_full_meta(102, "Платина", "Бэнтли", "Rap", &[], Some(0));
        let mixed_seed = with_full_meta(103, "Mixed", "Ночь Remix", "Trap", &[], None);
        let lat_seed = with_full_meta(104, "Travis", "Sicko Mode", "Trap", &[], Some(1_000_000));

        let fillers: Vec<Track> = (0..20)
            .map(|i| {
                with_full_meta(
                    200 + i,
                    &format!("СидАртист {i}"),
                    &format!("Русский трек {i}"),
                    "Trap",
                    &[],
                    Some(500_000),
                )
            })
            .collect();

        let latin_artist_rus_title = with_full_meta(
            301,
            "BOULEVARD DEPO",
            "Белый шум",
            "Other",
            &[],
            Some(500_000),
        );
        let mixed_title =
            with_full_meta(302, "Artist M", "Трек Remix", "Other", &[], Some(500_000));
        let latin_outlier = with_full_meta(
            303,
            "English Band",
            "Pure English",
            "Other",
            &[],
            Some(500_000),
        );
        let latin_genre_match =
            with_full_meta(304, "US Rapper", "Trap Anthem", "Phonk", &[], Some(500_000));
        let latin_tag_match = with_full_meta(
            305,
            "US Cloud",
            "Cloud Nine",
            "Other",
            &["cloud"],
            Some(500_000),
        );
        let obscure_rus = with_full_meta(306, "Ноунейм", "Редкий трек", "Trap", &[], Some(10));
        let mid_rus = with_full_meta(307, "Андер", "Средний трек", "Trap", &[], Some(1_000));

        let mut list = fillers;
        list.push(latin_artist_rus_title);
        list.push(mixed_title);
        list.push(latin_outlier);
        list.push(latin_genre_match);
        list.push(latin_tag_match);
        list.push(obscure_rus);
        list.push(mid_rus);

        // Case A: 3 Cyrillic + 1 mixed -> 100% non-mixed Cyrillic (>= 70%).
        let res_strict = rank_autopilot_candidates_detailed(
            &[list.clone()],
            &RankAutopilotOptions {
                seed_tracks: vec![
                    cyr_seed1.clone(),
                    cyr_seed2.clone(),
                    cyr_seed3.clone(),
                    mixed_seed,
                ],
                temperature: Some(0.0),
                limit: 30,
                ..Default::default()
            },
        );
        let strict_ids: Vec<u64> = res_strict.iter().map(|r| r.track.id).collect();
        assert!(strict_ids.contains(&301));
        assert!(strict_ids.contains(&302));
        assert!(!strict_ids.contains(&303));
        assert!(strict_ids.contains(&304));
        assert!(strict_ids.contains(&305));

        assert_eq!(
            res_strict
                .iter()
                .find(|r| r.track.id == 301)
                .unwrap()
                .breakdown
                .script_penalty,
            0.0
        );
        assert_eq!(
            res_strict
                .iter()
                .find(|r| r.track.id == 302)
                .unwrap()
                .breakdown
                .script_penalty,
            0.0
        );
        assert_eq!(
            res_strict
                .iter()
                .find(|r| r.track.id == 304)
                .unwrap()
                .breakdown
                .script_penalty,
            -1.5
        );
        assert_eq!(
            res_strict
                .iter()
                .find(|r| r.track.id == 305)
                .unwrap()
                .breakdown
                .script_penalty,
            -1.5
        );

        let obscure_bd = res_strict
            .iter()
            .find(|r| r.track.id == 306)
            .unwrap()
            .breakdown;
        assert_eq!(obscure_bd.popularity_penalty, -1.5);
        let mid_bd = res_strict
            .iter()
            .find(|r| r.track.id == 307)
            .unwrap()
            .breakdown;
        let expected_mid_gap = (1_001.0_f64.log10() - 1_000_001.0_f64.log10()).abs();
        assert!((mid_bd.popularity_penalty - -(expected_mid_gap - 2.0) * 0.75).abs() < 1e-9);

        // Case B: 2 Cyrillic + 1 Latin -> 66.7% < 70%, no script mismatch or outlier cut.
        let res_under70 = rank_autopilot_candidates_detailed(
            &[list.clone()],
            &RankAutopilotOptions {
                seed_tracks: vec![cyr_seed1.clone(), cyr_seed2.clone(), lat_seed],
                temperature: Some(0.0),
                limit: 30,
                ..Default::default()
            },
        );
        let under70_outlier = res_under70.iter().find(|r| r.track.id == 303).unwrap();
        assert_eq!(under70_outlier.breakdown.script_penalty, 0.0);

        // Case C: Non-empty fallback when ALL candidates are outliers.
        let all_outliers: Vec<Track> = (0..22)
            .map(|i| {
                with_full_meta(
                    400 + i,
                    &format!("English {i}"),
                    &format!("English Song {i}"),
                    "Other",
                    &[],
                    Some(500_000),
                )
            })
            .collect();
        let res_fallback = rank_autopilot_candidates_detailed(
            &[all_outliers],
            &RankAutopilotOptions {
                seed_tracks: vec![cyr_seed1.clone(), cyr_seed2.clone(), cyr_seed3.clone()],
                temperature: Some(0.0),
                limit: 5,
                ..Default::default()
            },
        );
        assert_eq!(res_fallback.len(), 5);
        assert_eq!(res_fallback[0].breakdown.script_penalty, -1.5);

        // Case D: V2 preserves zero script/popularity penalties and skips outlier gate.
        let res_v2 = rank_autopilot_candidates_detailed_with(
            &[list],
            &RankAutopilotOptions {
                seed_tracks: vec![cyr_seed1, cyr_seed2, cyr_seed3],
                scoring_version: AutopilotScoringVersion::V2,
                limit: 30,
                ..Default::default()
            },
            primary_artist_key,
            || 0.0,
        );
        let v2_outlier = res_v2.iter().find(|r| r.track.id == 303).unwrap();
        assert_eq!(v2_outlier.breakdown.script_penalty, 0.0);
        assert_eq!(v2_outlier.breakdown.popularity_penalty, 0.0);
    }

    #[test]
    fn v3_first_batch_halves_temperature_and_order_batch_coherently_matches_ts_parity() {
        let with_meta = |id: u64,
                         artist: &str,
                         title: &str,
                         genre: &str,
                         tags: &[&str],
                         plays: u64,
                         dur: u64| {
            let mut t = make_track(id, artist, title);
            t.genre = Some(genre.to_string());
            if !tags.is_empty() {
                t.tags = Some(tags.iter().map(|s| (*s).to_string()).collect());
            }
            t.plays = Some(plays);
            t.duration_ms = dur;
            t
        };

        let t0 = with_meta(
            1,
            "Alpha",
            "Track Zero",
            "Trap",
            &["dark", "808"],
            100_000,
            180_000,
        );
        let t1_contrast = with_meta(
            2,
            "Beta",
            "Песня Один",
            "Classical",
            &["piano"],
            500,
            420_000,
        );
        let t2_same_fam_tags = with_meta(
            3,
            "Gamma",
            "Track Two",
            "Phonk",
            &["dark", "808"],
            120_000,
            190_000,
        );
        let t3_same_fam = with_meta(4, "Delta", "Track Three", "Hip-Hop", &[], 150_000, 200_000);
        let t4_cooldown = with_meta(
            5,
            "Alpha",
            "Alpha Encore",
            "Trap",
            &["dark", "808"],
            100_000,
            180_000,
        );

        let chained = order_batch_coherently(
            &[t0, t1_contrast, t2_same_fam_tags, t3_same_fam, t4_cooldown],
            &OrderBatchOptions {
                cooldown_window: 2,
                ..Default::default()
            },
        );
        assert_eq!(
            chained.iter().map(|t| t.id).collect::<Vec<_>>(),
            vec![1, 3, 4, 5, 2]
        );

        let seed = with_meta(90, "Seed", "Seed Song", "Other", &[], 10_000, 180_000);
        let pool: Vec<Track> = (0..6)
            .map(|i| {
                with_meta(
                    10 + i,
                    &format!("Artist {i}"),
                    &format!("Song {i}"),
                    "Other",
                    &[],
                    10_000,
                    180_000,
                )
            })
            .collect();

        let later_batch = rank_autopilot_candidates_with(
            std::slice::from_ref(&pool),
            &RankAutopilotOptions {
                seed_tracks: vec![seed.clone()],
                is_first_batch: false,
                limit: 4,
                ..Default::default()
            },
            primary_artist_key,
            make_lcg(777),
        );
        let first_batch = rank_autopilot_candidates_with(
            &[pool],
            &RankAutopilotOptions {
                seed_tracks: vec![seed],
                is_first_batch: true,
                limit: 4,
                ..Default::default()
            },
            primary_artist_key,
            make_lcg(777),
        );
        assert_eq!(
            later_batch.iter().map(|t| t.id).collect::<Vec<_>>(),
            vec![11, 12, 13, 10]
        );
        assert_eq!(
            first_batch.iter().map(|t| t.id).collect::<Vec<_>>(),
            vec![10, 12, 11, 13]
        );
    }

    #[test]
    fn step23_profile_station_anchor_decay_and_nan_guard_match_ts_parity() {
        let decayed5 = pick_weighted_autopilot_seeds(&WeightedAutopilotSeedOptions {
            anchor_id: Some(10),
            tracks_played_since_start: Some(5),
            profile_ids: Some(&[10, 11, 12]),
            completed_ids: &[30],
            ..Default::default()
        });
        assert_eq!(decayed5[0].id, 10);
        assert!((decayed5[0].weight - 0.98).abs() < 1e-9);
        assert_eq!(
            decayed5.iter().map(|s| s.id).collect::<Vec<_>>(),
            vec![10, 12, 30]
        );
        assert!((decayed5[1].weight - 1.0).abs() < 1e-9);
        assert!((decayed5[2].weight - 1.2).abs() < 1e-9);

        let decayed_floor = pick_weighted_autopilot_seeds(&WeightedAutopilotSeedOptions {
            anchor_id: Some(10),
            tracks_played_since_start: Some(30),
            profile_ids: Some(&[10, 11]),
            liked_session_ids: &[50],
            completed_ids: &[30],
            ..Default::default()
        });
        assert_eq!(decayed_floor[0].id, 10);
        assert!((decayed_floor[0].weight - 0.5).abs() < 1e-9);
        assert_eq!(
            decayed_floor[1],
            WeightedSeed {
                id: 11,
                weight: 1.0
            }
        );
        assert_eq!(
            decayed_floor[2],
            WeightedSeed {
                id: 50,
                weight: 1.35
            }
        );

        let station_seeds = pick_weighted_autopilot_seeds(&WeightedAutopilotSeedOptions {
            anchor_id: Some(10),
            is_station: true,
            tracks_played_since_start: Some(50),
            profile_ids: Some(&[10, 20, 30]),
            liked_session_ids: &[20],
            autopilot_completed_ids: Some(&[40]),
            ..Default::default()
        });
        assert_eq!(
            station_seeds,
            vec![
                WeightedSeed {
                    id: 10,
                    weight: 1.1
                },
                WeightedSeed {
                    id: 30,
                    weight: 1.0
                },
                WeightedSeed {
                    id: 20,
                    weight: 1.35
                },
            ]
        );

        let mut multipliers = HashMap::new();
        multipliers.insert(10, 0.6);
        multipliers.insert(12, 5.0);
        multipliers.insert(40, 0.05);
        let ap_only_fresh = pick_weighted_autopilot_seeds(&WeightedAutopilotSeedOptions {
            anchor_id: Some(10),
            tracks_played_since_start: Some(10),
            profile_ids: Some(&[10, 11, 12]),
            autopilot_completed_ids: Some(&[40]),
            seed_multipliers: Some(&multipliers),
            ..Default::default()
        });
        assert_eq!(ap_only_fresh[0].id, 10);
        assert!((ap_only_fresh[0].weight - 0.78 * 0.6).abs() < 1e-9);
        assert_eq!(ap_only_fresh[1].id, 12);
        assert!((ap_only_fresh[1].weight - 1.6).abs() < 1e-9);
        assert_eq!(ap_only_fresh[2].id, 40);
        assert!((ap_only_fresh[2].weight - 1.2 * 0.75 * 0.2).abs() < 1e-9);

        let t_good = make_track(2, "Beta", "Song Two");
        let t_plain = make_track(1, "Alpha", "Song One");
        let nan_rng = rank_autopilot_candidates_detailed_with(
            &[vec![t_good, t_plain]],
            &RankAutopilotOptions {
                limit: 2,
                ..Default::default()
            },
            primary_artist_key,
            || f64::NAN,
        );
        assert_eq!(nan_rng[0].track.id, 2);
        assert!(nan_rng[1].breakdown.total.is_finite());
    }

    #[test]
    fn step24_penalized_genre_families_and_tags_match_ts_parity() {
        let mut seed = make_track(100, "Seed", "Seed Song");
        seed.genre = Some("Trap".to_string());
        seed.tags = Some(vec!["dark".to_string()]);

        let mut trap_track = make_track(1, "Artist A", "Trap Track");
        trap_track.genre = Some("Phonk".to_string());
        trap_track.tags = Some(vec!["Dark".to_string(), "808".to_string()]);

        let mut house_track = make_track(2, "Artist B", "House Track");
        house_track.genre = Some("Deep House".to_string());
        house_track.tags = Some(vec!["groove".to_string()]);

        let mut penalized_fams = HashMap::new();
        penalized_fams.insert("hiphop".to_string(), 2.0);
        let mut penalized_tags = HashMap::new();
        penalized_tags.insert("Dark".to_string(), 1.5);
        penalized_tags.insert("808".to_string(), 0.5);

        let penalized = rank_autopilot_candidates_detailed(
            &[vec![trap_track.clone(), house_track]],
            &RankAutopilotOptions {
                seed_tracks: vec![seed.clone()],
                penalized_genre_families: penalized_fams,
                penalized_tags,
                temperature: Some(0.0),
                limit: 2,
                ..Default::default()
            },
        );
        let trap_bd = penalized
            .iter()
            .find(|r| r.track.id == 1)
            .unwrap()
            .breakdown;
        let house_bd = penalized
            .iter()
            .find(|r| r.track.id == 2)
            .unwrap()
            .breakdown;
        assert!((trap_bd.genre_tag - -0.7).abs() < 1e-9);
        assert!((house_bd.genre_tag - -2.2).abs() < 1e-9);

        let mut capped_fams = HashMap::new();
        capped_fams.insert("hiphop".to_string(), 10.0);
        let mut capped_tags = HashMap::new();
        capped_tags.insert("dark".to_string(), 10.0);
        let capped = rank_autopilot_candidates_detailed(
            &[vec![trap_track]],
            &RankAutopilotOptions {
                seed_tracks: vec![seed],
                penalized_genre_families: capped_fams,
                penalized_tags: capped_tags,
                temperature: Some(0.0),
                limit: 1,
                ..Default::default()
            },
        );
        assert!((capped[0].breakdown.genre_tag - -1.3).abs() < 1e-9);
    }

    #[test]
    fn step26_max_seeds_5_decaying_weights_match_ts_parity() {
        let full5 = pick_weighted_autopilot_seeds(&WeightedAutopilotSeedOptions {
            anchor_id: Some(10),
            tracks_played_since_start: Some(5),
            profile_ids: Some(&[10, 11, 12, 13, 14]),
            liked_session_ids: &[50],
            completed_ids: &[30, 31],
            autopilot_completed_ids: Some(&[40, 41]),
            max_seeds: 5,
            ..Default::default()
        });
        assert_eq!(
            full5.iter().map(|s| s.id).collect::<Vec<_>>(),
            vec![10, 14, 50, 13, 31]
        );
        let expected_full_weights = [0.98, 0.95, 1.35, 0.85, 1.2];
        for (seed, expected) in full5.iter().zip(expected_full_weights) {
            assert!((seed.weight - expected).abs() < 1e-9);
        }

        let station5 = pick_weighted_autopilot_seeds(&WeightedAutopilotSeedOptions {
            anchor_id: Some(10),
            is_station: true,
            tracks_played_since_start: Some(50),
            profile_ids: Some(&[10, 14]),
            liked_session_ids: &[50],
            completed_ids: &[30, 31],
            autopilot_completed_ids: Some(&[40]),
            max_seeds: 5,
            ..Default::default()
        });
        assert_eq!(
            station5,
            vec![
                WeightedSeed {
                    id: 10,
                    weight: 1.1
                },
                WeightedSeed {
                    id: 14,
                    weight: 0.95
                },
                WeightedSeed {
                    id: 50,
                    weight: 1.35
                },
                WeightedSeed {
                    id: 31,
                    weight: 1.2
                },
                WeightedSeed {
                    id: 30,
                    weight: 1.0
                },
            ]
        );

        let profile_only5 = pick_weighted_autopilot_seeds(&WeightedAutopilotSeedOptions {
            anchor_id: Some(10),
            tracks_played_since_start: Some(0),
            profile_ids: Some(&[10, 11, 12, 13, 14]),
            max_seeds: 5,
            ..Default::default()
        });
        assert_eq!(
            profile_only5.iter().map(|s| s.id).collect::<Vec<_>>(),
            vec![10, 14, 13, 12, 11]
        );
        let expected_profile_weights = [1.1, 0.95, 0.85, 0.75, 0.65];
        for (seed, expected) in profile_only5.iter().zip(expected_profile_weights) {
            assert!((seed.weight - expected).abs() < 1e-9);
        }

        let ap_fresh = pick_weighted_autopilot_seeds(&WeightedAutopilotSeedOptions {
            anchor_id: Some(10),
            tracks_played_since_start: Some(0),
            profile_ids: Some(&[10, 14]),
            autopilot_completed_ids: Some(&[40, 41]),
            max_seeds: 5,
            ..Default::default()
        });
        assert_eq!(
            ap_fresh,
            vec![
                WeightedSeed {
                    id: 10,
                    weight: 1.1
                },
                WeightedSeed {
                    id: 14,
                    weight: 0.95
                },
                WeightedSeed {
                    id: 41,
                    weight: 1.2 * 0.75
                },
                WeightedSeed {
                    id: 40,
                    weight: 0.75
                },
            ]
        );
    }

    #[test]
    fn v3_vibe_protection_fortuna812_yupi_vs_madk1d_matches_ts_parity() {
        assert_eq!(
            classify_track_genre_family(
                Some("Other"),
                Some(&["digicore".to_string(), "2025".to_string()])
            ),
            Some(GenreFamily::Pop)
        );
        assert_eq!(
            classify_track_genre_family(
                None,
                Some(&["вичуха".to_string(), "coldwave".to_string()])
            ),
            Some(GenreFamily::Electronic)
        );
        assert_eq!(
            classify_track_genre_family(
                Some(""),
                Some(&["постпанк".to_string(), "шугейз".to_string()])
            ),
            Some(GenreFamily::Rock)
        );
        assert_eq!(
            classify_track_genre_family(
                Some("None"),
                Some(&["emo rap".to_string(), "plugg".to_string()])
            ),
            Some(GenreFamily::Hiphop)
        );
        assert_eq!(
            classify_track_genre_family(Some("Podcast"), Some(&["hyperpop".to_string()])),
            None
        );

        assert!(are_adjacent_genre_families(
            GenreFamily::Electronic,
            GenreFamily::Pop
        ));
        assert!(are_adjacent_genre_families(
            GenreFamily::Pop,
            GenreFamily::Electronic
        ));
        assert!(are_adjacent_genre_families(
            GenreFamily::Rnb,
            GenreFamily::Hiphop
        ));
        assert!(!are_adjacent_genre_families(
            GenreFamily::Hiphop,
            GenreFamily::Pop
        ));
        assert!(!are_adjacent_genre_families(
            GenreFamily::Hiphop,
            GenreFamily::Rock
        ));
        assert!(!are_adjacent_genre_families(
            GenreFamily::Hiphop,
            GenreFamily::Electronic
        ));

        let with_meta = |id: u64,
                         artist: &str,
                         title: &str,
                         genre: Option<&str>,
                         tags: &[&str],
                         plays: u64,
                         likes: u64| {
            let mut t = make_track(id, artist, title);
            t.genre = genre.map(str::to_string);
            t.tags = Some(tags.iter().map(|s| (*s).to_string()).collect());
            t.plays = Some(plays);
            t.likes = Some(likes);
            t
        };

        let seed_a = with_meta(
            1001,
            "Fortuna812",
            "glitter glitch",
            Some("Other"),
            &["hyperpop", "glitchcore", "underground"],
            15_000,
            1_200,
        );
        let seed_b = with_meta(
            1002,
            "юпи",
            "осколки",
            Some(""),
            &["постпанк", "шугейз", "underground"],
            25_000,
            2_000,
        );

        let madk1d_viral = with_meta(
            2001,
            "madk1d",
            "вирусный рэп",
            Some("Hip-Hop & Rap"),
            &["plugg"],
            20_000_000,
            400_000,
        );
        let adjacent_witch_house = with_meta(
            2002,
            "кристалл",
            "холод",
            Some("Witch House"),
            &["вичуха", "underground"],
            18_000,
            1_500,
        );
        let same_seed_digi = with_meta(
            2003,
            "nyx812",
            "pixel tears",
            Some("Other"),
            &["digicore", "hyperpop"],
            12_000,
            900,
        );
        let low_rank_hard_outlier = with_meta(
            2004,
            "Random Rapper",
            "Андерграунд бит",
            Some("Other"),
            &["андеграунд рэп"],
            20_000,
            1_000,
        );
        let true_co_match = with_meta(
            2005,
            "тени лета",
            "стекло",
            Some("Other"),
            &["постпанк", "hyperpop", "underground"],
            22_000,
            1_800,
        );

        let related_fillers_a: Vec<Track> = (0..15)
            .map(|i| {
                with_meta(
                    3001 + i,
                    &format!("FillerA {i}"),
                    &format!("ТрекA {i}"),
                    Some("Pop"),
                    &[],
                    20_000,
                    1_000,
                )
            })
            .collect();
        let station_fillers_a: Vec<Track> = (0..17)
            .map(|i| {
                with_meta(
                    3101 + i,
                    &format!("FillerS {i}"),
                    &format!("ТрекS {i}"),
                    Some("Pop"),
                    &[],
                    20_000,
                    1_000,
                )
            })
            .collect();

        let mut list0 = vec![
            madk1d_viral.clone(),
            adjacent_witch_house,
            true_co_match.clone(),
        ];
        list0.extend(related_fillers_a);
        list0.push(low_rank_hard_outlier.clone());

        let mut list1 = vec![same_seed_digi, madk1d_viral];
        list1.extend(station_fillers_a);
        list1.push(low_rank_hard_outlier);

        let list2 = vec![true_co_match];

        let ranked = rank_autopilot_candidates_detailed(
            &[list0, list1, list2],
            &RankAutopilotOptions {
                seed_ids: vec![1001, 1001, 1002],
                seed_weights: vec![1.2, 1.38, 1.0],
                seed_tracks: vec![seed_a.clone(), seed_a.clone(), seed_b],
                temperature: Some(0.0),
                limit: 40,
                ..Default::default()
            },
        );

        let ids: Vec<u64> = ranked.iter().map(|r| r.track.id).collect();
        assert!(!ids.contains(&2004));
        assert_eq!(ids[0], 2005);
        assert!(
            ids.iter().position(|&id| id == 2003).unwrap()
                < ids.iter().position(|&id| id == 2001).unwrap()
        );
        assert!(
            ids.iter().position(|&id| id == 2002).unwrap()
                < ids.iter().position(|&id| id == 2001).unwrap()
        );

        let mad_bd = ranked
            .iter()
            .find(|r| r.track.id == 2001)
            .unwrap()
            .breakdown;
        let expected_mad_rrf = 1.38 * (42.0 / 13.0) + 0.35;
        let seed_median = 15_001.0_f64.log10();
        let expected_mad_pop = -((20_000_001.0_f64.log10() - seed_median - 1.3) * 0.9).min(2.0);
        assert!((mad_bd.rrf - expected_mad_rrf).abs() < 1e-9);
        assert_eq!(mad_bd.co_occurrence, 0.0);
        assert!((mad_bd.genre_tag - -2.2).abs() < 1e-9);
        assert!((mad_bd.popularity_penalty - expected_mad_pop).abs() < 1e-9);
        assert_eq!(mad_bd.script_penalty, 0.0);

        let co_bd = ranked
            .iter()
            .find(|r| r.track.id == 2005)
            .unwrap()
            .breakdown;
        assert!((co_bd.co_occurrence - 1.8).abs() < 1e-9);
        assert!((co_bd.genre_tag - 2.0).abs() < 1e-9);

        let witch_bd = ranked
            .iter()
            .find(|r| r.track.id == 2002)
            .unwrap()
            .breakdown;
        assert!((witch_bd.genre_tag - -0.1).abs() < 1e-9);

        let softmax_pool: Vec<Track> = (0..12)
            .map(|i| {
                with_meta(
                    4001 + i,
                    &format!("PoolArtist {i}"),
                    &format!("PoolSong {i}"),
                    Some("Pop"),
                    &[],
                    20_000,
                    500,
                )
            })
            .collect();
        let similar_picks = rank_autopilot_candidates_with(
            std::slice::from_ref(&softmax_pool),
            &RankAutopilotOptions {
                seed_tracks: vec![seed_a.clone()],
                mode: AutopilotMode::Similar,
                limit: 1,
                ..Default::default()
            },
            primary_artist_key,
            || 0.99,
        );
        let discovery_picks = rank_autopilot_candidates_with(
            &[softmax_pool],
            &RankAutopilotOptions {
                seed_tracks: vec![seed_a],
                mode: AutopilotMode::Discovery,
                limit: 1,
                ..Default::default()
            },
            primary_artist_key,
            || 0.99,
        );
        assert!(similar_picks[0].id <= 4006);
        assert!(discovery_picks[0].id > 4006);
    }

    #[test]
    fn soft_penalized_artists_helpers_and_100_paired_runs_match_ts_parity() {
        let mut map = HashMap::new();
        apply_soft_artist_penalty(&mut map, "madk1d", SOFT_ARTIST_PENALTY_DURATION);
        assert_eq!(map.get("madk1d"), Some(&5));
        apply_soft_artist_penalty(&mut map, "madk1d", SOFT_ARTIST_PENALTY_DURATION);
        assert_eq!(map.get("madk1d"), Some(&5));

        decay_soft_artist_penalties(&mut map, 1);
        assert_eq!(map.get("madk1d"), Some(&4));
        decay_soft_artist_penalties(&mut map, 3);
        assert_eq!(map.get("madk1d"), Some(&1));

        let prev = map.get("madk1d").copied().unwrap_or(0);
        apply_soft_artist_penalty(&mut map, "madk1d", SOFT_ARTIST_PENALTY_DURATION);
        assert_eq!(map.get("madk1d"), Some(&5));
        revert_soft_artist_penalty(&mut map, "madk1d", prev);
        assert_eq!(map.get("madk1d"), Some(&1));
        decay_soft_artist_penalties(&mut map, 1);
        assert!(!map.contains_key("madk1d"));

        let with_meta =
            |id: u64, artist: &str, title: &str, tags: &[&str], plays: u64, likes: u64| {
                let mut t = make_track(id, artist, title);
                t.genre = Some("Pop".to_string());
                t.tags = Some(tags.iter().map(|s| (*s).to_string()).collect());
                t.plays = Some(plays);
                t.likes = Some(likes);
                t
            };

        let seed = with_meta(
            1001,
            "Fortuna812",
            "glitter glitch",
            &["hyperpop", "digicore"],
            25_000,
            2_000,
        );
        let candidates = vec![
            with_meta(2001, "madk1d", "трек один", &["hyperpop"], 28_000, 2_100),
            with_meta(2002, "nyx812", "pixel dust", &["hyperpop"], 24_000, 1_900),
            with_meta(
                2003,
                "yuki812",
                "chrome heart",
                &["digicore"],
                22_000,
                1_800,
            ),
            with_meta(2004, "madk1d", "трек два", &["digicore"], 27_000, 2_000),
            with_meta(2005, "kiri", "neon glass", &["hyperpop"], 21_000, 1_700),
            with_meta(2006, "velo", "starlight", &["hyperpop"], 20_000, 1_600),
            with_meta(2007, "sova", "ice echo", &["digicore"], 19_000, 1_500),
            with_meta(2008, "lumi", "soft static", &["hyperpop"], 18_000, 1_400),
        ];

        let mut baseline_mad = 0usize;
        let mut penalized_mad = 0usize;
        let mut recovered_mad = 0usize;

        for run in 0..100u32 {
            let lcg_seed = 10_000u32.wrapping_add(run.wrapping_mul(7919));
            let base = rank_autopilot_candidates_with(
                std::slice::from_ref(&candidates),
                &RankAutopilotOptions {
                    seed_tracks: vec![seed.clone()],
                    limit: 5,
                    ..Default::default()
                },
                primary_artist_key,
                make_lcg(lcg_seed),
            );
            baseline_mad += base
                .iter()
                .filter(|t| primary_artist_key(t) == "madk1d")
                .count();

            let mut soft_map = HashMap::new();
            apply_soft_artist_penalty(&mut soft_map, "madk1d", 5);
            let pen = rank_autopilot_candidates_with(
                std::slice::from_ref(&candidates),
                &RankAutopilotOptions {
                    soft_penalized_artists: soft_map.clone(),
                    seed_tracks: vec![seed.clone()],
                    limit: 5,
                    ..Default::default()
                },
                primary_artist_key,
                make_lcg(lcg_seed),
            );
            penalized_mad += pen
                .iter()
                .filter(|t| primary_artist_key(t) == "madk1d")
                .count();

            decay_soft_artist_penalties(&mut soft_map, 5);
            assert!(soft_map.is_empty());
            let rec = rank_autopilot_candidates_with(
                std::slice::from_ref(&candidates),
                &RankAutopilotOptions {
                    soft_penalized_artists: soft_map,
                    seed_tracks: vec![seed.clone()],
                    limit: 5,
                    ..Default::default()
                },
                primary_artist_key,
                make_lcg(lcg_seed),
            );
            recovered_mad += rec
                .iter()
                .filter(|t| primary_artist_key(t) == "madk1d")
                .count();
        }

        assert!(penalized_mad < baseline_mad);
        assert!(penalized_mad <= baseline_mad / 2);
        assert_eq!(recovered_mad, baseline_mad);

        // Fallback helper respects rejected_ids and soft_penalized_artists.
        let mut rejected_ids = HashSet::new();
        rejected_ids.insert(2002);
        let mut soft_map = HashMap::new();
        apply_soft_artist_penalty(&mut soft_map, "madk1d", 5);
        let fb = rank_fallback_candidates(
            &candidates[..4],
            &RankAutopilotOptions {
                rejected_ids,
                soft_penalized_artists: soft_map,
                seed_tracks: vec![seed],
                temperature: Some(0.0),
                limit: 3,
                ..Default::default()
            },
        );
        assert!(!fb.iter().any(|t| t.id == 2002));
        assert_eq!(fb[0].id, 2003);
    }

    #[test]
    fn artist_match_label_guard_and_station_30_track_golden_parity() {
        let self_seed = make_track(1, "Fortuna812", "glitter");
        let mut label_seed = make_track(2, "Fortuna812", "glitter");
        label_seed.user = UserRef {
            id: 999,
            username: "Vortex Records".to_string(),
            permalink_url: "https://soundcloud.com/vortex-records".to_string(),
        };

        assert_eq!(
            resolve_station_user_id(&self_seed, Some("fortuna812")),
            Some(10)
        );
        assert_eq!(
            resolve_station_user_id(&label_seed, Some("fortuna812")),
            None
        );

        let mut label_other = label_seed.clone();
        label_other.id = 3;
        label_other.artist = "OtherRapper".to_string();
        assert!(!is_artist_match(&label_other, Some("fortuna812"), None));
        assert!(!is_artist_match(
            &label_other,
            Some("fortuna812"),
            Some(999)
        ));

        let mut collab = label_other.clone();
        collab.artist = "OtherRapper x Fortuna812".to_string();
        assert!(is_artist_match(&collab, Some("fortuna812"), None));

        let mut feat_title = label_other;
        feat_title.title = "Night (feat. Fortuna812)".to_string();
        assert!(is_artist_match(&feat_title, Some("fortuna812"), None));

        let with_meta = |id: u64,
                         artist: &str,
                         title: &str,
                         genre: &str,
                         tags: &[&str],
                         plays: u64,
                         likes: u64| {
            let mut t = make_track(id, artist, title);
            t.genre = Some(genre.to_string());
            t.tags = Some(tags.iter().map(|s| (*s).to_string()).collect());
            t.plays = Some(plays);
            t.likes = Some(likes);
            t
        };

        let seed = with_meta(
            9000,
            "Fortuna812",
            "anchor track",
            "Pop",
            &["hyperpop", "digicore"],
            30_000,
            2_500,
        );
        let mut fortuna_catalog: Vec<Track> = (0..32)
            .map(|i| {
                with_meta(
                    100 + i,
                    "Fortuna812",
                    &format!("Fortuna Song {i}"),
                    "Pop",
                    &["hyperpop", "digicore"],
                    25_000,
                    2_000,
                )
            })
            .collect();
        fortuna_catalog[0].user = UserRef {
            id: 999,
            username: "Vortex Label".to_string(),
            permalink_url: "https://soundcloud.com/vortex".to_string(),
        };
        let worthy_guests: Vec<Track> = (0..10)
            .map(|i| {
                with_meta(
                    500 + i,
                    &format!("GuestArtist {i}"),
                    &format!("Guest Song {i}"),
                    "Pop",
                    &["hyperpop", "digicore"],
                    26_000,
                    2_100,
                )
            })
            .collect();
        let hard_mismatch = with_meta(
            701,
            "madk1d",
            "Hard Rap",
            "Hip-Hop & Rap",
            &["trap"],
            20_000_000,
            300_000,
        );
        let mut label_unrelated = with_meta(
            702,
            "Label Stranger",
            "Label Track",
            "Pop",
            &["hyperpop"],
            25_000,
            500,
        );
        label_unrelated.user = UserRef {
            id: 999,
            username: "Vortex Label".to_string(),
            permalink_url: "https://soundcloud.com/vortex".to_string(),
        };

        let mut guest_list = vec![hard_mismatch, label_unrelated];
        guest_list.extend(worthy_guests.clone());

        let mut recent_ids = HashSet::new();
        recent_ids.insert(seed.id);
        let mut recent_title_keys = HashSet::new();
        recent_title_keys.insert(normalize_track_key(&seed.artist, &seed.title));
        let mut tail_artists = vec!["fortuna812".to_string()];
        let mut all_picks = Vec::new();
        let mut auto_count = 0usize;
        let mut primary_count = 0usize;
        let mut last_picked_was_guest = false;
        let mut rng = make_lcg(424242);

        for batch_limit in [12usize, 4, 4, 4, 4, 2] {
            let picks = rank_autopilot_candidates_with(
                &[fortuna_catalog.clone(), guest_list.clone()],
                &RankAutopilotOptions {
                    recent_ids: recent_ids.clone(),
                    recent_title_keys: recent_title_keys.clone(),
                    tail_artists: tail_artists.clone(),
                    seed_ids: vec![seed.id, seed.id],
                    seed_weights: vec![1.1, 1.05],
                    seed_tracks: vec![seed.clone(), seed.clone()],
                    station_artist_key: Some("fortuna812".to_string()),
                    station_auto_count: auto_count,
                    station_primary_count: primary_count,
                    last_picked_was_guest,
                    limit: batch_limit,
                    ..Default::default()
                },
                primary_artist_key,
                &mut rng,
            );
            assert_eq!(picks.len(), batch_limit);
            for t in picks {
                recent_ids.insert(t.id);
                recent_title_keys.insert(normalize_track_key(&t.artist, &t.title));
                tail_artists.push(primary_artist_key(&t));
                let is_primary = is_artist_match(&t, Some("fortuna812"), None);
                auto_count += 1;
                if is_primary {
                    primary_count += 1;
                }
                last_picked_was_guest = !is_primary;
                all_picks.push(t);
            }
        }

        let ids: Vec<u64> = all_picks.iter().map(|t| t.id).collect();
        assert_eq!(
            ids,
            vec![
                101, 100, 105, 103, 500, 109, 102, 104, 110, 108, 501, 112, 106, 115, 113, 111,
                107, 120, 116, 114, 503, 117, 119, 121, 118, 122, 126, 123, 124, 131
            ]
        );
        assert!(primary_count >= 27);

        let exhausted = rank_autopilot_candidates_detailed(
            &[fortuna_catalog[..2].to_vec(), worthy_guests[..4].to_vec()],
            &RankAutopilotOptions {
                tail_artists: vec!["fortuna812".to_string()],
                seed_tracks: vec![seed.clone(), seed.clone()],
                station_artist_key: Some("fortuna812".to_string()),
                temperature: Some(0.0),
                limit: 5,
                ..Default::default()
            },
        );
        assert_eq!(exhausted.len(), 5);
        assert_eq!(exhausted[0].station_deviation_reason, None);
        assert_eq!(exhausted[1].station_deviation_reason, None);
        assert_eq!(
            exhausted[2].station_deviation_reason.as_deref(),
            Some("primary_catalog_exhausted")
        );

        // Trailing whitespace after a closing bracket must normalize identically to TS.
        assert_eq!(normalize_single_artist_token("Fortuna812) "), "fortuna812");
        let mut trailing_space_feat = make_track(777, "Other", "Song (feat. Fortuna812) ) ");
        trailing_space_feat.user = UserRef {
            id: 777,
            username: "Other".to_string(),
            permalink_url: "https://soundcloud.com/other".to_string(),
        };
        assert!(is_artist_match(
            &trailing_space_feat,
            Some("fortuna812"),
            None
        ));

        // Cross-batch station_last_guest_slot prevents a 2nd guest in the same 10-track block
        // even when the previous batch ended on a primary track.
        let same_block_picks = rank_autopilot_candidates_with(
            &[fortuna_catalog[..10].to_vec(), worthy_guests[..4].to_vec()],
            &RankAutopilotOptions {
                recent_ids: [seed.id].into_iter().collect(),
                tail_artists: vec!["fortuna812".to_string()],
                seed_tracks: vec![seed.clone()],
                station_artist_key: Some("fortuna812".to_string()),
                station_auto_count: 14,
                station_primary_count: 13,
                last_picked_was_guest: false,
                station_last_guest_slot: Some(11),
                temperature: Some(0.0),
                limit: 4,
                ..Default::default()
            },
            primary_artist_key,
            make_lcg(123),
        );
        assert_eq!(same_block_picks.len(), 4);
        assert!(
            same_block_picks
                .iter()
                .all(|t| is_artist_match(t, Some("fortuna812"), None))
        );

        let next_block_picks = rank_autopilot_candidates_with(
            &[fortuna_catalog[..10].to_vec(), worthy_guests[..4].to_vec()],
            &RankAutopilotOptions {
                recent_ids: [seed.id].into_iter().collect(),
                tail_artists: vec!["fortuna812".to_string()],
                seed_tracks: vec![seed.clone()],
                station_artist_key: Some("fortuna812".to_string()),
                station_auto_count: 20,
                station_primary_count: 19,
                last_picked_was_guest: false,
                station_last_guest_slot: Some(11),
                temperature: Some(0.0),
                limit: 4,
                ..Default::default()
            },
            primary_artist_key,
            make_lcg(123),
        );
        assert_eq!(next_block_picks.len(), 4);
        assert!(
            next_block_picks
                .iter()
                .any(|t| !is_artist_match(t, Some("fortuna812"), None))
        );

        // Station prefer_full_playable keeps primary preview tracks when guests have ok tracks.
        let primary_previews: Vec<Track> = (0..4)
            .map(|i| {
                let mut t = with_meta(
                    800 + i,
                    "Fortuna812",
                    &format!("Preview {i}"),
                    "Pop",
                    &["hyperpop"],
                    25_000,
                    2_000,
                );
                t.playability = Playability::Preview;
                t
            })
            .collect();
        let preview_picks = rank_autopilot_candidates_with(
            &[primary_previews, worthy_guests[..10].to_vec()],
            &RankAutopilotOptions {
                recent_ids: [seed.id].into_iter().collect(),
                tail_artists: vec!["fortuna812".to_string()],
                seed_tracks: vec![seed],
                station_artist_key: Some("fortuna812".to_string()),
                prefer_full_playable: true,
                temperature: Some(0.0),
                limit: 6,
                ..Default::default()
            },
            primary_artist_key,
            make_lcg(123),
        );
        let primary_preview_count = preview_picks
            .iter()
            .filter(|t| is_artist_match(t, Some("fortuna812"), None))
            .count();
        assert_eq!(primary_preview_count, 4);
    }
}
