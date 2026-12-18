//! HTTP cache rules: what is stored, for how long, revalidation, and the byte budget that
//! keeps heavy sites from growing memory without limit.

use nirvana_net::cache::{Lookup, ResourceCache};
use nirvana_net::error::NetError;
use nirvana_net::handler::ProtocolHandler;
use nirvana_net::loader::ResourceLoader;
use nirvana_net::response::Response;
use nirvana_url::Url;
use std::sync::{Arc, Mutex};

const NOW: i64 = 1_800_000_000;

fn resp(status: u16, mime: &str, headers: &[(&str, &str)], body: &[u8]) -> Response {
    let mut r = Response::ok(body.to_vec(), Some(mime.to_string()));
    r.status = status;
    for (k, v) in headers {
        r.headers.insert(k.to_string(), v.to_string());
    }
    r
}

fn fresh(c: &ResourceCache, url: &str, at: i64) -> bool {
    matches!(c.lookup_at(url, at), Lookup::Fresh(_))
}

#[test]
fn html_without_a_lifetime_is_never_served_stale_on_reload() {
    let c = ResourceCache::new(16);
    c.insert_at("https://news.example/".into(), resp(200, "text/html", &[], b"<p>old</p>"), NOW);
    assert!(!fresh(&c, "https://news.example/", NOW + 1));
    c.insert_at("https://api.example/scores".into(), resp(200, "application/json", &[], b"{}"), NOW);
    assert!(!fresh(&c, "https://api.example/scores", NOW + 1), "live API data must not be cached");
    // A static script without headers gets the short heuristic lifetime.
    c.insert_at("https://cdn.example/a.js".into(), resp(200, "text/javascript", &[], b"1"), NOW);
    assert!(fresh(&c, "https://cdn.example/a.js", NOW + 299));
    assert!(!fresh(&c, "https://cdn.example/a.js", NOW + 301));
}

#[test]
fn errors_are_not_cached_unless_the_server_says_so() {
    let c = ResourceCache::new(16);
    c.insert_at("https://x/500".into(), resp(500, "text/css", &[("cache-control", "max-age=60")], b""), NOW);
    c.insert_at("https://x/404".into(), resp(404, "text/css", &[], b""), NOW);
    c.insert_at("https://x/206".into(), resp(206, "video/mp4", &[("cache-control", "max-age=60")], b""), NOW);
    assert!(c.is_empty());
    c.insert_at("https://x/gone".into(), resp(404, "text/css", &[("cache-control", "max-age=60")], b""), NOW);
    assert!(fresh(&c, "https://x/gone", NOW + 10));
}

#[test]
fn max_age_expires_and_vary_star_and_no_store() {
    let c = ResourceCache::new(16);
    c.insert_at("https://x/a.css".into(), resp(200, "text/css", &[("cache-control", "public, max-age=100")], b""), NOW);
    assert!(fresh(&c, "https://x/a.css", NOW + 99) && !fresh(&c, "https://x/a.css", NOW + 100));
    c.insert_at(
        "https://x/b.css".into(),
        resp(
            200,
            "text/css",
            &[("date", "Fri, 15 Jan 2027 08:00:00 GMT"), ("expires", "Fri, 15 Jan 2027 08:10:00 GMT")],
            b"",
        ),
        NOW,
    );
    assert!(fresh(&c, "https://x/b.css", NOW + 599) && !fresh(&c, "https://x/b.css", NOW + 600));
    c.insert_at("https://x/c.css".into(), resp(200, "text/css", &[("vary", "*")], b""), NOW);
    c.insert_at("https://x/d.css".into(), resp(200, "text/css", &[("cache-control", "no-store")], b""), NOW);
    c.insert_at("https://x/e.css".into(), resp(200, "text/css", &[("cache-control", "no-cache")], b""), NOW);
    assert!(matches!(c.lookup_at("https://x/c.css", NOW), Lookup::Miss));
    assert!(matches!(c.lookup_at("https://x/d.css", NOW), Lookup::Miss));
    assert!(matches!(c.lookup_at("https://x/e.css", NOW), Lookup::Miss), "no-cache without validator");
}

