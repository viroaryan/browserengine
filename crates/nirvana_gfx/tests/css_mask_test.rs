//! CSS masks (CSS Masking 1 §7): gradient and SVG `<mask>` mask layers, `mask-mode`,
//! `mask-composite`, `mask-size` / `-position` / `-repeat`, and the mask applying to the
//! element's whole content, children included.

use nirvana_core::color::Rgba;
use nirvana_core::geometry::Size;
use nirvana_css::parser::parse_css;
use nirvana_gfx::builder::build_display_list;
use nirvana_gfx::canvas::Canvas;
use nirvana_html::parse_html;
use nirvana_layout::layout_document;
use nirvana_style::compute::compute_styles;

fn render(body: &str) -> Canvas {
    let html = format!(r#"<!DOCTYPE html><html><body style="margin:0; background:#ffffff;">{body}</body></html>"#);
    let dom = parse_html(&html);
    let sheet = parse_css("");
    let styles = compute_styles(&dom, &[&sheet]);
    let root = layout_document(&dom, &styles, Size::new(200.0, 200.0)).unwrap();
    let list = build_display_list(&root, &styles, &dom);
    let mut canvas = Canvas::new(200, 200);
    canvas.clear_with_color(Rgba::WHITE);
    canvas.render_display_list(&list);
    canvas
}

fn near(a: Rgba, b: (u8, u8, u8), tol: i32) -> bool {
    (a.r as i32 - b.0 as i32).abs() <= tol && (a.g as i32 - b.1 as i32).abs() <= tol && (a.b as i32 - b.2 as i32).abs() <= tol
}

const GREEN: (u8, u8, u8) = (0, 128, 0);
const WHITE: (u8, u8, u8) = (255, 255, 255);

fn boxed(style: &str, inner: &str) -> String {
    format!(r#"<div style="width:100px;height:100px;background:#008000;{style}">{inner}</div>"#)
}

#[test]
fn gradient_mask_hides_the_transparent_part() {
    let c = render(&boxed("mask-image:linear-gradient(to right, black 50%, transparent 50%)", ""));
    assert!(near(c.pixel_at(25, 50), GREEN, 2), "{:?}", c.pixel_at(25, 50));
    assert!(near(c.pixel_at(75, 50), WHITE, 2), "{:?}", c.pixel_at(75, 50));
}

#[test]
fn mask_covers_children_too() {
    let c = render(&boxed(
        "mask-image:linear-gradient(to bottom, black 50%, transparent 50%)",
        r#"<div style="width:100px;height:100px;background:#0000ff"></div>"#,
    ));
    assert!(near(c.pixel_at(50, 25), (0, 0, 255), 2), "{:?}", c.pixel_at(50, 25));
    assert!(near(c.pixel_at(50, 75), WHITE, 2), "{:?}", c.pixel_at(50, 75));
}

#[test]
fn mask_size_position_and_repeat() {
    // A 50x50 opaque tile, not repeated, in the bottom-right corner.
    let c = render(&boxed(
        "mask-image:linear-gradient(black, black);mask-size:50px 50px;mask-repeat:no-repeat;mask-position:right bottom",
        "",
    ));
    assert!(near(c.pixel_at(75, 75), GREEN, 2), "{:?}", c.pixel_at(75, 75));
    assert!(near(c.pixel_at(25, 25), WHITE, 2), "{:?}", c.pixel_at(25, 25));
    assert!(near(c.pixel_at(75, 25), WHITE, 2), "{:?}", c.pixel_at(75, 25));
}

#[test]
fn shorthand_sets_every_part() {
    let c = render(&boxed("mask:linear-gradient(black, black) right bottom / 50px 50px no-repeat", ""));
    assert!(near(c.pixel_at(75, 75), GREEN, 2), "{:?}", c.pixel_at(75, 75));
    assert!(near(c.pixel_at(25, 25), WHITE, 2), "{:?}", c.pixel_at(25, 25));
}

#[test]
fn luminance_mode_uses_brightness() {
    // A white image keeps everything; black (opaque) keeps nothing under luminance.
    let c = render(&boxed("mask-image:linear-gradient(white, white);mask-mode:luminance", ""));
    assert!(near(c.pixel_at(50, 50), GREEN, 2), "{:?}", c.pixel_at(50, 50));
    let c = render(&boxed("mask-image:linear-gradient(black, black);mask-mode:luminance", ""));
    assert!(near(c.pixel_at(50, 50), WHITE, 2), "{:?}", c.pixel_at(50, 50));
    // Alpha mode keeps the opaque black.
    let c = render(&boxed("mask-image:linear-gradient(black, black);mask-mode:alpha", ""));
    assert!(near(c.pixel_at(50, 50), GREEN, 2), "{:?}", c.pixel_at(50, 50));
}

#[test]
fn composite_operators_join_layers() {
    let top = "linear-gradient(to right, black 50%, transparent 50%)";
    let bottom = "linear-gradient(to bottom, black 50%, transparent 50%)";
    let at = |op: &str, x: u32, y: u32| {
        render(&boxed(&format!("mask-image:{top}, {bottom};mask-composite:{op}"), "")).pixel_at(x, y)
    };
    // Quadrants: top-left in both, top-right only bottom layer, bottom-left only top layer.
    assert!(near(at("add", 25, 75), GREEN, 2));
    assert!(near(at("add", 75, 75), WHITE, 2));
    assert!(near(at("intersect", 25, 25), GREEN, 2));
    assert!(near(at("intersect", 25, 75), WHITE, 2));
    assert!(near(at("subtract", 25, 75), GREEN, 2));
    assert!(near(at("subtract", 25, 25), WHITE, 2));
    assert!(near(at("exclude", 75, 25), GREEN, 2));
    assert!(near(at("exclude", 25, 25), WHITE, 2));
}

#[test]
fn svg_mask_element_is_drawn_as_luminance() {
    let svg = r##"<svg height="0" width="0"><mask id="m"><rect x="0" y="0" width="50" height="100" fill="white"/></mask></svg>"##;
    let c = render(&format!("{svg}{}", boxed("mask-image:url(#m)", "")));
    assert!(near(c.pixel_at(25, 50), GREEN, 2), "{:?}", c.pixel_at(25, 50));
    assert!(near(c.pixel_at(75, 50), WHITE, 2), "{:?}", c.pixel_at(75, 50));
}

#[test]
fn reference_to_a_non_mask_element_hides_the_element() {
    let svg = r##"<svg height="0" width="0"><clipPath id="c"><rect width="10" height="10"/></clipPath></svg>"##;
    let c = render(&format!("{svg}{}", boxed("mask-image:url(#c)", "")));
    assert!(near(c.pixel_at(50, 50), WHITE, 2), "{:?}", c.pixel_at(50, 50));
}

#[test]
fn none_means_no_mask() {
    let c = render(&boxed("mask-image:none", ""));
    assert!(near(c.pixel_at(50, 50), GREEN, 2));
}
