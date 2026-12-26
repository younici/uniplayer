//! Sync document codecs mirroring `src/main/sync/docs.ts`.
//!
//! Converts local library domains (`likes`, `playlists`, `lyrics`, `follows`, `secrets`,
//! `history`, `themes`, `settings`) to CRDT change documents and back while preserving unknown
//! future fields stored in `serde_json::Map`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use uniplayer_types::{
    HistoryPlaylistEntry, HistoryStationEntry, HistoryTrackEntry, ListeningHistory, Playability,
    Track, UserRef, is_local_track,
};

use crate::merge::{
    Doc, Entry, SCHEMA_V, Stamp, Want, apply_stamp, diff_map, is_live, is_tomb, order_of,
    place_order, reg_entry, spread,
};

/// All 16 hexadecimal shard suffixes used for own lyrics documents (`lyrics:0`..`lyrics:f`).
pub const LYRICS_SHARDS: [&str; 16] = [
    "0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "a", "b", "c", "d", "e", "f",
];

/// Largest integer safely representable in JavaScript (`2^53 - 1`).
const MAX_SAFE_INT: u64 = 9_007_199_254_740_991;

/// Creates an empty document header for `(kind, name)`.
#[must_use]
pub fn empty_doc(kind: &str, name: &str) -> Doc {
    let mut d = Doc::new();
    d.insert("v".to_string(), Value::from(SCHEMA_V));
    d.insert("kind".to_string(), Value::String(kind.to_string()));
    d.insert("name".to_string(), Value::String(name.to_string()));
    d.insert("rev".to_string(), Value::from(0));
    d.insert("by".to_string(), Value::String(String::new()));
    d
}

fn doc_map<'a>(doc: Option<&'a Doc>, field: &str) -> Option<&'a Entry> {
    doc.and_then(|d| d.get(field)).and_then(Value::as_object)
}

fn ms_of_hlc(at: i64) -> u64 {
    if at <= 0 {
        0
    } else {
        u64::try_from(at / 1000).unwrap_or(0)
    }
}

fn hlc_of_ms(t: u64) -> i64 {
    if t == 0 {
        1000
    } else {
        i64::try_from(t).unwrap_or(0).saturating_mul(1000)
    }
}

fn value_as_i64(v: &Value) -> i64 {
    v.as_i64()
        .or_else(|| v.as_u64().and_then(|n| i64::try_from(n).ok()))
        .unwrap_or(0)
}

fn value_as_u64(v: &Value) -> u64 {
    v.as_u64()
        .or_else(|| v.as_i64().and_then(|n| u64::try_from(n).ok()))
        .unwrap_or(0)
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

/// Validates a SoundCloud CDN artwork URL (`https://<host>.sndcdn.com/...`).
#[must_use]
pub fn sc_artwork(value: Option<&Value>) -> Option<String> {
    let s = value?.as_str()?;
    let rest = s.strip_prefix("https://")?;
    let host_end = rest.find('/')?;
    let host = &rest[..host_end];
    if !host
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    {
        return None;
    }
    let prefix = host.strip_suffix(".sndcdn.com")?;
    if prefix.is_empty() {
        return None;
    }
    Some(s.to_string())
}

fn sc_artwork_str(value: Option<&str>) -> Option<String> {
    let s = value?;
    sc_artwork(Some(&Value::String(s.to_string())))
}

fn sc_permalink(value: &str) -> String {
    if value.starts_with("https://soundcloud.com/") {
        value.to_string()
    } else {
        String::new()
    }
}

/// Validates a numeric track or user ID string (1..=16 digits, `1..=MAX_SAFE_INT`).
#[must_use]
pub fn is_valid_track_id(k: &str) -> bool {
    if k.is_empty() || k.len() > 16 || !k.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    k.parse::<u64>().is_ok_and(|n| n > 0 && n <= MAX_SAFE_INT)
}

/// Validates a local playlist identifier (`local-<16 lowercase hex chars>`).
#[must_use]
pub fn is_valid_playlist_id(id: &str) -> bool {
    match id.strip_prefix("local-") {
        Some(hex) => {
            hex.len() == 16
                && hex
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        }
        None => false,
    }
}

fn is_valid_from(s: &str) -> bool {
    (1..=80).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b':' | b'-'))
}

fn entries_by_at(map: Option<&Entry>) -> Vec<(&str, &Entry, i64)> {
    let Some(m) = map else {
        return Vec::new();
    };
    let mut out: Vec<(&str, &Entry, i64)> = m
        .iter()
        .filter_map(|(k, v)| {
            let e = v.as_object()?;
            if is_tomb(e) {
                return None;
            }
            Some((k.as_str(), e, e.get("at").map_or(0, value_as_i64)))
        })
        .collect();
    out.sort_by_key(|item| item.2);
    out
}

fn on_true_want() -> Want {
    let mut w = Want::new();
    w.insert("on".to_string(), Value::Bool(true));
    w
}