#[test]
fn stale_entries_with_validators_are_revalidated() {
    let c = ResourceCache::new(16);
    let url = "https://x/app.js";
    c.insert_at(url.into(), resp(200, "text/javascript", &[("cache-control", "max-age=10"), ("etag", "\"v1\"")], b"code"), NOW);
    match c.lookup_at(url, NOW + 20) {
        Lookup::Stale { if_none_match, .. } => assert_eq!(if_none_match.as_deref(), Some("\"v1\"")),
        other => panic!("expected stale, got {other:?}"),
    }
    let not_modified = resp(304, "text/javascript", &[("cache-control", "max-age=60")], b"");
    let back = c.revalidated_at(url, &not_modified, NOW + 20).expect("revalidated");
    assert_eq!(back.body, b"code");
    assert_eq!(back.status, 200);
    assert!(fresh(&c, url, NOW + 79) && !fresh(&c, url, NOW + 81));
}

#[test]
fn byte_budget_and_big_bodies_are_bounded() {
    let c = ResourceCache::with_limits(1000, 10_000, 4_000);
    let ok = |n: usize| resp(200, "image/png", &[("cache-control", "max-age=600")], &vec![0u8; n]);
    c.insert_at("https://x/huge.png".into(), ok(5_000), NOW);
    assert!(c.is_empty(), "a body over the per-entry cap is not kept");
    for i in 0..20 {
        c.insert_at(format!("https://x/{i}.png"), ok(1_000), NOW + i);
    }
    assert!(c.total_bytes() <= 10_000, "total {}", c.total_bytes());
    assert!(fresh(&c, "https://x/19.png", NOW + 30));
    assert!(matches!(c.lookup_at("https://x/0.png", NOW + 30), Lookup::Miss));
    // Recently used entries survive over older unused ones.
    c.lookup_at("https://x/14.png", NOW + 31);
    for i in 20..24 {
        c.insert_at(format!("https://x/{i}.png"), ok(1_000), NOW + 32);
    }
    assert!(fresh(&c, "https://x/14.png", NOW + 33));
    assert!(matches!(c.lookup_at("https://x/15.png", NOW + 33), Lookup::Miss));
    c.clear();
    assert_eq!(c.total_bytes(), 0);
}

/// One request's headers as name and value pairs.
type Headers = Vec<(String, String)>;
#[derive(Debug, Clone, Default)]
struct Origin {
    seen: Arc<Mutex<Vec<Headers>>>,
}

impl ProtocolHandler for Origin {
    fn can_handle(&self, scheme: &str) -> bool {
        scheme == "mock"
    }
    fn fetch(&self, url: &Url) -> Result<Response, NetError> {
        self.fetch_with_headers(url, &[])
    }
    fn fetch_with_headers(&self, _url: &Url, headers: &[(&str, &str)]) -> Result<Response, NetError> {
        self.seen
            .lock()
            .unwrap()
            .push(headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect());
        if headers.iter().any(|(k, v)| *k == "If-None-Match" && *v == "\"abc\"") {
            return Ok(resp(304, "text/css", &[("cache-control", "max-age=0")], b""));
        }
        Ok(resp(200, "text/css", &[("cache-control", "max-age=0"), ("etag", "\"abc\"")], b"body{}"))
    }
}

#[test]
fn loader_sends_if_none_match_and_uses_the_cached_body_on_304() {
    let origin = Origin::default();
    let loader = ResourceLoader::with_handlers(vec![Box::new(origin.clone())]);
    let url = Url::parse("mock://site/style.css").unwrap();
    assert_eq!(loader.fetch(&url).unwrap().body, b"body{}");
    let second = loader.fetch(&url).unwrap();
    assert_eq!(second.status, 200);
    assert_eq!(second.body, b"body{}");
    let seen = origin.seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert!(seen[0].is_empty());
    assert!(seen[1].iter().any(|(k, v)| k == "If-None-Match" && v == "\"abc\""));
}

#[test]
fn data_urls_are_not_cached() {
    let loader = ResourceLoader::new();
    loader.fetch_string("data:text/css,body{}").unwrap();
    assert!(loader.cache().is_empty());
}
