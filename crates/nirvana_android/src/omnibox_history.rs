//! Omnibox history and bookmark search for the app, on the storage crate's full-text index
//! ([`FtsHistoryIndex`]: BM25F over titles and URLs plus frecency). The app's own store
//! (SharedPreferences in `BrowserModels.kt`) stays the source of truth: it seeds this
//! in-memory index at start-up and keeps it current; the index only answers queries.

use std::sync::{Mutex, OnceLock};

use nirvana_storage::vault_fts_history::{BookmarkTree, FtsHistoryIndex, SuggestionSource, VisitType};

fn index() -> &'static Mutex<FtsHistoryIndex> {
    static INDEX: OnceLock<Mutex<FtsHistoryIndex>> = OnceLock::new();
    INDEX.get_or_init(|| Mutex::new(FtsHistoryIndex::new()))
}

fn with_index<T>(f: impl FnOnce(&mut FtsHistoryIndex) -> T) -> T {
    // A panic while holding the lock leaves a usable index: take it back.
    let mut guard = index().lock().unwrap_or_else(|p| p.into_inner());
    f(&mut guard)
}

fn indexable(url: &str) -> bool {
    let u = url.trim();
    !u.is_empty() && !u.starts_with("nirvana://") && !u.starts_with("about:") && !u.starts_with("javascript:")
}

/// One history or bookmark row from the app's store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredItem {
    pub url: String,
    pub title: String,
    pub at_ms: u64,
}

/// Replaces the whole index with the app's history (any order) and bookmarks.
pub fn rebuild(history: &[StoredItem], bookmarks: &[StoredItem]) {
    let mut fresh = FtsHistoryIndex::new();
    let mut hist: Vec<&StoredItem> = history.iter().filter(|h| indexable(&h.url)).collect();
    hist.sort_by_key(|h| h.at_ms);
    for h in hist {
        fresh.record_visit(&h.url, &h.title, "", VisitType::Link, h.at_ms);
    }
    for b in bookmarks.iter().filter(|b| indexable(&b.url)) {
        fresh.add_bookmark(BookmarkTree::MOBILE_BOOKMARKS_ID, b.title.clone(), b.url.clone(), Vec::new(), b.at_ms);
    }
    with_index(|ix| *ix = fresh);
}

/// Records a page visit. `typed` visits (the user typed the address) rank higher.
pub fn record_visit(url: &str, title: &str, typed: bool, now_ms: u64) {
    if !indexable(url) {
        return;
    }
    let kind = if typed { VisitType::Typed } else { VisitType::Link };
    with_index(|ix| {
        ix.record_visit(url, title, "", kind, now_ms);
    });
}

/// Adds or removes the bookmark for `url`.
pub fn set_bookmark(url: &str, title: &str, on: bool, now_ms: u64) {
    if !indexable(url) {
        return;
    }
    with_index(|ix| {
        let existing = ix.bookmarks().find_by_url(url);
        if on {
            if existing.is_empty() {
                ix.add_bookmark(BookmarkTree::MOBILE_BOOKMARKS_ID, title.to_string(), url.to_string(), Vec::new(), now_ms);
            }
        } else {
            for id in existing {
                ix.delete_bookmark(id);
            }
        }
    });
}

/// Forgets every history visit (bookmarks stay).
pub fn clear_history() {
    with_index(|ix| {
        ix.delete_history_range(0, u64::MAX);
    });
}

/// One omnibox row: where it goes, its title, and whether it is a bookmark.
#[derive(Debug, Clone, PartialEq)]
pub struct Suggestion {
    pub url: String,
    pub title: String,
    pub bookmark: bool,
}

/// The best `limit` history and bookmark matches for what the user typed.
pub fn query(input: &str, limit: usize, now_ms: u64) -> Vec<Suggestion> {
    if input.trim().is_empty() || limit == 0 {
        return Vec::new();
    }
    with_index(|ix| {
        ix.omnibox_autocomplete(input, limit, now_ms)
            .into_iter()
            .map(|s| Suggestion {
                bookmark: !matches!(s.source, SuggestionSource::History),
                url: s.url,
                title: s.title,
            })
            .collect()
    })
}

/// [`query`] as a JSON array of `{"url","title","bookmark"}` objects, for the app.
pub fn query_json(input: &str, limit: usize, now_ms: u64) -> String {
    let mut out = String::from("[");
    for (i, s) in query(input, limit, now_ms).iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str("{\"url\":");
        push_json_str(&mut out, &s.url);
        out.push_str(",\"title\":");
        push_json_str(&mut out, &s.title);
        out.push_str(if s.bookmark { ",\"bookmark\":true}" } else { ",\"bookmark\":false}" });
    }
    out.push(']');
    out
}

fn push_json_str(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Parses the app's rebuild payload: one item per line, `url \t title \t at_ms`.
pub fn parse_items(payload: &str) -> Vec<StoredItem> {
    payload
        .lines()
        .filter_map(|line| {
            let mut parts = line.splitn(3, '\t');
            let url = parts.next()?.trim().to_string();
            let title = parts.next().unwrap_or("").to_string();
            let at_ms = parts.next().and_then(|v| v.trim().parse().ok()).unwrap_or(0);
            (!url.is_empty()).then_some(StoredItem { url, title, at_ms })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::push_json_str;

    #[test]
    fn json_strings_are_escaped() {
        let mut out = String::new();
        push_json_str(&mut out, "a \"q\" \\ b\n\u{1}é");
        assert_eq!(out, "\"a \\\"q\\\" \\\\ b\\n\\u0001é\"");
    }
}
