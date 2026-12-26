//! Pure parser turning pasted links and track lines into structured [`Source`] entries.
//!
//! Ports `src/main/import/parse.ts` 1:1.

use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use url::Url;

/// Parsed import request extracted from a line of pasted text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Source {
    /// Yandex Music user playlist (`/users/<owner>/playlists/<id>` or `/users/<owner>/tracks`).
    YandexPlaylist {
        /// Account login or username.
        owner: String,
        /// Numeric playlist ID (`"3"` for likes).
        id: String,
    },
    /// Yandex Music shared playlist UUID (`/playlists/<uuid>`).
    YandexShared {
        /// Lowercased share UUID (including optional `lk.` / `ar.` prefix).
        uuid: String,
    },
    /// Yandex Music album (`/album/<id>`).
    YandexAlbum {
        /// Numeric album ID.
        id: String,
    },
    /// Yandex Music track (`/album/<album>/track/<id>` or `/track/<id>`).
    YandexTrack {
        /// Numeric track ID.
        id: String,
    },
    /// Spotify playlist (`open.spotify.com/playlist/<id>` or `spotify:playlist:<id>`).
    SpotifyPlaylist {
        /// 22-character Spotify ID.
        id: String,
    },
    /// Spotify album.
    SpotifyAlbum {
        /// 22-character Spotify ID.
        id: String,
    },
    /// Spotify track.
    SpotifyTrack {
        /// 22-character Spotify ID.
        id: String,
    },
    /// Short `spotify.link/...` redirect link.
    SpotifyShort {
        /// Raw short URL.
        url: String,
    },
    /// YouTube / YouTube Music playlist ID (`PL...`, `OLAK5uy_...`, `RDCLAK5uy_...`).
    YoutubePlaylist {
        /// Playlist identifier.
        id: String,
    },
    /// YouTube Music album browse ID (`MPREb_...`).
    YoutubeAlbum {
        /// Album browse identifier.
        id: String,
    },
    /// Single YouTube video ID (11 characters).
    YoutubeTrack {
        /// Video identifier.
        id: String,
    },
    /// VK playlist, album, or user audio page requiring an authenticated browser view.
    VkList {
        /// Canonical VK URL.
        url: String,
        /// Deduplication key (`"<owner>_<id>"` or `"audios<owner>"`).
        key: String,
    },
    /// Plain-text track line (`"Artist — Title"` with optional numbering and duration).
    Line {
        /// Parsed artist string (empty when no separator dash was present).
        artist: String,
        /// Parsed track title.
        title: String,
        /// Parsed duration in milliseconds, when present at the end of the line.
        duration_ms: Option<u64>,
    },
}

/// Cleaned title and artist extracted from a YouTube (Music) video entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct YoutubeTitle {
    /// Cleaned track title.
    pub title: String,
    /// Cleaned artist name.
    pub artist: String,
}

static YANDEX_RE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r"(?i)^https?://(?:www\.)?music\.yandex\.(?:ru|com|by|kz|uz|ua)(/[^\s?#]*)").ok()
});
static YANDEX_USER_PL_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^/users/([^/]+)/playlists/(\d+)").ok());
static YANDEX_USER_TRACKS_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^/users/([^/]+)/tracks/?$").ok());
static YANDEX_SHARED_RE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r"(?i)^/playlists/((?:lk\.|ar\.)?[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})",
    )
    .ok()
});
static YANDEX_ALBUM_TRACK_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^/album/\d+/track/(\d+)").ok());
static YANDEX_TRACK_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^/track/(\d+)").ok());
static YANDEX_ALBUM_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^/album/(\d+)").ok());

static SPOTIFY_RE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r"(?i)^https?://open\.spotify\.com/(?:intl-[a-z-]+/)?(?:embed/)?(playlist|album|track)/([A-Za-z0-9]{22})",
    )
    .ok()
});
static SPOTIFY_URI_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?i)^spotify:(playlist|album|track):([A-Za-z0-9]{22})$").ok());
static SPOTIFY_SHORT_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?i)^https?://spotify\.link/[A-Za-z0-9]+$").ok());

static YOUTUBE_RE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r"(?i)^https?://(?:(?:www|m|music)\.)?(?:youtube\.com|youtu\.be)/").ok()
});
static VIDEO_ID_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_-]{11}$").ok());
static LIST_ID_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_-]{2,64}$").ok());
static YT_SHORTS_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^/(?:shorts|embed|live)/([^/]+)").ok());
static YT_ALBUM_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^/browse/(MPREb_[A-Za-z0-9_-]+)").ok());

