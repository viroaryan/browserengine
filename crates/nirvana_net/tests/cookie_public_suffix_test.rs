//! RFC 6265 §5.3 step 5 (and RFC 6265bis §5.7): a `Domain` attribute that is a public
//! suffix would hand the cookie to every site under that suffix, so it is refused, or kept
//! host-only when it equals the request's own host.

use nirvana_net::cookie::{CookieJar, parse_set_cookie};
use nirvana_url::Url;

fn set(jar: &mut CookieJar, origin: &str, header: &str) {
    let url = Url::parse(origin).unwrap();
    let cookie = parse_set_cookie(header, url.host().unwrap(), "/").unwrap();
    jar.store(cookie, &url);
}

fn sent_to(jar: &CookieJar, url: &str) -> Option<String> {
    jar.get_cookie_header_value(&Url::parse(url).unwrap(), true)
}

#[test]
fn a_cookie_for_a_whole_public_suffix_is_refused() {
    for (origin, suffix, other) in [
        ("https://evil.com/", "com", "https://bank.com/"),
        ("https://evil.co.uk/", "co.uk", "https://bank.co.uk/"),
        ("https://alice.github.io/", "github.io", "https://bob.github.io/"),
        ("https://a.b.vercel.app/", "vercel.app", "https://c.vercel.app/"),
    ] {
        let mut jar = CookieJar::new();
        set(&mut jar, origin, &format!("sid=evil; Domain={suffix}; Path=/"));
        set(&mut jar, origin, &format!("sid2=evil; Domain=.{suffix}; Path=/"));
        assert_eq!(sent_to(&jar, other), None, "Domain={suffix} from {origin} reached {other}");
    }
}

#[test]
fn a_registrable_domain_cookie_still_works_across_its_subdomains() {
    let mut jar = CookieJar::new();
    set(&mut jar, "https://www.example.co.uk/", "a=1; Domain=example.co.uk; Path=/");
    assert_eq!(sent_to(&jar, "https://shop.example.co.uk/").as_deref(), Some("a=1"));
    assert_eq!(sent_to(&jar, "https://other.co.uk/"), None);
}

#[test]
fn a_host_that_is_itself_a_public_suffix_keeps_its_cookie_host_only() {
    // RFC 6265 §5.3 step 5: the domain equals the request host, so the cookie stays,
    // but only for that host.
    let mut jar = CookieJar::new();
    set(&mut jar, "https://github.io/", "a=1; Domain=github.io; Path=/");
    assert_eq!(sent_to(&jar, "https://github.io/").as_deref(), Some("a=1"));
    assert_eq!(sent_to(&jar, "https://bob.github.io/"), None);
}
