//! Text repair, normalization, version-word detection, and query generation.

use std::collections::HashSet;
use std::sync::LazyLock;

use aho_corasick::AhoCorasick;
use regex::Regex;
use unicode_normalization::UnicodeNormalization;

use crate::Candidate;

/// Code page 850 (old Windows console), upper half (0x80..=0xFF).
/// UTF-8 bytes displayed in CP850 look like `"ðƒð╗ð░"`.
const CP850_80: [u32; 128] = [
    0x00C7, 0x00FC, 0x00E9, 0x00E2, 0x00E4, 0x00E0, 0x00E5, 0x00E7, 0x00EA, 0x00EB, 0x00E8, 0x00EF,
    0x00EE, 0x00EC, 0x00C4, 0x00C5, 0x00C9, 0x00E6, 0x00C6, 0x00F4, 0x00F6, 0x00F2, 0x00FB, 0x00F9,
    0x00FF, 0x00D6, 0x00DC, 0x00F8, 0x00A3, 0x00D8, 0x00D7, 0x0192, 0x00E1, 0x00ED, 0x00F3, 0x00FA,
    0x00F1, 0x00D1, 0x00AA, 0x00BA, 0x00BF, 0x00AE, 0x00AC, 0x00BD, 0x00BC, 0x00A1, 0x00AB, 0x00BB,
    0x2591, 0x2592, 0x2593, 0x2502, 0x2524, 0x00C1, 0x00C2, 0x00C0, 0x00A9, 0x2563, 0x2551, 0x2557,
    0x255D, 0x00A2, 0x00A5, 0x2510, 0x2514, 0x2534, 0x252C, 0x251C, 0x2500, 0x253C, 0x00E3, 0x00C3,
    0x255A, 0x2554, 0x2569, 0x2566, 0x2560, 0x2550, 0x256C, 0x00A4, 0x00F0, 0x00D0, 0x00CA, 0x00CB,
    0x00C8, 0x0131, 0x00CD, 0x00CE, 0x00CF, 0x2518, 0x250C, 0x2588, 0x2584, 0x00A6, 0x00CC, 0x2580,
    0x00D3, 0x00DF, 0x00D4, 0x00D2, 0x00F5, 0x00D5, 0x00B5, 0x00FE, 0x00DE, 0x00DA, 0x00DB, 0x00D9,
    0x00FD, 0x00DD, 0x00AF, 0x00B4, 0x00AD, 0x00B1, 0x2017, 0x00BE, 0x00B6, 0x00A7, 0x00F7, 0x00B8,
    0x00B0, 0x00A8, 0x00B7, 0x00B9, 0x00B3, 0x00B2, 0x25A0, 0x00A0,
];

/// Windows-1252 bytes 0x80..=0x9F (0xA0..=0xFF match Latin-1 code points).
/// UTF-8 bytes displayed in CP1252 look like `"ÐŸÐ»Ð°"`.
const CP1252_80: [u32; 32] = [
    0x20AC, 0x0081, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021, 0x02C6, 0x2030, 0x0160, 0x2039,
    0x0152, 0x008D, 0x017D, 0x008F, 0x0090, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022, 0x2013, 0x2014,
    0x02DC, 0x2122, 0x0161, 0x203A, 0x0153, 0x009D, 0x017E, 0x0178,
];

