//! Generated data must not hold raw invisible or bidi format characters: clippy denies
//! some of them in literals (`invisible_characters`), and none of them can be reviewed.
//! The generators write them as `\u{..}` escapes.

const INVISIBLE: &[char] = &[
    '\u{ad}', '\u{61c}', '\u{180e}', '\u{200b}', '\u{200c}', '\u{200d}', '\u{200e}', '\u{200f}', '\u{202a}',
    '\u{202b}', '\u{202c}', '\u{202d}', '\u{202e}', '\u{2060}', '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}',
    '\u{feff}',
];

#[test]
fn generated_intl_data_has_no_raw_invisible_characters() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/src/intl");
    let mut checked = 0;
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        for (n, line) in text.lines().enumerate() {
            if let Some(c) = line.chars().find(|c| INVISIBLE.contains(c)) {
                panic!("{}:{}: raw U+{:04X}; write it as \\u{{{:x}}}", path.display(), n + 1, c as u32, c as u32);
            }
        }
        checked += 1;
    }
    assert!(checked > 5, "expected the intl sources, found {checked}");
}

#[test]
fn escaped_data_keeps_the_characters() {
    // The escapes must decode to the same text the CLDR data had: the Persian display
    // names and the Arabic number data use these marks.
    let data = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/intl/locale_data.rs")).unwrap();
    assert!(data.contains("\\u{200f}"), "right-to-left marks are escaped, not dropped");
    assert!(data.contains("\\u{200c}"), "zero-width non-joiners are escaped, not dropped");
}
