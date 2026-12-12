//! SVG image sniffing and natural size (CSS Images 3 §4.1, SVG 2 §8.2).

use nirvana_gfx::svg::{decode_svg, is_svg_bytes};

#[test]
fn an_svg_that_starts_with_a_comment_or_doctype_is_still_svg() {
    let commented = b"<!-- license --><svg xmlns='http://www.w3.org/2000/svg' width='4' height='4'/>";
    let prolog = b"<?xml version='1.0'?>\n<!DOCTYPE svg>\n<svg width='4' height='4'/>";
    assert!(is_svg_bytes(commented));
    assert!(is_svg_bytes(prolog));
    assert!(!is_svg_bytes(b"<!-- x --><html></html>"));
}

#[test]
fn a_small_svg_keeps_its_css_size_while_drawn_sharper() {
    let d = decode_svg(b"<svg xmlns='http://www.w3.org/2000/svg' width='16' height='16'><rect width='16' height='16'/></svg>").unwrap();
    assert!(d.width >= 16, "rasterized at least at its own size");
    assert_eq!(d.natural_size(), (16.0, 16.0));
}

#[test]
fn an_extreme_ratio_is_kept_exactly() {
    let d = decode_svg(b"<svg xmlns='http://www.w3.org/2000/svg' width='8px' viewBox='0 0 2147483647 1'/>").unwrap();
    let (w, h) = d.natural_size();
    assert_eq!(w, 8.0);
    assert!(h < 0.01, "height stays near zero, got {h}");
}

#[test]
fn a_zero_viewbox_paints_nothing() {
    let d = decode_svg(b"<svg xmlns='http://www.w3.org/2000/svg' width='8' viewBox='0 0 8 0'><rect width='100%' height='100%' fill='lime'/></svg>").unwrap();
    assert!(d.rgba_pixels.chunks(4).all(|p| p[3] == 0), "fully transparent");
}
