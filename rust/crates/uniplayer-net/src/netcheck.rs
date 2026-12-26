//! Connectivity diagnostics mirroring `src/main/system/netcheck.ts`.

use std::time::{Duration, Instant};

use reqwest::Client;
use uniplayer_types::NetCheck;

use crate::proxy::HttpClientFactory;

const CHECK_TIMEOUT: Duration = Duration::from_secs(8);

const TARGETS: &[(&str, &str)] = &[
    ("soundcloud.com", "https://soundcloud.com/"),
    ("SoundCloud API (api-v2)", "https://api-v2.soundcloud.com/"),
    ("Audio CDN (sndcdn)", "https://cf-hls-media.sndcdn.com/"),
    ("Artwork CDN", "https://i1.sndcdn.com/"),
    ("LRCLIB (lyrics)", "https://lrclib.net/"),
];

async fn probe_target(client: &Client, name: &str, url: &str) -> NetCheck {
    let started = Instant::now();
    match client.get(url).timeout(CHECK_TIMEOUT).send().await {
        Ok(res) => {
            let status = res.status().as_u16();
            let ms = started.elapsed().as_secs_f64() * 1000.0;
            NetCheck {
                name: name.to_string(),
                ok: true,
                ms: Some(ms.round()),
                detail: format!("HTTP {status}"),
            }
        }
        Err(err) => {
            let detail = if err.is_timeout() {
                "timed out (8 s)".to_string()
            } else {
                err.to_string()
            };
            NetCheck {
                name: name.to_string(),
                ok: false,
                ms: None,
                detail,
            }
        }
    }
}

/// Probes SoundCloud web, SoundCloud API, audio/artwork CDNs, LRCLIB, and the built-in proxy
/// (when configured).
///
/// Any HTTP response status counts as reachable (the API returns 401/404 without query params);
/// only transport errors and timeouts fail the check.
pub async fn run_netcheck(factory: &HttpClientFactory) -> Vec<NetCheck> {
    let active = match factory.client() {
        Ok(c) => c,
        Err(err) => {
            return vec![NetCheck {
                name: "HTTP client".to_string(),
                ok: false,
                ms: None,
                detail: err.to_string(),
            }];
        }
    };

    let (sc_web, sc_api, cdn_audio, cdn_art, lrclib) = tokio::join!(
        probe_target(&active, TARGETS[0].0, TARGETS[0].1),
        probe_target(&active, TARGETS[1].0, TARGETS[1].1),
        probe_target(&active, TARGETS[2].0, TARGETS[2].1),
        probe_target(&active, TARGETS[3].0, TARGETS[3].1),
        probe_target(&active, TARGETS[4].0, TARGETS[4].1),
    );

    let mut results = vec![sc_web, sc_api, cdn_audio, cdn_art, lrclib];

    if factory.has_builtin_proxy() {
        let builtin_check = match factory.builtin_client() {
            Ok(client) => {
                probe_target(
                    &client,
                    "Built-in proxy",
                    "https://soundcloud.com/robots.txt",
                )
                .await
            }
            Err(err) => NetCheck {
                name: "Built-in proxy".to_string(),
                ok: false,
                ms: None,
                detail: err.to_string(),
            },
        };
        results.push(builtin_check);
    }

    results
}
