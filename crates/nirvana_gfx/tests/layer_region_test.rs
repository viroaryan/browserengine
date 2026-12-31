//! Region-limited layer compositing must paint exactly what a full-size composite paints.
//!
//! Layers (filters, clip-path, 2D/3D transforms, opacity, blend) are only allocated and
//! composited over the part of the frame they can touch. These tests render a scrolled
//! viewport and compare it pixel by pixel with the same rows cut out of a tall render
//! of the whole page, so a region that is too small (missing blur spread, shadow offset
//! or transformed corners) shows up as a mismatch.

use nirvana_core::color::Rgba;
use nirvana_core::geometry::Size;
use nirvana_css::parser::parse_css;
use nirvana_gfx::builder::build_display_list;
use nirvana_gfx::canvas::Canvas;
use nirvana_gfx::display_list::DisplayList;
use nirvana_html::parse_html;
use nirvana_layout::layout_document;
use nirvana_style::compute::compute_styles;

const W: u32 = 240;
const TALL: u32 = 900;

fn list_for(body: &str) -> DisplayList {
    let html = format!(r#"<html><body style="margin:0; background:#ffffff;">{body}</body></html>"#);
    let dom = parse_html(&html);
    let sheet = parse_css("");
    let styles = compute_styles(&dom, &[&sheet]);
    let root = layout_document(&dom, &styles, Size::new(W as f32, TALL as f32)).unwrap();
    build_display_list(&root, &styles, &dom)
}

fn assert_viewport_matches_full(body: &str, scroll: u32, view_h: u32) {
    let list = list_for(body);
    let mut full = Canvas::new(W, TALL);
    full.clear_with_color(Rgba::WHITE);
    full.render_display_list(&list);

    let mut view = Canvas::new(W, view_h);
    view.clear_with_color(Rgba::WHITE);
    view.render_display_list_with_offset(&list, 0.0, -(scroll as f32));

    let mut worst = 0i32;
    let mut at = (0, 0);
    for y in 0..view_h {
        for x in 0..W {
            let a = view.pixel_at(x, y);
            let b = full.pixel_at(x, y + scroll);
            let d = [
                (a.r as i32 - b.r as i32).abs(),
                (a.g as i32 - b.g as i32).abs(),
                (a.b as i32 - b.b as i32).abs(),
            ]
            .into_iter()
            .max()
            .unwrap();
            if d > worst {
                worst = d;
                at = (x, y);
            }
        }
    }
    assert!(
        worst <= 3,
        "viewport differs from full render by {worst} at {at:?} (view {:?} vs full {:?})",
        view.pixel_at(at.0, at.1),
        full.pixel_at(at.0, at.1 + scroll)
    );
}

const SPACER: &str = r#"<div style="height:300px;background:#eeeeee"></div>"#;

#[test]
fn blur_straddling_viewport_top_matches() {
    let body = format!(
        r#"{SPACER}<div style="margin:20px;width:150px;height:120px;background:#0040ff;filter:blur(8px)"></div>{SPACER}"#
    );
    // Viewport starts inside the blurred box: blur must still sample rows above it.
    assert_viewport_matches_full(&body, 370, 200);
}

#[test]
fn drop_shadow_below_viewport_bottom_matches() {
    let body = format!(
        r#"{SPACER}<div style="margin:20px;width:120px;height:80px;background:#ff2060;filter:drop-shadow(10px 30px 6px rgba(0,0,0,.7))"></div>{SPACER}"#
    );
    // The shadow hangs below the box; the viewport ends between box and shadow.
    assert_viewport_matches_full(&body, 200, 210);
}

#[test]
fn rotated_3d_card_partly_offscreen_matches() {
    let body = format!(
        r#"{SPACER}<div style="margin:30px;width:160px;height:120px;background:linear-gradient(135deg,#f06,#48f);transform:perspective(300px) rotateY(40deg) rotateX(20deg)">text</div>{SPACER}"#
    );
    assert_viewport_matches_full(&body, 360, 180);
}

#[test]
fn clip_path_opacity_and_blend_matches() {
    let body = format!(
        r#"{SPACER}<div style="background:#20a040;padding:10px"><div style="width:180px;height:140px;background:#ffcc00;opacity:.6;mix-blend-mode:multiply;clip-path:circle(45%)"></div></div>{SPACER}"#
    );
    assert_viewport_matches_full(&body, 340, 170);
}

#[test]
fn nested_layers_with_transform_and_filter_match() {
    let body = format!(
        r#"{SPACER}<div style="transform:rotate(10deg) scale(1.1);opacity:.8"><div style="margin:20px;width:140px;height:100px;background:#8000ff;filter:blur(4px) saturate(2)"></div></div>{SPACER}"#
    );
    assert_viewport_matches_full(&body, 330, 160);
}

#[test]
fn translucent_gradient_inside_layer_is_painted() {
    // A gradient with translucent stops drawn inside a compositing layer used to be
    // dropped (the fast path skipped pixels that were not opaque yet).
    let list = list_for(
        r#"<div style="opacity:.99;width:200px;height:100px"><div style="width:200px;height:100px;background:linear-gradient(90deg,rgba(255,0,0,.5),rgba(0,0,255,.5))"></div></div>"#,
    );
    let mut c = Canvas::new(W, 200);
    c.clear_with_color(Rgba::WHITE);
    c.render_display_list(&list);
    let p = c.pixel_at(10, 50);
    assert!(p.r > 200 && p.g < 160 && p.b < 160, "left edge should be pinkish red, got {p:?}");
    let p = c.pixel_at(190, 50);
    assert!(p.b > 200 && p.r < 160 && p.g < 160, "right edge should be light blue, got {p:?}");

    let list = list_for(
        r#"<div style="opacity:.99;width:200px;height:100px"><div style="width:200px;height:100px;background:radial-gradient(circle,rgba(0,128,0,.5),rgba(0,128,0,.5))"></div></div>"#,
    );
    let mut c = Canvas::new(W, 200);
    c.clear_with_color(Rgba::WHITE);
    c.render_display_list(&list);
    let p = c.pixel_at(100, 50);
    assert!(p.g > 150 && p.r < 200 && p.r > 80, "radial translucent green should show, got {p:?}");
}

#[test]
fn tiled_parallel_raster_matches_single_threaded_with_layers() {
    // Enough commands and height for the tiled path; effects straddle tile edges.
    let mut body = String::new();
    for i in 0..60 {
        let fx = match i % 5 {
            0 => "filter:blur(5px)",
            1 => "transform:perspective(300px) rotateY(35deg)",
            2 => "opacity:.6;mix-blend-mode:multiply;clip-path:circle(40%)",
            3 => "transform:rotate(12deg) scale(1.2);filter:drop-shadow(4px 12px 3px #000)",
            _ => "box-shadow:0 10px 20px rgba(0,0,0,.5)",
        };
        body.push_str(&format!(
            r#"<div style="display:inline-block;margin:6px;width:100px;height:70px;background:linear-gradient(135deg,#f06,#48f);{fx}">c{i}</div>"#
        ));
    }
    let list = list_for(&body);
    assert!(list.commands.len() >= 80, "need the tiled path, got {} commands", list.commands.len());

    let mut single = Canvas::new(W, TALL);
    single.clear_with_color(Rgba::WHITE);
    single.render_display_list_band_with_scale(&list, 0.0, 0.0, 1.0, 0, TALL);

    let mut tiled = Canvas::new(W, TALL);
    tiled.clear_with_color(Rgba::WHITE);
    tiled.render_display_list_with_scale(&list, 0.0, 0.0, 1.0);

    let mut worst = 0i32;
    let mut at = (0, 0);
    for y in 0..TALL {
        for x in 0..W {
            let a = single.pixel_at(x, y);
            let b = tiled.pixel_at(x, y);
            let d = (a.r as i32 - b.r as i32).abs().max((a.g as i32 - b.g as i32).abs()).max((a.b as i32 - b.b as i32).abs());
            if d > worst {
                worst = d;
                at = (x, y);
            }
        }
    }
    assert!(worst <= 3, "tiled render differs by {worst} at {at:?}");
}

#[test]
fn tiled_raster_with_backdrop_blur_matches_single_threaded() {
    let mut body = String::from(r#"<div style="position:relative">"#);
    for i in 0..120 {
        let hue = (i * 37) % 360;
        body.push_str(&format!(
            r#"<div style="display:inline-block;margin:4px;width:60px;height:40px;background:hsl({hue},80%,50%)">x{i}</div>"#
        ));
    }
    // Frosted panels laid over the coloured cards, some across tile edges.
    for top in [100, 220, 330, 450, 560, 700] {
        body.push_str(&format!(
            r#"<div style="position:absolute;left:10px;top:{top}px;width:200px;height:90px;background:rgba(255,255,255,.3);backdrop-filter:blur(8px);border-radius:10px"></div>"#
        ));
    }
    body.push_str("</div>");
    let list = list_for(&body);
    assert!(list.commands.len() >= 80);

    let mut single = Canvas::new(W, TALL);
    single.clear_with_color(Rgba::WHITE);
    single.render_display_list_band_with_scale(&list, 0.0, 0.0, 1.0, 0, TALL);

    let mut tiled = Canvas::new(W, TALL);
    tiled.clear_with_color(Rgba::WHITE);
    tiled.render_display_list_with_scale(&list, 0.0, 0.0, 1.0);

    for y in 0..TALL {
        for x in 0..W {
            let (a, b) = (single.pixel_at(x, y), tiled.pixel_at(x, y));
            let d = (a.r as i32 - b.r as i32).abs().max((a.g as i32 - b.g as i32).abs()).max((a.b as i32 - b.b as i32).abs());
            assert!(d <= 3, "tiled backdrop render differs by {d} at ({x},{y}): {a:?} vs {b:?}");
        }
    }
}

/// A transform that throws a layer's corners past `i32` (hostile pages do this) saturates
/// the float-to-int casts; the one-pixel margin around the destination area used to
/// overflow there (debug builds panicked, release wrapped to an inverted area).
/// Found by `brutal_pipeline_stress_test` with 2,500 random pages.
#[test]
fn compositing_a_layer_mapped_beyond_i32_does_not_overflow() {
    use nirvana_gfx::layer::{PxRect, SrcGeom, composite_in};
    use nirvana_style::values::MixBlendMode;
    let (w, h) = (8u32, 8u32);
    let src = vec![255u8; (4 * 4 * 4) as usize];
    for m in [
        [1.0e30f32, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
        [1.0, 0.0, 0.0, 0.0, -1.0e30, 0.0, 0.0, 0.0, 1.0],
        [1.0, 0.0, -1.0e30, 0.0, 1.0, 1.0e30, 0.0, 0.0, 1.0],
    ] {
        let mut dst = vec![0u8; (w * h * 4) as usize];
        let written = composite_in(
            &mut dst,
            &src,
            w,
            h,
            Some(&m),
            1.0,
            MixBlendMode::Normal,
            PxRect { x0: 0, y0: 0, x1: w as i32, y1: h as i32 },
            &|_, _| true,
            PxRect { x0: 0, y0: 0, x1: 4, y1: 4 },
            SrcGeom { w: 4, h: 4, ox: 0, oy: 0 },
        );
        assert!(written.x0 <= written.x1 && written.y0 <= written.y1, "{written:?}");
    }
}
