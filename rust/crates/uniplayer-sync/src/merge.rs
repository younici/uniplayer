//! Pure CRDT merge engine matching `src/main/sync/merge.ts`.
//!
//! Documents are JSON objects (`{v, kind, name, rev, by, ...}`) containing *registers*
//! (`{v, at, by}`) and *maps* of stamped entries (`{"123": {on, at, by, ...}}`). Every register
//! and entry carries a hybrid logical clock stamp `(at, by)` where the greater tuple wins.
//! Merging is commutative, associative, and idempotent.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::SyncError;

/// Current sync document schema version.
pub const SCHEMA_V: i64 = 1;
/// Tombstones older than this many days are garbage collected on write.
pub const TOMB_DAYS: i64 = 180;

/// Largest integer safely representable in JavaScript (`2^53 - 1`).
const MAX_SAFE_INT: i64 = 9_007_199_254_740_991;
/// Base-62 alphabet used for fractional playlist order indices.
const DIGITS: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

/// A hybrid logical clock stamp identifying one write.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stamp {
    /// Logical timestamp (`unix_ms * 1000 + counter`).
    pub at: i64,
    /// Six-character writing install tag used as deterministic tie-breaker.
    pub by: String,
}

/// JSON object representing one CRDT map entry or register.
pub type Entry = Map<String, Value>;
/// JSON object representing a full sync document (preserving unknown future fields).
pub type Doc = Map<String, Value>;
/// Desired entry contents before stamping.
pub type Want = Map<String, Value>;

/// State of a hybrid logical clock.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClockState {
    /// Highest logical timestamp issued or observed so far.
    pub last: i64,
    /// Offset in milliseconds (`server_ms - local_ms`).
    pub offset: i64,
}

/// Advances the hybrid logical clock and returns the next strictly monotonic stamp.
pub fn hlc_tick(state: &mut ClockState, now_ms: i64) -> i64 {
    let physical = now_ms.saturating_add(state.offset).saturating_mul(1000);
    state.last = physical.max(state.last.saturating_add(1));
    state.last
}

/// Observes a timestamp received from another device so future local stamps sort after it.
pub fn hlc_observe(state: &mut ClockState, at: i64) {
    if (0..=MAX_SAFE_INT).contains(&at) && at > state.last {
        state.last = at;
    }
}

/// Clamp applied to stamps far in the future so a skewed clock cannot win forever.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cap {
    /// Stamps strictly greater than `above`...
    pub above: i64,
    /// ...are clamped down to `to`.
    pub to: i64,
}

/// Builds the standard future-clock cap (more than 24 hours ahead of `server_ms`).
#[must_use]
pub fn cap_for(server_ms: i64) -> Cap {
    Cap {
        above: server_ms.saturating_add(86_400_000).saturating_mul(1000),
        to: server_ms.saturating_mul(1000),
    }
}

/// Returns `true` when stamp `a` wins over stamp `b`.
#[must_use]
pub fn newer(a: &Stamp, b: &Stamp) -> bool {
    a.at > b.at || (a.at == b.at && a.by > b.by)
}

/// Extracts a [`Stamp`] from a JSON value when both `at` (number) and `by` (string) exist.
#[must_use]
pub fn stamp_of(v: &Value) -> Option<Stamp> {
    let obj = v.as_object()?;
    let at = value_as_i64(obj.get("at")?)?;
    let by = obj.get("by")?.as_str()?;
    Some(Stamp {
        at,
        by: by.to_string(),
    })
}

fn entry_stamp(e: &Entry) -> Option<Stamp> {
    let at = value_as_i64(e.get("at")?)?;
    let by = e.get("by")?.as_str()?;
    Some(Stamp {
        at,
        by: by.to_string(),
    })
}

fn value_as_i64(v: &Value) -> Option<i64> {
    if let Some(n) = v.as_i64() {
        return Some(n);
    }
    if let Some(n) = v.as_u64() {
        return i64::try_from(n).ok();
    }
    None
}

