//! Reader view finds a news page's article the way Firefox's Readability does, and keeps
//! what the story is made of: its picture (also a lazily loaded one), its lists and
//! quotes, its links, and a title, author and date on top. The site's menus, ads,
//! trending links, comments and footer stay out.

use nirvana_engine::engine::NirvanaEngine;
use std::io::{Read, Write};
use std::net::TcpListener;

const ARTICLE: &str = include_str!("fixtures/reader_article.html");

fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                ARTICLE.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(ARTICLE.as_bytes());
        }
    });
    format!("http://{addr}")
}

fn reader() -> (String, String) {
    let origin = serve();
    let mut e = NirvanaEngine::new(400, 800);
    e.navigate(&format!("{origin}/news/monsoon")).unwrap();
    (e.extract_reader_html().expect("the page has an article"), origin)
}

#[test]
fn the_article_is_kept_whole() {
    let (html, origin) = reader();
    assert_eq!(html.matches("<h1>").count(), 1, "one title: {html}");
    assert!(html.contains("<h1>Monsoon arrives early in Kerala</h1>"), "{html}");
    assert!(html.contains("Priya Nair · 30 Dec 2026"), "author and date under the title");
    assert!(html.contains(&format!("<img src=\"{origin}/news/rain.png\"")), "the lazily loaded picture, not its placeholder, at its whole address");
    assert!(html.contains("Rain over Kochi on Monday."), "its caption");
    assert!(html.contains("<li>Sowing of paddy can start"), "lists stay lists");
    assert!(html.contains("<blockquote>"), "quotes stay quotes");
    assert!(html.contains(&format!("<a href=\"{origin}/weather\">seven-day forecast</a>")), "links stay");
    assert!(html.contains("<h2>What it means for farmers</h2>"));
}

#[test]
fn the_rest_of_the_site_stays_out() {
    let (html, _) = reader();
    for junk in ["Trending now", "Cricket", "ADVERTISEMENT", "Great article", "Subscribe to my channel", "All rights reserved", "Sign in"] {
        assert!(!html.contains(junk), "{junk} is not part of the article");
    }
}
