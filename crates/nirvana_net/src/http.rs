//! HTTP/HTTPS protocol handler on the engine's own client (`client`), with IPv4-first
//! fallback and short deadlines for subresources.

use crate::client::{self, ClientError, IpFamily, Options, RedirectRewrite, Reply};
use crate::error::NetError;
use crate::handler::ProtocolHandler;
use crate::response::Response;
use nirvana_url::Url;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

const HTTP_TIMEOUT_SECS: u64 = 10;
const SUBRESOURCE_TIMEOUT_SECS: u64 = 4;

const DEFAULT_MOBILE_UA: &str = "Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36";

/// Protocol handler for `http://` and `https://` URLs with adaptive IPv4-first / IPv6 fallback.
///
/// Many consumer Wi-Fi and mobile networks advertise AAAA records whose IPv6 route blackholes
/// for 3–4 seconds before failing. Preferring IPv4 avoids multi-second stalls on every host
/// while automatically flipping to dual-stack/IPv6 when on IPv6-only (e.g. NAT64) networks.
/// Every handler shares one connection pool, so HTTP/2 connections and keep-alive sockets
/// are reused across documents, scripts and images.
#[derive(Debug, Clone)]
pub struct HttpHandler {
    prefer_any_ip: Arc<AtomicBool>,
}

impl Default for HttpHandler {
    fn default() -> Self {
        Self { prefer_any_ip: Arc::new(AtomicBool::new(true)) }
    }
}

fn options(family: IpFamily, fast: bool, body_limit: usize) -> Options {
    let (resolve, connect, response, total) = if fast {
        (2, 2, 3, SUBRESOURCE_TIMEOUT_SECS)
    } else {
        (3, 4, 7, HTTP_TIMEOUT_SECS)
    };
    Options {
        family,
        resolve_timeout: Duration::from_secs(resolve),
        connect_timeout: Duration::from_secs(connect),
        response_timeout: Duration::from_secs(response),
        total_timeout: Duration::from_secs(total),
        body_limit,
        max_redirects: 10,
        redirect_rewrite: None,
    }
}

fn to_response(reply: Reply) -> Response {
    let mut headers = HashMap::new();
    let mut mime_type = None;
    for (k, v) in &reply.headers {
        if k == "content-type" {
            mime_type = Some(v.split(';').next().unwrap_or(v).trim().to_string());
        }
        headers.insert(k.clone(), v.clone());
    }
    Response { status: reply.status, headers, raw_headers: reply.headers, body: reply.body, mime_type, final_url: Some(reply.url) }
}

/// Whether to retry over the other address family. Requests that may already have reached
/// the server are only retried when repeating them is harmless. Fast subresource timeouts
/// are not retried so a single dead tracker/CDN cannot double page load stalls.
fn should_retry_alt_ip(err: &ClientError, method: &str, fast: bool) -> bool {
    err.is_connect_failure()
        || matches!(err, ClientError::Tls(_))
        || (!fast && matches!(err, ClientError::Timeout | ClientError::Io(_)) && matches!(method, "GET" | "HEAD" | "OPTIONS"))
}

impl HttpHandler {
    fn run(&self, method: &str, url: &Url, headers: &[(String, String)], body: Option<Vec<u8>>, fast: bool, limit: usize) -> Result<Response, NetError> {
        self.run_rewriting(method, url, headers, body, fast, limit, None)
    }

    #[allow(clippy::too_many_arguments)]
    fn run_rewriting(
        &self,
        method: &str,
        url: &Url,
        headers: &[(String, String)],
        body: Option<Vec<u8>>,
        fast: bool,
        limit: usize,
        rewrite: Option<&RedirectRewrite>,
    ) -> Result<Response, NetError> {
        let use_any_first = self.prefer_any_ip.load(Ordering::Relaxed);
        let (first, second) = if use_any_first { (IpFamily::Any, IpFamily::Ipv4Only) } else { (IpFamily::Ipv4Only, IpFamily::Any) };
        let client = client::shared();
        let opts = |family| {
            let mut o = options(family, fast, limit);
            o.redirect_rewrite = rewrite.cloned();
            o
        };
        match client.send(method, url, headers, body.clone(), &opts(first)) {
            Ok(r) => Ok(to_response(r)),
            Err(err) if should_retry_alt_ip(&err, method, fast) => match client.send(method, url, headers, body, &opts(second)) {
                Ok(r) => {
                    self.prefer_any_ip.store(!use_any_first, Ordering::Relaxed);
                    Ok(to_response(r))
                }
                Err(e2) => Err(NetError::NetworkFailure(e2.to_string())),
            },
            Err(err) => Err(NetError::NetworkFailure(err.to_string())),
        }
    }

    fn fetch_internal(&self, url: &Url, req_headers: &[(&str, &str)], fast: bool) -> Result<Response, NetError> {
        let headers = navigation_headers(req_headers, fast);
        let limit = if fast { 8 * 1024 * 1024 } else { 25 * 1024 * 1024 };
        self.run("GET", url, &headers, None, fast, limit)
    }
}