static VK_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?i)^https?://(?:(?:m|www)\.)?vk\.(?:com|ru)/").ok());
static VK_HASH_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?i)^[0-9a-f]{6,40}$").ok());
static VK_Z_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?i)^audio_playlist(-?\d+)_(\d+)(?:/([0-9a-f]+))?").ok());
static VK_MUSIC_PATH_RE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r"(?i)^/music/(playlist|album)/(-?\d+)_(\d+)(?:_([0-9a-f]+))?/?$").ok()
});
static VK_AUDIO_PL_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?i)^/audio_playlist(-?\d+)_(\d+)(?:_([0-9a-f]+))?/?$").ok());
static VK_AUDIOS_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^/audios(-?\d+)/?$").ok());

static HTTP_PREFIX_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?i)^https?://").ok());
static WS_RE: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"\s+").ok());
static NUM_DOT_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^\d{1,4}\s*[.)]\s+").ok());
static NUM_DASH_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^\d{1,4}\s+[-–—]\s+").ok());
static TRAILING_LEN_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"\s+\(?(\d{1,2}):([0-5]\d)\)?$").ok());
static DASH_SPACED_RE: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"\s+[-–—]\s+").ok());
static DASH_LONG_RE: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"[–—]").ok());
static EDGE_QUOTES_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r#"^["«“]|["»”]$"#).ok());

static SAME_SONG_RE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r"(?i)remaster|^(radio|single|album|clean|explicit|original|mono|stereo)( (edit|version|mix))?$|^(from|из) |саундтрек|soundtrack|^\d{4}( version)?$",
    )
    .ok()
});
static OTHER_VERSION_RE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(remix|rmx|mix|live|acoustic|instrumental|slowed|sped up|speed up|nightcore|bootleg|flip|cover|demo|unplugged|orchestral|piano|edit|extended|version)\b|ремикс|кавер|акустик",
    )
    .ok()
});

static VIDEO_WORDS_RE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r"(?i)^(?:official\s+)?(?:(?:hd|hq|4k)\s+)?(?:music\s+|lyrics?\s+|hd\s+)?(?:video|audio|visuali[sz]er|clip|lyrics?)(?:\s+(?:hd|hq|4k))?$|^(?:hd|hq|4k|mv|m/v|official|lyrics?|audio only)$|^(?:премьера|клип|официальный клип|official video премьера).*$",
    )
    .ok()
});
static BRACKETED_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"\s*[(\[【]([^)\]】]*)[)\]】]").ok());
static TRAILING_YEAR_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"[,\s]*(?:19|20)\d{2}$").ok());
static PIPE_TAIL_RE: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"\s+[|｜].*$").ok());
static TRAILING_VIDEO_TAG_RE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r"(?i)\s+(?:official\s+(?:music\s+)?video|official\s+audio|lyric\s+video)$").ok()
});
static CHANNEL_TOPIC_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?i)\s*-\s*Topic$").ok());
static CHANNEL_OFFICIAL_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?i)\s+official(?:\s+channel)?$").ok());
static NON_ALNUM_RE: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"[^\p{L}\p{N}]+").ok());

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (hi, lo) {
                out.push(((h << 4) | l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| input.to_owned())
}

fn query_param(url: &Url, name: &str) -> Option<String> {
    url.query_pairs()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.into_owned())
}

fn youtube_source(word: &str) -> Option<Source> {
    let url = Url::parse(word).ok()?;
    let list = query_param(&url, "list");
    let path = url.path();
    let host = url.host_str().unwrap_or_default();
    let video = if host.ends_with("youtu.be") {
        path.trim_start_matches('/')
            .split('/')
            .next()
            .unwrap_or_default()
            .to_owned()
    } else if path == "/watch" {
        query_param(&url, "v").unwrap_or_default()
    } else {
        YT_SHORTS_RE
            .as_ref()
            .and_then(|re| re.captures(path))
            .and_then(|c| c.get(1))
            .map(|m| m.as_str().to_owned())
            .unwrap_or_default()
    };

    if let Some(album) = YT_ALBUM_RE
        .as_ref()
        .and_then(|re| re.captures(path))
        .and_then(|c| c.get(1))
    {
        return Some(Source::YoutubeAlbum {
            id: album.as_str().to_owned(),
        });
    }
    if let Some(list_id) = list {
        let valid = LIST_ID_RE.as_ref().is_some_and(|re| re.is_match(&list_id));
        if valid && (!list_id.starts_with("RD") || list_id.starts_with("RDCLAK5uy_")) {
            return Some(Source::YoutubePlaylist { id: list_id });
        }
    }
    if VIDEO_ID_RE.as_ref().is_some_and(|re| re.is_match(&video)) {
        return Some(Source::YoutubeTrack { id: video });
    }
    None
}

