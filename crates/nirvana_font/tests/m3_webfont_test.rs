use nirvana_font::{DEFAULT_FONT_BYTES, Font, rasterize_run, register_web_font, resolve_font};

#[test]
fn dynamic_webfont_registration_serves_registered_family_and_weight() {
    assert!(register_web_font("NirvanaDisplay", 700, false, DEFAULT_FONT_BYTES));
    let resolved = resolve_font(&["NirvanaDisplay".to_string()], 700, false);
    assert_eq!(resolved.face.family, "NirvanaDisplay");
    assert_eq!(resolved.face.weight, 700);
    assert!(!resolved.synthetic_bold);

    // Invalid/non-TTF bytes must be rejected safely without panicking
    assert!(!register_web_font("BadFont", 400, false, b"not a font file at all"));
}

#[test]
fn covers_plain_ascii_handles_full_and_missing_glyphs() {
    let default_face = resolve_font(&["Arimo".to_string()], 400, false);
    assert!(default_face.face.font.covers_plain_ascii("Hello, world! 123"));

    // A non-ASCII glyph missing from the primary face must segment onto a fallback face
    // rather than failing or panicking in `rasterize_run`.
    let glyphs = rasterize_run(&default_face, "A✓", 16.0, 0.0);
    assert_eq!(glyphs.len(), 2);
    let font = Font::from_bytes(DEFAULT_FONT_BYTES).unwrap();
    assert!(font.covers_plain_ascii("ABC"));
}
