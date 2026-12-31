//! The omnibox's history and bookmark search on the engine's full-text index.

use nirvana_engine::omnibox_history::{self as oh, StoredItem};

fn item(url: &str, title: &str, at_ms: u64) -> StoredItem {
    StoredItem { url: url.into(), title: title.into(), at_ms }
}

const NOW: u64 = 1_800_000_000_000;

// The index is process-wide, so one test drives it end to end.
#[test]
fn omnibox_index_ranks_tracks_and_forgets() {
    oh::rebuild(
        &[
            item("https://doc.rust-lang.org/book/", "The Rust Programming Language", NOW - 3_600_000),
            item("https://news.ycombinator.com/", "Hacker News", NOW - 60_000),
            item("nirvana://settings", "Settings", NOW),
            item("https://example.com/rusty-pipes", "Plumbing supplies", NOW - 86_400_000 * 30),
        ],
        &[item("https://github.com/rust-lang/rust", "rust-lang/rust on GitHub", NOW - 86_400_000)],
    );

    // Words match titles and URLs, not just substrings; internal pages never show.
    let hits = oh::query("rust", 5, NOW);
    let urls: Vec<&str> = hits.iter().map(|s| s.url.as_str()).collect();
    assert!(urls.contains(&"https://doc.rust-lang.org/book/"), "{urls:?}");
    assert!(urls.contains(&"https://github.com/rust-lang/rust"), "{urls:?}");
    assert!(oh::query("settings", 5, NOW).is_empty());
    let gh = hits.iter().find(|s| s.url.contains("github")).unwrap();
    assert!(gh.bookmark);
    let book = hits.iter().find(|s| s.url.contains("doc.rust")).unwrap();
    assert!(!book.bookmark);
    assert_eq!(book.title, "The Rust Programming Language");

    // Multi-word queries narrow down.
    let prog = oh::query("rust programming", 5, NOW);
    assert_eq!(prog.first().map(|s| s.url.as_str()), Some("https://doc.rust-lang.org/book/"));

    // New visits are searchable at once; bookmarks can be removed.
    oh::record_visit("https://crates.io/crates/serde", "serde - crates.io", true, NOW);
    assert_eq!(oh::query("serde", 3, NOW).first().map(|s| s.url.as_str()), Some("https://crates.io/crates/serde"));
    oh::set_bookmark("https://github.com/rust-lang/rust", "", false, NOW);
    assert!(!oh::query("github", 5, NOW).iter().any(|s| s.url.contains("github")));
    oh::set_bookmark("https://crates.io/crates/serde", "serde", true, NOW);
    assert!(oh::query("serde", 3, NOW).iter().any(|s| s.bookmark));

    // Clearing history keeps bookmarks.
    oh::clear_history();
    assert!(oh::query("hacker", 5, NOW).is_empty());
    assert!(oh::query("serde", 3, NOW).iter().any(|s| s.url == "https://crates.io/crates/serde" && s.bookmark));

    // Limits are respected.
    assert!(oh::query("serde", 0, NOW).is_empty());
    assert!(oh::query("   ", 5, NOW).is_empty());
}

#[test]
fn payload_parsing_and_json() {
    let items = oh::parse_items("https://a.example/\tA page\t42\n\n  \tno url\t1\nhttps://b.example/\n");
    assert_eq!(items, vec![item("https://a.example/", "A page", 42), item("https://b.example/", "", 0)]);
    // No match gives an empty JSON array.
    let raw = oh::query_json("zzzz-nothing-matches", 3, NOW);
    assert_eq!(raw, "[]");
}
