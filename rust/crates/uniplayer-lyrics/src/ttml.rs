//! TTML lyrics parser supporting word/syllable timing and background vocals.
//!
//! Ports `src/main/ttml.ts` using `roxmltree` for XML parsing and entity decoding.

use std::sync::LazyLock;

use regex::Regex;
use roxmltree::{Document, Node};
use serde::{Deserialize, Serialize};
use uniplayer_types::LyricWord;

/// One parsed line from a TTML lyrics document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TtmlLine {
    /// Line start time in seconds.
    pub t: f64,
    /// Line end time in seconds.
    pub end: f64,
    /// Joined line text with collapsed whitespace.
    pub text: String,
    /// Individual timed words or syllables when the document carries timed spans.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub words: Option<Vec<LyricWord>>,
}

static ENTITY_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?i)&(#x[0-9a-f]+|#\d+|[a-z]+);").ok());

static WS_RE: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"\s+").ok());

static TT_OPEN_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?i)<tt\b([^>]*)>").ok());

fn collapse_ws(s: &str) -> String {
    if let Some(re) = WS_RE.as_ref() {
        re.replace_all(s, " ").into_owned()
    } else {
        s.split_whitespace().collect::<Vec<_>>().join(" ")
    }
}

/// Decodes common HTML/XML named and numeric character entities.
///
/// Mirrors `decodeEntities` in `src/main/ttml.ts`. Unknown entities and out-of-range code points
/// are left unchanged.
#[must_use]
pub fn decode_entities(s: &str) -> String {
    let Some(re) = ENTITY_RE.as_ref() else {
        return s.to_owned();
    };
    re.replace_all(s, |caps: &regex::Captures<'_>| {
        let Some(whole) = caps.get(0).map(|m| m.as_str()) else {
            return String::new();
        };
        let Some(entity) = caps.get(1).map(|m| m.as_str()) else {
            return whole.to_owned();
        };
        if let Some(rest) = entity.strip_prefix('#') {
            let parsed = if let Some(hex) = rest.strip_prefix(['x', 'X']) {
                u32::from_str_radix(hex, 16).ok()
            } else {
                rest.parse::<u32>().ok()
            };
            if let Some(code) = parsed {
                if code > 0 && code <= 0x10_FFFF {
                    if let Some(ch) = char::from_u32(code) {
                        return ch.to_string();
                    }
                }
            }
            return whole.to_owned();
        }
        match entity.to_ascii_lowercase().as_str() {
            "amp" => "&".to_owned(),
            "lt" => "<".to_owned(),
            "gt" => ">".to_owned(),
            "quot" => "\"".to_owned(),
            "apos" => "'".to_owned(),
            "nbsp" => " ".to_owned(),
            _ => whole.to_owned(),
        }
    })
    .into_owned()
}

/// Parses TTML timestamps (`"00:01:30.500"`, `"1:16.656"`, `"12.5"`, `"12.5s"`) into seconds.
///
/// Returns `f64::NAN` when the input is missing or unreadable.
#[must_use]
pub fn parse_time(v: Option<&str>) -> f64 {
    let Some(raw) = v else {
        return f64::NAN;
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return f64::NAN;
    }
    let s = trimmed.strip_suffix('s').unwrap_or(trimmed);
    if s.is_empty() {
        return f64::NAN;
    }
    let mut acc = 0.0_f64;
    for part in s.split(':') {
        let Ok(n) = part.parse::<f64>() else {
            return f64::NAN;
        };
        if !n.is_finite() {
            return f64::NAN;
        }
        acc = acc * 60.0 + n;
    }
    acc
}

