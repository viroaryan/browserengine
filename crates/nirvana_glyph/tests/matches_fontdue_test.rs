//! The lazy font draws the same glyphs as fontdue, builds only the outlines it is asked
//! for, and reads the same metrics, mapping and kerning.

use nirvana_glyph::{Font, FontSettings};

const FONT: &[u8] = include_bytes!("../../nirvana_font/assets/default_font.ttf");

fn reference() -> fontdue::Font {
    fontdue::Font::from_bytes(FONT, fontdue::FontSettings::default()).expect("reference parses")
}

fn lazy() -> Font {
    Font::from_bytes(std::sync::Arc::new(FONT.to_vec()), FontSettings::default()).expect("parses")
}

#[test]
fn parsing_builds_no_outline_and_drawing_builds_one() {
    let f = lazy();
    assert_eq!(f.built_glyphs(), 0);
    let _ = f.rasterize('g', 16.0);
    assert_eq!(f.built_glyphs(), 1);
    let _ = f.rasterize('g', 32.0);
    assert_eq!(f.built_glyphs(), 1, "one outline serves every size");
}

#[test]
fn mapping_metrics_and_kerning_match_fontdue() {
    let (r, f) = (reference(), lazy());
    assert_eq!(f.units_per_em(), r.units_per_em());
    assert_eq!(f.glyph_count(), r.glyph_count());
    for c in (' '..='~').chain("éßŁΩжא€✓\u{0915}".chars()) {
        assert_eq!(f.lookup_glyph_index(c), r.lookup_glyph_index(c), "{c:?}");
        for px in [9.0, 13.0, 16.0, 27.5] {
            let (a, b) = (f.metrics(c, px), r.metrics(c, px));
            assert_eq!((a.xmin, a.ymin, a.width, a.height), (b.xmin, b.ymin, b.width, b.height), "{c:?} at {px}");
            assert!((a.advance_width - b.advance_width).abs() < 1e-4);
            assert!((f.advance_width(c, px) - b.advance_width).abs() < 1e-4);
        }
    }
    for (l, rr) in [('A', 'V'), ('T', 'o'), ('L', 'T'), ('a', 'b')] {
        assert_eq!(f.horizontal_kern(l, rr, 16.0), r.horizontal_kern(l, rr, 16.0), "{l}{rr}");
    }
    let (a, b) = (f.horizontal_line_metrics(16.0).unwrap(), r.horizontal_line_metrics(16.0).unwrap());
    assert_eq!((a.ascent, a.descent, a.line_gap), (b.ascent, b.descent, b.line_gap));
}

#[test]
fn coverage_matches_fontdue() {
    let (r, f) = (reference(), lazy());
    let mut worst = 0i32;
    for c in ('!'..='~').chain("éßΩж€".chars()) {
        for px in [10.0, 14.0, 16.0, 23.0, 48.0] {
            let (ma, a) = f.rasterize(c, px);
            let (mb, b) = r.rasterize(c, px);
            assert_eq!((ma.width, ma.height), (mb.width, mb.height), "{c:?} at {px}");
            for (x, y) in a.iter().zip(&b) {
                worst = worst.max((*x as i32 - *y as i32).abs());
            }
        }
    }
    // fontdue's x86 build rounds with SSE; the portable maths here is what it runs on
    // arm64. Coverage may differ by one step at most.
    assert!(worst <= 1, "largest coverage difference {worst}");
}
