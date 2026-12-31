//! L2 network/origin isolation tests: SOP, CSP (including inline), mixed content,
//! blocked schemes, redirect origin re-checks, and first-party cookie partitioning.

use nirvana_net::cookie::{parse_set_cookie, Cookie, CookieJar, SameSite};
use nirvana_net::sandbox::{
    is_navigable_scheme, is_subresource_scheme_allowed, may_redirect, site_key_of_host, BlockReason,
    RequestKind, SandboxCounters, SecurityGate,
};
use nirvana_net::security::{CspPolicy, Origin};
use nirvana_url::Url;

fn url(raw: &str) -> Url {
    Url::parse(raw).expect("test URL parses")
}

fn origin(raw: &str) -> Origin {
    Origin::from_url(&url(raw))
}

fn gate(doc: &str, csp: Option<&str>) -> SecurityGate {
    SecurityGate::new(
        &url(doc),
        csp.map(|header| CspPolicy::parse(header).expect("csp parses")),
        SandboxCounters::default(),
    )
}

// --- Same-Origin Policy ---

#[test]
fn same_origin_requires_matching_scheme_host_and_port() {
    let base = origin("https://example.com/app");

    assert!(base.is_same_origin(&origin("https://example.com/other")));
    assert!(base.is_same_origin(&origin("https://example.com:443/")));
    assert!(!base.is_same_origin(&origin("https://example.com:8443/")));
    assert!(!base.is_same_origin(&origin("http://example.com/")));
    assert!(!base.is_same_origin(&origin("https://sub.example.com/")));
    assert!(!base.is_same_origin(&origin("https://example.org/")));
}

#[test]
fn opaque_origins_are_never_same_origin_but_have_a_stable_storage_key() {
    let a = origin("data:text/html,one");
    let b = origin("data:text/html,two");
    assert!(a.is_opaque() && b.is_opaque());
    assert!(!a.is_same_origin(&b));
    assert_eq!(a.storage_key(), "null");
    assert_eq!(b.storage_key(), "null");
    assert_eq!(origin("https://example.com/").storage_key(), "https://example.com");
    assert_eq!(origin("https://example.com:8443/").storage_key(), "https://example.com:8443");
}

#[test]
fn site_keys_group_subdomains_without_merging_sites() {
    assert_eq!(site_key_of_host("a.example.com"), "example.com");
    assert_eq!(site_key_of_host("example.com"), "example.com");
    assert_eq!(site_key_of_host("example.org"), "example.org");
    assert_eq!(site_key_of_host("a.b.example.co.uk"), "example.co.uk");
    assert_eq!(site_key_of_host("127.0.0.1"), "127.0.0.1");
    assert_eq!(site_key_of_host("[::1]"), "[::1]");
}

// --- CSP: external resources ---

#[test]
fn csp_blocks_scripts_styles_and_images_outside_the_allow_list() {
    let gate = gate(
        "https://example.com/page",
        Some("default-src 'self'; script-src 'self' https://trusted.example; img-src 'self' https://cdn.example"),
    );

    assert_eq!(
        gate.check(RequestKind::Script, &url("https://example.com/app.js")),
        Ok(())
    );
    assert_eq!(
        gate.check(RequestKind::Script, &url("https://trusted.example/lib.js")),
        Ok(())
    );
    assert_eq!(
        gate.check(RequestKind::Script, &url("https://evil.example/xss.js")),
        Err(BlockReason::CspViolation)
    );
    assert_eq!(
        gate.check(RequestKind::Image, &url("https://cdn.example/logo.png")),
        Ok(())
    );
    assert_eq!(
        gate.check(RequestKind::Image, &url("https://tracker.example/pixel.gif")),
        Err(BlockReason::CspViolation)
    );
    // style-src falls back to default-src 'self'.
    assert_eq!(
        gate.check(RequestKind::Stylesheet, &url("https://fonts.example/x.css")),
        Err(BlockReason::CspViolation)
    );
    assert_eq!(
        gate.check(RequestKind::Stylesheet, &url("https://example.com/x.css")),
        Ok(())
    );
}

