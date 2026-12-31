//! Per-corner and elliptic `border-radius` (CSS Backgrounds 3 §5): the shorthand with
//! one to four radii and a `/`, the corner longhands, percentages of each side, and the
//! painted background, border, overflow clip and shadow following each corner.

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
    let root = layout_document(&dom, &styles, Size::new(300.0, 300.0)).unwrap();
    let list = build_display_list(&root, &styles, &dom);
    let mut canvas = Canvas::new(300, 300);
    canvas.clear_with_color(Rgba::WHITE);
    canvas.render_display_list(&list);
    canvas
}

fn radii_of(style: &str) -> nirvana_core::Radii {
    let html = format!(r#"<!DOCTYPE html><div id=t style="width:200px;height:100px;{style}"></div>"#);
    let dom = parse_html(&html);
    let styles = compute_styles(&dom, &[&parse_css("")]);
    let id = dom.nodes().find(|&n| dom.get_attribute(n, "id") == Some("t")).unwrap();
    styles.get_style(id).unwrap().resolved_radii(200.0, 100.0)
}

fn green(p: Rgba) -> bool {
    p.g > 100 && p.r < 60 && p.b < 60
}
fn white(p: Rgba) -> bool {
    p.r > 240 && p.g > 240 && p.b > 240
}

#[test]
fn shorthand_expands_one_to_four_values_and_a_slash() {
    assert_eq!(radii_of("border-radius:10px").0, [(10.0, 10.0); 4]);
    assert_eq!(radii_of("border-radius:8px 8px 0 0").0, [(8.0, 8.0), (8.0, 8.0), (0.0, 0.0), (0.0, 0.0)]);
    assert_eq!(radii_of("border-radius:1px 2px 3px").0, [(1.0, 1.0), (2.0, 2.0), (3.0, 3.0), (2.0, 2.0)]);
    assert_eq!(radii_of("border-radius:10px 20px / 5px").0, [(10.0, 5.0), (20.0, 5.0), (10.0, 5.0), (20.0, 5.0)]);
}

#[test]
fn longhands_logical_names_and_percentages() {
    assert_eq!(radii_of("border-top-left-radius:30px 10px").0[0], (30.0, 10.0));
    assert_eq!(radii_of("border-bottom-right-radius:7px").0[2], (7.0, 7.0));
    assert_eq!(radii_of("border-start-end-radius:4px").0[1], (4.0, 4.0));
    // 10% is 20px across a 200px side and 10px down a 100px one.
    assert_eq!(radii_of("border-radius:10%").0, [(20.0, 10.0); 4]);
    // A longhand after the shorthand overrides one corner.
    let r = radii_of("border-radius:5px;border-top-right-radius:0");
    assert_eq!(r.0, [(5.0, 5.0), (0.0, 0.0), (5.0, 5.0), (5.0, 5.0)]);
}

#[test]
fn overlapping_radii_scale_down_together() {
    // 50% of a 200x100 box is an ellipse; 999px everywhere becomes a pill.
    assert_eq!(radii_of("border-radius:50%").0, [(100.0, 50.0); 4]);
    assert_eq!(radii_of("border-radius:999px").0, [(50.0, 50.0); 4]);
}

#[test]
fn invalid_values_keep_the_previous_radii() {
    assert_eq!(radii_of("border-radius:6px;border-radius:-3px").0, [(6.0, 6.0); 4]);
    assert_eq!(radii_of("border-radius:6px;border-radius:1px 2px 3px 4px 5px").0, [(6.0, 6.0); 4]);
}

#[test]
fn only_the_named_corners_are_rounded() {
    let c = render(r#"<div style="width:100px;height:100px;background:#008000;border-radius:40px 40px 0 0"></div>"#);
    assert!(white(c.pixel_at(1, 1)), "{:?}", c.pixel_at(1, 1));
    assert!(white(c.pixel_at(98, 1)), "{:?}", c.pixel_at(98, 1));
    assert!(green(c.pixel_at(1, 98)), "{:?}", c.pixel_at(1, 98));
    assert!(green(c.pixel_at(98, 98)), "{:?}", c.pixel_at(98, 98));
}

#[test]
fn elliptic_corner_follows_both_radii() {
    // A 100px by 20px top-left corner: (50, 2) is outside the curve, (50, 15) inside.
    let c = render(r#"<div style="width:200px;height:100px;background:#008000;border-top-left-radius:100px 20px"></div>"#);
    assert!(white(c.pixel_at(30, 2)), "{:?}", c.pixel_at(30, 2));
    assert!(green(c.pixel_at(50, 15)), "{:?}", c.pixel_at(50, 15));
    assert!(green(c.pixel_at(150, 2)), "{:?}", c.pixel_at(150, 2));
}

#[test]
fn border_and_overflow_clip_follow_each_corner() {
    let c = render(
        r#"<div style="width:100px;height:100px;border:10px solid #008000;border-radius:0 60px 0 0;overflow:hidden">
             <div style="width:100px;height:100px;background:#0000ff"></div></div>"#,
    );
    // Square top-left corner: border colour right in the corner.
    assert!(green(c.pixel_at(1, 1)), "{:?}", c.pixel_at(1, 1));
    // Rounded top-right: the corner pixel is empty.
    assert!(white(c.pixel_at(118, 1)), "{:?}", c.pixel_at(118, 1));
    // The child is clipped by the inner curve (50px radius inside the border).
    assert!(c.pixel_at(108, 12).b < 200 || white(c.pixel_at(108, 12)), "{:?}", c.pixel_at(108, 12));
    assert!(c.pixel_at(15, 15).b > 200, "{:?}", c.pixel_at(15, 15));
}

#[test]
fn round_box_casts_a_round_spread_shadow() {
    let c = render(r#"<div style="margin:100px;width:20px;height:20px;border-radius:50%;box-shadow:0 0 0 60px #008000"></div>"#);
    // The shadow is a circle of radius 70 round (110, 110): its bounding corners stay empty.
    assert!(white(c.pixel_at(45, 45)), "{:?}", c.pixel_at(45, 45));
    assert!(green(c.pixel_at(110, 45)), "{:?}", c.pixel_at(110, 45));
}

/// The straight middle of each row is painted as one span; every pixel must still get the
/// coverage the per-pixel formula gives (outer edge less inner edge).
#[test]
fn rounded_border_spans_match_per_pixel_coverage() {
    use nirvana_core::Radii;
    use nirvana_layout::dimensions::EdgeSizes;
    use nirvana_core::geometry::Rect;
    let rect = Rect::new(10.3, 7.6, 120.4, 61.2);
    let radii = Radii([(14.0, 14.0), (9.5, 6.0), (20.0, 20.0), (3.0, 11.0)]);
    let widths = EdgeSizes { top: 3.5, right: 2.0, bottom: 5.0, left: 1.25 };
    let mut c = Canvas::new(160, 90);
    c.clear_with_color(Rgba::new(255, 255, 255, 255));
    c.draw_rounded_borders(rect, radii, widths, Rgba::new(0, 0, 0, 255));
    let outer = radii.fit_uniform(rect.width(), rect.height());
    let inner_rect = Rect::new(
        rect.x() + widths.left,
        rect.y() + widths.top,
        rect.width() - widths.left - widths.right,
        rect.height() - widths.top - widths.bottom,
    );
    let inner = outer.inset(widths.top, widths.right, widths.bottom, widths.left);
    let cov = |r: Rect, rr: &Radii, x: f32, y: f32| {
        nirvana_gfx::shadow::rounded_rect_coverage_radii(r.x(), r.y(), r.x() + r.width(), r.y() + r.height(), rr, x, y)
    };
    for y in 0..90u32 {
        for x in 0..160u32 {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let a = ((cov(rect, &outer, px, py) - cov(inner_rect, &inner, px, py)).clamp(0.0, 1.0) * 255.0).round();
            let want = (255.0 - a) as i32;
            let got = c.pixel_at(x, y).r as i32;
            assert!((got - want).abs() <= 1, "pixel ({x},{y}): {got} vs {want}");
        }
    }
}