fn on_false_tomb() -> Want {
    let mut w = Want::new();
    w.insert("on".to_string(), Value::Bool(false));
    w
}

// ---- likes --------------------------------------------------------------------------------------

/// Liked track entry with timestamp in milliseconds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LikedTrack {
    /// SoundCloud track ID.
    pub id: u64,
    /// When the track was liked (ms since epoch).
    pub at: u64,
}

/// Saved playlist/album entry preserving full playlist JSON (including unknown fields).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LikedPlaylist {
    /// Playlist object containing at least `"id"`.
    pub playlist: Map<String, Value>,
    /// When the playlist was saved (ms since epoch).
    pub at: u64,
}

/// In-memory shape of liked tracks, hidden items, and saved playlists.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LikesShape {
    /// Liked tracks.
    pub liked: Vec<LikedTrack>,
    /// Track IDs hidden from SoundCloud's likes list.
    pub hidden: Vec<u64>,
    /// Saved playlists and albums.
    #[serde(default)]
    pub playlists: Vec<LikedPlaylist>,
    /// Playlist IDs hidden from SoundCloud's list.
    #[serde(default)]
    pub hidden_playlists: Vec<String>,
}

/// Builds a `likes` change document relative to `shadow`.
pub fn likes_changes<S: FnMut() -> Stamp>(
    data: &LikesShape,
    shadow: Option<&Doc>,
    mut stamp_fn: S,
    first: bool,
) -> Doc {
    let mut at_map: BTreeMap<String, i64> = BTreeMap::new();
    let mut tracks: BTreeMap<String, Want> = BTreeMap::new();
    for (i, l) in data.liked.iter().enumerate() {
        let k = l.id.to_string();
        tracks.insert(k.clone(), on_true_want());
        let counter = i64::try_from(i % 1000).unwrap_or(0);
        at_map.insert(format!("t{k}"), hlc_of_ms(l.at).saturating_add(counter));
    }
    let mut lists: BTreeMap<String, Want> = BTreeMap::new();
    for l in &data.playlists {
        if let Some(pid) = l.playlist.get("id").and_then(Value::as_str) {
            let mut w = on_true_want();
            w.insert("playlist".to_string(), Value::Object(l.playlist.clone()));
            lists.insert(pid.to_string(), w);
            at_map.insert(format!("l{pid}"), hlc_of_ms(l.at));
        }
    }
    let hidden: BTreeMap<String, Want> = data
        .hidden
        .iter()
        .map(|id| (id.to_string(), on_true_want()))
        .collect();
    let hidden_lists: BTreeMap<String, Want> = data
        .hidden_playlists
        .iter()
        .map(|id| (id.clone(), on_true_want()))
        .collect();

    let tomb = on_false_tomb();
    let ft = |k: &str| at_map.get(&format!("t{k}")).copied().unwrap_or(1000);
    let fh = |k: &str| at_map.get(&format!("h{k}")).copied().unwrap_or(1000);
    let fl = |k: &str| at_map.get(&format!("l{k}")).copied().unwrap_or(1000);
    let fx = |k: &str| at_map.get(&format!("x{k}")).copied().unwrap_or(1000);

    let mut doc = empty_doc("likes", "likes");
    doc.insert(
        "tracks".to_string(),
        Value::Object(diff_map(
            &tracks,
            doc_map(shadow, "tracks"),
            &mut stamp_fn,
            &tomb,
            if first { Some(&ft) } else { None },
        )),
    );
    doc.insert(
        "hidden".to_string(),
        Value::Object(diff_map(
            &hidden,
            doc_map(shadow, "hidden"),
            &mut stamp_fn,
            &tomb,
            if first { Some(&fh) } else { None },
        )),
    );
    doc.insert(
        "lists".to_string(),
        Value::Object(diff_map(
            &lists,
            doc_map(shadow, "lists"),
            &mut stamp_fn,
            &tomb,
            if first { Some(&fl) } else { None },
        )),
    );
    doc.insert(
        "hiddenLists".to_string(),
        Value::Object(diff_map(
            &hidden_lists,
            doc_map(shadow, "hiddenLists"),
            &mut stamp_fn,
            &tomb,
            if first { Some(&fx) } else { None },
        )),
    );
    doc
}

/// Decodes a merged `likes` document back into [`LikesShape`].
#[must_use]
pub fn likes_from(doc: &Doc) -> LikesShape {
    let liked = entries_by_at(doc_map(Some(doc), "tracks"))
        .into_iter()
        .filter_map(|(k, _, at)| {
            if !is_valid_track_id(k) {
                return None;
            }
            Some(LikedTrack {
                id: k.parse::<u64>().ok()?,
                at: ms_of_hlc(at),
            })
        })
        .collect();
    let hidden = entries_by_at(doc_map(Some(doc), "hidden"))
        .into_iter()
        .filter_map(|(k, _, _)| {
            if !is_valid_track_id(k) {
                return None;
            }
            k.parse::<u64>().ok()
        })
        .collect();
    let playlists = entries_by_at(doc_map(Some(doc), "lists"))
        .into_iter()
        .filter_map(|(k, e, at)| {
            let pl = e.get("playlist")?.as_object()?;
            if pl.get("id").and_then(Value::as_str) != Some(k) {
                return None;
            }
            Some(LikedPlaylist {
                playlist: pl.clone(),
                at: ms_of_hlc(at),
            })
        })
        .collect();
    let hidden_playlists = entries_by_at(doc_map(Some(doc), "hiddenLists"))
        .into_iter()
        .map(|(k, _, _)| k.to_string())
        .collect();

    LikesShape {
        liked,
        hidden,
        playlists,
        hidden_playlists,
    }
}