/// Version words that indicate a different recording (slowed, remix, instrumental, cover, etc.).
const VERSION_WORDS: &[&str] = &[
    "slowed",
    "slow",
    "sped",
    "speed up",
    "sped up",
    "spedup",
    "nightcore",
    "daycore",
    "reverb",
    "remix",
    "rmx",
    "flip",
    "bootleg",
    "cover",
    "covers",
    "instrumental",
    "inst",
    "karaoke",
    "acapella",
    "a capella",
    "8d",
    "bass boosted",
    "bassboosted",
    "boosted",
    "bassboost",
    "boost",
    "live",
    "extended",
    "edit",
    "mashup",
    "loop",
    "looped",
    "hour",
    "1 hour",
    "phonk",
    "lofi",
    "lo-fi",
    "piano",
    "orchestral",
    "chopped",
    "screwed",
    "mix",
    "version",
    "demo",
    "snippet",
    "leak",
    "intro",
    "preview",
    "screw",
    "parody",
    "tribute",
    "tiny desk",
    "concert",
    "session",
    "sessions",
    "unplugged",
    "acoustic",
    "metalcore",
    "hardcore",
    "metal",
    "rock version",
    "minecraft",
    "8 bit",
    "8bit",
    "chiptune",
    "ai",
    "ai cover",
    "meme",
    "reaction",
    "tutorial",
    "type beat",
    "beat",
    "remake",
    "remade",
    "reprod",
    "recreation",
    "recreated",
    "pitched",
    "stacked",
    "gym",
    "workout",
    "motivation",
    "на русском",
    "кавер",
    "перевод",
    "ремикс",
    "ремейк",
    "пародия",
    "минус",
    "караоке",
    "замедленная",
    "замедленный",
    "ускоренная",
    "ускоренный",
    "speed",
    "instumental",
    "instrumentals",
    "instrumetal",
    "slowedreverb",
    "dub",
    "dubedit",
    "dubmix",
    "minus",
    "backing",
    "orchestra",
    "rework",
    "reworked",
    "blend",
    "refunk",
    "soundalike",
    "reinterpretation",
    "orig",
    "vs",
    "v",
    "versus",
];

/// Words an upload's title may add without being another version.
const FILLER: &[&str] = &[
    "official",
    "audio",
    "video",
    "music",
    "lyrics",
    "lyric",
    "hq",
    "hd",
    "full",
    "song",
    "by",
    "with",
    "and",
    "the",
    "original",
    "mp3",
    "m4a",
    "wav",
    "x",
    "feat",
    "ft",
    "prod",
    "new",
    "single",
    "album",
    "track",
    "high",
    "quality",
    "explicit",
    "clean",
    "unreleased",
    "kbps",
    "128k",
    "320k",
];

static PRIMARY_ARTIST_SPLIT: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r"(?i)\s*(?:,|&|;|/|\bx\b|\bfeat\.?|\bft\.?|\bfeaturing\b|\band\b)\s*").ok()
});

static BRACKET_NOISE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r"[(\[{]\s*(?:official(?: music)? (?:audio|video)|audio|lyrics?(?: video)?|explicit|clean|hq|hd|free download|out now)\s*[)\]}]",
    )
    .ok()
});

static FEAT_NOISE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"\b(?:feat|ft|featuring|prod|prod by)\b\.?[^()\[\]]*").ok());

static NON_ALNUM: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"[^\p{L}\p{N}]+").ok());

static WS_RUN: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"\s+").ok());

static ORIGINAL_MIX: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"\boriginal mix\b").ok());

static PROD_WORD: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"\bprod\b").ok());

static BOUNDARY_LETTER: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"[\p{Latin}\p{Cyrillic}\p{N}]").ok());

static VERSION_AC: LazyLock<Option<AhoCorasick>> =
    LazyLock::new(|| AhoCorasick::new(VERSION_WORDS).ok());

fn has_mojibake_marker(s: &str) -> bool {
    let mut prev: Option<char> = None;
    for ch in s.chars() {
        if ('\u{0080}'..='\u{2600}').contains(&ch)
            && matches!(prev, Some('Ð' | 'Ñ' | 'Ã' | 'Â' | 'ð'))
        {
            return true;
        }
        prev = Some(ch);
    }
    false
}

fn decode_single_byte(s: &str, map_upper: impl Fn(char) -> Option<u8>) -> Option<String> {
    let mut out = Vec::with_capacity(s.len());
    for ch in s.chars() {
        let code = ch as u32;
        if code < 0x80 {
            out.push(code as u8);
        } else {
            out.push(map_upper(ch)?);
        }
    }
    String::from_utf8(out).ok()
}

fn cp850_byte(ch: char) -> Option<u8> {
    let code = ch as u32;
    CP850_80
        .iter()
        .position(|&entry| entry == code)
        .map(|idx| 0x80 + idx as u8)
}

fn cp1252_byte(ch: char) -> Option<u8> {
    let code = ch as u32;
    if let Some(idx) = CP1252_80.iter().position(|&entry| entry == code) {
        return Some(0x80 + idx as u8);
    }
    if (0xA0..=0xFF).contains(&code) {
        return Some(code as u8);
    }
    None
}

