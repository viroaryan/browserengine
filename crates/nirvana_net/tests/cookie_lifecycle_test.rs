//! Cookie expiry, deletion, prefixes, ordering, limits and saving to disk: what keeps a
//! user signed in across app restarts and lets sites sign them out.

use nirvana_net::cookie::{
    default_cookie_path, parse_cookie_date, parse_set_cookie, parse_set_cookie_at, CookieJar,
};
use nirvana_url::Url;

fn url(s: &str) -> Url {
    Url::parse(s).unwrap()
}

fn header(jar: &CookieJar, u: &str) -> String {
    jar.get_cookie_header_value(&url(u), true).unwrap_or_default()
}

#[test]
fn cookie_dates_in_every_common_format() {
    // 2030-06-09 14:00:00 UTC
    let want = 1_907_244_000;
    assert_eq!(parse_cookie_date("Sun, 09 Jun 2030 14:00:00 GMT"), Some(want));
    assert_eq!(parse_cookie_date("Sunday, 09-Jun-30 14:00:00 GMT"), Some(want));
    assert_eq!(parse_cookie_date("Sun Jun  9 14:00:00 2030"), Some(want));
    assert_eq!(parse_cookie_date("Sun, 09-Jun-2030 14:00:00 UTC"), Some(want));
    assert_eq!(parse_cookie_date("Thu, 01 Jan 1970 00:00:00 GMT"), Some(0));
    assert_eq!(parse_cookie_date("not a date"), None);
    assert_eq!(parse_cookie_date("Sun, 32 Jun 2030 14:00:00 GMT"), None);
}

#[test]
fn expires_and_max_age_set_the_expiry() {
    let now = 1_800_000_000;
    let c = parse_set_cookie_at("a=1; Expires=Sun, 09 Jun 2030 14:00:00 GMT", "x.com", "/", now).unwrap();
    assert_eq!(c.expires, Some(1_907_244_000));
    let c = parse_set_cookie_at(
        "a=1; Max-Age=60; Expires=Sun, 09 Jun 2030 14:00:00 GMT",
        "x.com",
        "/",
        now,
    )
    .unwrap();
    assert_eq!(c.expires, Some(now + 60), "Max-Age wins over Expires");
    let c = parse_set_cookie_at("a=1", "x.com", "/", now).unwrap();
    assert_eq!(c.expires, None, "no expiry means a session cookie");
    let c = parse_set_cookie_at("a=1; Max-Age=abc", "x.com", "/", now).unwrap();
    assert_eq!(c.expires, None, "a malformed Max-Age is ignored");
}

#[test]
fn past_expires_deletes_the_cookie_so_sign_out_works() {
    let mut jar = CookieJar::new();
    let site = url("https://shop.example.com/");
    jar.store(parse_set_cookie("sid=abc; Path=/; Secure", "shop.example.com", "/").unwrap(), &site);
    assert_eq!(header(&jar, "https://shop.example.com/cart"), "sid=abc");
    jar.store(
        parse_set_cookie("sid=; Path=/; Expires=Thu, 01 Jan 1970 00:00:00 GMT", "shop.example.com", "/")
            .unwrap(),
        &site,
    );
    assert_eq!(header(&jar, "https://shop.example.com/cart"), "", "logout cookie must delete sid");
}

#[test]
fn names_are_case_sensitive() {
    let mut jar = CookieJar::new();
    let site = url("https://a.com/");
    jar.store(parse_set_cookie("SID=upper", "a.com", "/").unwrap(), &site);
    jar.store(parse_set_cookie("sid=lower", "a.com", "/").unwrap(), &site);
    let h = header(&jar, "https://a.com/");
    assert!(h.contains("SID=upper") && h.contains("sid=lower"), "{h}");
}

#[test]
fn default_path_is_the_request_directory() {
    assert_eq!(default_cookie_path("/account/login"), "/account");
    assert_eq!(default_cookie_path("/login"), "/");
    assert_eq!(default_cookie_path(""), "/");
    assert_eq!(default_cookie_path("/a/b/"), "/a/b");
}