// ---- own lyrics (16 shards) ---------------------------------------------------------------------

/// A user-written lyrics entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LyricEntry {
    /// Lyrics text.
    pub text: String,
    /// Last updated timestamp (ms since epoch).
    pub at: u64,
}

/// Returns the hexadecimal shard suffix (`"0"`..`"f"`) for `track_id`.
#[must_use]
pub fn lyrics_shard(track_id: &str) -> String {
    let n = track_id.parse::<u64>().unwrap_or(0);
    format!("{:x}", n % 16)
}

/// Builds a `lyrics:<shard>` change document relative to `shadow`.
pub fn lyrics_changes<S: FnMut() -> Stamp>(
    by_track: &BTreeMap<String, LyricEntry>,
    shard: &str,
    shadow: Option<&Doc>,
    mut stamp_fn: S,
    first: bool,
) -> Doc {
    let mut want: BTreeMap<String, Want> = BTreeMap::new();
    for (id, entry) in by_track {
        if lyrics_shard(id) == shard {
            let mut w = Want::new();
            w.insert("text".to_string(), Value::String(entry.text.clone()));
            want.insert(id.clone(), w);
        }
    }
    let mut tomb = Want::new();
    tomb.insert("text".to_string(), Value::Null);
    let first_at = |k: &str| by_track.get(k).map_or(1000, |e| hlc_of_ms(e.at));

    let mut doc = empty_doc("lyrics", &format!("lyrics:{shard}"));
    doc.insert(
        "byTrack".to_string(),
        Value::Object(diff_map(
            &want,
            doc_map(shadow, "byTrack"),
            &mut stamp_fn,
            &tomb,
            if first { Some(&first_at) } else { None },
        )),
    );
    doc
}

/// Decodes a merged `lyrics:<shard>` document into track-ID keyed entries.
#[must_use]
pub fn lyrics_from(doc: &Doc) -> BTreeMap<String, LyricEntry> {
    let mut out = BTreeMap::new();
    let Some(map) = doc_map(Some(doc), "byTrack") else {
        return out;
    };
    for (k, v) in map {
        if !is_valid_track_id(k) {
            continue;
        }
        if let Some(e) = v.as_object() {
            if let Some(text) = e.get("text").and_then(Value::as_str) {
                if text.chars().count() <= 30_000 {
                    out.insert(
                        k.clone(),
                        LyricEntry {
                            text: text.to_string(),
                            at: ms_of_hlc(e.get("at").map_or(0, value_as_i64)),
                        },
                    );
                }
            }
        }
    }
    out
}

// ---- own playlists ------------------------------------------------------------------------------

/// Lightweight item stored inside a synced own playlist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListItemShape {
    /// SoundCloud track ID.
    pub id: u64,
    /// Duration in milliseconds.
    pub duration_ms: u64,
    /// Optional SoundCloud CDN artwork URL.
    pub artwork_url: Option<String>,
}

/// Sync shape of a user-owned playlist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListShape {
    /// Local playlist ID (`local-<16 hex>`).
    pub id: String,
    /// Playlist title.
    pub title: String,
    /// Ordered playlist items.
    pub items: Vec<ListItemShape>,
    /// Creation timestamp (ms since epoch).
    pub created: u64,
    /// Optional source identifier (e.g., SoundCloud playlist ID when copied).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
}