/// Returns `true` when an entry is a removal tombstone (`on: false` or `text: null`).
#[must_use]
pub fn is_tomb(e: &Entry) -> bool {
    e.get("on").and_then(Value::as_bool) == Some(false) || e.get("text").is_some_and(Value::is_null)
}

/// Returns `true` when an entry is present and not a tombstone.
#[must_use]
pub fn is_live(e: Option<&Entry>) -> bool {
    e.is_some_and(|entry| !is_tomb(entry))
}

fn schema_for(kind: &str) -> (&'static [&'static str], &'static [&'static str]) {
    match kind {
        "likes" => (&["tracks", "hidden", "lists", "hiddenLists"], &[]),
        "playlist" => (&["items"], &["title", "deleted"]),
        "lyrics" => (&["byTrack"], &[]),
        "secrets" => (&[], &["friend", "scToken"]),
        "follows" => (&["users"], &[]),
        "history" => (&["tracks", "playlists", "stations"], &[]),
        "themes" => (&["items"], &[]),
        "settings" => (&["values"], &[]),
        _ => (&[], &[]),
    }
}

fn cap_entry(e: &Entry, cap: Option<Cap>) -> Entry {
    let Some(c) = cap else {
        return e.clone();
    };
    let mut out = e.clone();
    if let Some(at) = out.get("at").and_then(value_as_i64) {
        if at > c.above {
            out.insert("at".to_string(), Value::from(c.to));
        }
    }
    if let Some(pos_at) = out.get("posAt").and_then(value_as_i64) {
        if pos_at > c.above {
            out.insert("posAt".to_string(), Value::from(c.to));
        }
    }
    out
}

fn pick_reg(field: &str, a: Option<&Value>, b: Option<&Value>, cap: Option<Cap>) -> Option<Entry> {
    let x = a
        .and_then(Value::as_object)
        .filter(|m| entry_stamp(m).is_some())
        .map(|m| cap_entry(m, cap));
    let y = b
        .and_then(Value::as_object)
        .filter(|m| entry_stamp(m).is_some())
        .map(|m| cap_entry(m, cap));
    match (x, y) {
        (Some(xe), Some(ye)) => {
            if field == "deleted" {
                let xv = xe.get("v").and_then(Value::as_bool) == Some(true);
                let yv = ye.get("v").and_then(Value::as_bool) == Some(true);
                if xv != yv {
                    return if xv { Some(xe) } else { Some(ye) };
                }
            }
            match (entry_stamp(&xe), entry_stamp(&ye)) {
                (Some(xs), Some(ys)) if newer(&xs, &ys) => Some(xe),
                _ => Some(ye),
            }
        }
        (Some(xe), None) => Some(xe),
        (None, Some(ye)) => Some(ye),
        (None, None) => None,
    }
}

fn merge_item(x: &Entry, y: &Entry) -> Entry {
    let mut m = match (entry_stamp(x), entry_stamp(y)) {
        (Some(xs), Some(ys)) if newer(&xs, &ys) => x.clone(),
        _ => y.clone(),
    };
    let px = x.get("posAt").and_then(value_as_i64).map(|at| Stamp {
        at,
        by: x
            .get("posBy")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
    });
    let py = y.get("posAt").and_then(value_as_i64).map(|at| Stamp {
        at,
        by: y
            .get("posBy")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
    });
    let p = match (px, py) {
        (None, _) => y,
        (_, None) => x,
        (Some(s1), Some(s2)) if newer(&s1, &s2) => x,
        _ => y,
    };
    for key in ["pos", "posAt", "posBy"] {
        match p.get(key) {
            Some(v) => {
                m.insert(key.to_string(), v.clone());
            }
            None => {
                m.remove(key);
            }
        }
    }
    m
}