fn vk_source(word: &str) -> Option<Source> {
    let url = Url::parse(word).ok()?;
    let access_hash = query_param(&url, "access_hash");
    let make_list = |kind: &str, owner: &str, id: &str, hash: Option<&str>| -> Source {
        let chosen = hash
            .filter(|h| VK_HASH_RE.as_ref().is_some_and(|re| re.is_match(h)))
            .or(access_hash.as_deref());
        let suffix = chosen.map(|h| format!("_{h}")).unwrap_or_default();
        Source::VkList {
            url: format!("https://vk.com/music/{kind}/{owner}_{id}{suffix}"),
            key: format!("{owner}_{id}"),
        }
    };

    let z = query_param(&url, "z")
        .or_else(|| query_param(&url, "w"))
        .unwrap_or_default();
    if let Some(caps) = VK_Z_RE.as_ref().and_then(|re| re.captures(&z)) {
        if let (Some(owner), Some(id)) = (caps.get(1), caps.get(2)) {
            return Some(make_list(
                "playlist",
                owner.as_str(),
                id.as_str(),
                caps.get(3).map(|m| m.as_str()),
            ));
        }
    }
    let path = url.path();
    if let Some(caps) = VK_MUSIC_PATH_RE.as_ref().and_then(|re| re.captures(path)) {
        if let (Some(kind), Some(owner), Some(id)) = (caps.get(1), caps.get(2), caps.get(3)) {
            return Some(make_list(
                &kind.as_str().to_ascii_lowercase(),
                owner.as_str(),
                id.as_str(),
                caps.get(4).map(|m| m.as_str()),
            ));
        }
    }
    if let Some(caps) = VK_AUDIO_PL_RE.as_ref().and_then(|re| re.captures(path)) {
        if let (Some(owner), Some(id)) = (caps.get(1), caps.get(2)) {
            return Some(make_list(
                "playlist",
                owner.as_str(),
                id.as_str(),
                caps.get(3).map(|m| m.as_str()),
            ));
        }
    }
    if let Some(caps) = VK_AUDIOS_RE.as_ref().and_then(|re| re.captures(path)) {
        if let Some(owner) = caps.get(1) {
            let id = owner.as_str();
            return Some(Source::VkList {
                url: format!("https://vk.com/audios{id}?section=all"),
                key: format!("audios{id}"),
            });
        }
    }
    None
}

fn yandex_source(path: &str) -> Option<Source> {
    if let Some(caps) = YANDEX_USER_PL_RE.as_ref().and_then(|re| re.captures(path)) {
        if let (Some(owner), Some(id)) = (caps.get(1), caps.get(2)) {
            return Some(Source::YandexPlaylist {
                owner: percent_decode(owner.as_str()),
                id: id.as_str().to_owned(),
            });
        }
    }
    if let Some(caps) = YANDEX_USER_TRACKS_RE
        .as_ref()
        .and_then(|re| re.captures(path))
    {
        if let Some(owner) = caps.get(1) {
            return Some(Source::YandexPlaylist {
                owner: percent_decode(owner.as_str()),
                id: "3".to_owned(),
            });
        }
    }
    if let Some(caps) = YANDEX_SHARED_RE.as_ref().and_then(|re| re.captures(path)) {
        if let Some(uuid) = caps.get(1) {
            return Some(Source::YandexShared {
                uuid: uuid.as_str().to_ascii_lowercase(),
            });
        }
    }
    if let Some(caps) = YANDEX_ALBUM_TRACK_RE
        .as_ref()
        .and_then(|re| re.captures(path))
    {
        if let Some(id) = caps.get(1) {
            return Some(Source::YandexTrack {
                id: id.as_str().to_owned(),
            });
        }
    }
    if let Some(caps) = YANDEX_TRACK_RE.as_ref().and_then(|re| re.captures(path)) {
        if let Some(id) = caps.get(1) {
            return Some(Source::YandexTrack {
                id: id.as_str().to_owned(),
            });
        }
    }
    if let Some(caps) = YANDEX_ALBUM_RE.as_ref().and_then(|re| re.captures(path)) {
        if let Some(id) = caps.get(1) {
            return Some(Source::YandexAlbum {
                id: id.as_str().to_owned(),
            });
        }
    }
    None
}

