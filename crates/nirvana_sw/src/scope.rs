//! W3C Service Workers §4.2 Scope normalization, secure-context validation,
//! `Service-Worker-Allowed` max-scope checking, and longest-prefix registration matching.
#![forbid(unsafe_code)]

use std::fmt;

use nirvana_url::Url;

/// Service Worker error categories aligned with W3C Service Workers Level 1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SwError {
    SecurityError(String),
    TypeError(String),
    NetworkError(String),
    InvalidStateError(String),
    AbortError(String),
    ScriptError(String),
}

impl SwError {
    pub fn dom_name(&self) -> &'static str {
        match self {
            Self::SecurityError(_) => "SecurityError",
            Self::TypeError(_) => "TypeError",
            Self::NetworkError(_) => "NetworkError",
            Self::InvalidStateError(_) => "InvalidStateError",
            Self::AbortError(_) => "AbortError",
            Self::ScriptError(_) => "ScriptError",
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::SecurityError(s)
            | Self::TypeError(s)
            | Self::NetworkError(s)
            | Self::InvalidStateError(s)
            | Self::AbortError(s)
            | Self::ScriptError(s) => s,
        }
    }
}

impl fmt::Display for SwError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.dom_name(), self.message())
    }
}

impl std::error::Error for SwError {}

/// W3C `ServiceWorkerUpdateViaCache`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UpdateViaCache {
    #[default]
    Imports,
    All,
    None,
}

impl UpdateViaCache {
    pub fn parse(s: &str) -> Result<Self, SwError> {
        match s {
            "imports" => Ok(Self::Imports),
            "all" => Ok(Self::All),
            "none" => Ok(Self::None),
            other => Err(SwError::TypeError(format!("invalid updateViaCache mode '{other}'"))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Imports => "imports",
            Self::All => "all",
            Self::None => "none",
        }
    }
}

/// W3C `NavigationPreloadState`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NavigationPreloadState {
    pub enabled: bool,
    pub header_value: String,
}

impl Default for NavigationPreloadState {
    fn default() -> Self {
        Self { enabled: false, header_value: "true".into() }
    }
}

/// Returns `true` if `url` is a potentially trustworthy (secure) context for Service Workers.
pub fn is_secure_sw_url(url: &Url) -> bool {
    if url.scheme() == "https" {
        return true;
    }
    if url.scheme() == "http" {
        // Secure Contexts §3.2: localhost names and every loopback address (all of
        // 127.0.0.0/8, and ::1 however it is written).
        let host = url.host().unwrap_or("");
        let v6 = host.strip_prefix('[').and_then(|h| h.strip_suffix(']'));
        return host == "localhost"
            || host.ends_with(".localhost")
            || host.parse::<std::net::Ipv4Addr>().is_ok_and(|ip| ip.is_loopback())
            || v6.and_then(|h| h.parse::<std::net::Ipv6Addr>().ok()).is_some_and(|ip| ip.is_loopback());
    }
    false
}

/// Extracts the canonical origin string (`scheme://host[:port]`) of `url`.
pub fn url_origin(url: &Url) -> String {
    let scheme = url.scheme();
    let host = url.host().unwrap_or("");
    let port = url.port();
    let default_port = match scheme {
        "http" => 80,
        "https" => 443,
        _ => 0,
    };
    if port != 0 && port != default_port {
        format!("{scheme}://{host}:{port}")
    } else {
        format!("{scheme}://{host}")
    }
}

/// Strips fragment (`#...`) from a URL string.
pub fn strip_fragment(url: &str) -> String {
    url.split('#').next().unwrap_or(url).to_string()
}

/// Computes the default scope URL for a script URL (directory of the script, ending in `/`).
pub fn default_scope_for_script(script_url: &Url) -> String {
    let origin = url_origin(script_url);
    let path = script_url.path();
    let dir = match path.rfind('/') {
        Some(idx) => &path[..=idx],
        None => "/",
    };
    format!("{origin}{dir}")
}