#[test]
fn csp_denies_inline_code_unless_unsafe_inline_or_a_matching_nonce() {
    let policy = CspPolicy::parse("script-src 'self' 'nonce-abc'; style-src 'unsafe-inline'")
        .expect("policy parses");

    let gate = SecurityGate::new(
        &url("https://example.com/"),
        Some(policy),
        SandboxCounters::default(),
    );

    assert!(!gate.allows_inline(RequestKind::Script, None));
    assert!(gate.allows_inline(RequestKind::Script, Some("abc")));
    assert!(!gate.allows_inline(RequestKind::Script, Some("other")));
    assert!(gate.allows_inline(RequestKind::Stylesheet, None));
    // With no policy at all inline code always runs.
    let open = SecurityGate::new(&url("https://example.com/"), None, SandboxCounters::default());
    assert!(open.allows_inline(RequestKind::Script, None));
}

#[test]
fn csp_refusals_are_counted_once_per_request_and_per_script() {
    let counters = SandboxCounters::default();
    let gate = SecurityGate::new(
        &url("https://example.com/"),
        Some(CspPolicy::parse("script-src 'self'").unwrap()),
        counters.clone(),
    );
    assert!(gate.check(RequestKind::Script, &url("https://evil.example/a.js")).is_err());
    assert!(gate.check(RequestKind::Script, &url("https://evil.example/b.js")).is_err());
    assert!(gate.check(RequestKind::Image, &url("https://evil.example/c.png")).is_ok());

    assert_eq!(counters.csp_violations(), 2);
    assert_eq!(counters.blocked_scripts(), 2);
}

// --- Mixed content ---

#[test]
fn https_document_blocks_http_and_ws_subresources() {
    let counters = SandboxCounters::default();
    let gate = SecurityGate::new(&url("https://bank.example/"), None, counters.clone());

    assert_eq!(
        gate.check(RequestKind::Image, &url("http://cdn.example/a.png")),
        Err(BlockReason::MixedContent)
    );
    assert_eq!(
        gate.check(RequestKind::Script, &url("http://cdn.example/a.js")),
        Err(BlockReason::MixedContent)
    );
    assert_eq!(
        gate.check(RequestKind::Stylesheet, &url("ws://cdn.example/a.css")),
        Err(BlockReason::BlockedScheme)
    );
    assert_eq!(
        gate.check(RequestKind::Image, &url("https://cdn.example/a.png")),
        Ok(())
    );
    // `data:` images are not mixed content.
    assert_eq!(
        gate.check(RequestKind::Image, &url("data:image/png;base64,AAAA")),
        Ok(())
    );
    assert_eq!(counters.mixed_content_blocked(), 2);
}

#[test]
fn http_document_allows_http_subresources() {
    let gate = gate("http://plain.example/", None);
    assert_eq!(
        gate.check(RequestKind::Image, &url("http://cdn.example/a.png")),
        Ok(())
    );
}

// --- Blocked scheme list ---

#[test]
fn subresource_scheme_allow_list_is_explicit() {
    assert!(is_subresource_scheme_allowed("https", RequestKind::Image, "https"));
    assert!(is_subresource_scheme_allowed("https", RequestKind::Image, "data"));
    assert!(!is_subresource_scheme_allowed("https", RequestKind::Script, "data"));
    assert!(is_subresource_scheme_allowed("https", RequestKind::Stylesheet, "data"));
    assert!(is_subresource_scheme_allowed("https", RequestKind::Image, "blob"));
    assert!(!is_subresource_scheme_allowed("https", RequestKind::Image, "javascript"));
    assert!(!is_subresource_scheme_allowed("https", RequestKind::Image, "mailto"));
    assert!(!is_subresource_scheme_allowed("https", RequestKind::Image, "about"));
    // `file:` only for local documents.
    assert!(!is_subresource_scheme_allowed("https", RequestKind::Image, "file"));
    assert!(is_subresource_scheme_allowed("file", RequestKind::Image, "file"));

    assert!(is_navigable_scheme("https"));
    assert!(is_navigable_scheme("about"));
    assert!(!is_navigable_scheme("javascript"));
    assert!(!is_navigable_scheme("ws"));
}

#[test]
fn script_and_javascript_urls_are_refused_as_subresources() {
    let counters = SandboxCounters::default();
    let gate = SecurityGate::new(&url("https://example.com/"), None, counters.clone());

    assert_eq!(
        gate.check(RequestKind::Script, &url("javascript:void(0)")),
        Err(BlockReason::BlockedScheme)
    );
    assert_eq!(
        gate.check(RequestKind::Image, &url("file:///sdcard/logo.png")),
        Err(BlockReason::LocalFileFromRemote)
    );
    assert_eq!(counters.blocked_schemes(), 2);
}

