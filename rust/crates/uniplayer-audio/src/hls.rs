//! Pure Rust HLS M3U8 playlist parser supporting master and media playlists.
//!
//! Handles `#EXT-X-MAP` initialization segments used by SoundCloud's fragmented MP4/AAC streams,
//! `#EXT-X-BYTERANGE`, `#EXTINF` duration accumulation, and relative URL resolution against the
//! playlist's base URL.

use std::fmt;

use url::Url;

/// Error returned when parsing an HLS M3U8 playlist fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HlsParseError {
    /// The playlist did not begin with the required `#EXTM3U` header.
    MissingHeader,
    /// The supplied base URL could not be parsed.
    InvalidBaseUrl(String),
    /// A segment, init map, or variant URI could not be resolved against the base URL.
    InvalidUri {
        /// Raw URI string from the playlist.
        raw: String,
        /// Reason resolution failed.
        reason: String,
    },
    /// A playlist tag had malformed attribute or numeric syntax.
    InvalidAttribute {
        /// Tag name such as `#EXTINF` or `#EXT-X-MAP`.
        tag: &'static str,
        /// Raw attribute payload.
        value: String,
    },
}

impl fmt::Display for HlsParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingHeader => f.write_str("HLS playlist is missing the #EXTM3U header"),
            Self::InvalidBaseUrl(msg) => write!(f, "invalid HLS base URL: {msg}"),
            Self::InvalidUri { raw, reason } => {
                write!(f, "invalid HLS URI '{raw}': {reason}")
            }
            Self::InvalidAttribute { tag, value } => {
                write!(f, "invalid attribute for {tag}: '{value}'")
            }
        }
    }
}

impl std::error::Error for HlsParseError {}

/// Optional byte range (`length[@offset]`) for `#EXT-X-MAP` or `#EXT-X-BYTERANGE`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HlsByteRange {
    /// Number of bytes to read.
    pub length: u64,
    /// Starting byte offset, or `None` to continue immediately after the previous range.
    pub offset: Option<u64>,
}

/// Initialization segment declared by `#EXT-X-MAP` (required for fMP4/AAC playback).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HlsInitSegment {
    /// Absolute URL to the initialization segment.
    pub uri: String,
    /// Optional byte range within the initialization resource.
    pub byte_range: Option<HlsByteRange>,
}

/// Individual media segment declared by `#EXTINF`.
#[derive(Debug, Clone, PartialEq)]
pub struct HlsSegment {
    /// Absolute URL to the media segment.
    pub uri: String,
    /// Segment duration in seconds.
    pub duration_sec: f64,
    /// Optional byte range within the segment resource.
    pub byte_range: Option<HlsByteRange>,
}

/// Variant stream entry inside an HLS master playlist (`#EXT-X-STREAM-INF`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HlsVariant {
    /// Absolute URL to the variant's media playlist.
    pub uri: String,
    /// Peak bitrate in bits per second reported by `BANDWIDTH`.
    pub bandwidth: u64,
    /// Optional `CODECS` attribute value.
    pub codecs: Option<String>,
}

/// Parsed HLS media playlist containing resolved segment URLs and total duration.
#[derive(Debug, Clone, PartialEq)]
pub struct HlsMediaPlaylist {
    /// Maximum segment duration declared by `#EXT-X-TARGETDURATION`.
    pub target_duration_sec: Option<f64>,
    /// Starting sequence number declared by `#EXT-X-MEDIA-SEQUENCE`.
    pub media_sequence: u64,
    /// Optional `#EXT-X-MAP` initialization segment (fMP4/AAC).
    pub init_segment: Option<HlsInitSegment>,
    /// Ordered list of media segments with absolute URLs.
    pub segments: Vec<HlsSegment>,
    /// Sum of all segment durations in seconds.
    pub total_duration_sec: f64,
    /// Whether `#EXT-X-ENDLIST` was present.
    pub is_vod: bool,
}

