//! Sandbox enforcement primitives: request classes, scheme allow-lists, a single
//! subresource security gate, and tamper-evident enforcement counters.
//!
//! Every subresource a document pulls in (stylesheet, script, image, `fetch`) passes
//! through [`SecurityGate::check`] exactly once. Redirect hops are re-checked with
//! [`SecurityGate::check_redirect`] so an `https:` document cannot be downgraded to
//! `http:` by a redirect, and a CSP violation cannot be laundered through a redirect.

use crate::security::{CspDirective, CspPolicy, Origin};
use nirvana_url::Url;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// The class of a subresource request, used to select the applicable policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RequestKind {
    /// A top-level document navigation.
    Document,
    /// A linked stylesheet (`<link rel=stylesheet>`).
    Stylesheet,
    /// A script (`<script src>`).
    Script,
    /// An image (`<img src>`, `srcset`, CSS `background-image`).
    Image,
    /// A web font (`@font-face { src: url(...) }`).
    Font,
    /// A `fetch()`/XHR-style connection.
    Connect,
}

impl RequestKind {
    /// Returns the CSP directive that governs this request class, if any.
    pub fn csp_directive(self) -> Option<CspDirective> {
        match self {
            RequestKind::Document => None,
            RequestKind::Stylesheet => Some(CspDirective::StyleSrc),
            RequestKind::Script => Some(CspDirective::ScriptSrc),
            RequestKind::Image => Some(CspDirective::ImgSrc),
            RequestKind::Font => Some(CspDirective::FontSrc),
            RequestKind::Connect => Some(CspDirective::ConnectSrc),
        }
    }

    /// Returns a short stable label used in telemetry and error strings.
    pub fn label(self) -> &'static str {
        match self {
            RequestKind::Document => "document",
            RequestKind::Stylesheet => "stylesheet",
            RequestKind::Script => "script",
            RequestKind::Image => "image",
            RequestKind::Font => "font",
            RequestKind::Connect => "connect",
        }
    }
}

/// Why a request was refused by the sandbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockReason {
    /// The URL scheme is not fetchable in the current context (e.g. `javascript:`,
    /// `mailto:`, or `data:` used as a script).
    BlockedScheme,
    /// An `https:` document requested an `http:`/`ws:` subresource.
    MixedContent,
    /// A `Content-Security-Policy` directive refused the URL.
    CspViolation,
    /// A local `file:` resource was requested by a remote document.
    LocalFileFromRemote,
    /// A redirect hop moved the request into an origin the policy refuses.
    CrossOriginRedirect,
    /// An inline block (`<script>`/`<style>` body) was refused because the policy
    /// lacks `'unsafe-inline'` and the nonce does not match.
    InlineBlocked,
}

impl BlockReason {
    /// Returns a short stable label used in telemetry and error strings.
    pub fn label(self) -> &'static str {
        match self {
            BlockReason::BlockedScheme => "blocked_scheme",
            BlockReason::MixedContent => "mixed_content",
            BlockReason::CspViolation => "csp_violation",
            BlockReason::LocalFileFromRemote => "local_file_from_remote",
            BlockReason::CrossOriginRedirect => "cross_origin_redirect",
            BlockReason::InlineBlocked => "inline_blocked",
        }
    }
}

/// Schemes that can never be fetched as a subresource (they are not network protocols
/// and have no handler of their own).
pub const NON_FETCHABLE_SCHEMES: &[&str] = &[
    "javascript",
    "mailto",
    "tel",
    "about",
    "chrome",
    "ws",
    "wss",
    "ftp",
];

/// Schemes accepted for a top-level document navigation.
pub const NAVIGABLE_SCHEMES: &[&str] = &["http", "https", "file", "data", "about", "blob"];

/// Whether `scheme` may be used for a top-level navigation.
pub fn is_navigable_scheme(scheme: &str) -> bool {
    NAVIGABLE_SCHEMES
        .iter()
        .any(|s| scheme.eq_ignore_ascii_case(s))
}

