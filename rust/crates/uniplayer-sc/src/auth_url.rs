//! Parsing and validation helpers for SoundCloud browser sign-in and deep-link URLs.
//!
//! 1:1 port of `src/main/soundcloud/browser-signin-url.ts` plus constant-time CSRF nonce matching.

use std::sync::LazyLock;

use regex::Regex;
use url::Url;

/// Custom URI scheme registered by UniPlayer for sign-in callbacks and friend links.
pub const PROTOCOL: &str = "uniplayer";

static FRIEND_CODE_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^SKY-[2-9A-HJ-NP-Z]{5}$").ok());

static SIGNIN_PREFIX_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?i)^(?:uniplayer|scplayer)://signin").ok());

static COOKIE_TOKEN_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?i)\boauth_token=([^;\s]+)").ok());

/// Returns `true` when `token` consists solely of printable non-space ASCII bytes (`0x21..=0x7e`)
/// and has length `8..=4096`.
#[must_use]
pub fn is_valid_token(token: &str) -> bool {
    let bytes = token.as_bytes();
    (8..=4096).contains(&bytes.len()) && bytes.iter().all(|&b| (0x21..=0x7e).contains(&b))
}

fn hex_value(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Decodes `%XX` escapes as UTF-8 (without converting `+` to spaces, matching `decodeURIComponent`).
fn percent_decode_component(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hi = hex_value(*bytes.get(i + 1)?)?;
            let lo = hex_value(*bytes.get(i + 2)?)?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn has_percent_escape(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes
        .windows(3)
        .any(|w| w[0] == b'%' && hex_value(w[1]).is_some() && hex_value(w[2]).is_some())
}

fn clean_token(raw: &str) -> Option<String> {
    let mut token = raw.trim().trim_end_matches('/').to_string();
    // A cookie kept percent-encoded arrives encoded once more.
    if has_percent_escape(&token) {
        if let Some(decoded) = percent_decode_component(&token) {
            token = decoded;
        }
    }
    // A cookie value may arrive wrapped in double quotes.
    let unquoted = token
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(&token)
        .trim();
    if is_valid_token(unquoted) {
        Some(unquoted.to_string())
    } else {
        None
    }
}

fn query_param(raw_url: &str, key: &str) -> Option<String> {
    let parsed = Url::parse(raw_url).ok()?;
    parsed
        .query_pairs()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.into_owned())
}

/// Extracts a valid friend code from a `uniplayer://friend/SKY-XXXXX` argument, if present.
#[must_use]
pub fn parse_friend_from_args<S: AsRef<str>>(argv: &[S]) -> Option<String> {
    let prefix = format!("{PROTOCOL}://friend/");
    for arg in argv {
        let s = arg.as_ref();
        if s.len() < prefix.len() {
            continue;
        }
        let Some((head, tail)) = s.split_at_checked(prefix.len()) else {
            continue;
        };
        if !head.eq_ignore_ascii_case(&prefix) {
            continue;
        }
        let code = tail.trim_end_matches('/').to_ascii_uppercase();
        if FRIEND_CODE_RE.as_ref().is_some_and(|re| re.is_match(&code)) {
            return Some(code);
        }
    }
    None
}

/// Extracts a SoundCloud `oauth_token` from whatever the user pasted.
///
/// Accepts deep links (`uniplayer://signin?token=...` or `scplayer://`), loopback callbacks
/// (`http://127.0.0.1.../callback?...token=...`), cookie/DevTools text (`oauth_token=...`), or
/// a bare token. Rejects SoundCloud profile/track URLs and HTML/whitespace noise.
#[must_use]
pub fn parse_flexible_token(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        let parsed = Url::parse(trimmed).ok()?;
        if parsed.host_str() != Some("127.0.0.1") {
            return None;
        }
        let tok = parsed
            .query_pairs()
            .find(|(k, _)| k == "token")
            .map(|(_, v)| v.into_owned())?;
        return clean_token(&tok);
    }

    if SIGNIN_PREFIX_RE
        .as_ref()
        .is_some_and(|re| re.is_match(trimmed))
    {
        let tok = query_param(trimmed, "token")?;
        return clean_token(&tok);
    }

    if let Some(caps) = COOKIE_TOKEN_RE.as_ref().and_then(|re| re.captures(trimmed)) {
        if let Some(m) = caps.get(1) {
            return clean_token(m.as_str());
        }
    }

    if trimmed
        .chars()
        .any(|c| c.is_whitespace() || c == '<' || c == '>')
        || trimmed.contains("://")
    {
        return None;
    }

    clean_token(trimmed)
}

