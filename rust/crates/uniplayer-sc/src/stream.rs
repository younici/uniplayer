//! Transcoding selection and signed stream URL resolution.
//!
//! 1:1 port of `src/main/soundcloud/stream.ts` plus signed URL resolution and preview detection.

use serde::Deserialize;
use uniplayer_core::CoreError;
use uniplayer_types::{StreamInfo, StreamProtocol, StreamQuality};
use url::Url;

use crate::http::{RequestOptions, ScHttp};
use crate::mappers::{RawTranscoding, is_playable};

#[derive(Clone, Copy)]
enum TranscodingPreference {
    Playback,
    Download,
}

fn transcoding_score(
    t: &RawTranscoding,
    quality: StreamQuality,
    pref: TranscodingPreference,
) -> i32 {
    let protocol = t
        .format
        .as_ref()
        .and_then(|f| f.protocol.as_deref())
        .unwrap_or("");
    let mime = t
        .format
        .as_ref()
        .and_then(|f| f.mime_type.as_deref())
        .unwrap_or("");
    let preset = t.preset.as_deref().unwrap_or("");
    let combined = format!("{mime}{preset}");
    let is_aac_hls = protocol == "hls"
        && (combined.contains("mp4a")
            || combined.contains("audio/mp4")
            || combined.contains("aac"));

    let mut score = match pref {
        TranscodingPreference::Playback => {
            if is_aac_hls {
                300
            } else if protocol == "progressive" {
                200
            } else if protocol == "hls" {
                100
            } else {
                0
            }
        }
        TranscodingPreference::Download => {
            if protocol == "progressive" {
                350
            } else if is_aac_hls {
                300
            } else if protocol == "hls" {
                250
            } else {
                0
            }
        }
    };

    match quality {
        StreamQuality::High => {
            if t.quality.as_deref() == Some("hq") {
                score += 20;
            }
            if preset.contains("160") {
                score += 10;
            }
        }
        StreamQuality::Low => {
            if preset.contains("96") || t.quality.as_deref() == Some("lq") {
                score += 20;
            }
        }
    }

    if t.snipped == Some(true) {
        score -= 1000;
    }
    score
}

/// Picks the best playable transcoding for the requested [`StreamQuality`].
///
/// Order: AAC HLS (preferring `hq`/`160` for [`StreamQuality::High`], `96`/`lq` for
/// [`StreamQuality::Low`]), progressive MP3, then MP3 HLS. Full streams always beat 30-second
/// snippets.
#[must_use]
pub fn pick_transcoding(
    list: &[RawTranscoding],
    quality: StreamQuality,
) -> Option<&RawTranscoding> {
    list.iter()
        .filter(|t| is_playable(t))
        .max_by_key(|t| transcoding_score(t, quality, TranscodingPreference::Playback))
}

/// Picks the best playable transcoding for offline downloading.
///
/// Prefers seekable single-file progressive MP3 (`350`) first, then AAC HLS (`300`), then MP3 HLS
/// (`250`), applying quality bonuses and preferring full streams over 30-second snippets.
#[must_use]
pub fn pick_download_transcoding(
    list: &[RawTranscoding],
    quality: StreamQuality,
) -> Option<&RawTranscoding> {
    list.iter()
        .filter(|t| is_playable(t))
        .max_by_key(|t| transcoding_score(t, quality, TranscodingPreference::Download))
}

/// Returns `true` when the resolved CDN URL host indicates a 30-second preview stream.
#[must_use]
pub fn is_preview_url(raw_url: &str) -> bool {
    Url::parse(raw_url)
        .ok()
        .and_then(|u| {
            u.host_str()
                .map(|h| h.to_ascii_lowercase().contains("preview"))
        })
        .unwrap_or(false)
}

#[derive(Debug, Deserialize)]
struct SignedStreamResponse {
    url: Option<String>,
}

