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