/// Builds a `pl:<id>` change document relative to `shadow`. Returns `None` if already deleted.
pub fn playlist_changes<S: FnMut() -> Stamp>(
    list: Option<&ListShape>,
    shadow: Option<&Doc>,
    mut stamp_fn: S,
    first: bool,
) -> Option<Doc> {
    let shadow_id = shadow
        .and_then(|s| s.get("id"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let name = format!("pl:{}", list.map_or(shadow_id, |l| l.id.as_str()));

    let Some(pl) = list else {
        let sh = shadow?;
        let already_deleted = sh
            .get("deleted")
            .and_then(Value::as_object)
            .and_then(|d| d.get("v"))
            .and_then(Value::as_bool)
            == Some(true);
        if already_deleted {
            return None;
        }
        let mut doc = empty_doc("playlist", &name);
        if let Some(id_val) = sh.get("id") {
            doc.insert("id".to_string(), id_val.clone());
        }
        doc.insert(
            "deleted".to_string(),
            Value::Object(reg_entry(Value::Bool(true), &stamp_fn())),
        );
        doc.insert("items".to_string(), Value::Object(Entry::new()));
        return Some(doc);
    };

    let mut doc = empty_doc("playlist", &name);
    doc.insert("id".to_string(), Value::String(pl.id.clone()));
    doc.insert("created".to_string(), Value::from(pl.created));
    if let Some(from) = &pl.from {
        doc.insert("from".to_string(), Value::String(from.clone()));
    }

    let t0 = if first || shadow.is_none() {
        Some(Stamp {
            at: hlc_of_ms(pl.created),
            by: stamp_fn().by,
        })
    } else {
        None
    };

    let mut next_stamp = || match &t0 {
        Some(s) => s.clone(),
        None => stamp_fn(),
    };

    let mut want: BTreeMap<String, Want> = BTreeMap::new();
    for item in &pl.items {
        let mut w = on_true_want();
        w.insert("durationMs".to_string(), Value::from(item.duration_ms));
        w.insert(
            "artworkUrl".to_string(),
            item.artwork_url.clone().map_or(Value::Null, Value::String),
        );
        want.insert(item.id.to_string(), w);
    }

    let tomb = on_false_tomb();
    let shadow_items = doc_map(shadow, "items");
    let ft = |_k: &str| t0.as_ref().map_or(1000, |s| s.at);
    let mut items = diff_map(
        &want,
        shadow_items,
        &mut next_stamp,
        &tomb,
        if t0.is_some() { Some(&ft) } else { None },
    );

    let order: Vec<String> = pl.items.iter().map(|i| i.id.to_string()).collect();
    let pos_map: BTreeMap<String, String> = if shadow.is_none() {
        order.iter().cloned().zip(spread(order.len())).collect()
    } else {
        let empty = Entry::new();
        place_order(&order, shadow_items.unwrap_or(&empty))
    };

    for (k, pos) in pos_map {
        let st = next_stamp();
        let mut entry = items
            .get(&k)
            .and_then(Value::as_object)
            .or_else(|| {
                shadow_items
                    .and_then(|s| s.get(&k))
                    .and_then(Value::as_object)
            })
            .cloned()
            .unwrap_or_default();
        entry.insert("pos".to_string(), Value::String(pos));
        entry.insert("posAt".to_string(), Value::from(st.at));
        entry.insert("posBy".to_string(), Value::String(st.by));
        items.insert(k, Value::Object(entry));
    }

    doc.insert("items".to_string(), Value::Object(items));
    let shadow_title = shadow
        .and_then(|s| s.get("title"))
        .and_then(Value::as_object)
        .and_then(|t| t.get("v"))
        .and_then(Value::as_str);
    if shadow_title != Some(pl.title.as_str()) {
        doc.insert(
            "title".to_string(),
            Value::Object(reg_entry(Value::String(pl.title.clone()), &next_stamp())),
        );
    }
    if shadow.is_none() {
        doc.insert(
            "deleted".to_string(),
            Value::Object(reg_entry(Value::Bool(false), &next_stamp())),
        );
    }
    Some(doc)
}

/// Decodes a merged playlist document into [`ListShape`], or `None` if deleted or invalid.
#[must_use]
pub fn playlist_from(doc: &Doc) -> Option<ListShape> {
    let deleted = doc
        .get("deleted")
        .and_then(Value::as_object)
        .and_then(|d| d.get("v"))
        .and_then(Value::as_bool)
        == Some(true);
    if deleted {
        return None;
    }
    let id = doc.get("id").and_then(Value::as_str)?;
    if !is_valid_playlist_id(id) {
        return None;
    }
    let empty = Entry::new();
    let items_map = doc_map(Some(doc), "items").unwrap_or(&empty);
    let title = doc
        .get("title")
        .and_then(Value::as_object)
        .and_then(|t| t.get("v"))
        .and_then(Value::as_str)
        .map_or_else(String::new, |s| truncate_chars(s, 100));
    let items = order_of(items_map)
        .into_iter()
        .filter_map(|k| {
            if !is_valid_track_id(&k) {
                return None;
            }
            let e = items_map.get(&k)?.as_object()?;
            Some(ListItemShape {
                id: k.parse::<u64>().ok()?,
                duration_ms: e.get("durationMs").map_or(0, value_as_u64),
                artwork_url: sc_artwork(e.get("artworkUrl")),
            })
        })
        .collect();
    let created = doc.get("created").map_or(0, value_as_u64);
    let from = doc
        .get("from")
        .and_then(Value::as_str)
        .filter(|s| is_valid_from(s))
        .map(ToString::to_string);

    Some(ListShape {
        id: id.to_string(),
        title,
        items,
        created,
        from,
    })
}

/// Builds the matching key used on first sync to deduplicate restored playlists with new IDs.
#[must_use]
pub fn list_key(title: &str, ids: &[u64]) -> String {
    let mut out = format!("{title}\u{0000}");
    for (i, id) in ids.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&id.to_string());
    }
    out
}