/// The request headers a navigation (or a subresource fetch when `fast`) sends: browser
/// defaults, then the caller's, which replace defaults of the same name.
fn navigation_headers(req_headers: &[(&str, &str)], fast: bool) -> Vec<(String, String)> {
    let mut headers: Vec<(String, String)> = Vec::with_capacity(req_headers.len() + 12);
    if !req_headers.iter().any(|(name, _)| name.eq_ignore_ascii_case("user-agent")) {
        headers.push(("User-Agent".into(), DEFAULT_MOBILE_UA.into()));
    }
    // Only advertise image formats the engine decodes (AVIF, WebP, PNG, JPEG, GIF, SVG,
    // BMP, ICO; JPEG XL and TIFF decode too but, like Chrome, are not asked for). Image
    // CDNs negotiate on this header, so it must never claim a format we can't draw.
    headers.push((
        "Accept".into(),
        "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,image/apng,image/png,image/svg+xml,*/*;q=0.8".into(),
    ));
    headers.push(("Accept-Language".into(), "en-US,en;q=0.9".into()));
    headers.push(("Upgrade-Insecure-Requests".into(), "1".into()));
    if !fast {
        headers.push(("Sec-CH-UA".into(), "\"Google Chrome\";v=\"131\", \"Chromium\";v=\"131\", \"Not_A Brand\";v=\"24\"".into()));
        headers.push(("Sec-CH-UA-Mobile".into(), "?1".into()));
        headers.push(("Sec-CH-UA-Platform".into(), "\"Android\"".into()));
        headers.push(("Sec-Fetch-Dest".into(), "document".into()));
        headers.push(("Sec-Fetch-Mode".into(), "navigate".into()));
        headers.push(("Sec-Fetch-Site".into(), "none".into()));
        headers.push(("Sec-Fetch-User".into(), "?1".into()));
    }
    for (k, v) in req_headers {
        // A caller's header replaces our default of the same name.
        headers.retain(|(n, _)| !n.eq_ignore_ascii_case(k));
        headers.push(((*k).to_string(), (*v).to_string()));
    }
    headers
}

impl HttpHandler {
    /// Performs a script-initiated request (`fetch` / `XMLHttpRequest`) with any method and body.
    ///
    /// Unlike navigation fetches this sends `Accept: */*` by default and never adds
    /// `Upgrade-Insecure-Requests`; the caller supplies cookies and the referrer.
    pub fn request(&self, method: &str, url: &Url, req_headers: &[(String, String)], body: Option<Vec<u8>>, body_limit: usize) -> Result<Response, NetError> {
        let has = |n: &str| req_headers.iter().any(|(k, _)| k.eq_ignore_ascii_case(n));
        let mut headers = Vec::with_capacity(req_headers.len() + 3);
        if !has("user-agent") {
            headers.push(("User-Agent".to_string(), DEFAULT_MOBILE_UA.to_string()));
        }
        if !has("accept") {
            headers.push(("Accept".to_string(), "*/*".to_string()));
        }
        if !has("accept-language") {
            headers.push(("Accept-Language".to_string(), "en-US,en;q=0.9".to_string()));
        }
        headers.extend(req_headers.iter().cloned());
        self.run(&method.to_ascii_uppercase(), url, &headers, body, false, body_limit)
    }
}

impl ProtocolHandler for HttpHandler {
    fn can_handle(&self, scheme: &str) -> bool {
        scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")
    }

    fn fetch(&self, url: &Url) -> Result<Response, NetError> {
        self.fetch_internal(url, &[], false)
    }

    fn fetch_with_headers(&self, url: &Url, req_headers: &[(&str, &str)]) -> Result<Response, NetError> {
        self.fetch_internal(url, req_headers, false)
    }

    fn fetch_fast_with_headers(&self, url: &Url, req_headers: &[(&str, &str)]) -> Result<Response, NetError> {
        self.fetch_internal(url, req_headers, true)
    }

    fn fetch_navigation_rewriting(
        &self,
        url: &Url,
        req_headers: &[(&str, &str)],
        rewrite: &RedirectRewrite,
    ) -> Result<Response, NetError> {
        let headers = navigation_headers(req_headers, false);
        self.run_rewriting("GET", url, &headers, None, false, 25 * 1024 * 1024, Some(rewrite))
    }

    fn send_navigation_with_body(
        &self,
        url: &Url,
        req_headers: &[(&str, &str)],
        content_type: &str,
        body: &[u8],
    ) -> Result<Response, NetError> {
        let mut headers = navigation_headers(req_headers, false);
        headers.retain(|(n, _)| !n.eq_ignore_ascii_case("content-type"));
        headers.push(("Content-Type".into(), content_type.to_string()));
        if let Some((_, v)) = headers.iter_mut().find(|(n, _)| n.eq_ignore_ascii_case("cache-control")) {
            *v = "max-age=0".into();
        } else {
            headers.push(("Cache-Control".into(), "max-age=0".into()));
        }
        self.run("POST", url, &headers, Some(body.to_vec()), false, 25 * 1024 * 1024)
    }
}
