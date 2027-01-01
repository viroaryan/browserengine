//! Script's `URL` uses the engine's URL Standard parser. Before, it was a regular
//! expression: credentials stayed in `host`, `bücher.de` stayed in Unicode, `0x7f.1` was
//! not an IPv4 address, spaces stayed raw in `href`, and `new URL('x', 'mailto:a')` worked.
use nirvana_engine::engine::NirvanaEngine;

fn eval(e: &mut NirvanaEngine, code: &str) -> String {
    e.evaluate_js(code).unwrap_or_else(|err| panic!("{code}: {err:?}"))
}

fn engine() -> NirvanaEngine {
    let mut e = NirvanaEngine::new(300, 300);
    e.load_html("<html><body></body></html>", None);
    e
}

#[test]
fn components_follow_the_url_standard() {
    let mut e = engine();
    let got = eval(&mut e, "var u = new URL('HTTPS://user:p%40ss@Bücher.DE:8443/a b/../c?q=1 2#f g');
        [u.href, u.protocol, u.username, u.password, u.host, u.hostname, u.port, u.pathname, u.search, u.hash, u.origin].join(' | ')");
    assert_eq!(
        got,
        "https://user:p%40ss@xn--bcher-kva.de:8443/c?q=1%202#f%20g | https: | user | p%40ss | xn--bcher-kva.de:8443 | xn--bcher-kva.de | 8443 | /c | ?q=1%202 | #f%20g | https://xn--bcher-kva.de:8443"
    );
    let got = eval(&mut e, "[new URL('http://0x7f.1/').host, new URL('http://[0:0::1]/').host, new URL('http://example.com:80/').port, new URL('blob:https://a.com/x').origin, new URL('mailto:a@b').pathname].join(' | ')");
    assert_eq!(got, "127.0.0.1 | [::1] |  | https://a.com | a@b");
}

#[test]
fn parsing_failures_and_relative_urls() {
    let mut e = engine();
    let got = eval(&mut e, "function t(f){ try { return f(); } catch (err) { return err.name; } }
        [t(function(){ return new URL('http://ex ample.com'); }), t(function(){ return new URL('x', 'mailto:a@b'); }),
         URL.canParse('http://256.0.0.1'), URL.canParse('/a', 'https://x.org'), String(URL.parse('nope')),
         new URL('../g?y#s', 'http://a/b/c/d;p?q').href, new URL('//cdn.x.org/l.js', 'https://site.com/').href].join(' | ')");
    assert_eq!(got, "TypeError | TypeError | false | true | null | http://a/b/g?y#s | https://cdn.x.org/l.js");
}

#[test]
fn setters_and_search_params() {
    let mut e = engine();
    let got = eval(&mut e, "var u = new URL('http://example.com/path?a=1');
        u.hostname = 'bad host'; var h1 = u.host;
        u.host = 'other.org:81'; u.protocol = 'https'; u.port = '443'; u.pathname = 'x y'; u.hash = 'top';
        u.searchParams.append('b', 'two words'); u.username = 'me';
        var s = u.search, href = u.href;
        u.search = ''; var noQuery = u.href;
        u.protocol = 'foo';
        [h1, s, href, noQuery, u.protocol].join(' | ')");
    assert_eq!(
        got,
        // Port 443 is https's default, so setting it removes the port.
        "example.com | ?a=1&b=two+words | https://me@other.org/x%20y?a=1&b=two+words#top | https://me@other.org/x%20y#top | https:"
    );
}
