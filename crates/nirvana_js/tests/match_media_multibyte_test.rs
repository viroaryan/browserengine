//! `matchMedia` queries with multi-byte characters.

use nirvana_js::streams_bitmap::MediaQueryListRegistry;

#[test]
fn media_queries_with_multibyte_text_do_not_panic() {
    // The `not` / `only` / `and` keyword check sliced the query by bytes.
    let mut reg = MediaQueryListRegistry::default();
    for q in ["n\u{e9}t screen", "o\u{1cde}", "screen a\u{e9}d (min-width: 1px)", "\u{e9}"] {
        let _ = reg.match_media(q);
    }
}
