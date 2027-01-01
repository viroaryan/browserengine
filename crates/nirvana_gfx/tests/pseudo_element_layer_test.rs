//! A `::before`/`::after` box paints with its own transform and opacity, not its host's
//! (CSS Pseudo 4 §3: generated boxes are styled by their own rules). Before the fix the
//! painter read the host element's style, so the rotated chevron of a collapsible
//! section heading was drawn as an unrotated corner.

use nirvana_core::color::Rgba;
use nirvana_core::geometry::Size;
use nirvana_css::parser::parse_css;
use nirvana_gfx::builder::build_display_list;
use nirvana_gfx::canvas::Canvas;
use nirvana_html::parse_html;
use nirvana_layout::layout_document;
use nirvana_style::compute::compute_styles;

fn render(body: &str, css: &str) -> Canvas {
    let html = format!(r#"<html><body style="margin:0; background:#ffffff;">{body}</body></html>"#);
    let dom = parse_html(&html);
    let sheet = parse_css(css);
    let styles = compute_styles(&dom, &[&sheet]);
    let root = layout_document(&dom, &styles, Size::new(200.0, 200.0)).unwrap();
    let list = build_display_list(&root, &styles, &dom);
    let mut canvas = Canvas::new(200, 200);
    canvas.clear_with_color(Rgba::WHITE);
    canvas.render_display_list(&list);
    canvas
}

fn is_red(p: Rgba) -> bool {
    p.r > 200 && p.g < 60 && p.b < 60
}

#[test]
fn rotated_after_box_is_drawn_as_a_diamond() {
    // A 100px red square at (50,50), rotated 45deg about its centre (100,100): its
    // corners move off the square, and the diamond's tips reach past its sides.
    let css = "div::after{content:'';display:block;margin:50px;width:100px;height:100px;background:#ff0000;transform:rotate(45deg)}";
    let c = render("<div></div>", css);
    assert!(is_red(c.pixel_at(100, 100)), "centre {:?}", c.pixel_at(100, 100));
    assert!(!is_red(c.pixel_at(53, 53)), "an unrotated corner was painted: {:?}", c.pixel_at(53, 53));
    assert!(is_red(c.pixel_at(100, 35)), "the rotated top tip is missing: {:?}", c.pixel_at(100, 35));
}

#[test]
fn before_box_uses_its_own_opacity() {
    let css = "div{position:relative} div::before{content:'';display:block;width:50px;height:50px;background:#ff0000;opacity:0.5}";
    let c = render("<div></div>", css);
    let p = c.pixel_at(25, 25);
    assert!(p.r > 240 && (110..=145).contains(&p.g), "half-transparent red over white expected, got {p:?}");
}

#[test]
fn host_transform_is_not_applied_twice_to_its_pseudo_box() {
    // The host moves 50px right and its ::before moves with it, once.
    let css = "div{transform:translateX(50px);width:100px} div::before{content:'';display:block;width:20px;height:20px;background:#ff0000}";
    let c = render("<div></div>", css);
    assert!(is_red(c.pixel_at(60, 10)), "{:?}", c.pixel_at(60, 10));
    assert!(!is_red(c.pixel_at(10, 10)), "painted without the host's translate");
    assert!(!is_red(c.pixel_at(110, 10)), "host translate applied twice");
}