fn merge_map(
    kind: &str,
    field: &str,
    a: Option<&Value>,
    b: Option<&Value>,
    cap: Option<Cap>,
) -> Entry {
    let x = a.and_then(Value::as_object);
    let y = b.and_then(Value::as_object);
    let mut keys = BTreeSet::new();
    if let Some(m) = x {
        keys.extend(m.keys().cloned());
    }
    if let Some(m) = y {
        keys.extend(m.keys().cloned());
    }
    let mut out = Entry::new();
    for k in keys {
        let ex = x
            .and_then(|m| m.get(&k))
            .and_then(Value::as_object)
            .filter(|m| entry_stamp(m).is_some())
            .map(|m| cap_entry(m, cap));
        let ey = y
            .and_then(|m| m.get(&k))
            .and_then(Value::as_object)
            .filter(|m| entry_stamp(m).is_some())
            .map(|m| cap_entry(m, cap));
        let chosen = match (ex, ey) {
            (Some(e1), Some(e2)) => {
                if kind == "playlist" && field == "items" {
                    merge_item(&e1, &e2)
                } else {
                    match (entry_stamp(&e1), entry_stamp(&e2)) {
                        (Some(s1), Some(s2)) if newer(&s1, &s2) => e1,
                        _ => e2,
                    }
                }
            }
            (Some(e1), None) => e1,
            (None, Some(e2)) => e2,
            (None, None) => continue,
        };
        out.insert(k, Value::Object(chosen));
    }
    out
}

/// Merges two versions of a sync document into one.
///
/// Fixed and unknown fields come from `a` (the server's by convention), filled from `b`.
/// Every register and map entry selects the winner according to [`newer`] and optional `cap`.
#[must_use]
pub fn merge_docs(a: &Doc, b: &Doc, cap: Option<Cap>) -> Doc {
    let kind = a.get("kind").and_then(Value::as_str).unwrap_or("");
    let (maps, regs) = schema_for(kind);

    let mut out = b.clone();
    for (k, v) in a {
        out.insert(k.clone(), v.clone());
    }

    let va = a.get("v").and_then(value_as_i64).unwrap_or(0);
    let vb = b.get("v").and_then(value_as_i64).unwrap_or(0);
    out.insert("v".to_string(), Value::from(va.max(vb)));

    let ra = a.get("rev").and_then(value_as_i64).unwrap_or(0);
    let rb = b.get("rev").and_then(value_as_i64).unwrap_or(0);
    out.insert("rev".to_string(), Value::from(ra.max(rb)));

    for f in regs {
        if let Some(r) = pick_reg(f, a.get(*f), b.get(*f), cap) {
            out.insert((*f).to_string(), Value::Object(r));
        }
    }
    for f in maps {
        let merged = merge_map(kind, f, a.get(*f), b.get(*f), cap);
        out.insert((*f).to_string(), Value::Object(merged));
    }

    if kind == "playlist" {
        let deleted = out
            .get("deleted")
            .and_then(Value::as_object)
            .and_then(|d| d.get("v"))
            .and_then(Value::as_bool)
            == Some(true);
        if deleted {
            out.insert("items".to_string(), Value::Object(Entry::new()));
        }
    }

    out
}

/// Drops tombstones strictly older than `before` (an HLC value) from every schema map.
#[must_use]
pub fn gc_doc(doc: &Doc, before: i64) -> Doc {
    let kind = doc.get("kind").and_then(Value::as_str).unwrap_or("");
    let (maps, _) = schema_for(kind);
    if maps.is_empty() {
        return doc.clone();
    }
    let mut out = doc.clone();
    for f in maps {
        if let Some(map) = doc.get(*f).and_then(Value::as_object) {
            let mut kept = Entry::new();
            for (k, v) in map {
                let drop_it = v
                    .as_object()
                    .is_some_and(|e| is_tomb(e) && entry_stamp(e).is_some_and(|s| s.at < before));
                if !drop_it {
                    kept.insert(k.clone(), v.clone());
                }
            }
            out.insert((*f).to_string(), Value::Object(kept));
        }
    }
    out
}

