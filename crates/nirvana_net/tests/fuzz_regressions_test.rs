//! Server-controlled header values that crashed a parser under `cargo fuzz` (see `fuzz/`).

use nirvana_net::cookie::{parse_cookie_date, parse_set_cookie};

#[test]
fn non_ascii_cookie_date_is_ignored_not_a_panic() {
    // A two-byte character straddling byte 3 crashed the month check.
    assert_eq!(parse_cookie_date("\u{6a2}\u{6a2}"), None);
    let c = parse_set_cookie("id=1; Expires=\u{6a2}\u{6a2} 10:00:00 2030", "example.com", "/");
    assert!(c.is_some(), "the cookie itself is still kept, without the bad date");
}

#[test]
fn ordinary_cookie_dates_still_parse() {
    assert!(parse_cookie_date("Wed, 21 Oct 2015 07:28:00 GMT").is_some());
}

#[test]
fn csp_source_with_non_ascii_text_is_not_a_panic() {
    use nirvana_net::web_security::{CspDisposition, CspPolicy3};
    // Found by the fuzzer: a multi-byte character across byte 7 of a source expression
    // crashed the `'nonce-` check.
    let _ = CspPolicy3::parse("script-src \u{3b1}\u{14}\u{0}\u{0}\u{0}\u{0}\u{0}\u{0}\u{3b1}", CspDisposition::Enforce);
    let _ = CspPolicy3::parse("script-src 'nonce\u{3b1}abc'", CspDisposition::Enforce);
}
