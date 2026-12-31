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