fn link_source(word: &str) -> Option<Source> {
    if let Some(caps) = YANDEX_RE.as_ref().and_then(|re| re.captures(word)) {
        if let Some(path) = caps.get(1) {
            return yandex_source(path.as_str());
        }
    }
    let sp_caps = SPOTIFY_RE
        .as_ref()
        .and_then(|re| re.captures(word))
        .or_else(|| SPOTIFY_URI_RE.as_ref().and_then(|re| re.captures(word)));
    if let Some(caps) = sp_caps {
        if let (Some(kind), Some(id)) = (caps.get(1), caps.get(2)) {
            let id_owned = id.as_str().to_owned();
            return Some(match kind.as_str().to_ascii_lowercase().as_str() {
                "playlist" => Source::SpotifyPlaylist { id: id_owned },
                "album" => Source::SpotifyAlbum { id: id_owned },
                _ => Source::SpotifyTrack { id: id_owned },
            });
        }
    }
    if SPOTIFY_SHORT_RE
        .as_ref()
        .is_some_and(|re| re.is_match(word))
    {
        return Some(Source::SpotifyShort {
            url: word.to_owned(),
        });
    }
    if YOUTUBE_RE.as_ref().is_some_and(|re| re.is_match(word)) {
        return youtube_source(word);
    }
    if VK_RE.as_ref().is_some_and(|re| re.is_match(word)) {
        return vk_source(word);
    }
    None
}

fn collapse_ws(s: &str) -> String {
    if let Some(re) = WS_RE.as_ref() {
        re.replace_all(s, " ").trim().to_owned()
    } else {
        s.split_whitespace().collect::<Vec<_>>().join(" ")
    }
}

fn strip_edge_quotes(s: &str) -> String {
    if let Some(re) = EDGE_QUOTES_RE.as_ref() {
        return re.replace_all(s, "").trim().to_owned();
    }
    s.trim().to_owned()
}

/// Parses a single line of text (`"Artist — Title"`, optional numbering and trailing `"3:45"`).
///
/// Returns `None` for blank lines.
#[must_use]
pub fn line_source(raw: &str) -> Option<Source> {
    let mut line = collapse_ws(raw);
    if let Some(re) = NUM_DOT_RE.as_ref() {
        line = re.replace(&line, "").into_owned();
    }
    if let Some(re) = NUM_DASH_RE.as_ref() {
        line = re.replace(&line, "").into_owned();
    }
    let mut duration_ms = None;
    if let Some(caps) = TRAILING_LEN_RE.as_ref().and_then(|re| re.captures(&line)) {
        if let (Some(whole), Some(min_m), Some(sec_m)) = (caps.get(0), caps.get(1), caps.get(2)) {
            if let (Ok(min), Ok(sec)) =
                (min_m.as_str().parse::<u64>(), sec_m.as_str().parse::<u64>())
            {
                duration_ms = Some((min * 60 + sec) * 1000);
                line = line[..whole.start()].trim().to_owned();
            }
        }
    }

    let sep = DASH_SPACED_RE
        .as_ref()
        .and_then(|re| re.find(&line))
        .or_else(|| DASH_LONG_RE.as_ref().and_then(|re| re.find(&line)));
    let (artist, title_raw) = match sep {
        Some(m) if m.start() > 0 => (
            line[..m.start()].trim().to_owned(),
            line[m.end()..].trim().to_owned(),
        ),
        _ => (String::new(), line),
    };
    let title = strip_edge_quotes(&title_raw);
    if title.is_empty() {
        return None;
    }
    Some(Source::Line {
        artist,
        title,
        duration_ms,
    })
}

