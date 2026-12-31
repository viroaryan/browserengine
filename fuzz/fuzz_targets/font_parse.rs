#![no_main]
use libfuzzer_sys::fuzz_target;

// Web fonts come straight from pages: WOFF/WOFF2 unwrapping, sfnt parsing, shaping and
// glyph rasterizing.
fuzz_target!(|data: &[u8]| {
    if data.len() > 1 << 20 {
        return;
    }
    let _ = nirvana_font::read_face_info(data);
    let bytes = nirvana_font::webfont::decode_web_font_bytes(data);
    let sfnt: &[u8] = bytes.as_deref().unwrap_or(data);
    if let Ok(font) = nirvana_font::Font::from_bytes(sfnt) {
        let _ = font.shaped_glyphs("Hi fi ffi \u{0928}\u{092e}\u{0938}\u{094d}\u{0924}\u{0947}", false);
        let _ = font.shaped_glyphs("\u{0645}\u{0631}\u{062d}\u{0628}\u{0627}", true);
        for c in ['a', 'g', '\u{0915}', '\u{1F600}'] {
            let _ = font.rasterize_glyph(c, 24.0);
        }
    }
});
