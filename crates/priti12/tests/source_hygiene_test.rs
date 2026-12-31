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
fn packed_data_keeps_the_characters() {
    // The big tables are stored compressed (`intl::packed`); the marks must survive the
    // generator's escapes and the packing: the Bengali display names and the Persian and
    // Arabic number data use them.
    let bn = priti12::intl::locale_data::DISPLAY_NAMES_BN.get();
    assert!(bn.contains("\u{9b9}\u{9cd}\u{200c}\u{9ae}"), "zero-width non-joiners are kept, not dropped");
    let mut vm = priti12::Vm::new();
    let r = vm.eval("new Intl.NumberFormat('fa').format(-5) + '|' + new Intl.NumberFormat('ar-EG').format(-5)");
    let s = match r {
        Ok(v) => vm.display(&v),
        Err(e) => format!("threw {e}"),
    };
    assert_eq!(s, "\u{200e}\u{2212}\u{6f5}|\u{61c}-\u{665}", "left-to-right and Arabic letter marks are kept");
}
