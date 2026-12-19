//! `backdrop-filter` with every filter function, the element's opacity, the clips in
//! force and Backdrop Roots (Filter Effects 2 §3).

use nirvana_core::color::Rgba;
use nirvana_core::geometry::Size;
use nirvana_css::parser::parse_css;
use nirvana_gfx::builder::build_display_list;
use nirvana_gfx::canvas::Canvas;
use nirvana_html::parse_html;
use nirvana_layout::layout_document;
use nirvana_style::compute::compute_styles;

fn render_doc(html: &str, css: &str) -> Canvas {
    let dom = parse_html(html);
    let sheet = parse_css(css);
    let styles = compute_styles(&dom, &[&sheet]);
    let root = layout_document(&dom, &styles, Size::new(200.0, 200.0)).unwrap();
    let list = build_display_list(&root, &styles, &dom);
    let mut canvas = Canvas::new(200, 200);
    canvas.clear_with_color(Rgba::WHITE);
    canvas.render_display_list(&list);
    canvas
}

fn render(body: &str) -> Canvas {
    render_doc(&format!(r#"<html><body style="margin:0; background:#ffffff;">{body}</body></html>"#), "")
}

fn near(a: Rgba, b: (u8, u8, u8), tol: i32) -> bool {
    (a.r as i32 - b.0 as i32).abs() <= tol && (a.g as i32 - b.1 as i32).abs() <= tol && (a.b as i32 - b.2 as i32).abs() <= tol
}

const GREEN: &str = r#"<div style="position:absolute;left:0;top:0;width:100px;height:100px;background:#008000"></div>"#;

#[test]
fn invert_backdrop_inverts_what_is_behind() {
    let c = render(&format!(
        r#"{GREEN}<div style="position:absolute;left:50px;top:0;width:100px;height:100px;backdrop-filter:invert(1)"></div>"#
    ));
    // Behind the filter: green turns magenta, white turns black.
    assert!(near(c.pixel_at(75, 50), (255, 127, 255), 2), "{:?}", c.pixel_at(75, 50));
    assert!(near(c.pixel_at(125, 50), (0, 0, 0), 2), "{:?}", c.pixel_at(125, 50));
    // Outside it nothing changes.
    assert!(near(c.pixel_at(25, 50), (0, 128, 0), 2));
    assert!(near(c.pixel_at(175, 50), (255, 255, 255), 2));
}

#[test]
fn grayscale_and_brightness_backdrops() {
    let c = render(&format!(
        r#"{GREEN}<div style="position:absolute;left:0;top:0;width:100px;height:100px;backdrop-filter:grayscale(1)"></div>"#
    ));
    let p = c.pixel_at(50, 50);
    assert!(p.r == p.g && p.g == p.b, "{p:?}");
    let c = render(&format!(
        r#"{GREEN}<div style="position:absolute;left:0;top:0;width:100px;height:100px;backdrop-filter:brightness(0)"></div>"#
    ));
    assert!(near(c.pixel_at(50, 50), (0, 0, 0), 1), "{:?}", c.pixel_at(50, 50));
}

#[test]
fn opacity_zero_hides_the_backdrop() {
    let c = render(&format!(
        r#"{GREEN}<div style="position:absolute;left:0;top:0;width:100px;height:100px;backdrop-filter:invert(1);opacity:0"></div>"#
    ));
    assert!(near(c.pixel_at(50, 50), (0, 128, 0), 1), "{:?}", c.pixel_at(50, 50));
}

#[test]
fn half_opacity_mixes_the_backdrop_with_the_original() {
    let c = render(&format!(
        r#"{GREEN}<div style="position:absolute;left:0;top:0;width:100px;height:100px;backdrop-filter:brightness(0);opacity:0.5"></div>"#
    ));
    // Half of green over half of black.
    assert!(near(c.pixel_at(50, 50), (0, 64, 0), 3), "{:?}", c.pixel_at(50, 50));
}

#[test]
fn root_element_backdrop_does_nothing() {
    let c = render_doc(
        r#"<html style="background:#008000;backdrop-filter:invert(1)"><body style="margin:0"></body></html>"#,
        "",
    );
    assert!(near(c.pixel_at(100, 100), (0, 128, 0), 1), "{:?}", c.pixel_at(100, 100));
}

#[test]
fn backdrop_stays_inside_an_overflow_clip() {
    let c = render(&format!(
        r#"{GREEN}<div style="position:absolute;left:0;top:0;width:60px;height:60px;overflow:hidden">
             <div style="width:150px;height:150px;backdrop-filter:invert(1)"></div></div>"#
    ));
    assert!(near(c.pixel_at(30, 30), (255, 127, 255), 2), "{:?}", c.pixel_at(30, 30));
    // Past the clip the green is untouched.
    assert!(near(c.pixel_at(80, 80), (0, 128, 0), 1), "{:?}", c.pixel_at(80, 80));
}

#[test]
fn backdrop_root_hides_what_is_painted_before_it() {
    // The opacity ancestor is a Backdrop Root: inside it nothing has been painted, so
    // the inverted backdrop is empty and the green shows through untouched.
    let c = render(&format!(
        r#"{GREEN}<div style="position:absolute;left:0;top:0;width:100px;height:100px;opacity:0.99">
             <div style="width:100px;height:100px;backdrop-filter:invert(1)"></div></div>"#
    ));
    assert!(near(c.pixel_at(50, 50), (0, 128, 0), 2), "{:?}", c.pixel_at(50, 50));
}

#[test]
fn will_change_makes_a_backdrop_root() {
    for wc in ["filter", "opacity", "backdrop-filter", "clip-path, transform"] {
        let c = render(&format!(
            r#"{GREEN}<div style="position:absolute;left:0;top:0;width:100px;height:100px;will-change:{wc}">
                 <div style="width:100px;height:100px;backdrop-filter:invert(1)"></div></div>"#
        ));
        assert!(near(c.pixel_at(50, 50), (0, 128, 0), 2), "{wc}: {:?}", c.pixel_at(50, 50));
    }
    // `will-change: transform` alone makes no Backdrop Root.
    let c = render(&format!(
        r#"{GREEN}<div style="position:absolute;left:0;top:0;width:100px;height:100px;will-change:transform">
             <div style="width:100px;height:100px;backdrop-filter:invert(1)"></div></div>"#
    ));
    assert!(near(c.pixel_at(50, 50), (255, 127, 255), 2), "{:?}", c.pixel_at(50, 50));
}

#[test]
fn a_moved_ancestor_is_no_backdrop_root() {
    let c = render(&format!(
        r#"{GREEN}<div style="position:absolute;left:0;top:0;width:100px;height:100px;transform:translateX(50px)">
             <div style="width:100px;height:100px;backdrop-filter:invert(1)"></div></div>"#
    ));
    // The filter moved 50px right: the right half of the green is inverted, the left not.
    assert!(near(c.pixel_at(75, 50), (255, 127, 255), 2), "{:?}", c.pixel_at(75, 50));
    assert!(near(c.pixel_at(25, 50), (0, 128, 0), 1), "{:?}", c.pixel_at(25, 50));
    assert!(near(c.pixel_at(125, 50), (0, 0, 0), 2), "{:?}", c.pixel_at(125, 50));
}