#[test]
fn secure_and_prefixed_cookies_need_https() {
    let mut jar = CookieJar::new();
    let http = url("http://a.com/");
    let https = url("https://a.com/");
    jar.store(parse_set_cookie("s=1; Secure", "a.com", "/").unwrap(), &http);
    jar.store(parse_set_cookie("__Secure-x=1", "a.com", "/").unwrap(), &https);
    jar.store(parse_set_cookie("__Host-y=1; Secure; Path=/; Domain=a.com", "a.com", "/").unwrap(), &https);
    jar.store(parse_set_cookie("n=1; SameSite=None", "a.com", "/").unwrap(), &https);
    assert_eq!(header(&jar, "https://a.com/"), "", "all four must be rejected");

    jar.store(parse_set_cookie("__Host-ok=1; Secure; Path=/", "a.com", "/").unwrap(), &https);
    jar.store(parse_set_cookie("__Secure-ok=1; Secure", "a.com", "/").unwrap(), &https);
    let h = header(&jar, "https://a.com/");
    assert!(h.contains("__Host-ok=1") && h.contains("__Secure-ok=1"), "{h}");
}

#[test]
fn longer_paths_come_first() {
    let mut jar = CookieJar::new();
    let site = url("https://a.com/");
    jar.store(parse_set_cookie("a=root; Path=/", "a.com", "/").unwrap(), &site);
    jar.store(parse_set_cookie("a=deep; Path=/x/y", "a.com", "/").unwrap(), &site);
    assert_eq!(header(&jar, "https://a.com/x/y/z"), "a=deep; a=root");
}

#[test]
fn per_domain_limit_drops_the_oldest() {
    let mut jar = CookieJar::new();
    let site = url("https://a.com/");
    for i in 0..300 {
        jar.store(parse_set_cookie(&format!("c{i}=v"), "a.com", "/").unwrap(), &site);
    }
    assert_eq!(jar.all_cookies().len(), 180);
    let h = header(&jar, "https://a.com/");
    assert!(!h.contains("c0=v") && h.contains("c299=v"));
    let big = "x".repeat(5000);
    jar.store(parse_set_cookie(&format!("big={big}"), "a.com", "/").unwrap(), &site);
    assert!(!header(&jar, "https://a.com/").contains("big="), "oversized cookie rejected");
}

#[test]
fn persistent_cookies_survive_a_restart_and_session_cookies_do_not() {
    let now = 1_800_000_000;
    let mut jar = CookieJar::new();
    let site = url("https://news.example.org/");
    jar.store(
        parse_set_cookie_at("login=tok%en\tvalue; Max-Age=86400; Secure; HttpOnly", "news.example.org", "/", now)
            .unwrap(),
        &site,
    );
    jar.store(
        parse_set_cookie_at("consent=yes; Domain=example.org; Max-Age=3600; SameSite=Strict", "news.example.org", "/", now)
            .unwrap(),
        &site,
    );
    jar.store(parse_set_cookie_at("tmp=1", "news.example.org", "/", now).unwrap(), &site);
    let v = jar.version();
    let saved = jar.to_persistent_string(now);
    assert_eq!(jar.version(), v, "saving does not change the jar");

    let mut restored = CookieJar::new();
    assert_eq!(restored.load_persistent_str(&saved, now + 10), 2);
    let cookies = restored.all_cookies();
    let login = cookies.iter().find(|c| c.name == "login").unwrap();
    assert_eq!(login.value, "tok%en\tvalue");
    assert!(login.secure && login.http_only && login.host_only);
    let consent = cookies.iter().find(|c| c.name == "consent").unwrap();
    assert!(!consent.host_only && consent.domain == "example.org");
    assert!(cookies.iter().all(|c| c.name != "tmp"), "session cookies are not saved");

    // Loaded later than one hour: the consent cookie has expired.
    let mut late = CookieJar::new();
    assert_eq!(late.load_persistent_str(&saved, now + 7200), 1);

    // Garbage and other formats load nothing.
    assert_eq!(CookieJar::new().load_persistent_str("junk\nmore", now), 0);
    assert_eq!(
        CookieJar::new().load_persistent_str("NIRVANA-COOKIES 1\na\tb\n\t\t\t\t\t\t\n", now),
        0
    );
}

#[test]
fn version_tracks_changes() {
    let mut jar = CookieJar::new();
    let v0 = jar.version();
    jar.store(parse_set_cookie("a=1", "a.com", "/").unwrap(), &url("https://a.com/"));
    assert!(jar.version() > v0);
    let v1 = jar.version();
    jar.clear_site("www.a.com");
    assert!(jar.version() > v1);
    assert!(jar.all_cookies().is_empty());
}