/// Extracts the CSRF `nonce` from a `uniplayer://signin?nonce=...&token=...` argument, if present.
#[must_use]
pub fn parse_nonce_from_args<S: AsRef<str>>(argv: &[S]) -> Option<String> {
    for arg in argv {
        let s = arg.as_ref();
        if !SIGNIN_PREFIX_RE.as_ref().is_some_and(|re| re.is_match(s)) {
            continue;
        }
        if let Some(nonce) = query_param(s, "nonce") {
            let trimmed = nonce.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

/// Extracts the `token` from a `uniplayer://signin?token=...` (or `scplayer://signin?token=...`)
/// argument, if present.
#[must_use]
pub fn parse_token_from_args<S: AsRef<str>>(argv: &[S]) -> Option<String> {
    for arg in argv {
        let s = arg.as_ref();
        if !SIGNIN_PREFIX_RE.as_ref().is_some_and(|re| re.is_match(s)) {
            continue;
        }
        let Some(raw_token) = query_param(s, "token") else {
            tracing::debug!("login: browser link without a token query parameter");
            continue;
        };
        if let Some(token) = clean_token(&raw_token) {
            return Some(token);
        }
        // Log only length and never the token value itself.
        tracing::debug!(
            length = raw_token.len(),
            "login: browser link without a usable token"
        );
    }
    None
}

/// Performs a constant-time comparison between a received nonce and the active session nonce.
#[must_use]
pub fn matches_active_nonce(nonce: Option<&str>, active_nonce: &str) -> bool {
    let Some(candidate) = nonce else {
        return false;
    };
    if candidate.is_empty() || active_nonce.is_empty() {
        return false;
    }
    let a = candidate.as_bytes();
    let b = active_nonce.as_bytes();
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn parse_token_from_args_extracts_clean_tokens() {
        assert_eq!(
            parse_token_from_args(&["uniplayer://signin?token=2-123456-7890abcdef"]),
            Some("2-123456-7890abcdef".to_string())
        );
        assert_eq!(
            parse_token_from_args(&["scplayer://signin?token=2-123456-7890abcdef"]),
            Some("2-123456-7890abcdef".to_string())
        );
        assert_eq!(
            parse_token_from_args(&["uniplayer://signin/?token=2-123456-7890abcdef"]),
            Some("2-123456-7890abcdef".to_string())
        );
    }

    #[test]
    fn parse_token_from_args_decodes_percent_encoding_and_strips_quotes() {
        assert_eq!(
            parse_token_from_args(&["uniplayer://signin?token=2-123456%2D7890abcdef"]),
            Some("2-123456-7890abcdef".to_string())
        );
        assert_eq!(
            parse_token_from_args(&[r#"uniplayer://signin?token="2-123456-7890abcdef""#]),
            Some("2-123456-7890abcdef".to_string())
        );
    }

    #[test]
    fn parse_token_from_args_rejects_invalid_or_missing_urls() {
        let empty: &[&str] = &[];
        assert_eq!(parse_token_from_args(empty), None);
        assert_eq!(parse_token_from_args(&["https://soundcloud.com"]), None);
        assert_eq!(parse_token_from_args(&["uniplayer://signin"]), None);
        assert_eq!(
            parse_token_from_args(&["uniplayer://signin?token=short"]),
            None
        );
        assert_eq!(
            parse_token_from_args(&["uniplayer://signin?token=bad token with spaces"]),
            None
        );
    }

    #[test]
    fn parse_friend_from_args_matches_valid_codes_only() {
        assert_eq!(
            parse_friend_from_args(&["uniplayer://friend/SKY-23456"]),
            Some("SKY-23456".to_string())
        );
        assert_eq!(
            parse_friend_from_args(&["uniplayer://friend/sky-23456/"]),
            Some("SKY-23456".to_string())
        );
        let empty: &[&str] = &[];
        assert_eq!(parse_friend_from_args(empty), None);
        assert_eq!(parse_friend_from_args(&["uniplayer://friend/"]), None);
        assert_eq!(
            parse_friend_from_args(&["uniplayer://friend/INVALID"]),
            None
        );
        assert_eq!(
            parse_friend_from_args(&["uniplayer://friend/SKY-10000"]),
            None
        );
    }

    #[test]
    fn parse_flexible_token_handles_all_supported_formats() {
        let tok = "2-123456-7890abcdef";
        assert_eq!(
            parse_flexible_token(&format!("  {tok}  ")),
            Some(tok.to_string())
        );
        assert_eq!(
            parse_flexible_token(&format!("\"{tok}\"")),
            Some(tok.to_string())
        );
        assert_eq!(
            parse_flexible_token("uniplayer://signin?token=2-123456%2D7890abcdef"),
            Some(tok.to_string())
        );
        assert_eq!(
            parse_flexible_token(&format!("scplayer://signin?token=\"{tok}\"")),
            Some(tok.to_string())
        );
        assert_eq!(
            parse_flexible_token(&format!(
                "http://127.0.0.1:45821/callback?nonce=abc&token={tok}"
            )),
            Some(tok.to_string())
        );
        assert_eq!(
            parse_flexible_token(&format!("sc_anonymous_id=123; oauth_token={tok}; other=1")),
            Some(tok.to_string())
        );
        assert_eq!(
            parse_flexible_token(&format!("oauth_token=\"{tok}\"")),
            Some(tok.to_string())
        );
    }

    #[test]
    fn parse_flexible_token_rejects_urls_html_and_noise() {
        assert_eq!(parse_flexible_token(""), None);
        assert_eq!(parse_flexible_token("short"), None);
        assert_eq!(
            parse_flexible_token("https://soundcloud.com/artist/track"),
            None
        );
        assert_eq!(parse_flexible_token("https://m.soundcloud.com/user"), None);
        assert_eq!(
            parse_flexible_token("https://on.soundcloud.com/abc123"),
            None
        );
        assert_eq!(
            parse_flexible_token("http://www.soundcloud.com/discover"),
            None
        );
        assert_eq!(
            parse_flexible_token("<html><body>2-123456-7890abcdef</body></html>"),
            None
        );
        assert_eq!(parse_flexible_token("bad token with spaces"), None);
        assert_eq!(
            parse_flexible_token("https://example.com/?token=2-123456-7890abcdef"),
            None
        );
    }

    #[test]
    fn parse_nonce_and_constant_time_match() {
        assert_eq!(
            parse_nonce_from_args(&["uniplayer://signin?nonce=abc123&token=2-123456-7890abcdef"]),
            Some("abc123".to_string())
        );
        assert_eq!(
            parse_nonce_from_args(&["uniplayer://signin?token=2-123456-7890abcdef"]),
            None
        );
        assert!(matches_active_nonce(Some("secret-nonce"), "secret-nonce"));
        assert!(!matches_active_nonce(Some("secret-noncf"), "secret-nonce"));
        assert!(!matches_active_nonce(Some("short"), "secret-nonce"));
        assert!(!matches_active_nonce(None, "secret-nonce"));
        assert!(!matches_active_nonce(Some(""), ""));
    }
}