/// Ensures fragments using common TTML namespace prefixes (`ttm:`, `tts:`, `ttp:`, `itunes:`)
/// without declaring them can still be parsed by strict XML (`roxmltree`).
fn prepare_xml(ttml: &str) -> String {
    let normalized = ttml.replace("&nbsp;", "&#160;");
    let Some(re) = TT_OPEN_RE.as_ref() else {
        return normalized;
    };
    let Some(caps) = re.captures(&normalized) else {
        return normalized;
    };
    let Some(full) = caps.get(0) else {
        return normalized;
    };
    let attrs = caps.get(1).map_or("", |m| m.as_str());
    let mut extra = String::new();
    let namespaces = [
        ("ttm", "http://www.w3.org/ns/ttml#metadata"),
        ("tts", "http://www.w3.org/ns/ttml#styling"),
        ("ttp", "http://www.w3.org/ns/ttml#parameter"),
        ("itunes", "http://music.apple.com/lyric-ttml-internal"),
    ];
    for (prefix, uri) in namespaces {
        let decl = format!("xmlns:{prefix}=");
        let use_pat = format!("{prefix}:");
        if normalized.contains(&use_pat) && !attrs.contains(&decl) {
            extra.push_str(&format!(" xmlns:{prefix}=\"{uri}\""));
        }
    }
    if extra.is_empty() {
        return normalized;
    }
    let mut out = String::with_capacity(normalized.len() + extra.len());
    out.push_str(&normalized[..full.start()]);
    out.push_str("<tt");
    out.push_str(attrs);
    out.push_str(&extra);
    out.push('>');
    out.push_str(&normalized[full.end()..]);
    out
}

fn is_bg_span(node: Node<'_, '_>) -> bool {
    node.attributes()
        .any(|a| a.name() == "role" && a.value() == "x-bg" && a.namespace().is_some())
}

struct OpenSpan {
    timed: bool,
    bg: bool,
    begin: f64,
    end: f64,
    text: String,
}

fn walk_p_children(
    node: Node<'_, '_>,
    stack: &mut Vec<OpenSpan>,
    words: &mut Vec<LyricWord>,
    loose: &mut String,
) {
    for child in node.children() {
        if child.is_text() {
            let Some(raw) = child.text() else {
                continue;
            };
            if let Some(open) = stack.iter_mut().rev().find(|s| s.timed) {
                open.text.push_str(raw);
            } else if let Some(last) = words.last_mut() {
                last.text.push_str(&collapse_ws(raw));
            } else {
                loose.push_str(raw);
            }
        } else if child.is_element() {
            let tag = child.tag_name().name();
            if tag.eq_ignore_ascii_case("span") {
                let begin = parse_time(child.attribute("begin"));
                let end = parse_time(child.attribute("end"));
                let parent_bg = stack.last().is_some_and(|s| s.bg);
                let bg = is_bg_span(child) || parent_bg;
                stack.push(OpenSpan {
                    timed: begin.is_finite(),
                    bg,
                    begin,
                    end,
                    text: String::new(),
                });
                walk_p_children(child, stack, words, loose);
                if let Some(top) = stack.pop() {
                    if top.timed {
                        if !top.text.trim().is_empty() {
                            words.push(LyricWord {
                                t: top.begin,
                                end: if top.end.is_finite() {
                                    top.end
                                } else {
                                    top.begin
                                },
                                text: top.text,
                                bg: if top.bg { Some(true) } else { None },
                            });
                        } else if let Some(last) = words.last_mut() {
                            last.text.push_str(&top.text);
                        }
                    }
                }
            } else if tag.eq_ignore_ascii_case("br") {
                if let Some(last) = words.last_mut() {
                    last.text.push(' ');
                } else {
                    loose.push(' ');
                }
            } else {
                walk_p_children(child, stack, words, loose);
            }
        }
    }
}

fn read_line(p: Node<'_, '_>) -> Option<TtmlLine> {
    let mut stack = Vec::new();
    let mut words = Vec::new();
    let mut loose = String::new();
    walk_p_children(p, &mut stack, &mut words, &mut loose);

    let begin = parse_time(p.attribute("begin"));
    let end = parse_time(p.attribute("end"));

    if let (Some(first), Some(last)) = (words.first(), words.last()) {
        let joined: String = words.iter().map(|w| w.text.as_str()).collect();
        let text = collapse_ws(&joined).trim().to_owned();
        let t = if begin.is_finite() { begin } else { first.t };
        let line_end = if end.is_finite() { end } else { last.end };
        return Some(TtmlLine {
            t,
            end: line_end,
            text,
            words: Some(words),
        });
    }

    let text = collapse_ws(&loose).trim().to_owned();
    if !begin.is_finite() {
        return None;
    }
    Some(TtmlLine {
        t: begin,
        end: if end.is_finite() { end } else { begin },
        text,
        words: None,
    })
}