/// Parses every recognized link and plain-text track line in `text`, up to `limit` items.
///
/// Lines containing recognized links emit only those links; lines containing unrecognized
/// `http(s)://` URLs are skipped so URLs are never mistaken for track titles.
#[must_use]
pub fn parse_import_input(text: &str, limit: usize) -> Vec<Source> {
    let mut out = Vec::new();
    for raw_line in text.split('\n') {
        if out.len() >= limit {
            break;
        }
        let line = raw_line.trim_end_matches('\r');
        let words: Vec<&str> = line.split_whitespace().collect();
        let links: Vec<Source> = words.iter().filter_map(|w| link_source(w)).collect();
        if !links.is_empty() {
            out.extend(links);
        } else if !words
            .iter()
            .any(|w| HTTP_PREFIX_RE.as_ref().is_some_and(|re| re.is_match(w)))
        {
            if let Some(s) = line_source(line) {
                out.push(s);
            }
        }
    }
    out.truncate(limit);
    out
}

/// Reports whether a version string marks the same master recording (e.g. remaster, radio edit).
#[must_use]
pub fn is_same_song(v: &str) -> bool {
    SAME_SONG_RE
        .as_ref()
        .is_some_and(|re| re.is_match(v.trim()))
}

/// Reports whether a version string denotes a distinct recording (remix, live, cover, etc.).
#[must_use]
pub fn is_other_version(v: &str) -> bool {
    OTHER_VERSION_RE.as_ref().is_some_and(|re| re.is_match(v))
}

fn keep_version(v: &str) -> bool {
    !is_same_song(v) && is_other_version(v)
}

/// Appends Yandex's separate `version` label when it denotes a different recording.
#[must_use]
pub fn with_version(title: &str, version: Option<&str>) -> String {
    let Some(v) = version.map(str::trim).filter(|s| !s.is_empty()) else {
        return title.to_owned();
    };
    if keep_version(v) {
        format!("{title} ({v})")
    } else {
        title.to_owned()
    }
}

/// Normalizes Spotify titles that append a version after `" - "`.
#[must_use]
pub fn spotify_title(title: &str) -> String {
    let Some(at) = title.find(" - ") else {
        return title.to_owned();
    };
    if at == 0 {
        return title.to_owned();
    }
    let v = title[at + 3..].trim();
    if keep_version(v) {
        format!("{} ({v})", &title[..at])
    } else {
        title[..at].to_owned()
    }
}

fn channel_artist(name: &str) -> String {
    let mut out = name.to_owned();
    if let Some(re) = CHANNEL_TOPIC_RE.as_ref() {
        out = re.replace(&out, "").into_owned();
    }
    if let Some(stripped) = out.strip_suffix("VEVO") {
        out = stripped.to_owned();
    }
    if let Some(re) = CHANNEL_OFFICIAL_RE.as_ref() {
        out = re.replace(&out, "").into_owned();
    }
    out.trim().to_owned()
}

fn same_name(a: &str, b: &str) -> bool {
    let clean = |s: &str| {
        let lower = s.to_lowercase();
        if let Some(re) = NON_ALNUM_RE.as_ref() {
            re.replace_all(&lower, "").into_owned()
        } else {
            lower.chars().filter(|c| c.is_alphanumeric()).collect()
        }
    };
    clean(a) == clean(b)
}