// ---- followed artists ---------------------------------------------------------------------------

/// Minimal SoundCloud user object kept in the `follows` document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FollowUser {
    /// SoundCloud user ID.
    pub id: u64,
    /// Display username.
    pub username: String,
    /// Canonical SoundCloud profile URL.
    pub permalink_url: String,
    /// Optional avatar URL on `sndcdn.com`.
    pub avatar_url: Option<String>,
}

/// Followed artist record with timestamp in milliseconds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FollowShape {
    /// Followed user info.
    pub user: FollowUser,
    /// When the follow was recorded (ms since epoch).
    pub at: u64,
}

/// Builds a `follows` change document relative to `shadow`.
pub fn follows_changes<S: FnMut() -> Stamp>(
    users: &BTreeMap<String, FollowShape>,
    shadow: Option<&Doc>,
    mut stamp_fn: S,
    first: bool,
) -> Doc {
    let mut want: BTreeMap<String, Want> = BTreeMap::new();
    for (id, f) in users {
        let mut w = on_true_want();
        if let Ok(v) = serde_json::to_value(&f.user) {
            w.insert("user".to_string(), v);
        }
        want.insert(id.clone(), w);
    }
    let tomb = on_false_tomb();
    let first_at = |k: &str| users.get(k).map_or(1000, |f| hlc_of_ms(f.at));

    let mut doc = empty_doc("follows", "follows");
    doc.insert(
        "users".to_string(),
        Value::Object(diff_map(
            &want,
            doc_map(shadow, "users"),
            &mut stamp_fn,
            &tomb,
            if first { Some(&first_at) } else { None },
        )),
    );
    doc
}

/// Decodes a merged `follows` document into user-ID keyed records.
#[must_use]
pub fn follows_from(doc: &Doc) -> BTreeMap<String, FollowShape> {
    let mut out = BTreeMap::new();
    let Some(map) = doc_map(Some(doc), "users") else {
        return out;
    };
    for (k, v) in map {
        let Some(e) = v.as_object() else { continue };
        if !is_live(Some(e)) || !is_valid_track_id(k) {
            continue;
        }
        let Ok(kid) = k.parse::<u64>() else { continue };
        let Some(u) = e.get("user").and_then(Value::as_object) else {
            continue;
        };
        if u.get("id").map_or(0, value_as_u64) != kid {
            continue;
        }
        let Some(username) = u.get("username").and_then(Value::as_str) else {
            continue;
        };
        let permalink = u
            .get("permalinkUrl")
            .and_then(Value::as_str)
            .map_or_else(String::new, sc_permalink);
        out.insert(
            k.clone(),
            FollowShape {
                user: FollowUser {
                    id: kid,
                    username: truncate_chars(username, 200),
                    permalink_url: permalink,
                    avatar_url: sc_artwork(u.get("avatarUrl")),
                },
                at: ms_of_hlc(e.get("at").map_or(0, value_as_i64)),
            },
        );
    }
    out
}

// ---- secrets (friend code & SoundCloud session token) -------------------------------------------

/// Builds a `secrets` change document for the friend code and SoundCloud session token.
pub fn secrets_changes<S: FnMut() -> Stamp>(
    friend: Option<&str>,
    sc_token: Option<&str>,
    shadow: Option<&Doc>,
    server: Option<&Doc>,
    mut stamp_fn: S,
) -> Doc {
    let mut out = empty_doc("secrets", "secrets");
    let has_friend = |d: Option<&Doc>| {
        d.and_then(|doc| doc.get("friend"))
            .and_then(Value::as_object)
            .and_then(|r| r.get("v"))
            .is_some_and(Value::is_string)
    };
    if let Some(code) = friend {
        if !code.is_empty() && !has_friend(server) && !has_friend(shadow) {
            out.insert(
                "friend".to_string(),
                Value::Object(reg_entry(Value::String(code.to_string()), &stamp_fn())),
            );
        }
    }
    if let Some(tok) = sc_token {
        if (8..=4096).contains(&tok.len()) {
            let shadow_tok = shadow
                .and_then(|d| d.get("scToken"))
                .and_then(Value::as_object)
                .and_then(|r| r.get("v"))
                .and_then(Value::as_str);
            let server_tok = server
                .and_then(|d| d.get("scToken"))
                .and_then(Value::as_object)
                .and_then(|r| r.get("v"))
                .and_then(Value::as_str);
            if shadow_tok != Some(tok) && server_tok != Some(tok) {
                out.insert(
                    "scToken".to_string(),
                    Value::Object(reg_entry(Value::String(tok.to_string()), &stamp_fn())),
                );
            }
        }
    }
    out
}

/// Extracts a valid friend secret from a `secrets` document.
#[must_use]
pub fn friend_from(doc: Option<&Doc>) -> Option<String> {
    let v = doc?.get("friend")?.as_object()?.get("v")?.as_str()?;
    if (20..=100).contains(&v.len()) {
        Some(v.to_string())
    } else {
        None
    }
}

