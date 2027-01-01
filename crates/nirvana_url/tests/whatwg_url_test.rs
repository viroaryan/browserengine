//! The URL Standard's parser: results checked against what the standard (and every
//! browser) gives for each input. Before this parser, credentials were dropped,
//! spaces failed, IPv4 numbers and IPv6 hosts weren't normalized, IDN hosts stayed in
//! Unicode, `//` in a path collapsed and `https://a.com:0/` lost its port.
use nirvana_url::{Url, UrlComponent};

fn href(input: &str) -> Option<String> {
    Url::parse(input).ok().map(|u| u.as_str())
}

fn rel(input: &str, base: &str) -> Option<String> {
    let b = Url::parse(base).unwrap();
    Url::parse_with_base(input, Some(&b)).ok().map(|u| u.as_str())
}

#[test]
fn absolute_urls() {
    let cases: &[(&str, Option<&str>)] = &[
        ("http://user:pass@example.com:8080/p?q#f", Some("http://user:pass@example.com:8080/p?q#f")),
        ("HTTP://EXAMPLE.COM/", Some("http://example.com/")),
        ("http://example.com:80/", Some("http://example.com/")),
        ("https://example.com:0/", Some("https://example.com:0/")),
        ("http://example.com", Some("http://example.com/")),
        ("  http://example.com/\t\n ", Some("http://example.com/")),
        ("http://a@b@c/", Some("http://a%40b@c/")),
        ("http://example.com/a b", Some("http://example.com/a%20b")),
        ("http://example.com/a//b", Some("http://example.com/a//b")),
        ("http://example.com/%7Efoo/../bar", Some("http://example.com/bar")),
        ("http://example.com/a/%2e%2E/b", Some("http://example.com/b")),
        ("http://example.com/?q=a b'", Some("http://example.com/?q=a%20b%27")),
        ("foo://x/?q=a'b", Some("foo://x/?q=a'b")),
        ("http://example.com/#a b", Some("http://example.com/#a%20b")),
        ("http://example.com/é", Some("http://example.com/%C3%A9")),
        ("mailto:someone@example.com", Some("mailto:someone@example.com")),
        ("data:text/plain,hi there", Some("data:text/plain,hi there")),
        ("javascript:alert(1)", Some("javascript:alert(1)")),
        ("http:\\\\example.com\\a\\b", Some("http://example.com/a/b")),
        ("file:///C:/dir/../x", Some("file:///C:/x")),
        ("file:///C:/..", Some("file:///C:/")),
        ("file://localhost/etc/hosts", Some("file:///etc/hosts")),
        ("file:///sdcard/Download/a.html", Some("file:///sdcard/Download/a.html")),
        ("http://ex ample.com/", None),
        ("http://example.com:65536/", None),
        ("http://example.com:8a/", None),
        ("http://", None),
        ("http://@/", None),
        ("not a url", None),
        ("", None),
    ];
    for &(input, want) in cases {
        assert_eq!(href(input).as_deref(), want, "{input:?}");
    }
}

#[test]
fn hosts() {
    let cases: &[(&str, Option<&str>)] = &[
        ("http://0x7f.1/", Some("http://127.0.0.1/")),
        ("http://2130706433/", Some("http://127.0.0.1/")),
        ("http://0300.0250.1.1/", Some("http://192.168.1.1/")),
        ("http://%30%78%37%66.1/", Some("http://127.0.0.1/")),
        ("http://127.1/", Some("http://127.0.0.1/")),
        ("http://256.256.256.256/", None),
        ("http://1.2.3.4.5/", None),
        ("http://foo.09/", None),
        ("http://[0:0:0:0:0:0:0:1]/", Some("http://[::1]/")),
        ("http://[2001:db8:0:0:1:0:0:1]/", Some("http://[2001:db8::1:0:0:1]/")),
        ("http://[::ffff:192.168.0.1]/", Some("http://[::ffff:c0a8:1]/")),
        ("http://[::1]:8080/", Some("http://[::1]:8080/")),
        ("http://[::1/", None),
        ("http://[1::2::3]/", None),
        ("http://bücher.de/", Some("http://xn--bcher-kva.de/")),
        ("http://münchen.de/", Some("http://xn--mnchen-3ya.de/")),
        ("http://EXAMPLE\u{3002}com/", Some("http://example.com/")),
        ("http://ex%41mple.com/", Some("http://example.com/")),
        ("foo://Host/", Some("foo://Host/")),
    ];
    for &(input, want) in cases {
        assert_eq!(href(input).as_deref(), want, "{input:?}");
    }
    let u = Url::parse("http://[::1]:8080/").unwrap();
    assert_eq!((u.host(), u.port()), (Some("[::1]"), 8080));
}

