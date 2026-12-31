//! Registration rules of W3C Service Workers §8 (Register, Update) and §4.2 scope
//! matching: secure contexts, origins, max scope, `Service-Worker-Allowed`, encoded
//! slashes, fragments and longest-prefix matching.

use nirvana_sw::{SwError, match_longest_scope, resolve_and_validate_scope};

fn ok(page: &str, script: &str, scope: Option<&str>, allowed: Option<&str>) -> (String, String, String) {
    resolve_and_validate_scope(page, script, scope, allowed).unwrap_or_else(|e| panic!("{page} {script} {scope:?} {allowed:?}: {e}"))
}

fn security(page: &str, script: &str, scope: Option<&str>, allowed: Option<&str>) {
    match resolve_and_validate_scope(page, script, scope, allowed) {
        Err(SwError::SecurityError(_)) => {}
        other => panic!("{page} {script} {scope:?} {allowed:?}: expected SecurityError, got {other:?}"),
    }
}

fn type_error(page: &str, script: &str, scope: Option<&str>) {
    match resolve_and_validate_scope(page, script, scope, None) {
        Err(SwError::TypeError(_)) => {}
        other => panic!("{page} {script} {scope:?}: expected TypeError, got {other:?}"),
    }
}

#[test]
fn the_default_scope_is_the_script_directory() {
    assert_eq!(ok("https://a.test/", "/sw.js", None, None).2, "https://a.test/");
    assert_eq!(ok("https://a.test/app/page", "sw.js", None, None).2, "https://a.test/app/");
    assert_eq!(ok("https://a.test/app/page", "/app/v2/sw.js?x=1", None, None).2, "https://a.test/app/v2/");
}

#[test]
fn a_scope_may_not_reach_above_the_script_directory() {
    // Not even the same path without its trailing slash, and not by `..`.
    security("https://a.test/app/", "/app/sw.js", Some("/app"), None);
    security("https://a.test/app/", "/app/sw.js", Some("/"), None);
    security("https://a.test/app/", "/app/sw.js", Some("/app/../"), None);
    security("https://a.test/app/", "/app/sw.js", Some("/app/%2e%2e/"), None);
    assert_eq!(ok("https://a.test/app/", "/app/sw.js", Some("/app/sub/"), None).2, "https://a.test/app/sub/");
    assert_eq!(ok("https://a.test/app/", "/app/sw.js", Some("sub/x?q=1"), None).2, "https://a.test/app/sub/x?q=1");
}

#[test]
fn service_worker_allowed_widens_the_max_scope_only_within_the_origin() {
    assert_eq!(ok("https://a.test/app/", "/app/sw.js", Some("/"), Some("/")).2, "https://a.test/");
    // Relative to the script, not the page.
    assert_eq!(ok("https://a.test/x/y/", "/app/js/sw.js", Some("/app/"), Some("../")).2, "https://a.test/app/");
    security("https://a.test/x/", "/app/js/sw.js", Some("/x/"), Some("../"));
    security("https://a.test/app/", "/app/sw.js", Some("/"), Some("https://b.test/"));
}

#[test]
fn script_and_scope_stay_on_the_page_origin() {
    security("https://a.test/", "https://b.test/sw.js", None, None);
    security("https://a.test/", "/sw.js", Some("https://b.test/"), None);
    // A different port or scheme is a different origin.
    security("https://a.test/", "https://a.test:8443/sw.js", None, None);
    security("https://localhost/", "http://localhost/sw.js", None, None);
}

#[test]
fn only_secure_pages_and_scripts_register() {
    security("http://a.test/", "/sw.js", None, None);
    assert!(resolve_and_validate_scope("data:text/html,x", "sw.js", None, None).is_err());
    assert!(resolve_and_validate_scope("https://a.test/", "data:text/javascript,1", None, None).is_err());
    assert!(resolve_and_validate_scope("https://a.test/", "blob:https://a.test/0-1", None, None).is_err());
    ok("http://localhost:8080/", "/sw.js", None, None);
    ok("http://app.localhost/", "/sw.js", None, None);
    ok("http://[::1]/", "/sw.js", None, None);
    // Secure Contexts §3.2: all of 127.0.0.0/8 is loopback.
    ok("http://127.0.0.1/", "/sw.js", None, None);
    ok("http://127.8.9.10/", "/sw.js", None, None);
}

#[test]
fn encoded_slashes_are_refused_in_script_and_scope_paths() {
    type_error("https://a.test/", "/a%2fsw.js", None);
    type_error("https://a.test/", "/a%5Csw.js", None);
    type_error("https://a.test/", "/sw.js", Some("/x%2F/"));
    // In the query they are only data.
    ok("https://a.test/", "/sw.js?p=a%2fb", None, None);
}

#[test]
fn fragments_are_dropped_from_script_and_scope() {
    let (_, script, scope) = ok("https://a.test/", "/sw.js#frag", Some("/#top"), None);
    assert_eq!(script, "https://a.test/sw.js");
    assert_eq!(scope, "https://a.test/");
}

#[test]
fn the_longest_matching_scope_controls_a_client() {
    let regs = [("https://a.test/", 1), ("https://a.test/app/", 2), ("https://a.test/app/admin/", 3)];
    assert_eq!(match_longest_scope("https://a.test/app/admin/x#f", regs).map(|r| r.1), Some(3));
    assert_eq!(match_longest_scope("https://a.test/app/", regs).map(|r| r.1), Some(2));
    assert_eq!(match_longest_scope("https://a.test/other", regs).map(|r| r.1), Some(1));
    assert_eq!(match_longest_scope("https://b.test/app/", regs).map(|r| r.1), None);
    // The order of registrations does not matter.
    let rev = [("https://a.test/app/admin/", 3), ("https://a.test/", 1), ("https://a.test/app/", 2)];
    assert_eq!(match_longest_scope("https://a.test/app/admin/", rev).map(|r| r.1), Some(3));
}