// --- Redirect origin re-check ---

#[test]
fn redirect_from_https_to_http_is_rechecked_as_mixed_content() {
    let counters = SandboxCounters::default();
    let gate = SecurityGate::new(&url("https://bank.example/"), None, counters.clone());

    let start = url("https://cdn.example/style.css");
    let landed = url("http://cdn.example/style.css");
    assert_eq!(
        gate.check_redirect(RequestKind::Stylesheet, &start, &landed),
        Err(BlockReason::MixedContent)
    );
    assert_eq!(counters.mixed_content_blocked(), 1);
}

#[test]
fn redirect_leaving_the_document_origin_is_allowed_and_counted() {
    let counters = SandboxCounters::default();
    let gate = SecurityGate::new(&url("https://example.com/"), None, counters.clone());

    // Cross-origin but still HTTPS: allowed, recorded for telemetry.
    let start = url("https://example.com/app.js");
    let landed = url("https://cdn.example/app.js");
    assert_eq!(gate.check_redirect(RequestKind::Script, &start, &landed), Ok(()));
    assert_eq!(counters.cross_origin_redirects(), 1);

    // A redirect back into the document origin is still an origin change.
    let start = url("https://cdn.example/app.js");
    let landed = url("https://example.com/app.js");
    assert_eq!(gate.check_redirect(RequestKind::Script, &start, &landed), Ok(()));
    assert_eq!(counters.cross_origin_redirects(), 2);

    // A same-origin redirect adds nothing.
    let start = url("https://cdn.example/a.js");
    let landed = url("https://cdn.example/b.js");
    assert_eq!(gate.check_redirect(RequestKind::Script, &start, &landed), Ok(()));
    assert_eq!(counters.cross_origin_redirects(), 2);
}

#[test]
fn redirect_into_a_csp_denied_host_is_refused() {
    let gate = gate("https://example.com/", Some("script-src 'self'"));
    let start = url("https://example.com/go");
    let landed = url("https://evil.example/xss.js");
    assert_eq!(
        gate.check_redirect(RequestKind::Script, &start, &landed),
        Err(BlockReason::CspViolation)
    );
}

// --- First-party cookie partitioning and SameSite ---

#[test]
fn cookies_are_partitioned_by_top_level_site() {
    let mut jar = CookieJar::new();
    let counters = SandboxCounters::default();
    jar.set_counters(counters.clone());

    let bank = url("https://bank.example/account");
    let tracker = url("https://tracker.example/pixel");
    jar.set_top_level_site(Some(&bank));

    // First-party writes land in the partition.
    let cookie = parse_set_cookie("session=abc; Path=/", "bank.example", "/").unwrap();
    jar.store(cookie, &bank);
    assert_eq!(jar.get_cookie_header_value(&bank, true).as_deref(), Some("session=abc"));

    // A third-party cookie stored while the tab is on the bank site is refused.
    let third = parse_set_cookie("tid=zzz; Path=/", "tracker.example", "/").unwrap();
    jar.store(third, &tracker);
    assert_eq!(counters.third_party_cookies_rejected(), 1);
    assert_eq!(jar.get_cookie_header_value(&tracker, true), None);

    // After a top-level navigation to the tracker's own site it becomes first party...
    jar.set_top_level_site(Some(&tracker));
    assert_eq!(jar.get_cookie_header_value(&tracker, true), None);
    let own = parse_set_cookie("tid=zzz; Path=/", "tracker.example", "/").unwrap();
    jar.store(own, &tracker);
    assert_eq!(jar.get_cookie_header_value(&tracker, true).as_deref(), Some("tid=zzz"));

    // ...and the bank's cookie is no longer visible.
    assert_eq!(jar.get_cookie_header_value(&bank, true), None);
}

#[test]
fn partner_subdomains_share_a_partition() {
    let mut jar = CookieJar::new();
    let site = url("https://www.example.com/");
    jar.set_top_level_site(Some(&site));
    assert_eq!(jar.top_level_site(), Some("example.com"));

    let api = url("https://api.example.com/v1");
    let cookie = parse_set_cookie("k=v; Domain=example.com; Path=/", "api.example.com", "/").unwrap();
    jar.store(cookie, &api);
    assert_eq!(jar.get_cookie_header_value(&api, true).as_deref(), Some("k=v"));
}

