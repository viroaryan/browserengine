use nirvana_font::{DEFAULT_FONT_BYTES, register_web_font, resolve_font};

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
