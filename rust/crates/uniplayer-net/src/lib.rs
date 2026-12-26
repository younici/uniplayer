//! HTTP client factory, proxy routing, and connectivity diagnostics for UniPlayer.
//!
//! All outbound requests use `reqwest` backed by `rustls-tls` (no OpenSSL dependency) and share a
//! single [`HttpClientFactory`] so proxy mode changes and `Auto` route switches take effect cleanly.

pub mod netcheck;
pub mod proxy;

use thiserror::Error;
use uniplayer_core::CoreError;

pub use netcheck::run_netcheck;
pub use proxy::{
    BUILTIN_PROXY_HOSTS, BuiltinProxyConfig, DEFAULT_USER_AGENT, HttpClientFactory,
    ProxyCredentials, is_builtin_proxy_host, normalize_proxy_url,
};

/// Errors produced while configuring HTTP clients or proxies.
#[derive(Debug, Error)]
pub enum NetError {
    /// A custom or built-in proxy URL could not be parsed or validated.
    #[error("invalid proxy URL: {0}")]
    InvalidProxyUrl(String),
    /// A built-in proxy client was requested when no built-in proxy is configured.
    #[error("built-in proxy is not configured")]
    BuiltinProxyNotConfigured,
    /// Constructing the underlying `reqwest::Client` failed.
    #[error("failed to build HTTP client: {0}")]
    ClientBuild(#[source] reqwest::Error),
}

impl From<NetError> for CoreError {
    fn from(err: NetError) -> Self {
        match err {
            NetError::InvalidProxyUrl(_) | NetError::BuiltinProxyNotConfigured => {
                Self::Unavailable(err.to_string())
            }
            NetError::ClientBuild(_) => Self::Other(err.to_string()),
        }
    }
}
