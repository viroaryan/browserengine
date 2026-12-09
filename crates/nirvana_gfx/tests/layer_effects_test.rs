//! Compositing layers: CSS filters, clip-path, 2D/3D transforms and mix-blend-mode,
//! painted by the CPU canvas and compared with what Chromium draws.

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

#[test]
fn grayscale_filter_removes_colour() {
    let c = render(r#"<div style="width:100px;height:100px;background:#ff0000;filter:grayscale(1)"></div>"#);
    let p = c.pixel_at(50, 50);
    assert!(p.r == p.g && p.g == p.b, "expected grey, got {p:?}");
    // Rec.709 luma of pure red is ~54.
    assert!((40..=70).contains(&p.r), "{p:?}");
}

#[test]
fn invert_and_hue_rotate_with_degree_units() {
    let c = render(r#"<div style="width:100px;height:100px;background:#ffffff;filter:invert(1)"></div>"#);
    assert!(near(c.pixel_at(50, 50), (0, 0, 0), 2));
    // hue-rotate(180deg) turns red towards cyan-ish: red channel drops, green/blue rise.
    let c = render(r#"<div style="width:100px;height:100px;background:#ff0000;filter:hue-rotate(180deg)"></div>"#);
    let p = c.pixel_at(50, 50);
    assert!(p.r < 100 && p.g > 60 && p.b > 60, "{p:?}");
}

#[test]
fn blur_filter_softens_box_edges() {
    let c = render(r#"<div style="margin:50px;width:100px;height:100px;background:#000000;filter:blur(6px)"></div>"#);
    assert!(near(c.pixel_at(100, 100), (0, 0, 0), 8));
    let edge = c.pixel_at(50, 100);
    assert!(edge.r > 40 && edge.r < 220, "edge should be half-blurred, got {edge:?}");
    // Blur spreads paint outside the border box.
    assert!(c.pixel_at(46, 100).r < 250);
}

#[test]
fn clip_path_circle_cuts_corners() {
    let c = render(r#"<div style="width:100px;height:100px;background:#0000ff;clip-path:circle(50%)"></div>"#);
    assert!(near(c.pixel_at(50, 50), (0, 0, 255), 2));
    assert!(near(c.pixel_at(3, 3), (255, 255, 255), 2));
    assert!(near(c.pixel_at(97, 97), (255, 255, 255), 2));
}

#[test]
fn clip_path_polygon_triangle() {
    let c = render(r#"<div style="width:100px;height:100px;background:#00aa00;clip-path:polygon(50% 0,100% 100%,0 100%)"></div>"#);
    assert!(near(c.pixel_at(50, 80), (0, 170, 0), 2));
    assert!(near(c.pixel_at(10, 10), (255, 255, 255), 2));
    assert!(near(c.pixel_at(90, 10), (255, 255, 255), 2));
}

#[test]
fn rotate_45deg_turns_square_into_diamond() {
    let c = render(r#"<div style="margin:50px;width:100px;height:100px;background:#ff0000;transform:rotate(45deg)"></div>"#);
    // Centre stays painted, the original corners are now empty.
    assert!(near(c.pixel_at(100, 100), (255, 0, 0), 2));
    assert!(near(c.pixel_at(53, 53), (255, 255, 255), 2));
    // The diamond's tips reach beyond the original box (50 + 50 - 70.7 ≈ 29 on the left).
    assert!(near(c.pixel_at(35, 100), (255, 0, 0), 2));
}

#[test]
fn scale_with_transform_origin_top_left() {
    let c = render(r#"<div style="width:100px;height:100px;background:#ff0000;transform:scale(.5);transform-origin:0 0"></div>"#);
    assert!(near(c.pixel_at(25, 25), (255, 0, 0), 2));
    assert!(near(c.pixel_at(75, 75), (255, 255, 255), 2));
}

#[test]
fn rotate_y_with_perspective_narrows_box() {
    let c = render(
        r#"<div style="perspective:300px;margin:50px"><div style="width:100px;height:100px;background:#0000ff;transform:rotateY(60deg)"></div></div>"#,
    );
    assert!(near(c.pixel_at(100, 100), (0, 0, 255), 2));
    // rotateY(60deg) halves the width: the box's own left/right edges are empty.
    assert!(near(c.pixel_at(55, 100), (255, 255, 255), 2));
    assert!(near(c.pixel_at(145, 100), (255, 255, 255), 2));
}

#[test]
fn backface_hidden_box_flipped_is_not_painted() {
    let c = render(r#"<div style="width:100px;height:100px;background:#ff0000;transform:rotateY(180deg);backface-visibility:hidden"></div>"#);
    assert!(near(c.pixel_at(50, 50), (255, 255, 255), 2));
}

#[test]
fn mix_blend_multiply_darkens_backdrop() {
    let c = render(
        r#"<div style="width:100px;height:100px;background:#ffff00"><div style="width:100px;height:100px;background:#00ffff;mix-blend-mode:multiply"></div></div>"#,
    );
    // yellow × cyan = green
    assert!(near(c.pixel_at(50, 50), (0, 255, 0), 3), "{:?}", c.pixel_at(50, 50));
}

#[test]
fn image_set_picks_a_decodable_candidate() {
    let sheet = parse_css(
        r#"div { background-image: image-set(url("a.heic") type("image/heic") 1x, url("b.jpg") 1x, url("c.jpg") 2x); }"#,
    );
    let text = format!("{sheet:?}");
    assert!(text.contains("c.jpg"), "{text}");
    assert!(!text.contains("a.heic"), "{text}");
}