/// Extracts a valid SoundCloud session token from a `secrets` document.
#[must_use]
pub fn sc_token_from(doc: Option<&Doc>) -> Option<String> {
    let v = doc?.get("scToken")?.as_object()?.get("v")?.as_str()?;
    if (8..=4096).contains(&v.len()) {
        Some(v.to_string())
    } else {
        None
    }
}

// ---- listening history --------------------------------------------------------------------------

fn playability_str(p: Playability) -> &'static str {
    match p {
        Playability::Ok => "ok",
        Playability::Preview => "preview",
        Playability::Blocked => "blocked",
        Playability::Drm => "drm",
    }
}

fn playability_of(v: Option<&Value>) -> Playability {
    match v.and_then(Value::as_str) {
        Some("preview") => Playability::Preview,
        Some("blocked") => Playability::Blocked,
        Some("drm") => Playability::Drm,
        _ => Playability::Ok,
    }
}

fn track_want_obj(t: &Track) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("id".to_string(), Value::from(t.id));
    m.insert(
        "title".to_string(),
        Value::String(truncate_chars(&t.title, 200)),
    );
    m.insert(
        "artist".to_string(),
        Value::String(truncate_chars(&t.artist, 100)),
    );
    m.insert("userId".to_string(), Value::from(t.user.id));
    m.insert(
        "artworkUrl".to_string(),
        sc_artwork_str(t.artwork_url.as_deref()).map_or(Value::Null, Value::String),
    );
    m.insert(
        "permalinkUrl".to_string(),
        Value::String(sc_permalink(&t.permalink_url)),
    );
    m.insert("durationMs".to_string(), Value::from(t.duration_ms));
    m.insert(
        "playability".to_string(),
        Value::String(playability_str(t.playability).to_string()),
    );
    m
}

fn track_from_map(m: &Map<String, Value>, fallback_id: u64) -> Track {
    let artist = m
        .get("artist")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    Track {
        id: m.get("id").map_or(fallback_id, value_as_u64),
        title: m
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        artist: artist.clone(),
        user: UserRef {
            id: m.get("userId").map_or(0, value_as_u64),
            username: artist,
            permalink_url: String::new(),
        },
        duration_ms: m.get("durationMs").map_or(0, value_as_u64),
        artwork_url: sc_artwork(m.get("artworkUrl")),
        waveform_url: None,
        permalink_url: m
            .get("permalinkUrl")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        playability: playability_of(m.get("playability")),
        genre: None,
        tags: None,
        plays: None,
        likes: None,
    }
}

/// Builds a `history` change document relative to `shadow`.
pub fn history_changes<S: FnMut() -> Stamp>(
    history: &ListeningHistory,
    shadow: Option<&Doc>,
    mut stamp_fn: S,
    first: bool,
    now_ms: u64,
) -> Doc {
    let mut at_map: BTreeMap<String, i64> = BTreeMap::new();

    let mut want_tracks: BTreeMap<String, Want> = BTreeMap::new();
    for item in &history.tracks {
        let tid = item.track.id.to_string();
        if !is_valid_track_id(&tid) || is_local_track(item.track.id) {
            continue;
        }
        let mut w = track_want_obj(&item.track);
        w.insert("on".to_string(), Value::Bool(true));
        w.insert(
            "playedAt".to_string(),
            Value::from(if item.at > 0 { item.at } else { now_ms }),
        );
        want_tracks.insert(tid.clone(), w);
        at_map.insert(format!("t{tid}"), hlc_of_ms(item.at));
    }

    let mut want_playlists: BTreeMap<String, Want> = BTreeMap::new();
    for item in &history.playlists {
        let pid = truncate_chars(&item.id, 80);
        if pid.is_empty() {
            continue;
        }
        let mut w = on_true_want();
        w.insert("id".to_string(), Value::String(pid.clone()));
        w.insert(
            "title".to_string(),
            Value::String(truncate_chars(&item.title, 100)),
        );
        w.insert(
            "artworkUrl".to_string(),
            sc_artwork_str(item.artwork_url.as_deref()).map_or(Value::Null, Value::String),
        );
        w.insert(
            "userName".to_string(),
            Value::String(truncate_chars(&item.user_name, 100)),
        );
        w.insert("trackCount".to_string(), Value::from(item.track_count));
        w.insert("isAlbum".to_string(), Value::Bool(item.is_album));
        w.insert(
            "permalinkUrl".to_string(),
            Value::String(sc_permalink(&item.permalink_url)),
        );
        w.insert(
            "playedAt".to_string(),
            Value::from(if item.at > 0 { item.at } else { now_ms }),
        );
        want_playlists.insert(pid.clone(), w);
        at_map.insert(format!("l{pid}"), hlc_of_ms(item.at));
    }

    let mut want_stations: BTreeMap<String, Want> = BTreeMap::new();
    for item in &history.stations {
        let sid = item.seed.id.to_string();
        if !is_valid_track_id(&sid) || is_local_track(item.seed.id) {
            continue;
        }
        let mut w = on_true_want();
        w.insert(
            "seed".to_string(),
            Value::Object(track_want_obj(&item.seed)),
        );
        w.insert(
            "playedAt".to_string(),
            Value::from(if item.at > 0 { item.at } else { now_ms }),
        );
        want_stations.insert(sid.clone(), w);
        at_map.insert(format!("s{sid}"), hlc_of_ms(item.at));
    }

    let tomb = on_false_tomb();
    let ft = |k: &str| at_map.get(&format!("t{k}")).copied().unwrap_or(1000);
    let fl = |k: &str| at_map.get(&format!("l{k}")).copied().unwrap_or(1000);
    let fs = |k: &str| at_map.get(&format!("s{k}")).copied().unwrap_or(1000);

    let mut doc = empty_doc("history", "history");
    doc.insert(
        "tracks".to_string(),
        Value::Object(diff_map(
            &want_tracks,
            doc_map(shadow, "tracks"),
            &mut stamp_fn,
            &tomb,
            if first { Some(&ft) } else { None },
        )),
    );
    doc.insert(
        "playlists".to_string(),
        Value::Object(diff_map(
            &want_playlists,
            doc_map(shadow, "playlists"),
            &mut stamp_fn,
            &tomb,
            if first { Some(&fl) } else { None },
        )),
    );
    doc.insert(
        "stations".to_string(),
        Value::Object(diff_map(
            &want_stations,
            doc_map(shadow, "stations"),
            &mut stamp_fn,
            &tomb,
            if first { Some(&fs) } else { None },
        )),
    );
    doc
}

