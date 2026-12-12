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

use nirvana_gfx::background::{tile_size_natural, Natural};
use nirvana_gfx::svg::vector_raster;
use std::sync::Arc;

#[test]
fn a_percent_sized_svg_has_only_a_ratio() {
    let d = decode_svg(b"<svg xmlns='http://www.w3.org/2000/svg' width='100%' viewBox='0 0 16 8'/>").unwrap();
    let n = Natural::of(&d);
    assert_eq!((n.width, n.height), (None, None));
    assert_eq!(n.ratio, Some(2.0));
}

#[test]
fn a_ratio_only_image_fills_the_area_at_its_ratio() {
    let n = Natural { width: None, height: None, ratio: Some(2.0) };
    let auto = nirvana_style::background::BgSize::Axes(
        nirvana_style::background::SizeAxis::Auto,
        nirvana_style::background::SizeAxis::Auto,
    );
    assert_eq!(tile_size_natural(auto, 48.0, 32.0, n), (48.0, 24.0));
    let none = Natural::default();
    assert_eq!(tile_size_natural(auto, 48.0, 32.0, none), (48.0, 32.0));
}

#[test]
fn an_svg_is_drawn_again_sharp_at_its_shown_size() {
    let svg = b"<svg xmlns='http://www.w3.org/2000/svg' width='8' height='32'>\
        <rect width='100%' height='50%' fill='lime'/><rect y='50%' width='100%' height='50%' fill='aqua'/></svg>";
    let d = Arc::new(decode_svg(svg).unwrap());
    let big = vector_raster(&d, 192.0, 768.0);
    assert!(big.width >= 192 && big.height >= 768, "drawn at least at the shown size");
    assert_eq!(big.natural_size(), (8.0, 32.0), "natural size is kept");
    // The row just above the middle is pure lime and the row just below pure aqua.
    let row = |y: u32| &big.rgba_pixels[((y * big.width + big.width / 2) * 4) as usize..][..4];
    let mid = big.height / 2;
    assert_eq!(row(mid - 1), &[0, 255, 0, 255]);
    assert_eq!(row(mid), &[0, 255, 255, 255]);
}

#[test]
fn an_svg_without_viewbox_scales_its_shapes() {
    // A 16x16 icon whose shape uses absolute units still fills its raster.
    let d = decode_svg(b"<svg xmlns='http://www.w3.org/2000/svg' width='16' height='16'><rect width='16' height='16' fill='red'/></svg>").unwrap();
    let last = &d.rgba_pixels[d.rgba_pixels.len() - 4..];
    assert_eq!(last, &[255, 0, 0, 255], "bottom-right raster pixel is painted");
}