#[test]
fn cross_site_requests_withhold_lax_and_strict_cookies() {
    let mut jar = CookieJar::new();
    let site = url("https://shop.example/");
    jar.set_top_level_site(Some(&site));

    // The cookie is first-party for a subdomain of the same site.
    let cdn_same_site = url("https://static.shop.example/beacon");
    for (name, same_site) in [
        ("lax", SameSite::Lax),
        ("strict", SameSite::Strict),
        ("none_secure", SameSite::None),
    ] {
        jar.add_cookie(Cookie {
            name: name.to_string(),
            value: "v".to_string(),
            domain: "shop.example".to_string(),
            path: "/".to_string(),
            secure: true,
            http_only: false,
            same_site,
            max_age: None,
            host_only: false,
            expires: None,
        });
    }
    jar.add_cookie(Cookie {
        name: "none_insecure".to_string(),
        value: "v".to_string(),
        domain: "shop.example".to_string(),
        path: "/".to_string(),
        secure: false,
        http_only: false,
        same_site: SameSite::None,
        max_age: None,
        host_only: false,
        expires: None,
    });

    // Same-site request: everything is visible.
    let same_site_header = jar
        .get_cookie_header_value_for_request(&cdn_same_site, true, false)
        .unwrap_or_default();
    assert!(same_site_header.contains("lax"));
    assert!(same_site_header.contains("strict"));

    // Cross-site request: Lax/Strict are withheld, None+Secure survives.
    let cross_site_header = jar
        .get_cookie_header_value_for_request(&cdn_same_site, true, true)
        .unwrap_or_default();
    assert!(!cross_site_header.contains("lax"));
    assert!(!cross_site_header.contains("strict"));
    assert!(cross_site_header.contains("none_secure"));

    // A same-site request to a different site host still works after pinning.
}

#[test]
fn httponly_cookies_stay_hidden_from_scripts_inside_a_partition() {
    let mut jar = CookieJar::new();
    let url = url("https://example.com/");
    jar.set_top_level_site(Some(&url));

    jar.store_with_context(
        parse_set_cookie("sid=secret; HttpOnly; Path=/", "example.com", "/").unwrap(),
        &url,
        true,
    );
    jar.store_with_context(
        parse_set_cookie("theme=dark; Path=/", "example.com", "/").unwrap(),
        &url,
        false,
    );

    let script_view: Vec<&Cookie> = jar.get_cookies_for_url(&url, false);
    assert_eq!(script_view.len(), 1);
    assert_eq!(script_view[0].name, "theme");

    let network_view = jar.get_cookie_header_value(&url, true).unwrap_or_default();
    assert!(network_view.contains("sid=secret"));
}

#[test]
fn csp_strict_dynamic_and_nonced_external_scripts() {
    let g = gate(
        "https://old.reddit.com/",
        Some("script-src 'self' 'strict-dynamic' 'nonce-abc123'"),
    );

    // Parser-inserted cross-origin script without matching nonce is blocked.
    assert_eq!(
        g.check_script(&url("https://www.redditstatic.com/a.js"), None, false),
        Err(BlockReason::CspViolation)
    );
    // Parser-inserted cross-origin script carrying the CSP nonce is allowed.
    assert_eq!(
        g.check_script(&url("https://www.redditstatic.com/a.js"), Some("abc123"), false),
        Ok(())
    );
    // Dynamically injected script by an already-trusted script is allowed under `'strict-dynamic'`.
    assert_eq!(
        g.check_script(&url("https://www.redditstatic.com/dynamic.js"), None, true),
        Ok(())
    );
    // Mixed content is still blocked even under `'strict-dynamic'`.
    assert_eq!(
        g.check_script(&url("http://www.redditstatic.com/dyn.js"), None, true),
        Err(BlockReason::MixedContent)
    );
}

#[test]
fn web_pages_redirect_only_to_web_pages() {
    assert!(may_redirect("https", "http"));
    assert!(may_redirect("http", "HTTPS"));
    for to in ["file", "data", "about", "blob", "javascript", "content", "intent"] {
        assert!(!may_redirect("https", to), "https -> {to}");
    }
    assert!(may_redirect("file", "file"), "local pages may move between local files");
    assert!(!may_redirect("data", "file"));
}
