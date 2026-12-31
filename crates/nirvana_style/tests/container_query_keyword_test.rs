//! `@container` keyword parsing on input with multi-byte characters.

use nirvana_style::container_scroll_anim::ContainerQueryParser;

#[test]
fn keywords_next_to_multibyte_characters_do_not_panic() {
    // `consume_keyword_ci` sliced `rest[..kw.len()]` by bytes, which panicked when that
    // byte fell inside a character.
    let p = ContainerQueryParser::new();
    for q in ["n\u{e9}t (width > 1px)", "(width > 1px) a\u{e9}", "(width > 1px) \u{1cde}r (height > 1px)", "\u{e9}"] {
        let _ = p.parse(q);
    }
    assert!(p.parse("not (width > 1px)").is_ok());
}