/// Whether a document at `from` may hand the navigation on to `to` by itself: an HTTP
/// redirect or a `<meta http-equiv="refresh">`. Web pages reach only web pages; a
/// `file:` page may also reach other files. A web page that could redirect to `file:`
/// could load the browser's private files, or a downloaded page that reads them, as a
/// local document (browsers block both: Fetch §4.4 and HTML's "allowed to navigate").
pub fn may_redirect(from_scheme: &str, to_scheme: &str) -> bool {
    if to_scheme.eq_ignore_ascii_case("http") || to_scheme.eq_ignore_ascii_case("https") {
        return true;
    }
    to_scheme.eq_ignore_ascii_case("file") && from_scheme.eq_ignore_ascii_case("file")
}

/// Whether `scheme` may be fetched as a `kind` subresource of a document whose own
/// scheme is `doc_scheme`.
pub fn is_subresource_scheme_allowed(doc_scheme: &str, kind: RequestKind, scheme: &str) -> bool {
    let scheme = scheme.to_ascii_lowercase();
    if NON_FETCHABLE_SCHEMES.contains(&scheme.as_str()) {
        return false;
    }
    match scheme.as_str() {
        "http" | "https" => true,
        // Inline data is safe and side-effect free; only the non-executable resource types use it here.
        "data" => matches!(
            kind,
            RequestKind::Image | RequestKind::Stylesheet | RequestKind::Font
        ),
        // `blob:` URLs are owned by the document realm; we cannot resolve their backing
        // store yet, so they are allowed and documented as a known gap.
        "blob" => true,
        "file" => doc_scheme.eq_ignore_ascii_case("file")
            || doc_scheme.eq_ignore_ascii_case("about")
            || doc_scheme.eq_ignore_ascii_case("data"),
        _ => false,
    }
}

/// Returns the registrable-ish site key of a host: the last two labels, or the whole
/// host for IP literals, `localhost`, and single-label hosts.
///
/// This is deliberately a small approximation of the Public Suffix List (no extra
/// dependency): it is strict enough to keep `a.example.com` and `b.example.com` in the
/// same first-party partition while separating `example.com` and `example.org`.
pub fn site_key_of_host(host: &str) -> String {
    let host = host.trim_matches('.').to_ascii_lowercase();
    if host.is_empty() {
        return String::new();
    }
    if host.starts_with('[') || host.parse::<std::net::Ipv4Addr>().is_ok() {
        return host;
    }
    let labels: Vec<&str> = host.split('.').collect();
    if labels.len() <= 2 {
        return host;
    }
    let last = labels[labels.len() - 1];
    let second = labels[labels.len() - 2];
    // Two-part public suffixes common enough to matter for a mobile browser.
    let two_part_suffix = matches!(
        (second, last),
        ("co", "uk")
            | ("org", "uk")
            | ("ac", "uk")
            | ("gov", "uk")
            | ("co", "jp")
            | ("co", "in")
            | ("com", "au")
            | ("com", "br")
            | ("co", "za")
            | ("com", "cn")
    );
    if two_part_suffix && labels.len() >= 3 {
        return format!("{}.{}.{}", labels[labels.len() - 3], second, last);
    }
    format!("{second}.{last}")
}

/// Returns the site key of a URL, if it has a host.
pub fn site_key_of_url(url: &Url) -> Option<String> {
    url.host().map(site_key_of_host).filter(|s| !s.is_empty())
}

/// Enforcement counters shared by every sandbox layer.
///
/// The handle is cheap to clone and safe to share with the off-thread prefetch worker,
/// so network-triggered counters can be recorded without a lock.
#[derive(Debug, Clone, Default)]
pub struct SandboxCounters {
    inner: Arc<CounterSet>,
}

#[derive(Debug, Default)]
struct CounterSet {
    blocked_scripts: AtomicU64,
    csp_violations: AtomicU64,
    mixed_content_blocked: AtomicU64,
    blocked_schemes: AtomicU64,
    cross_origin_redirects: AtomicU64,
    quota_rejections: AtomicU64,
    budget_truncations: AtomicU64,
    script_budget_aborts: AtomicU64,
    watchdog_trips: AtomicU64,
    panics: AtomicU64,
    third_party_cookies_rejected: AtomicU64,
    storage_bytes_evicted: AtomicU64,
}