/// Collects every HLC timestamp in `doc` so the local clock can advance past them.
#[must_use]
pub fn stamps_of(doc: &Doc) -> Vec<i64> {
    let kind = doc.get("kind").and_then(Value::as_str).unwrap_or("");
    let (maps, regs) = schema_for(kind);
    let mut out = Vec::new();
    for f in regs {
        if let Some(s) = doc.get(*f).and_then(stamp_of) {
            out.push(s.at);
        }
    }
    for f in maps {
        if let Some(map) = doc.get(*f).and_then(Value::as_object) {
            for v in map.values() {
                if let Some(e) = v.as_object() {
                    if let Some(at) = e.get("at").and_then(value_as_i64) {
                        out.push(at);
                    }
                    out.push(e.get("posAt").and_then(value_as_i64).unwrap_or(0));
                }
            }
        }
    }
    out
}

/// Serializes any JSON value with deterministically sorted object keys via [`BTreeMap`].
#[must_use]
pub fn canon(v: &Value) -> String {
    match v {
        Value::Array(arr) => {
            let mut out = String::from("[");
            for (i, item) in arr.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&canon(item));
            }
            out.push(']');
            out
        }
        Value::Object(map) => {
            let sorted: BTreeMap<&str, &Value> =
                map.iter().map(|(k, val)| (k.as_str(), val)).collect();
            let mut out = String::from("{");
            for (i, (k, val)) in sorted.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                let encoded_key = serde_json::to_string(k).unwrap_or_else(|_| "\"\"".to_string());
                out.push_str(&encoded_key);
                out.push(':');
                out.push_str(&canon(val));
            }
            out.push('}');
            out
        }
        other => serde_json::to_string(other).unwrap_or_else(|_| "null".to_string()),
    }
}

/// Returns `true` when two documents have identical content (ignoring `rev` and `by`).
#[must_use]
pub fn same_content(a: Option<&Doc>, b: Option<&Doc>) -> bool {
    let (Some(da), Some(db)) = (a, b) else {
        return false;
    };
    let mut ca = da.clone();
    ca.insert("rev".to_string(), Value::from(0));
    ca.insert("by".to_string(), Value::String(String::new()));
    let mut cb = db.clone();
    cb.insert("rev".to_string(), Value::from(0));
    cb.insert("by".to_string(), Value::String(String::new()));
    canon(&Value::Object(ca)) == canon(&Value::Object(cb))
}

fn same_want(want: &Want, existing: Option<&Entry>) -> bool {
    let Some(e) = existing else {
        return false;
    };
    want.iter()
        .all(|(k, wv)| e.get(k).is_some_and(|ev| canon(wv) == canon(ev)))
}

/// Computes map entries that changed locally relative to `shadow`.
///
/// Unknown fields on existing entries are preserved. On a first sync (`first_at` is `Some`),
/// nothing is tombstoned and entries keep the local timestamp returned by `first_at`.
pub fn diff_map<S, F>(
    want: &BTreeMap<String, Want>,
    shadow: Option<&Entry>,
    mut stamp_fn: S,
    tomb: &Want,
    first_at: Option<&F>,
) -> Entry
where
    S: FnMut() -> Stamp,
    F: Fn(&str) -> i64,
{
    let mut out = Entry::new();
    for (k, w) in want {
        let old_entry = shadow.and_then(|s| s.get(k)).and_then(Value::as_object);
        if is_live(old_entry) && same_want(w, old_entry) {
            continue;
        }
        let mut entry = old_entry.cloned().unwrap_or_default();
        for (wk, wv) in w {
            entry.insert(wk.clone(), wv.clone());
        }
        let s = stamp_fn();
        let at = match first_at {
            Some(f) => f(k),
            None => s.at,
        };
        entry.insert("at".to_string(), Value::from(at));
        entry.insert("by".to_string(), Value::String(s.by));
        out.insert(k.clone(), Value::Object(entry));
    }

    if first_at.is_none() {
        if let Some(sh) = shadow {
            for (k, v) in sh {
                let old_entry = v.as_object();
                if is_live(old_entry) && !want.contains_key(k) {
                    let mut entry = tomb.clone();
                    let s = stamp_fn();
                    entry.insert("at".to_string(), Value::from(s.at));
                    entry.insert("by".to_string(), Value::String(s.by));
                    out.insert(k.clone(), Value::Object(entry));
                }
            }
        }
    }

    out
}

