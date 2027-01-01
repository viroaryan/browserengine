//! The per-face ASCII tables and the shaping cache must give exactly what the glyph metrics and
//! rustybuzz give when asked directly.

use nirvana_font::Font;

fn direct_ascii_width(font: &Font, text: &str, px: f32) -> f32 {
    let inner = font.inner();
    let mut w = 0.0f32;
    let mut prev: Option<char> = None;
    for ch in text.chars() {
        if let Some(p) = prev
            && let Some(k) = inner.horizontal_kern(p, ch, px)
        {
            w += k;
        }
        w += inner.metrics(ch, px).advance_width;
        prev = Some(ch);
    }
    w
}

#[test]
fn ascii_table_width_equals_glyph_metrics_bit_for_bit() {
    let font = Font::default_font();
    for text in ["Hello, World!", "AVATAR Yo To Wa", "The quick brown fox jumps over the lazy dog 0123456789", "~!@#$%^&*()_+{}|:\"<>?", " ", "LT AV WA Ty"] {
        for px in [9.0, 13.333, 16.0, 21.5, 48.0, 200.0] {
            let a = font.ascii_run_width(text, px);
            let b = direct_ascii_width(font, text, px);
            assert_eq!(a.to_bits(), b.to_bits(), "{text:?} at {px}px: {a} vs {b}");
        }
    }
}

#[test]
fn shaped_glyphs_are_cached_and_stable() {
    let font = Font::default_font();
    let a = font.shaped_glyphs("naïve café — “quoted”", false).expect("shapes");
    let b = font.shaped_glyphs("naïve café — “quoted”", false).expect("shapes");
    assert!(std::sync::Arc::ptr_eq(&a, &b), "second call should be served from the cache");
    assert!(a.iter().all(|g| g.x_advance > 0 || g.glyph_id == 0 || g.x_offset != 0 || g.x_advance == 0));
    assert!(a.len() >= 19);
    // Direction is part of the key.
    let r = font.shaped_glyphs("naïve café — “quoted”", true).expect("shapes");
    assert!(!std::sync::Arc::ptr_eq(&a, &r));
    assert_eq!(a.iter().map(|g| g.x_advance).sum::<i32>(), r.iter().map(|g| g.x_advance).sum::<i32>());
}

#[test]
fn shaping_cache_survives_many_distinct_words() {
    let font = Font::default_font();
    // More distinct entries than the cache keeps: it must start over, not grow forever or panic.
    for i in 0..20_000 {
        let w = format!("é{i}");
        assert!(font.shaped_glyphs(&w, false).is_some());
    }
    let w = font.shaped_glyphs("é0", false).unwrap();
    assert_eq!(w.len(), 2);
}

/// What `rustybuzz::shape` gives with a freshly parsed face and plan, as `shaped_glyphs`
/// did before it kept both.
fn shaped_fresh(bytes: &[u8], text: &str, rtl: bool) -> Vec<(u16, i32, i32, i32)> {
    let face = rustybuzz::Face::from_slice(bytes, 0).expect("face");
    let mut buf = rustybuzz::UnicodeBuffer::new();
    buf.push_str(text);
    buf.set_direction(if rtl { rustybuzz::Direction::RightToLeft } else { rustybuzz::Direction::LeftToRight });
    let out = rustybuzz::shape(&face, &[], buf);
    out.glyph_infos().iter().zip(out.glyph_positions()).map(|(i, p)| (i.glyph_id as u16, p.x_advance, p.x_offset, p.y_offset)).collect()
}

#[test]
fn kept_face_and_plans_shape_exactly_like_a_fresh_face() {
    // Latin with accents and typographic punctuation, punctuation alone (no script),
    // digits, Devanagari, Arabic (right to left) and mixed runs, in both directions and
    // interleaved, so plans for different scripts and directions are reused out of order.
    let texts = [
        "naïve café — “quoted”", "—“”…", "2026–27", "नमस्ते दुनिया", "हिंदी पाठ का आकार", "مرحبا بالعالم",
        "Ünïcödé ñ ß", "ok नमस्ते ok", "¡Hola! ¿Qué tal?", "क्षत्रिय श्री",
    ];
    let mut fonts: Vec<Vec<u8>> = vec![nirvana_font::DEFAULT_FONT_BYTES.to_vec()];
    for p in ["/usr/share/fonts/truetype/freefont/FreeSans.ttf", "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf", "/system/fonts/NotoSansDevanagari-Regular.otf"] {
        if let Ok(b) = std::fs::read(p) {
            fonts.push(b);
        }
    }
    for bytes in &fonts {
        let font = Font::from_bytes(bytes).expect("font");
        for round in 0..2 {
            for (k, text) in texts.iter().enumerate() {
                let rtl = (k + round) % 3 == 0;
                let got: Vec<_> = font
                    .shaped_glyphs(text, rtl)
                    .expect("shapes")
                    .iter()
                    .map(|g| (g.glyph_id, g.x_advance, g.x_offset, g.y_offset))
                    .collect();
                assert_eq!(got, shaped_fresh(bytes, text, rtl), "{text:?} rtl={rtl}");
            }
        }
    }
}

#[test]
fn remembered_coverage_matches_the_cmap() {
    // has_glyph remembers BMP answers; asked twice (and astral characters, which are not
    // remembered), it must agree with the font's own lookup every time.
    let font = Font::default_font();
    for round in 0..2 {
        for cp in (0u32..0x3000).chain(0xFF00..0x10000).chain([0x1F600, 0x10FFFF]) {
            let Some(c) = char::from_u32(cp) else { continue };
            assert_eq!(font.has_glyph(c), font.inner().lookup_glyph_index(c) > 0, "U+{cp:04X} round {round}");
        }
    }
}