/// Resolves and validates `(script_url, scope_url)` against `page_url` and an optional
/// `Service-Worker-Allowed` HTTP response header per W3C Service Workers §4.2.
pub fn resolve_and_validate_scope(
    page_url_str: &str,
    script_url_str: &str,
    scope_opt: Option<&str>,
    sw_allowed_header: Option<&str>,
) -> Result<(String, String, String), SwError> {
    let page_url = Url::parse(page_url_str)
        .map_err(|e| SwError::TypeError(format!("invalid document URL '{page_url_str}': {e}")))?;
    if !is_secure_sw_url(&page_url) {
        return Err(SwError::SecurityError(
            "Service Workers require a secure context (HTTPS or localhost)".into(),
        ));
    }

    let script_url = page_url
        .join(script_url_str)
        .map_err(|e| SwError::TypeError(format!("invalid Service Worker script URL: {e}")))?;
    if !is_secure_sw_url(&script_url) {
        return Err(SwError::SecurityError(
            "Service Worker script URL must be HTTPS or localhost".into(),
        ));
    }
    let page_origin = url_origin(&page_url);
    let script_origin = url_origin(&script_url);
    if page_origin != script_origin {
        return Err(SwError::SecurityError(format!(
            "Service Worker script origin '{script_origin}' does not match page origin '{page_origin}'"
        )));
    }
    if script_url.path().contains("%2f")
        || script_url.path().contains("%2F")
        || script_url.path().contains("%5c")
        || script_url.path().contains("%5C")
    {
        return Err(SwError::TypeError(
            "Service Worker script URL must not contain encoded slashes".into(),
        ));
    }

    let scope_url = match scope_opt {
        Some(s) => page_url
            .join(s)
            .map_err(|e| SwError::TypeError(format!("invalid Service Worker scope '{s}': {e}")))?,
        None => Url::parse(&default_scope_for_script(&script_url))
            .map_err(|e| SwError::TypeError(format!("invalid default scope: {e}")))?,
    };
    let scope_origin = url_origin(&scope_url);
    if scope_origin != page_origin {
        return Err(SwError::SecurityError(format!(
            "Service Worker scope origin '{scope_origin}' does not match page origin '{page_origin}'"
        )));
    }
    if scope_url.path().contains("%2f")
        || scope_url.path().contains("%2F")
        || scope_url.path().contains("%5c")
        || scope_url.path().contains("%5C")
    {
        return Err(SwError::TypeError(
            "Service Worker scope must not contain encoded slashes".into(),
        ));
    }

    let scope_clean = strip_fragment(&scope_url.as_str());
    let max_scope = match sw_allowed_header {
        Some(hdr) => {
            let allowed = script_url
                .join(hdr.trim())
                .map_err(|e| SwError::SecurityError(format!("invalid Service-Worker-Allowed: {e}")))?;
            if url_origin(&allowed) != script_origin {
                return Err(SwError::SecurityError(
                    "Service-Worker-Allowed header cannot cross origins".into(),
                ));
            }
            strip_fragment(&allowed.as_str())
        }
        None => default_scope_for_script(&script_url),
    };

    if !scope_clean.starts_with(&max_scope) {
        return Err(SwError::SecurityError(format!(
            "Service Worker scope '{scope_clean}' exceeds allowed max scope '{max_scope}'"
        )));
    }

    Ok((page_origin, strip_fragment(&script_url.as_str()), scope_clean))
}

/// Finds the longest-prefix matching scope for `client_url` from a list of `(scope, T)` entries.
pub fn match_longest_scope<'a, T>(
    client_url: &str,
    registrations: impl IntoIterator<Item = (&'a str, T)>,
) -> Option<(&'a str, T)> {
    let clean = strip_fragment(client_url);
    let mut best: Option<(&'a str, T)> = None;
    for (scope, item) in registrations {
        if clean.starts_with(scope) {
            let better = match &best {
                None => true,
                Some((best_scope, _)) => scope.len() > best_scope.len(),
            };
            if better {
                best = Some((scope, item));
            }
        }
    }
    best
}