/// Decodes a merged `history` document into [`ListeningHistory`], newest first.
#[must_use]
pub fn history_from(doc: &Doc) -> ListeningHistory {
    let mut tracks: Vec<HistoryTrackEntry> = entries_by_at(doc_map(Some(doc), "tracks"))
        .into_iter()
        .filter_map(|(k, e, at)| {
            if !is_valid_track_id(k) {
                return None;
            }
            let kid = k.parse::<u64>().ok()?;
            if is_local_track(kid) || e.get("id").map_or(0, value_as_u64) != kid {
                return None;
            }
            let played_at = e
                .get("playedAt")
                .map_or_else(|| ms_of_hlc(at), value_as_u64);
            Some(HistoryTrackEntry {
                track: track_from_map(e, kid),
                at: played_at,
            })
        })
        .collect();
    tracks.sort_by_key(|a| std::cmp::Reverse(a.at));
    tracks.truncate(300);

    let mut playlists: Vec<HistoryPlaylistEntry> = entries_by_at(doc_map(Some(doc), "playlists"))
        .into_iter()
        .filter_map(|(k, e, at)| {
            if e.get("id").and_then(Value::as_str) != Some(k) {
                return None;
            }
            let played_at = e
                .get("playedAt")
                .map_or_else(|| ms_of_hlc(at), value_as_u64);
            Some(HistoryPlaylistEntry {
                id: k.to_string(),
                title: e
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                artwork_url: sc_artwork(e.get("artworkUrl")),
                user_name: e
                    .get("userName")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                track_count: e.get("trackCount").map_or(0, value_as_u64),
                is_album: e.get("isAlbum").and_then(Value::as_bool).unwrap_or(false),
                permalink_url: e
                    .get("permalinkUrl")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                at: played_at,
            })
        })
        .collect();
    playlists.sort_by_key(|a| std::cmp::Reverse(a.at));
    playlists.truncate(100);

    let mut stations: Vec<HistoryStationEntry> = entries_by_at(doc_map(Some(doc), "stations"))
        .into_iter()
        .filter_map(|(k, e, at)| {
            if !is_valid_track_id(k) {
                return None;
            }
            let kid = k.parse::<u64>().ok()?;
            if is_local_track(kid) {
                return None;
            }
            let seed = e.get("seed")?.as_object()?;
            if seed.get("id").map_or(0, value_as_u64) != kid {
                return None;
            }
            let played_at = e
                .get("playedAt")
                .map_or_else(|| ms_of_hlc(at), value_as_u64);
            Some(HistoryStationEntry {
                seed: track_from_map(seed, kid),
                at: played_at,
            })
        })
        .collect();
    stations.sort_by_key(|a| std::cmp::Reverse(a.at));
    stations.truncate(100);

    ListeningHistory {
        tracks,
        playlists,
        stations,
    }
}