/// Top-level result returned by [`parse_playlist`].
#[derive(Debug, Clone, PartialEq)]
pub enum HlsPlaylist {
    /// Master playlist listing one or more bitrate/codec variants.
    Master(Vec<HlsVariant>),
    /// Media playlist listing playable audio segments.
    Media(HlsMediaPlaylist),
}

/// Selects the highest-bandwidth variant from a master playlist.
#[must_use]
pub fn best_variant(variants: &[HlsVariant]) -> Option<&HlsVariant> {
    variants.iter().max_by_key(|v| v.bandwidth)
}

/// Parses an HLS byte-range specification of the form `length` or `length@offset`.
#[must_use]
pub fn parse_byte_range(raw: &str) -> Option<HlsByteRange> {
    let trimmed = raw.trim();
    if let Some((len_str, off_str)) = trimmed.split_once('@') {
        let length = len_str.trim().parse::<u64>().ok()?;
        let offset = off_str.trim().parse::<u64>().ok()?;
        Some(HlsByteRange {
            length,
            offset: Some(offset),
        })
    } else {
        let length = trimmed.parse::<u64>().ok()?;
        Some(HlsByteRange {
            length,
            offset: None,
        })
    }
}

/// Parses an HLS master or media `.m3u8` playlist, resolving all relative URIs against `base_url`.
pub fn parse_playlist(input: &str, base_url: &str) -> Result<HlsPlaylist, HlsParseError> {
    let base =
        Url::parse(base_url).map_err(|err| HlsParseError::InvalidBaseUrl(err.to_string()))?;
    let cleaned = input.strip_prefix('\u{feff}').unwrap_or(input);

    let mut lines = cleaned
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty());

    match lines.next() {
        Some("#EXTM3U") => {}
        _ => return Err(HlsParseError::MissingHeader),
    }

    let mut variants: Vec<HlsVariant> = Vec::new();
    let mut segments: Vec<HlsSegment> = Vec::new();
    let mut target_duration_sec: Option<f64> = None;
    let mut media_sequence: u64 = 0;
    let mut init_segment: Option<HlsInitSegment> = None;
    let mut is_vod = false;

    let mut pending_variant: Option<(u64, Option<String>)> = None;
    let mut pending_duration: Option<f64> = None;
    let mut pending_byte_range: Option<HlsByteRange> = None;

    for line in lines {
        if let Some(rest) = line.strip_prefix("#EXT-X-STREAM-INF:") {
            let mut bandwidth = 0_u64;
            let mut codecs: Option<String> = None;
            for (key, value) in parse_attributes(rest) {
                match key {
                    "BANDWIDTH" => {
                        bandwidth =
                            value
                                .parse::<u64>()
                                .map_err(|_| HlsParseError::InvalidAttribute {
                                    tag: "#EXT-X-STREAM-INF",
                                    value: value.to_string(),
                                })?;
                    }
                    "CODECS" => codecs = Some(value.to_string()),
                    _ => {}
                }
            }
            pending_variant = Some((bandwidth, codecs));
        } else if let Some(rest) = line.strip_prefix("#EXT-X-TARGETDURATION:") {
            let secs = rest
                .trim()
                .parse::<f64>()
                .map_err(|_| HlsParseError::InvalidAttribute {
                    tag: "#EXT-X-TARGETDURATION",
                    value: rest.to_string(),
                })?;
            target_duration_sec = Some(secs.max(0.0));
        } else if let Some(rest) = line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
            media_sequence =
                rest.trim()
                    .parse::<u64>()
                    .map_err(|_| HlsParseError::InvalidAttribute {
                        tag: "#EXT-X-MEDIA-SEQUENCE",
                        value: rest.to_string(),
                    })?;
        } else if let Some(rest) = line.strip_prefix("#EXT-X-MAP:") {
            let mut uri_raw: Option<&str> = None;
            let mut byte_range: Option<HlsByteRange> = None;
            for (key, value) in parse_attributes(rest) {
                match key {
                    "URI" => uri_raw = Some(value),
                    "BYTERANGE" => {
                        byte_range = Some(parse_byte_range(value).ok_or_else(|| {
                            HlsParseError::InvalidAttribute {
                                tag: "#EXT-X-MAP",
                                value: value.to_string(),
                            }
                        })?);
                    }
                    _ => {}
                }
            }
            let raw = uri_raw.ok_or_else(|| HlsParseError::InvalidAttribute {
                tag: "#EXT-X-MAP",
                value: rest.to_string(),
            })?;
            let resolved = resolve_uri(&base, raw)?;
            init_segment = Some(HlsInitSegment {
                uri: resolved,
                byte_range,
            });
        } else if let Some(rest) = line.strip_prefix("#EXT-X-BYTERANGE:") {
            pending_byte_range =
                Some(
                    parse_byte_range(rest).ok_or_else(|| HlsParseError::InvalidAttribute {
                        tag: "#EXT-X-BYTERANGE",
                        value: rest.to_string(),
                    })?,
                );
        } else if let Some(rest) = line.strip_prefix("#EXTINF:") {
            let duration_str = rest.split(',').next().unwrap_or(rest).trim();
            let secs =
                duration_str
                    .parse::<f64>()
                    .map_err(|_| HlsParseError::InvalidAttribute {
                        tag: "#EXTINF",
                        value: rest.to_string(),
                    })?;
            pending_duration = Some(if secs.is_finite() { secs.max(0.0) } else { 0.0 });
        } else if line == "#EXT-X-ENDLIST" {
            is_vod = true;
        } else if line.starts_with('#') {
            // Ignore informational or unsupported tags (e.g., #EXT-X-VERSION, #EXT-X-PLAYLIST-TYPE).
        } else if let Some((bandwidth, codecs)) = pending_variant.take() {
            variants.push(HlsVariant {
                uri: resolve_uri(&base, line)?,
                bandwidth,
                codecs,
            });
        } else if let Some(duration_sec) = pending_duration.take() {
            segments.push(HlsSegment {
                uri: resolve_uri(&base, line)?,
                duration_sec,
                byte_range: pending_byte_range.take(),
            });
        }
    }

    if !variants.is_empty() && segments.is_empty() {
        return Ok(HlsPlaylist::Master(variants));
    }

    let total_duration_sec = segments.iter().map(|seg| seg.duration_sec).sum();
    Ok(HlsPlaylist::Media(HlsMediaPlaylist {
        target_duration_sec,
        media_sequence,
        init_segment,
        segments,
        total_duration_sec,
        is_vod,
    }))
}