#[test]
fn relative_references_rfc3986() {
    let base = "http://a/b/c/d;p?q";
    let cases: &[(&str, &str)] = &[
        ("g", "http://a/b/c/g"),
        ("./g", "http://a/b/c/g"),
        ("g/", "http://a/b/c/g/"),
        ("/g", "http://a/g"),
        ("//g", "http://g/"),
        ("?y", "http://a/b/c/d;p?y"),
        ("g?y", "http://a/b/c/g?y"),
        ("#s", "http://a/b/c/d;p?q#s"),
        ("g#s", "http://a/b/c/g#s"),
        (";x", "http://a/b/c/;x"),
        ("", "http://a/b/c/d;p?q"),
        (".", "http://a/b/c/"),
        ("..", "http://a/b/"),
        ("../g", "http://a/b/g"),
        ("../..", "http://a/"),
        ("../../../g", "http://a/g"),
        ("/./g", "http://a/g"),
        ("g.", "http://a/b/c/g."),
        ("..g", "http://a/b/c/..g"),
        ("http:g", "http://a/b/c/g"),
        ("https:g", "https://g/"),
        ("\\\\other\\x", "http://other/x"),
    ];
    for &(input, want) in cases {
        assert_eq!(rel(input, base).as_deref(), Some(want), "{input:?}");
    }
    assert_eq!(rel("x", "mailto:a@b"), None, "an opaque base takes no relative path");
    assert_eq!(rel("#f", "mailto:a@b").as_deref(), Some("mailto:a@b#f"));
    assert_eq!(rel("x.html", "file:///C:/dir/a.html").as_deref(), Some("file:///C:/dir/x.html"));
    assert_eq!(rel("/y", "file:///C:/dir/a.html").as_deref(), Some("file:///C:/y"));
}

#[test]
fn components_and_origin() {
    let u = Url::parse("https://user:pw@example.com:8443/a/b?x=1#frag").unwrap();
    assert_eq!(u.username(), "user");
    assert_eq!(u.password(), "pw");
    assert_eq!(u.host_port(), "example.com:8443");
    assert_eq!(u.origin(), "https://example.com:8443");
    assert_eq!(Url::parse("blob:https://example.com/uuid").unwrap().origin(), "https://example.com");
    assert_eq!(Url::parse("file:///x").unwrap().origin(), "null");
    assert_eq!(Url::parse("data:text/html,x").unwrap().origin(), "null");
    assert!(Url::parse("mailto:a@b").unwrap().has_opaque_path());
    assert_eq!(Url::parse("http://example.com/").unwrap().explicit_port(), None);
    assert_eq!(Url::parse("http://example.com/").unwrap().port(), 80);
}

fn set(url: &str, c: UrlComponent, v: &str) -> String {
    let mut u = Url::parse(url).unwrap();
    let _ = u.set(c, v);
    u.as_str()
}

#[test]
fn setters() {
    use UrlComponent::*;
    let base = "http://example.com/";
    assert_eq!(set(base, Host, "other.org:81"), "http://other.org:81/");
    assert_eq!(set(base, Hostname, "x.org:99"), base, "a hostname with a port is refused");
    assert_eq!(set(base, Hostname, "bücher.de"), "http://xn--bcher-kva.de/");
    assert_eq!(set(base, Port, "8080abc"), "http://example.com:8080/");
    assert_eq!(set("http://example.com:81/", Port, ""), base);
    assert_eq!(set(base, Port, "99999"), base);
    assert_eq!(set("http://example.com:443/", Protocol, "https"), "https://example.com/");
    assert_eq!(set(base, Protocol, "foo"), base, "special to non-special is refused");
    assert_eq!(set(base, Protocol, "ws:"), "ws://example.com/");
    assert_eq!(set(base, Pathname, "a b/../c"), "http://example.com/c");
    assert_eq!(set(base, Search, "q=1 2"), "http://example.com/?q=1%202");
    assert_eq!(set("http://example.com/?a", Search, ""), base);
    assert_eq!(set(base, Hash, "#x y"), "http://example.com/#x%20y");
    assert_eq!(set(base, Username, "us er"), "http://us%20er@example.com/");
    assert_eq!(set("http://u@example.com/", Password, "p:w"), "http://u:p%3Aw@example.com/");
    assert_eq!(set("file:///x", Port, "8"), "file:///x");
    assert_eq!(set("mailto:a@b", Pathname, "x"), "mailto:a@b");
}
