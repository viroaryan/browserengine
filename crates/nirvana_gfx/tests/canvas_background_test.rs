//! The root background covers the whole canvas, `background-attachment: fixed` stays
//! with the viewport, and big fixed overlays (dialogs, drawers) are painted.

use nirvana_core::color::Rgba;
use nirvana_core::geometry::Size;
use nirvana_gfx::builder::{build_display_list_full_with_viewport, FormState};
use nirvana_gfx::canvas::Canvas;
use nirvana_gfx::display_list::DisplayList;
use nirvana_gfx::image::ImageMap;
use nirvana_css::parse_css;
use nirvana_html::parse_html;
use nirvana_layout::layout::layout_document;
use nirvana_style::compute::compute_styles;

const VW: f32 = 200.0;
const VH: f32 = 150.0;

/// `html` with its `<style>` element's text applied as an author stylesheet.
fn display_list(html: &str) -> DisplayList {
    let dom = parse_html(html);
    let css = html
        .split_once("<style>")
        .and_then(|(_, rest)| rest.split_once("</style>"))
        .map(|(c, _)| c)
        .unwrap_or("");
    let sheet = parse_css(css);
    let style_tree = compute_styles(&dom, &[&sheet]);
    let root = layout_document(&dom, &style_tree, Size::new(VW, VH)).unwrap();
    build_display_list_full_with_viewport(&root, &style_tree, &dom, &ImageMap::new(), &FormState::default(), Size::new(VW, VH))
}

/// Paints the page scrolled down by `scroll_y` CSS px.
fn paint(list: &DisplayList, scroll_y: f32) -> Canvas {
    let mut c = Canvas::new(VW as u32, VH as u32);
    c.clear_with_color(Rgba::WHITE);
    c.render_display_list_with_scale(list, 0.0, -scroll_y, 1.0);
    c
}

fn rgb(c: Rgba) -> (u8, u8, u8) {
    (c.r, c.g, c.b)
}

#[test]
fn body_background_covers_the_canvas_not_just_the_body() {
    let list = display_list(
        r#"<html><head><style>
            html { margin: 0 } body { margin: 20px; height: 30px;
              background: linear-gradient(rgb(0,128,0), rgb(0,128,0)); }
        </style></head><body></body></html>"#,
    );
    let c = paint(&list, 0.0);
    // Outside the body's 30px-tall box, in its margin and below it.
    assert_eq!(rgb(c.pixel_at(5, 5)), (0, 128, 0));
    assert_eq!(rgb(c.pixel_at(100, 140)), (0, 128, 0));
}

#[test]
fn root_background_wins_over_body_and_body_keeps_its_own() {
    let list = display_list(
        r#"<html style="background: rgb(0,0,255)"><body style="margin: 10px; height: 20px; background: rgb(255,0,0)"></body></html>"#,
    );
    let c = paint(&list, 0.0);
    assert_eq!(rgb(c.pixel_at(2, 2)), (0, 0, 255));
    assert_eq!(rgb(c.pixel_at(100, 120)), (0, 0, 255));
    assert_eq!(rgb(c.pixel_at(50, 20)), (255, 0, 0));
}

#[test]
fn fixed_background_stays_with_the_viewport_when_scrolling() {
    // A 50px-tall green band at the top of the viewport, painted only inside the tall div.
    let list = display_list(
        r#"<html><head><style>
            body { margin: 0 }
            #tall { height: 1000px; background-color: rgb(255,255,0);
              background-image: linear-gradient(rgb(0,128,0), rgb(0,128,0));
              background-size: 100% 50px; background-repeat: no-repeat;
              background-attachment: fixed; }
        </style></head><body><div id="tall"></div></body></html>"#,
    );
    for scroll in [0.0, 300.0, 700.0] {
        let c = paint(&list, scroll);
        assert_eq!(rgb(c.pixel_at(100, 10)), (0, 128, 0), "band at top after scrolling {scroll}");
        assert_eq!(rgb(c.pixel_at(100, 100)), (255, 255, 0), "rest is the colour after scrolling {scroll}");
    }
}

#[test]
fn fixed_background_under_a_transform_scrolls_with_the_element() {
    let list = display_list(
        r#"<html><head><style>
            body { margin: 0 }
            #t { transform: translateX(0px) scale(1.0001); }
            #tall { height: 1000px; background-color: rgb(255,255,0);
              background-image: linear-gradient(rgb(0,128,0), rgb(0,128,0));
              background-size: 100% 50px; background-repeat: no-repeat;
              background-attachment: fixed; }
        </style></head><body><div id="t"><div id="tall"></div></div></body></html>"#,
    );
    let c = paint(&list, 300.0);
    // Treated as `scroll`: the band stayed at the top of the element, now off screen.
    assert_eq!(rgb(c.pixel_at(100, 10)), (255, 255, 0));
}

#[test]
fn large_fixed_dialog_is_painted() {
    let list = display_list(
        r#"<html><body style="margin:0">
            <div style="position: fixed; left: 0; top: 0; width: 200px; height: 150px; background: rgb(0,0,128)">
              <div style="margin: 20px; height: 40px; background: rgb(255,0,0)"></div>
            </div></body></html>"#,
    );
    let c = paint(&list, 0.0);
    assert_eq!(rgb(c.pixel_at(5, 5)), (0, 0, 128));
    assert_eq!(rgb(c.pixel_at(100, 40)), (255, 0, 0));
}