/// Inserts a [`Stamp`]'s `at` and `by` fields into an entry.
pub fn apply_stamp(entry: &mut Entry, stamp: &Stamp) {
    entry.insert("at".to_string(), Value::from(stamp.at));
    entry.insert("by".to_string(), Value::String(stamp.by.clone()));
}

/// Builds a register entry `{v, at, by}`.
#[must_use]
pub fn reg_entry(value: Value, stamp: &Stamp) -> Entry {
    let mut m = Entry::new();
    m.insert("v".to_string(), value);
    apply_stamp(&mut m, stamp);
    m
}

// ---- base-62 fractional indexing ----------------------------------------------------------------

fn digit_index(b: u8) -> usize {
    DIGITS.iter().position(|&d| d == b).unwrap_or(0)
}

/// Returns a base-62 fractional index strictly between `a` and `b` (`None` = start/end).
///
/// Keys never end in `'0'`, guaranteeing infinite room between any two distinct keys.
pub fn between(a: Option<&str>, b: Option<&str>) -> Result<String, SyncError> {
    let lo = a.unwrap_or("");
    if let Some(hi) = b {
        if lo >= hi {
            return Err(SyncError::BadInput("positions out of order".to_string()));
        }
    }
    Ok(midpoint(lo, b))
}

fn midpoint(a: &str, b: Option<&str>) -> String {
    let ab = a.as_bytes();
    if let Some(bs) = b {
        let bb = bs.as_bytes();
        let mut n = 0usize;
        while n < bb.len() && ab.get(n).copied().unwrap_or(b'0') == bb[n] {
            n += 1;
        }
        if n > 0 {
            let mut out = bs[..n].to_string();
            let a_tail = a.get(n..).unwrap_or("");
            let b_tail = bs.get(n..).unwrap_or("");
            out.push_str(&midpoint(a_tail, Some(b_tail)));
            return out;
        }
    }
    let da = ab.first().copied().map_or(0, digit_index);
    let db = match b {
        Some(bs) => bs.as_bytes().first().copied().map_or(0, digit_index),
        None => DIGITS.len(),
    };
    if db.saturating_sub(da) > 1 {
        // Match JavaScript's Math.round((da + db) / 2), which rounds halves upward.
        let mid_idx = (da + db).div_ceil(2);
        return char::from(DIGITS[mid_idx.min(DIGITS.len() - 1)]).to_string();
    }
    if let Some(bs) = b {
        if bs.len() > 1 {
            return bs[..1].to_string();
        }
    }
    let mut out = char::from(DIGITS[da.min(DIGITS.len() - 1)]).to_string();
    let a_tail = a.get(1..).unwrap_or("");
    out.push_str(&midpoint(a_tail, None));
    out
}

/// Generates `n` evenly spaced base-62 fractional indices.
#[must_use]
pub fn spread(n: usize) -> Vec<String> {
    if n == 0 {
        return Vec::new();
    }
    let target = (n + 2) as f64;
    let computed = (target.ln() / 62_f64.ln()).ceil();
    let width = (computed as usize).saturating_add(1).max(2);
    let span = 62_u128.saturating_pow(u32::try_from(width).unwrap_or(10));
    let denom = (n + 1) as u128;

    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let mut v = ((i + 1) as u128).saturating_mul(span) / denom;
        let mut buf = vec![b'0'; width];
        for d in (0..width).rev() {
            let rem = usize::try_from(v % 62).unwrap_or(0);
            buf[d] = DIGITS[rem];
            v /= 62;
        }
        while buf.last() == Some(&b'0') {
            buf.pop();
        }
        out.push(String::from_utf8(buf).unwrap_or_default());
    }
    out
}