/// Parses all `<p>` lines inside a TTML document's `<body>`, sorted by start time.
///
/// Returns an empty vector when the document is malformed or contains no usable lines.
#[must_use]
pub fn parse_ttml(ttml: &str) -> Vec<TtmlLine> {
    let prepared = prepare_xml(ttml);
    let Ok(doc) = Document::parse(&prepared) else {
        return Vec::new();
    };
    let body = doc
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name().eq_ignore_ascii_case("body"))
        .unwrap_or_else(|| doc.root_element());
    let mut lines = Vec::new();
    for node in body.descendants() {
        if node.is_element() && node.tag_name().name().eq_ignore_ascii_case("p") {
            if let Some(line) = read_line(node) {
                let has_words = line.words.as_ref().is_some_and(|w| !w.is_empty());
                if !line.text.is_empty() || has_words {
                    lines.push(line);
                }
            }
        }
    }
    lines.sort_by(|a, b| a.t.total_cmp(&b.t));
    lines
}

/// Returns `true` when the parsed document carries per-word timing rather than line-only timing.
#[must_use]
pub fn word_timed(lines: &[TtmlLine]) -> bool {
    lines
        .iter()
        .any(|l| l.words.as_ref().is_some_and(|w| w.len() > 1))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn times_in_every_ttml_form() {
        assert_eq!(parse_time(Some("00:01:30.500")), 90.5);
        assert_eq!(parse_time(Some("1:16.656")), 76.656);
        assert_eq!(parse_time(Some("12.5")), 12.5);
        assert_eq!(parse_time(Some("12.5s")), 12.5);
        assert!(parse_time(Some("soon")).is_nan());
        assert!(parse_time(None).is_nan());
    }

    #[test]
    fn entities_decoded() {
        assert_eq!(
            decode_entities("rock &amp; roll &#39;n&#x27; &quot;x&quot;"),
            "rock & roll 'n' \"x\""
        );
        assert_eq!(decode_entities("a&nbsp;b &unknown;"), "a b &unknown;");
    }

    #[test]
    fn word_timed_lines_keep_spaces_and_background_vocals() {
        let ttml = r#"<tt><body><div><p begin="0:05.000" end="0:07.000" ttm:agent="v1"><span begin="0:05.000" end="0:05.500">word </span><span begin="0:05.500" end="0:06.000">one</span> <span ttm:role="x-bg"><span begin="0:06.000" end="0:07.000">(echo)</span></span></p><p begin="0:08.000" end="0:09.000"><span begin="0:08.000" end="0:08.400">be</span><span begin="0:08.400" end="0:09.000">cause</span></p></div></body></tt>"#;
        let lines = parse_ttml(ttml);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].text, "word one (echo)");
        let words: Vec<(f64, &str, bool)> = lines[0]
            .words
            .as_deref()
            .unwrap()
            .iter()
            .map(|w| (w.t, w.text.as_str(), w.bg.unwrap_or(false)))
            .collect();
        assert_eq!(
            words,
            vec![
                (5.0, "word ", false),
                (5.5, "one ", false),
                (6.0, "(echo)", true),
            ]
        );
        // Syllables of one word stay together.
        assert_eq!(lines[1].text, "because");
        assert!(word_timed(&lines));
    }

    #[test]
    fn line_timed_lines() {
        let ttml = r#"<tt><body><div><p begin="00:00:01.320" end="00:00:03.410">I&apos;ve been so sober</p></div></body></tt>"#;
        let lines = parse_ttml(ttml);
        assert_eq!(
            lines,
            vec![TtmlLine {
                t: 1.32,
                end: 3.41,
                text: "I've been so sober".to_owned(),
                words: None,
            }]
        );
        assert!(!word_timed(&lines));
    }

    #[test]
    fn declared_namespace_and_sorting_work() {
        let ttml = r#"<tt xmlns="http://www.w3.org/ns/ttml" xmlns:ttm="http://www.w3.org/ns/ttml#metadata"><body><div><p begin="10s" end="12s">second</p><p begin="2s" end="4s"><span ttm:role="x-bg"><span begin="2s" end="4s">(oh)</span></span></p></div></body></tt>"#;
        let lines = parse_ttml(ttml);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].text, "(oh)");
        assert_eq!(lines[0].words.as_deref().unwrap()[0].bg, Some(true));
        assert_eq!(lines[1].text, "second");
    }
}