/// Projects [`ListeningHistory`] to the exact fields kept by [`history_from`] for diffing.
#[must_use]
pub fn history_sync_view(h: &ListeningHistory) -> Value {
    let track_view = |t: &Track| -> Value { Value::Object(track_want_obj(t)) };
    let tracks: Vec<Value> = h
        .tracks
        .iter()
        .filter(|x| !is_local_track(x.track.id))
        .map(|x| {
            let mut m = Map::new();
            m.insert("track".to_string(), track_view(&x.track));
            m.insert("at".to_string(), Value::from(x.at));
            Value::Object(m)
        })
        .collect();
    let playlists: Vec<Value> = h
        .playlists
        .iter()
        .map(|p| {
            let mut m = Map::new();
            m.insert("id".to_string(), Value::String(truncate_chars(&p.id, 80)));
            m.insert(
                "title".to_string(),
                Value::String(truncate_chars(&p.title, 100)),
            );
            m.insert(
                "artworkUrl".to_string(),
                sc_artwork_str(p.artwork_url.as_deref()).map_or(Value::Null, Value::String),
            );
            m.insert(
                "userName".to_string(),
                Value::String(truncate_chars(&p.user_name, 100)),
            );
            m.insert("trackCount".to_string(), Value::from(p.track_count));
            m.insert("isAlbum".to_string(), Value::Bool(p.is_album));
            m.insert(
                "permalinkUrl".to_string(),
                Value::String(sc_permalink(&p.permalink_url)),
            );
            m.insert("at".to_string(), Value::from(p.at));
            Value::Object(m)
        })
        .collect();
    let stations: Vec<Value> = h
        .stations
        .iter()
        .filter(|x| !is_local_track(x.seed.id))
        .map(|x| {
            let mut m = Map::new();
            m.insert("seed".to_string(), track_view(&x.seed));
            m.insert("at".to_string(), Value::from(x.at));
            Value::Object(m)
        })
        .collect();

    let mut root = Map::new();
    root.insert("tracks".to_string(), Value::Array(tracks));
    root.insert("playlists".to_string(), Value::Array(playlists));
    root.insert("stations".to_string(), Value::Array(stations));
    Value::Object(root)
}

// ---- themes & settings (generic extensible codecs preserving unknown fields) --------------------

/// Builds a `themes` change document preserving arbitrary future fields inside each theme object.
pub fn themes_changes<S: FnMut() -> Stamp>(
    themes: &BTreeMap<String, Map<String, Value>>,
    shadow: Option<&Doc>,
    mut stamp_fn: S,
    first: bool,
) -> Doc {
    let mut want: BTreeMap<String, Want> = BTreeMap::new();
    for (id, payload) in themes {
        let mut w = payload.clone();
        w.insert("on".to_string(), Value::Bool(true));
        want.insert(id.clone(), w);
    }
    let tomb = on_false_tomb();
    let first_at = |_k: &str| 1000_i64;
    let mut doc = empty_doc("themes", "themes");
    doc.insert(
        "items".to_string(),
        Value::Object(diff_map(
            &want,
            doc_map(shadow, "items"),
            &mut stamp_fn,
            &tomb,
            if first { Some(&first_at) } else { None },
        )),
    );
    doc
}

/// Decodes a merged `themes` document while keeping all unknown fields on each theme object.
#[must_use]
pub fn themes_from(doc: &Doc) -> BTreeMap<String, Map<String, Value>> {
    let mut out = BTreeMap::new();
    let Some(map) = doc_map(Some(doc), "items") else {
        return out;
    };
    for (k, v) in map {
        let Some(e) = v.as_object() else { continue };
        if !is_live(Some(e)) {
            continue;
        }
        let mut payload = e.clone();
        payload.remove("on");
        payload.remove("at");
        payload.remove("by");
        out.insert(k.clone(), payload);
    }
    out
}

/// Builds a `settings` change document preserving arbitrary JSON values and unknown fields.
pub fn settings_changes<S: FnMut() -> Stamp>(
    values: &BTreeMap<String, Value>,
    shadow: Option<&Doc>,
    mut stamp_fn: S,
    first: bool,
) -> Doc {
    let mut want: BTreeMap<String, Want> = BTreeMap::new();
    for (k, v) in values {
        let mut w = on_true_want();
        w.insert("value".to_string(), v.clone());
        want.insert(k.clone(), w);
    }
    let tomb = on_false_tomb();
    let first_at = |_k: &str| 1000_i64;
    let mut doc = empty_doc("settings", "settings");
    doc.insert(
        "values".to_string(),
        Value::Object(diff_map(
            &want,
            doc_map(shadow, "values"),
            &mut stamp_fn,
            &tomb,
            if first { Some(&first_at) } else { None },
        )),
    );
    doc
}

/// Decodes a merged `settings` document into key/value pairs.
#[must_use]
pub fn settings_from(doc: &Doc) -> BTreeMap<String, Value> {
    let mut out = BTreeMap::new();
    let Some(map) = doc_map(Some(doc), "values") else {
        return out;
    };
    for (k, v) in map {
        let Some(e) = v.as_object() else { continue };
        if !is_live(Some(e)) {
            continue;
        }
        if let Some(val) = e.get("value") {
            out.insert(k.clone(), val.clone());
        }
    }
    out
}

/// Helper to stamp a standalone register value.
#[must_use]
pub fn stamped_register(value: Value, stamp: &Stamp) -> Entry {
    let mut e = Entry::new();
    e.insert("v".to_string(), value);
    apply_stamp(&mut e, stamp);
    e
}
