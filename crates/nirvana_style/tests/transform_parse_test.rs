//! Parsing `transform` / `filter` values that carry non-ASCII text.

use nirvana_style::effects::{parse_filter, parse_transform};

fn px(s: &str) -> Option<f32> {
    s.strip_suffix("px").and_then(|n| n.trim().parse().ok())
}

#[test]
fn a_transform_with_non_ascii_bytes_does_not_split_a_character() {
    // U+00A0 (NBSP) is C2 A0 in UTF-8 and U+0085 is C2 85. Both trailing bytes used to
    // read as whitespace when cast to `char`, so the parser cut the string between the
    // two bytes of one character and panicked, in release builds as well.
    for value in [
        "translate(10px)\u{a0}rotate(5deg)",
        "\u{85}scale(2)",
        "translate(1px,\u{a0}2px)",
        "skew(\u{838}deg) translate(3px)",
        "\u{a0}\u{a0}",
        // U+0838 is E0 A0 B8: the middle byte A0 ended the name early, and the next
        // name started at B8, inside the character.
        "\u{838}translate(3px)",
        "rotate(1deg) \u{838}\u{838}scale(2)",
    ] {
        let _ = parse_transform(value, &px);
        let _ = parse_filter(value, &px, &|_| None);
    }
    // Plain ASCII whitespace still separates functions.
    assert_eq!(parse_transform("translate(10px) rotate(5deg)", &px).len(), 2);
}