/// Computes the indices of a longest increasing subsequence in `xs` (patience sorting).
fn lis(xs: &[usize]) -> HashSet<usize> {
    let mut tails: Vec<usize> = Vec::new();
    let mut prev: Vec<Option<usize>> = vec![None; xs.len()];
    for (i, &x) in xs.iter().enumerate() {
        let mut lo = 0usize;
        let mut hi = tails.len();
        while lo < hi {
            let mid = (lo + hi) / 2;
            if xs[tails[mid]] < x {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if lo > 0 {
            prev[i] = Some(tails[lo - 1]);
        }
        if lo == tails.len() {
            tails.push(i);
        } else {
            tails[lo] = i;
        }
    }
    let mut out = HashSet::new();
    let mut cur = tails.last().copied();
    while let Some(idx) = cur {
        out.insert(idx);
        cur = prev[idx];
    }
    out
}

/// Returns a playlist's live track IDs ordered by fractional `pos` (ties broken by numeric ID).
#[must_use]
pub fn order_of(items: &Entry) -> Vec<String> {
    let mut live_items: Vec<(&str, &str, u64)> = items
        .iter()
        .filter_map(|(k, v)| {
            let e = v.as_object()?;
            if is_tomb(e) {
                return None;
            }
            let pos = e.get("pos").and_then(Value::as_str).unwrap_or("");
            let id = k.parse::<u64>().unwrap_or(0);
            Some((k.as_str(), pos, id))
        })
        .collect();
    live_items.sort_by(|a, b| a.1.cmp(b.1).then_with(|| a.2.cmp(&b.2)));
    live_items
        .into_iter()
        .map(|(k, _, _)| k.to_string())
        .collect()
}

/// Computes new fractional positions only for moved or added tracks using LIS stability.
///
/// Falls back to [`spread`] when duplicate/out-of-order positions exist or any new key exceeds
/// 16 characters.
#[must_use]
pub fn place_order(order: &[String], shadow_items: &Entry) -> BTreeMap<String, String> {
    let was = order_of(shadow_items);
    let index: HashMap<&str, usize> = was
        .iter()
        .enumerate()
        .map(|(i, k)| (k.as_str(), i))
        .collect();
    let known: Vec<(&str, usize)> = order
        .iter()
        .filter_map(|k| index.get(k.as_str()).map(|&at| (k.as_str(), at)))
        .collect();
    let known_ats: Vec<usize> = known.iter().map(|(_, at)| *at).collect();
    let keep_idxs = lis(&known_ats);
    let keep: HashSet<&str> = keep_idxs
        .into_iter()
        .filter_map(|j| known.get(j).map(|(k, _)| *k))
        .collect();

    let pos_of = |k: &str| -> &str {
        shadow_items
            .get(k)
            .and_then(Value::as_object)
            .and_then(|e| e.get("pos"))
            .and_then(Value::as_str)
            .unwrap_or("")
    };

    let mut out = BTreeMap::new();
    let mut prev: Option<String> = None;
    let mut ok = true;

    for (i, k) in order.iter().enumerate() {
        let existing_pos = pos_of(k);
        if keep.contains(k.as_str())
            && !existing_pos.is_empty()
            && prev.as_deref().is_none_or(|p| existing_pos > p)
        {
            prev = Some(existing_pos.to_string());
            continue;
        }
        let mut next: Option<&str> = None;
        for candidate in &order[i + 1..] {
            let p = pos_of(candidate);
            if keep.contains(candidate.as_str()) && !p.is_empty() {
                next = Some(p);
                break;
            }
        }
        match between(prev.as_deref(), next) {
            Ok(p) => {
                if p.len() > 16 {
                    ok = false;
                    break;
                }
                out.insert(k.clone(), p.clone());
                prev = Some(p);
            }
            Err(_) => {
                ok = false;
                break;
            }
        }
    }

    if ok {
        return out;
    }

    let fresh = spread(order.len());
    order.iter().cloned().zip(fresh).collect()
}