/// Repairs text whose UTF-8 bytes were mistakenly decoded as CP850 or Windows-1252.
///
/// Strings that do not contain a mojibake prefix or do not decode as valid UTF-8
/// are returned unchanged.
pub fn repair_mojibake(s: &str) -> String {
    if !has_mojibake_marker(s) {
        return s.to_owned();
    }
    if let Some(decoded) = decode_single_byte(s, cp850_byte) {
        return decoded;
    }
    if let Some(decoded) = decode_single_byte(s, cp1252_byte) {
        return decoded;
    }
    s.to_owned()
}

/// Extracts the main credited artist from a collaboration credit string.
///
/// For example, `"Drake, Don Toliver"` yields `"Drake"` and `"A x B feat. C"` yields `"A"`.
pub fn primary_artist(artist: &str) -> String {
    let Some(re) = PRIMARY_ARTIST_SPLIT.as_ref() else {
        return artist.trim().to_owned();
    };
    re.split(artist)
        .next()
        .map(|part| part.trim().to_owned())
        .unwrap_or_else(|| artist.to_owned())
}

pub(crate) fn plain(s: &str) -> String {
    repair_mojibake(s)
        .to_lowercase()
        .nfkd()
        .filter(|&ch| {
            !('\u{0300}'..='\u{036F}').contains(&ch) && !matches!(ch, '\'' | '’' | '‘' | '`' | '´')
        })
        .collect()
}

pub(crate) fn replace_non_alnum(s: &str) -> String {
    if let Some(re) = NON_ALNUM.as_ref() {
        re.replace_all(s, " ").into_owned()
    } else {
        s.chars()
            .map(|ch| if ch.is_alphanumeric() { ch } else { ' ' })
            .collect()
    }
}

fn collapse_ws(s: &str) -> String {
    if let Some(re) = WS_RUN.as_ref() {
        re.replace_all(s, " ").trim().to_owned()
    } else {
        s.split_whitespace().collect::<Vec<_>>().join(" ")
    }
}

/// Normalizes a title or artist for comparison.
///
/// Repairs mojibake, lowercases, strips combining marks and apostrophes, drops bracketed
/// release noise (`(Official Audio)`, `[Explicit]`, …) and featurings/producer credits,
/// replaces punctuation with spaces, and collapses whitespace.
pub fn normalize(s: &str) -> String {
    let mut out = plain(s);
    if let Some(re) = BRACKET_NOISE.as_ref() {
        out = re.replace_all(&out, " ").into_owned();
    }
    if let Some(re) = FEAT_NOISE.as_ref() {
        out = re.replace_all(&out, " ").into_owned();
    }
    let out = replace_non_alnum(&out);
    collapse_ws(&out)
}

pub(crate) fn word_set(s: &str) -> HashSet<String> {
    normalize(s)
        .split(' ')
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect()
}

fn is_boundary_letter(ch: char) -> bool {
    let Some(re) = BOUNDARY_LETTER.as_ref() else {
        return ch.is_alphanumeric();
    };
    let mut buf = [0u8; 4];
    re.is_match(ch.encode_utf8(&mut buf))
}

/// Finds version words present as whole Latin/Cyrillic/numeric tokens in `s`.
///
/// Featurings and producer credits are kept so phrases like
/// `"Rockstar ft Roddy Ricch Instrumental"` still report `"instrumental"`.
/// `"Original Mix"` is stripped because it denotes the original version.
pub fn version_marks(s: &str) -> HashSet<String> {
    let mut text = plain(s);
    if let Some(re) = ORIGINAL_MIX.as_ref() {
        text = re.replace_all(&text, " ").into_owned();
    }
    let text = replace_non_alnum(&text);
    let text = text.trim();

    let mut found = HashSet::new();
    let Some(ac) = VERSION_AC.as_ref() else {
        return found;
    };

    for m in ac.find_overlapping_iter(text) {
        let prev = text
            .get(..m.start())
            .and_then(|before| before.chars().next_back());
        let next = text.get(m.end()..).and_then(|after| after.chars().next());
        let left_ok = !prev.is_some_and(is_boundary_letter);
        let right_ok = !next.is_some_and(is_boundary_letter);
        if !left_ok || !right_ok {
            continue;
        }
        if let Some(&word) = VERSION_WORDS.get(m.pattern().as_usize()) {
            found.insert(word.to_owned());
        }
    }
    found
}