/// Extracts a clean title and artist from a YouTube or YouTube Music video entry.
#[must_use]
pub fn youtube_title(name: &str, artist: &str, uploaded: bool) -> YoutubeTitle {
    let mut title = if let Some(re) = BRACKETED_RE.as_ref() {
        re.replace_all(name, |caps: &regex::Captures<'_>| {
            let whole = caps.get(0).map_or("", |m| m.as_str());
            let inside = caps.get(1).map_or("", |m| m.as_str());
            let stripped = if let Some(yr) = TRAILING_YEAR_RE.as_ref() {
                yr.replace(inside, "").into_owned()
            } else {
                inside.to_owned()
            };
            if VIDEO_WORDS_RE
                .as_ref()
                .is_some_and(|vw| vw.is_match(stripped.trim()))
            {
                String::new()
            } else {
                whole.to_owned()
            }
        })
        .into_owned()
    } else {
        name.to_owned()
    };
    if let Some(re) = PIPE_TAIL_RE.as_ref() {
        title = re.replace(&title, "").into_owned();
    }
    if let Some(re) = TRAILING_VIDEO_TAG_RE.as_ref() {
        title = re.replace(&title, "").into_owned();
    }
    title = collapse_ws(&title);

    let mut who = channel_artist(artist);
    if let Some(m) = DASH_SPACED_RE.as_ref().and_then(|re| re.find(&title)) {
        if m.start() > 0 {
            let left = title[..m.start()].trim().to_owned();
            let right = title[m.end()..].trim().to_owned();
            if uploaded || who.is_empty() || same_name(&left, &who) || same_name(&left, artist) {
                who = left;
                title = right;
            } else {
                title = spotify_title(&format!("{left} - {right}"));
            }
        }
    }
    let cleaned = strip_edge_quotes(&title);
    YoutubeTitle {
        title: if cleaned.is_empty() {
            name.trim().to_owned()
        } else {
            cleaned
        },
        artist: who,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn yandex_music_links() {
        assert_eq!(
            parse_import_input(
                "https://music.yandex.ru/users/label%40strela.in/playlists/1001?utm_source=share",
                1000
            ),
            vec![Source::YandexPlaylist {
                owner: "label@strela.in".to_owned(),
                id: "1001".to_owned(),
            }]
        );
        assert_eq!(
            parse_import_input(
                "https://music.yandex.com/playlists/lk.1C3D398F-4071-805e-8574-9e8d81e828a7",
                1000
            ),
            vec![Source::YandexShared {
                uuid: "lk.1c3d398f-4071-805e-8574-9e8d81e828a7".to_owned(),
            }]
        );
        assert_eq!(
            parse_import_input("https://music.yandex.ru/users/someone/tracks", 1000),
            vec![Source::YandexPlaylist {
                owner: "someone".to_owned(),
                id: "3".to_owned(),
            }]
        );
        assert_eq!(
            parse_import_input("https://music.yandex.ru/album/41191261", 1000),
            vec![Source::YandexAlbum {
                id: "41191261".to_owned(),
            }]
        );
        assert_eq!(
            parse_import_input(
                "https://music.yandex.ru/album/41191261/track/149352017",
                1000
            ),
            vec![Source::YandexTrack {
                id: "149352017".to_owned(),
            }]
        );
    }

    #[test]
    fn spotify_links() {
        let text = "https://open.spotify.com/track/2LlQb7Uoj1kKyGhlkBf9aC\nhttps://open.spotify.com/intl-de/track/569uHYIB0X324FZOBEhvit?si=abc\n\nspotify:track:2D7iDoCv55FL4ZaCF5y89f";
        let ids: Vec<String> = parse_import_input(text, 1000)
            .into_iter()
            .filter_map(|s| match s {
                Source::SpotifyTrack { id } => Some(id),
                _ => None,
            })
            .collect();
        assert_eq!(
            ids,
            vec![
                "2LlQb7Uoj1kKyGhlkBf9aC",
                "569uHYIB0X324FZOBEhvit",
                "2D7iDoCv55FL4ZaCF5y89f"
            ]
        );
        assert_eq!(
            parse_import_input(
                "https://open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M?si=1",
                1000
            ),
            vec![Source::SpotifyPlaylist {
                id: "37i9dQZF1DXcBWIGoYBM5M".to_owned(),
            }]
        );
        assert_eq!(
            parse_import_input(
                "https://open.spotify.com/embed/album/4aawyAB9vmqN3uQ7FjRGTy",
                1000
            ),
            vec![Source::SpotifyAlbum {
                id: "4aawyAB9vmqN3uQ7FjRGTy".to_owned(),
            }]
        );
    }

    #[test]
    fn youtube_and_youtube_music_links() {
        assert_eq!(
            parse_import_input(
                "https://music.youtube.com/playlist?list=PLdbojgN8BYotZSRY9NOKRZvvorLm0io6g&si=x",
                1000
            ),
            vec![Source::YoutubePlaylist {
                id: "PLdbojgN8BYotZSRY9NOKRZvvorLm0io6g".to_owned(),
            }]
        );
        assert_eq!(
            parse_import_input(
                "https://www.youtube.com/playlist?list=OLAK5uy_mz6eafmqdRHSaR4IwG0ll6J6rgv0_ZpGw",
                1000
            ),
            vec![Source::YoutubePlaylist {
                id: "OLAK5uy_mz6eafmqdRHSaR4IwG0ll6J6rgv0_ZpGw".to_owned(),
            }]
        );
        assert_eq!(
            parse_import_input(
                "https://music.youtube.com/watch?v=RY8J9mcju_0&list=PLdbojgN8BYotZSRY9NOKRZvvorLm0io6g",
                1000
            ),
            vec![Source::YoutubePlaylist {
                id: "PLdbojgN8BYotZSRY9NOKRZvvorLm0io6g".to_owned(),
            }]
        );
        assert_eq!(
            parse_import_input(
                "https://www.youtube.com/watch?v=RY8J9mcju_0&list=RDRY8J9mcju_0&start_radio=1",
                1000
            ),
            vec![Source::YoutubeTrack {
                id: "RY8J9mcju_0".to_owned(),
            }]
        );
        assert_eq!(
            parse_import_input(
                "https://music.youtube.com/playlist?list=RDCLAK5uy_lbKA6kzB_y_RXCwrDuwr9OC1kmQtsz-OY",
                1000
            ),
            vec![Source::YoutubePlaylist {
                id: "RDCLAK5uy_lbKA6kzB_y_RXCwrDuwr9OC1kmQtsz-OY".to_owned(),
            }]
        );
        assert_eq!(
            parse_import_input("https://music.youtube.com/browse/MPREb_7ltM34kr0mH", 1000),
            vec![Source::YoutubeAlbum {
                id: "MPREb_7ltM34kr0mH".to_owned(),
            }]
        );
        assert_eq!(
            parse_import_input(
                "https://youtu.be/dQw4w9WgXcQ?si=abc\nhttps://m.youtube.com/watch?v=fyo1zZ2vKuc",
                1000
            ),
            vec![
                Source::YoutubeTrack {
                    id: "dQw4w9WgXcQ".to_owned(),
                },
                Source::YoutubeTrack {
                    id: "fyo1zZ2vKuc".to_owned(),
                },
            ]
        );
        assert!(parse_import_input("https://www.youtube.com/@someone", 1000).is_empty());
    }

    #[test]
    fn vk_links() {
        let vk = |url: &str, key: &str| {
            vec![Source::VkList {
                url: url.to_owned(),
                key: key.to_owned(),
            }]
        };
        assert_eq!(
            parse_import_input("https://vk.com/music/playlist/629082899_5", 1000),
            vk("https://vk.com/music/playlist/629082899_5", "629082899_5")
        );
        assert_eq!(
            parse_import_input(
                "https://vk.ru/music/playlist/-147845620_2425_5e5b0c1a7f3d2b9c11",
                1000
            ),
            vk(
                "https://vk.com/music/playlist/-147845620_2425_5e5b0c1a7f3d2b9c11",
                "-147845620_2425"
            )
        );
        assert_eq!(
            parse_import_input(
                "https://m.vk.com/music/album/-2000123456_17123456_ab12cd34ef",
                1000
            ),
            vk(
                "https://vk.com/music/album/-2000123456_17123456_ab12cd34ef",
                "-2000123456_17123456"
            )
        );
        assert_eq!(
            parse_import_input("https://vk.com/audio_playlist-36018360_85409173", 1000),
            vk(
                "https://vk.com/music/playlist/-36018360_85409173",
                "-36018360_85409173"
            )
        );
        assert_eq!(
            parse_import_input(
                "https://vk.com/audios629082899?z=audio_playlist629082899_5%2Fa1b2c3d4e5",
                1000
            ),
            vk(
                "https://vk.com/music/playlist/629082899_5_a1b2c3d4e5",
                "629082899_5"
            )
        );
        assert_eq!(
            parse_import_input(
                "https://vk.com/music/playlist/629082899_5?access_hash=a1b2c3d4e5",
                1000
            ),
            vk(
                "https://vk.com/music/playlist/629082899_5_a1b2c3d4e5",
                "629082899_5"
            )
        );
        assert_eq!(
            parse_import_input("https://vk.com/audios629082899", 1000),
            vk(
                "https://vk.com/audios629082899?section=all",
                "audios629082899"
            )
        );
        assert!(
            parse_import_input(
                "https://vk.com/audio-2001141706_96141706\nhttps://vk.com/id1",
                1000
            )
            .is_empty()
        );
    }

    #[test]
    fn youtube_titles_cleaned() {
        assert_eq!(
            youtube_title("One More Time", "Daft Punk", false),
            YoutubeTitle {
                title: "One More Time".to_owned(),
                artist: "Daft Punk".to_owned(),
            }
        );
        assert_eq!(
            youtube_title(
                "Rick Astley - Never Gonna Give You Up (Official Music Video)",
                "Rick Astley",
                false
            ),
            YoutubeTitle {
                title: "Never Gonna Give You Up".to_owned(),
                artist: "Rick Astley".to_owned(),
            }
        );
        assert_eq!(
            youtube_title(
                "Кино - Группа крови [HD] | Лучшие песни",
                "Music Channel",
                true
            ),
            YoutubeTitle {
                title: "Группа крови".to_owned(),
                artist: "Кино".to_owned(),
            }
        );
        assert_eq!(
            youtube_title("Song Name (Lyrics)", "ArtistVEVO", false),
            YoutubeTitle {
                title: "Song Name".to_owned(),
                artist: "Artist".to_owned(),
            }
        );
        assert_eq!(
            youtube_title("Song", "Artist - Topic", false),
            YoutubeTitle {
                title: "Song".to_owned(),
                artist: "Artist".to_owned(),
            }
        );
        assert_eq!(
            youtube_title(
                "MORGENSHTERN - 12 (Official Video, 2022)",
                "MORGENSHTERN",
                false
            ),
            YoutubeTitle {
                title: "12".to_owned(),
                artist: "MORGENSHTERN".to_owned(),
            }
        );
        assert_eq!(
            youtube_title("Dive In - Lofi", "Less Gravity & Midsummer Dream", false),
            YoutubeTitle {
                title: "Dive In".to_owned(),
                artist: "Less Gravity & Midsummer Dream".to_owned(),
            }
        );
        assert_eq!(
            youtube_title("Strobe - Club Edit (Official Audio)", "deadmau5", false),
            YoutubeTitle {
                title: "Strobe (Club Edit)".to_owned(),
                artist: "deadmau5".to_owned(),
            }
        );
        assert_eq!(
            youtube_title("Track (feat. Someone) [Remix]", "DJ", false),
            YoutubeTitle {
                title: "Track (feat. Someone) [Remix]".to_owned(),
                artist: "DJ".to_owned(),
            }
        );
    }

    #[test]
    fn text_lines_parsed() {
        assert_eq!(
            line_source("Fleetwood Mac — Dreams"),
            Some(Source::Line {
                artist: "Fleetwood Mac".to_owned(),
                title: "Dreams".to_owned(),
                duration_ms: None,
            })
        );
        assert_eq!(
            line_source("12. Jay-Z - 99 Problems 3:54"),
            Some(Source::Line {
                artist: "Jay-Z".to_owned(),
                title: "99 Problems".to_owned(),
                duration_ms: Some(234_000),
            })
        );
        assert_eq!(
            line_source("Кино – Группа крови"),
            Some(Source::Line {
                artist: "Кино".to_owned(),
                title: "Группа крови".to_owned(),
                duration_ms: None,
            })
        );
        assert_eq!(
            line_source("Just a title"),
            Some(Source::Line {
                artist: String::new(),
                title: "Just a title".to_owned(),
                duration_ms: None,
            })
        );
        assert_eq!(line_source("   "), None);
        assert_eq!(
            parse_import_input("https://example.com/whatever\nA - B", 1000),
            vec![Source::Line {
                artist: "A".to_owned(),
                title: "B".to_owned(),
                duration_ms: None,
            }]
        );
    }

    #[test]
    fn versions_kept_when_they_change_the_song() {
        assert_eq!(spotify_title("Dreams - 2004 Remaster"), "Dreams");
        assert_eq!(
            spotify_title(
                "Ghostbusters - from the \"Ghostbusters\" Original Motion Picture Soundtrack"
            ),
            "Ghostbusters"
        );
        assert_eq!(spotify_title("Song - Radio Edit"), "Song");
        assert_eq!(
            spotify_title("Song - Live at Wembley"),
            "Song (Live at Wembley)"
        );
        assert_eq!(
            spotify_title("Song - Kaskade Remix"),
            "Song (Kaskade Remix)"
        );
        assert_eq!(
            with_version("Any Other Name", Some("из фильма «Красота по-американски»")),
            "Any Other Name"
        );
        assert_eq!(
            with_version("Siesta Del Sol", Some("Laid Back Summer Cut")),
            "Siesta Del Sol"
        );
        assert_eq!(
            with_version("Weed", Some("Laid Back Mix")),
            "Weed (Laid Back Mix)"
        );
        assert_eq!(
            with_version("Yesterday", Some("Remastered 2009")),
            "Yesterday"
        );
    }
}
