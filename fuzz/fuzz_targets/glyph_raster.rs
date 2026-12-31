#![no_main]
use libfuzzer_sys::fuzz_target;
use std::sync::Arc;

// nirvana_glyph (the engine's fontdue fork, outlines built on demand) on a raw sfnt from
// a page: metrics, kerning and rasterizing the first glyphs at a small and a large size.
fuzz_target!(|data: &[u8]| {
    if data.len() > 1 << 20 {
        return;
    }
    let bytes: nirvana_glyph::FontData = Arc::new(data.to_vec());
    let Ok(font) = nirvana_glyph::Font::from_bytes(bytes, nirvana_glyph::FontSettings::default()) else { return };
    let _ = font.horizontal_line_metrics(16.0);
    let _ = font.vertical_line_metrics(16.0);
    let _ = font.horizontal_kern('A', 'V', 16.0);
    for index in 0..font.glyph_count().min(48) {
        let _ = font.metrics_indexed(index, 13.0);
        let _ = font.rasterize_indexed(index, 13.0);
    }
    for c in ['a', 'W', '\u{0915}', '\u{4e2d}'] {
        let _ = font.rasterize(c, 96.0);
    }
});