macro_rules! counter_accessors {
    ($(($get:ident, $add:ident, $field:ident)),* $(,)?) => {
        $(
            /// Returns the current value of the counter.
            pub fn $get(&self) -> u64 {
                self.inner.$field.load(Ordering::Relaxed)
            }

            /// Adds `n` to the counter.
            pub fn $add(&self, n: u64) {
                if n != 0 {
                    self.inner.$field.fetch_add(n, Ordering::Relaxed);
                }
            }
        )*
    };
}

impl SandboxCounters {
    counter_accessors!(
        (blocked_scripts, add_blocked_scripts, blocked_scripts),
        (csp_violations, add_csp_violations, csp_violations),
        (
            mixed_content_blocked,
            add_mixed_content_blocked,
            mixed_content_blocked
        ),
        (blocked_schemes, add_blocked_schemes, blocked_schemes),
        (
            cross_origin_redirects,
            add_cross_origin_redirects,
            cross_origin_redirects
        ),
        (quota_rejections, add_quota_rejections, quota_rejections),
        (
            budget_truncations,
            add_budget_truncations,
            budget_truncations
        ),
        (
            script_budget_aborts,
            add_script_budget_aborts,
            script_budget_aborts
        ),
        (watchdog_trips, add_watchdog_trips, watchdog_trips),
        (panics, add_panics, panics),
        (
            third_party_cookies_rejected,
            add_third_party_cookies_rejected,
            third_party_cookies_rejected
        ),
        (
            storage_bytes_evicted,
            add_storage_bytes_evicted,
            storage_bytes_evicted
        ),
    );

    /// Records one refusal attributed to `reason`.
    pub fn record_block(&self, kind: RequestKind, reason: BlockReason) {
        match reason {
            BlockReason::MixedContent => self.add_mixed_content_blocked(1),
            BlockReason::CspViolation => self.add_csp_violations(1),
            BlockReason::BlockedScheme | BlockReason::LocalFileFromRemote => {
                self.add_blocked_schemes(1)
            }
            BlockReason::CrossOriginRedirect => self.add_cross_origin_redirects(1),
            BlockReason::InlineBlocked => self.add_csp_violations(1),
        }
        if kind == RequestKind::Script {
            self.add_blocked_scripts(1);
        }
    }
}

/// A per-document subresource security gate.
///
/// The gate is the single place where scheme, mixed-content, CSP, and redirect-origin
/// rules are evaluated, and where refusals are counted. It never performs I/O.
#[derive(Debug, Clone)]
pub struct SecurityGate {
    doc_url: Url,
    doc_origin: Origin,
    doc_scheme: String,
    csp: Option<CspPolicy>,
    counters: SandboxCounters,
}

impl SecurityGate {
    /// Creates a gate for a document loaded from `doc_url` under an optional policy.
    pub fn new(doc_url: &Url, csp: Option<CspPolicy>, counters: SandboxCounters) -> Self {
        Self {
            doc_url: doc_url.clone(),
            doc_origin: Origin::from_url(doc_url),
            doc_scheme: doc_url.scheme().to_ascii_lowercase(),
            csp,
            counters,
        }
    }

    /// Returns the origin of the guarded document.
    pub fn document_origin(&self) -> &Origin {
        &self.doc_origin
    }

    /// Returns the guarded document URL.
    pub fn document_url(&self) -> &Url {
        &self.doc_url
    }

    /// Returns whether `url` resolves to the document's own origin.
    pub fn is_same_origin(&self, url: &Url) -> bool {
        self.doc_origin.is_same_origin(&Origin::from_url(url))
    }

    /// Evaluates one subresource request and counts a refusal when it fails.
    pub fn check(&self, kind: RequestKind, url: &Url) -> Result<(), BlockReason> {
        match self.evaluate(kind, url) {
            Ok(()) => Ok(()),
            Err(reason) => {
                self.counters.record_block(kind, reason);
                Err(reason)
            }
        }
    }

