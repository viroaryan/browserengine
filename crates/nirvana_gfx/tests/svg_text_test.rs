//! SVG `<text>` (SVG 2 §11) is drawn as glyph outlines, filled and stroked like a shape.
//! Before the fix it drew nothing, so chart labels and the words in SVG logos were missing.

use nirvana_core::color::Rgba;
use nirvana_core::geometry::Size;
use nirvana_css::parser::parse_css;
use nirvana_gfx::builder::build_display_list;
use nirvana_gfx::canvas::Canvas;
use nirvana_html::parse_html;
use nirvana_layout::layout_document;
use nirvana_style::compute::compute_styles;

fn render(body: &str) -> Canvas {
    let html = format!(r#"<html><body style="margin:0; background:#ffffff;">{body}</body></html>"#);
    let dom = parse_html(&html);
    let sheet = parse_css("");
    let styles = compute_styles(&dom, &[&sheet]);
    let root = layout_document(&dom, &styles, Size::new(300.0, 200.0)).unwrap();
    let list = build_display_list(&root, &styles, &dom);
    let mut canvas = Canvas::new(300, 200);
    canvas.clear_with_color(Rgba::WHITE);
    canvas.render_display_list(&list);
    canvas
}

/// x coordinates of pixels in the rows `y0..y1` that `pick` accepts.
fn xs(c: &Canvas, y0: u32, y1: u32, pick: impl Fn(Rgba) -> bool) -> Vec<u32> {
    let mut out = Vec::new();
    for y in y0..y1 {
        for x in 0..300 {
            if pick(c.pixel_at(x, y)) {
                out.push(x);
            }
        }
    }
    out
}

fn dark(p: Rgba) -> bool {
    p.r < 90 && p.g < 90 && p.b < 90
}

#[test]
fn text_is_painted_and_anchored() {
    let svg = r#"<svg width="300" height="200" viewBox="0 0 300 200" style="display:block">
        <text x="150" y="40" font-size="24" text-anchor="middle">Middle</text>
        <text x="290" y="90" font-size="24" text-anchor="end">End</text>
        <text x="10" y="140" font-size="24">Start</text></svg>"#;
    let c = render(svg);
    let mid = xs(&c, 18, 45, dark);
    assert!(!mid.is_empty(), "no glyphs painted for the middle-anchored text");
    let centre = (mid.iter().min().unwrap() + mid.iter().max().unwrap()) as f32 / 2.0;
    assert!((centre - 150.0).abs() < 4.0, "middle text centred at {centre}");
    let end = xs(&c, 68, 95, dark);
    assert!(end.iter().max().is_some_and(|&m| (284..=291).contains(&m)), "end text ends at {:?}", end.iter().max());
    let start = xs(&c, 118, 145, dark);
    assert!(start.iter().min().is_some_and(|&m| (10..=14).contains(&m)), "start text begins at {:?}", start.iter().min());
}

#[test]
fn fill_and_inherited_font_size_apply() {
    let svg = r##"<svg width="300" height="200" style="display:block"><g font-size="40" fill="#ff0000">
        <text x="10" y="60">Big</text></g></svg>"##;
    let c = render(svg);
    let red = xs(&c, 0, 80, |p| p.r > 200 && p.g < 80 && p.b < 80);
    assert!(red.len() > 200, "expected red 40px glyphs, found {} red pixels", red.len());
}

#[test]
fn tspans_are_drawn_in_source_order() {
    let svg = r##"<svg width="300" height="200" style="display:block"><text x="10" y="50" font-size="24">Line <tspan fill="#ff0000">two</tspan> parts</text></svg>"##;
    let c = render(svg);
    let black = xs(&c, 25, 55, dark);
    let red = xs(&c, 25, 55, |p| p.r > 200 && p.g < 80 && p.b < 80);
    assert!(!red.is_empty() && !black.is_empty());
    let (bmin, bmax) = (*black.iter().min().unwrap(), *black.iter().max().unwrap());
    let (rmin, rmax) = (*red.iter().min().unwrap(), *red.iter().max().unwrap());
    assert!(bmin < rmin && rmax < bmax, "red tspan {rmin}..{rmax} should sit inside the black text {bmin}..{bmax}");
}