/// Resolves a signed, short-lived CDN stream URL for `transcoding`.
pub async fn resolve_stream_url(
    http: &ScHttp,
    transcoding: &RawTranscoding,
    track_authorization: &str,
) -> Result<StreamInfo, CoreError> {
    let params = [("track_authorization", track_authorization.to_string())];
    let res: SignedStreamResponse = http
        .json(&transcoding.url, &params, RequestOptions::default())
        .await?;
    let stream_url = res.url.ok_or_else(|| {
        CoreError::ApiChanged("unexpected SoundCloud response: stream without url".to_string())
    })?;
    let protocol = if transcoding
        .format
        .as_ref()
        .and_then(|f| f.protocol.as_deref())
        == Some("hls")
    {
        StreamProtocol::Hls
    } else {
        StreamProtocol::Progressive
    };
    let mime = transcoding
        .format
        .as_ref()
        .and_then(|f| f.mime_type.clone())
        .unwrap_or_default();
    let snipped = transcoding.snipped == Some(true) || is_preview_url(&stream_url);
    Ok(StreamInfo {
        url: stream_url,
        protocol,
        mime,
        snipped,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::mappers::RawFormat;

    fn tc(
        protocol: &str,
        mime: &str,
        preset: &str,
        quality: &str,
        snipped: bool,
    ) -> RawTranscoding {
        RawTranscoding {
            url: format!("https://api-v2.soundcloud.com/media/{preset}"),
            preset: Some(preset.to_string()),
            snipped: Some(snipped),
            quality: Some(quality.to_string()),
            format: Some(RawFormat {
                protocol: Some(protocol.to_string()),
                mime_type: Some(mime.to_string()),
            }),
        }
    }

    #[test]
    fn prefers_aac_hls_respecting_quality_and_full_over_snippet() {
        let list = vec![
            tc("hls", "audio/mpeg", "mp3_1_0", "sq", false),
            tc("progressive", "audio/mpeg", "mp3_1_0", "sq", false),
            tc(
                "hls",
                "audio/mp4; codecs=\"mp4a.40.2\"",
                "aac_96k",
                "lq",
                false,
            ),
            tc(
                "hls",
                "audio/mp4; codecs=\"mp4a.40.2\"",
                "aac_160k",
                "hq",
                false,
            ),
        ];
        assert_eq!(
            pick_transcoding(&list, StreamQuality::High).and_then(|t| t.preset.as_deref()),
            Some("aac_160k")
        );
        assert_eq!(
            pick_transcoding(&list, StreamQuality::Low).and_then(|t| t.preset.as_deref()),
            Some("aac_96k")
        );

        let with_snippet = vec![
            tc(
                "hls",
                "audio/mp4; codecs=\"mp4a.40.2\"",
                "aac_160k",
                "hq",
                true,
            ),
            tc("progressive", "audio/mpeg", "mp3_1_0", "sq", false),
        ];
        assert_eq!(
            pick_transcoding(&with_snippet, StreamQuality::High).and_then(|t| t
                .format
                .as_ref()?
                .protocol
                .as_deref()),
            Some("progressive")
        );
    }

    #[test]
    fn detects_preview_hosts() {
        assert!(is_preview_url(
            "https://cf-preview-media.sndcdn.com/abc.m3u8"
        ));
        assert!(!is_preview_url("https://cf-hls-media.sndcdn.com/abc.m3u8"));
    }

    #[test]
    fn download_transcoding_prefers_progressive_then_aac_hls_then_mp3_hls() {
        let list = vec![
            tc("hls", "audio/mpeg", "mp3_1_0", "sq", false),
            tc(
                "hls",
                "audio/mp4; codecs=\"mp4a.40.2\"",
                "aac_160k",
                "hq",
                false,
            ),
            tc("progressive", "audio/mpeg", "mp3_1_0", "sq", false),
        ];
        assert_eq!(
            pick_download_transcoding(&list, StreamQuality::High).and_then(|t| t
                .format
                .as_ref()?
                .protocol
                .as_deref()),
            Some("progressive")
        );

        let hls_only = vec![
            tc("hls", "audio/mpeg", "mp3_1_0", "sq", false),
            tc(
                "hls",
                "audio/mp4; codecs=\"mp4a.40.2\"",
                "aac_160k",
                "hq",
                false,
            ),
        ];
        assert_eq!(
            pick_download_transcoding(&hls_only, StreamQuality::High)
                .and_then(|t| t.preset.as_deref()),
            Some("aac_160k")
        );

        let snipped_progressive = vec![
            tc("progressive", "audio/mpeg", "mp3_1_0", "sq", true),
            tc("hls", "audio/mpeg", "mp3_1_0", "sq", false),
        ];
        assert_eq!(
            pick_download_transcoding(&snipped_progressive, StreamQuality::High).and_then(|t| t
                .format
                .as_ref()?
                .protocol
                .as_deref()),
            Some("hls")
        );
    }
}