    /// Evaluates a `<script>` subresource request with optional element `nonce` and
    /// dynamic-insertion provenance for CSP Level 3 `'strict-dynamic'`.
    pub fn check_script(
        &self,
        url: &Url,
        nonce: Option<&str>,
        is_dynamic: bool,
    ) -> Result<(), BlockReason> {
        match self.evaluate_script(url, nonce, is_dynamic) {
            Ok(()) => Ok(()),
            Err(reason) => {
                self.counters.record_block(RequestKind::Script, reason);
                Err(reason)
            }
        }
    }

    /// Evaluates a request without touching the counters.
    pub fn evaluate(&self, kind: RequestKind, url: &Url) -> Result<(), BlockReason> {
        if !is_subresource_scheme_allowed(&self.doc_scheme, kind, url.scheme()) {
            return Err(if url.scheme().eq_ignore_ascii_case("file") {
                BlockReason::LocalFileFromRemote
            } else {
                BlockReason::BlockedScheme
            });
        }
        if crate::security::is_mixed_content(&self.doc_origin, url) {
            return Err(BlockReason::MixedContent);
        }
        if let Some(ref csp) = self.csp
            && let Some(directive) = kind.csp_directive()
            && !csp.is_allowed(directive, url, &self.doc_origin)
        {
            return Err(BlockReason::CspViolation);
        }
        Ok(())
    }

    fn evaluate_script(
        &self,
        url: &Url,
        nonce: Option<&str>,
        is_dynamic: bool,
    ) -> Result<(), BlockReason> {
        if !is_subresource_scheme_allowed(&self.doc_scheme, RequestKind::Script, url.scheme()) {
            return Err(if url.scheme().eq_ignore_ascii_case("file") {
                BlockReason::LocalFileFromRemote
            } else {
                BlockReason::BlockedScheme
            });
        }
        if crate::security::is_mixed_content(&self.doc_origin, url) {
            return Err(BlockReason::MixedContent);
        }
        if let Some(ref csp) = self.csp
            && !csp.allows_script_request(url, &self.doc_origin, nonce, is_dynamic)
        {
            return Err(BlockReason::CspViolation);
        }
        Ok(())
    }

    /// Re-evaluates a request after redirects landed on `final_url`.
    ///
    /// The full state is re-checked (a redirect to `http:` is mixed content even though
    /// the original URL was `https:`) and a cross-origin hop is reported separately so
    /// credential-bearing subresources can be attributed in telemetry.
    pub fn check_redirect(
        &self,
        kind: RequestKind,
        original: &Url,
        final_url: &Url,
    ) -> Result<(), BlockReason> {
        if let Err(reason) = self.evaluate(kind, final_url) {
            self.counters.record_block(kind, reason);
            return Err(reason);
        }
        if !Origin::from_url(original).is_same_origin(&Origin::from_url(final_url)) {
            // The hop changed origin (either direction): worth surfacing even though it is
            // allowed for subresources.
            self.counters.add_cross_origin_redirects(1);
        }
        Ok(())
    }

    /// Re-evaluates a `<script>` redirect with `'strict-dynamic'` / `nonce` context.
    pub fn check_script_redirect(
        &self,
        original: &Url,
        final_url: &Url,
        nonce: Option<&str>,
        is_dynamic: bool,
    ) -> Result<(), BlockReason> {
        if let Err(reason) = self.evaluate_script(final_url, nonce, is_dynamic) {
            self.counters.record_block(RequestKind::Script, reason);
            return Err(reason);
        }
        if !Origin::from_url(original).is_same_origin(&Origin::from_url(final_url)) {
            self.counters.add_cross_origin_redirects(1);
        }
        Ok(())
    }

    /// Whether an inline `<script>`/`<style>` block may execute under the policy.
    ///
    /// A block is allowed when there is no governing directive, when the directive lists
    /// `'unsafe-inline'` (or `*`), or when the element nonce is listed.
    pub fn allows_inline(&self, kind: RequestKind, nonce: Option<&str>) -> bool {
        let Some(directive) = kind.csp_directive() else {
            return true;
        };
        self.csp
            .as_ref()
            .is_none_or(|csp| csp.allows_inline(directive, nonce))
    }

    /// Counts an inline block refused by policy.
    pub fn block_inline(&self, kind: RequestKind) {
        self.counters.record_block(kind, BlockReason::InlineBlocked);
    }
}
