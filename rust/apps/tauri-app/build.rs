use std::fs;
use std::path::Path;

/// Reads `server.local.json` (`{ "api": "https://..." }`) from the repository root if present and
/// validates that it uses an HTTPS origin with no path or credentials.
fn read_server_api(repo_root: &Path) -> Option<String> {
    let path = repo_root.join("server.local.json");
    println!("cargo:rerun-if-changed={}", path.display());
    let raw = fs::read_to_string(path).ok()?;
    let val: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let api = val.get("api")?.as_str()?.trim().trim_end_matches('/');
    let rest = api.strip_prefix("https://")?;
    if rest.is_empty()
        || !rest
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '_'))
    {
        return None;
    }
    Some(api.to_string())
}

/// Reads `proxy.local.json` (`{ "scheme"?, "host", "port"?, "username", "password" }`) from the
/// repository root if present and serializes a normalized `{ "url", "username", "password" }` JSON
/// string for compile-time embedding into `HttpClientFactory`.
fn read_builtin_proxy(repo_root: &Path) -> Option<String> {
    let path = repo_root.join("proxy.local.json");
    println!("cargo:rerun-if-changed={}", path.display());
    let raw = fs::read_to_string(path).ok()?;
    let val: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let host = val.get("host")?.as_str()?.trim();
    let username = val.get("username")?.as_str()?;
    let password = val.get("password")?.as_str()?;
    if host.is_empty() || username.is_empty() || password.is_empty() {
        return None;
    }
    let scheme = match val.get("scheme").and_then(|v| v.as_str()) {
        Some("http") => "http",
        _ => "https",
    };
    let port = val.get("port").and_then(|v| v.as_u64()).unwrap_or(443);
    let normalized = serde_json::json!({
        "url": format!("{scheme}://{host}:{port}"),
        "username": username,
        "password": password,
    });
    Some(normalized.to_string())
}

fn main() {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default();
    let repo_root = Path::new(&manifest_dir).join("../../..");

    if let Some(api) = read_server_api(&repo_root) {
        println!("cargo:rustc-env=UNIPLAYER_SERVER_API={api}");
    }
    if let Some(proxy_json) = read_builtin_proxy(&repo_root) {
        println!("cargo:rustc-env=UNIPLAYER_BUILTIN_PROXY_JSON={proxy_json}");
    }

    tauri_build::build();
}