/// Share of normalized words from `a` that also appear in `b` (`0.0..=1.0`).
pub fn title_overlap(a: &str, b: &str) -> f64 {
    let wa = word_set(a);
    if wa.is_empty() {
        return 0.0;
    }
    let wb = word_set(b);
    let hit = wa.iter().filter(|w| wb.contains(*w)).count();
    hit as f64 / wa.len() as f64
}

/// Reports whether the main artist appears in the candidate's title and/or uploader name.
pub(crate) fn artist_presence(want_artist: &str, c: &Candidate) -> (bool, bool) {
    let main = normalize(&primary_artist(want_artist));
    let artist_words: Vec<&str> = main.split(' ').filter(|w| !w.is_empty()).collect();
    let title_words = word_set(&c.title);
    let in_title =
        !artist_words.is_empty() && artist_words.iter().all(|w| title_words.contains(*w));
    let is_by_artist = main.chars().count() >= 2 && normalize(&c.uploader).contains(&main);
    (in_title, is_by_artist)
}

/// Returns `true` when the candidate's uploader name contains the main credited artist.
pub fn by_artist(c: &Candidate, artist: &str) -> bool {
    artist_presence(artist, c).1
}

/// Normalized words in `got_title` that do not appear in `want_title`, `want_artist`, or filler words.
///
/// The returned list is sorted for deterministic output.
pub fn extra_words(want_title: &str, want_artist: &str, got_title: &str) -> Vec<String> {
    let mut known = word_set(want_title);
    known.extend(word_set(want_artist));
    known.extend(FILLER.iter().map(|&w| w.to_owned()));
    let mut extras: Vec<String> = word_set(got_title)
        .into_iter()
        .filter(|w| !known.contains(w))
        .collect();
    extras.sort();
    extras
}

/// Extra-word count including the candidate's uploader name (matching `match.ts` strictly).
pub(crate) fn extra_word_count_with_uploader(
    want_title: &str,
    want_artist: &str,
    c: &Candidate,
) -> usize {
    let mut known = word_set(want_title);
    known.extend(word_set(want_artist));
    known.extend(word_set(&c.uploader));
    known.extend(FILLER.iter().map(|&w| w.to_owned()));
    word_set(&c.title)
        .into_iter()
        .filter(|w| !known.contains(w))
        .count()
}

/// Returns `true` when the candidate title/uploader contains no new version words beyond the original.
pub(crate) fn same_version(want_title: &str, want_artist: &str, c: &Candidate) -> bool {
    let before = version_marks(&format!("{want_title} {want_artist}"));
    let after = version_marks(&format!("{} {}", c.title, c.uploader));
    after.is_subset(&before)
}

/// Returns `true` when `c.title` credits the uploader as producer while they are not the artist.
pub(crate) fn is_uploader_prod_remake(c: &Candidate, is_by_artist: bool) -> bool {
    if is_by_artist {
        return false;
    }
    let uploader = normalize(&c.uploader);
    if uploader.chars().count() < 3 {
        return false;
    }
    let title_lower = c.title.to_lowercase();
    let Some(re) = PROD_WORD.as_ref() else {
        return false;
    };
    let Some(m) = re.find(&title_lower) else {
        return false;
    };
    let Some(tail) = title_lower.get(m.start()..) else {
        return false;
    };
    replace_non_alnum(tail).contains(&uploader)
}

/// Builds deduplicated search queries from most to least specific.
///
/// Order: all credited artists + title, main artist + title, title keeping featurings/producer
/// credits (with bracketed release noise removed), then the normalized bare title.
pub fn search_queries(title: &str, artist: &str) -> Vec<String> {
    let norm_title = normalize(title);
    let mut as_written = plain(title);
    if let Some(re) = BRACKET_NOISE.as_ref() {
        as_written = re.replace_all(&as_written, " ").into_owned();
    }
    let as_written = collapse_ws(&replace_non_alnum(&as_written));

    let with_artist = |a: String| -> String {
        if a.is_empty() || norm_title.contains(&a) {
            norm_title.clone()
        } else {
            format!("{a} {norm_title}")
        }
    };

    let candidates = [
        with_artist(normalize(artist)),
        with_artist(normalize(&primary_artist(artist))),
        as_written,
        norm_title,
    ];

    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for q in candidates {
        if q.chars().count() > 1 && seen.insert(q.clone()) {
            out.push(q);
        }
    }
    out
}