fn resolve_uri(base: &Url, raw: &str) -> Result<String, HlsParseError> {
    base.join(raw)
        .map(|url| url.to_string())
        .map_err(|err| HlsParseError::InvalidUri {
            raw: raw.to_string(),
            reason: err.to_string(),
        })
}

/// Parses comma-separated `KEY=VALUE` HLS attribute lists while respecting quoted strings.
fn parse_attributes(input: &str) -> Vec<(&str, &str)> {
    let mut attrs = Vec::new();
    let bytes = input.as_bytes();
    let mut start = 0_usize;
    let mut in_quotes = false;

    for (idx, &byte) in bytes.iter().enumerate() {
        match byte {
            b'"' => in_quotes = !in_quotes,
            b',' if !in_quotes => {
                if let Some(pair) = parse_single_attribute(&input[start..idx]) {
                    attrs.push(pair);
                }
                start = idx + 1;
            }
            _ => {}
        }
    }
    if start < input.len() {
        if let Some(pair) = parse_single_attribute(&input[start..]) {
            attrs.push(pair);
        }
    }
    attrs
}

fn parse_single_attribute(part: &str) -> Option<(&str, &str)> {
    let (raw_key, raw_value) = part.split_once('=')?;
    let key = raw_key.trim();
    let value = raw_value.trim();
    let unquoted = value
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(value);
    Some((key, unquoted))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn parses_media_playlist_with_ext_x_map_and_relative_urls() {
        let m3u8 = "\u{feff}#EXTM3U
#EXT-X-VERSION:7
#EXT-X-TARGETDURATION:10
#EXT-X-MEDIA-SEQUENCE:0
#EXT-X-MAP:URI=\"init.mp4\",BYTERANGE=\"720@0\"
#EXTINF:10.000,
segments/seg_000.m4s
#EXTINF:10.000,
../other/seg_001.m4s?Policy=abc,123
#EXT-X-BYTERANGE:4096@1024
#EXTINF:5.5,Track tail
https://cdn.example.com/abs/seg_002.m4s
#EXT-X-ENDLIST
";
        let base = "https://cf-hls-media.sndcdn.com/playlist/track/index.m3u8";
        let parsed = parse_playlist(m3u8, base).unwrap();

        let HlsPlaylist::Media(media) = parsed else {
            panic!("expected media playlist");
        };
        assert!(media.is_vod);
        assert_eq!(media.target_duration_sec, Some(10.0));
        assert_eq!(media.media_sequence, 0);
        assert!((media.total_duration_sec - 25.5).abs() < 1e-6);

        let init = media.init_segment.unwrap();
        assert_eq!(
            init.uri,
            "https://cf-hls-media.sndcdn.com/playlist/track/init.mp4"
        );
        assert_eq!(
            init.byte_range,
            Some(HlsByteRange {
                length: 720,
                offset: Some(0)
            })
        );

        assert_eq!(media.segments.len(), 3);
        assert_eq!(
            media.segments[0].uri,
            "https://cf-hls-media.sndcdn.com/playlist/track/segments/seg_000.m4s"
        );
        assert_eq!(
            media.segments[1].uri,
            "https://cf-hls-media.sndcdn.com/playlist/other/seg_001.m4s?Policy=abc,123"
        );
        assert_eq!(
            media.segments[2].uri,
            "https://cdn.example.com/abs/seg_002.m4s"
        );
        assert_eq!(
            media.segments[2].byte_range,
            Some(HlsByteRange {
                length: 4096,
                offset: Some(1024)
            })
        );
    }

    #[test]
    fn parses_master_playlist_and_picks_best_variant() {
        let m3u8 = "#EXTM3U
#EXT-X-STREAM-INF:BANDWIDTH=64000,CODECS=\"mp4a.40.5\"
low/index.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=160000,CODECS=\"mp4a.40.2,mp4a.40.5\"
high/index.m3u8
";
        let base = "https://cdn.example.com/hls/master.m3u8";
        let HlsPlaylist::Master(variants) = parse_playlist(m3u8, base).unwrap() else {
            panic!("expected master playlist");
        };
        assert_eq!(variants.len(), 2);
        let best = best_variant(&variants).unwrap();
        assert_eq!(best.bandwidth, 160_000);
        assert_eq!(best.uri, "https://cdn.example.com/hls/high/index.m3u8");
        assert_eq!(best.codecs.as_deref(), Some("mp4a.40.2,mp4a.40.5"));
    }

    #[test]
    fn rejects_playlist_without_header() {
        let err = parse_playlist("segment_0.ts\n", "https://example.com/a.m3u8").unwrap_err();
        assert_eq!(err, HlsParseError::MissingHeader);
    }

    #[test]
    fn parses_byte_range_with_and_without_offset() {
        assert_eq!(
            parse_byte_range("1024@512"),
            Some(HlsByteRange {
                length: 1024,
                offset: Some(512)
            })
        );
        assert_eq!(
            parse_byte_range("2048"),
            Some(HlsByteRange {
                length: 2048,
                offset: None
            })
        );
        assert_eq!(parse_byte_range("bad"), None);
    }
}
