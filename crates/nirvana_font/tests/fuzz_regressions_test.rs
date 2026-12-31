//! Fonts that crashed the font loader under `cargo fuzz` (see `fuzz/`). A web font
//! controls every byte, so these must be refused cleanly, never panic.

const DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/fuzz");

fn load(name: &str) -> Result<nirvana_font::Font, &'static str> {
    nirvana_font::Font::from_bytes(&std::fs::read(format!("{DIR}/{name}")).unwrap())
}

#[test]
fn odd_length_utf16_full_name_is_refused() {
    // fontdue indexed one byte past the end of the record.
    assert!(load("font_name_odd_utf16.ttf").is_err());
}

#[test]
fn unpaired_surrogate_in_full_name_is_refused() {
    // fontdue built an invalid `char` from it (undefined behaviour).
    assert!(load("font_name_lone_surrogate.ttf").is_err());
}

#[test]
fn the_bundled_font_still_loads() {
    assert!(nirvana_font::Font::from_bytes(nirvana_font::DEFAULT_FONT_BYTES).is_ok());
}
