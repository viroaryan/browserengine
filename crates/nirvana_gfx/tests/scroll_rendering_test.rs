use nirvana_core::color::Rgba;
use nirvana_core::geometry::Rect;
use nirvana_gfx::canvas::Canvas;
use nirvana_gfx::display_list::{DisplayCommand, DisplayList};

#[test]
fn test_render_display_list_with_scroll_offset() {
    let mut canvas = Canvas::new(100, 100);
    let mut list = DisplayList::new();
    // A red box positioned at y = 50..100 in document coordinates
    list.push(DisplayCommand::SolidColor {
        rect: Rect::new(0.0, 50.0, 100.0, 50.0),
        color: Rgba::new(255, 0, 0, 255),
    });

    // When scrolled down by 50px (offset_y = -50.0), the box shifts to y = 0..50
    canvas.render_display_list_with_offset(&list, 0.0, -50.0);

    // Pixel at y = 10 should now be red
    assert_eq!(canvas.pixel_at(50, 10), Rgba::new(255, 0, 0, 255));
    // Pixel at y = 80 should be transparent black (0, 0, 0, 0)
    assert_eq!(canvas.pixel_at(50, 80), Rgba::new(0, 0, 0, 0));
}

#[test]
fn overflow_x_scroll_clips_horizontal_overflow_children() {
    let html = r#"<html><body style="margin:0; background:#ffffff;">
      <div style="width:100px; height:40px; overflow-x:auto; overflow-y:visible;">
        <div style="width:200px; height:40px; background:#00ff00;"></div>
      </div>
    </body></html>"#;
    let dom = nirvana_html::parse_html(html);
    let sheet = nirvana_css::parser::parse_css("");
    let styles = nirvana_style::compute::compute_styles(&dom, &[&sheet]);
    let root = nirvana_layout::layout::layout_document(
        &dom,
        &styles,
        nirvana_core::geometry::Size::new(300.0, 100.0),
    )
    .unwrap();
    let dl = nirvana_gfx::builder::build_display_list(&root, &styles, &dom);
    let mut canvas = Canvas::new(300, 100);
    canvas.render_display_list(&dl);

    assert_eq!(canvas.pixel_at(50, 20), Rgba::new(0, 255, 0, 255));
    assert_eq!(canvas.pixel_at(150, 20), Rgba::new(255, 255, 255, 255));
}

/// A fixed layer whose transform throws it far off screen used to overflow i32 while
/// computing its redraw band (debug builds panicked in `scroll_by`, release wrapped the
/// band to a bogus range). Found by `brutal_pipeline_stress_test` seed 3294.
#[test]
fn overlay_bands_survive_a_layer_projected_beyond_i32() {
    use nirvana_gfx::display_list::Layer;
    for scale_y in [1e30f32, -1e30] {
        let mut list = DisplayList::new();
        list.push(DisplayCommand::FixedBegin);
        list.push(DisplayCommand::PushLayer(Box::new(Layer {
            bounds: Rect::new(0.0, 0.0, 50.0, 50.0),
            opacity: 1.0,
            blend: Default::default(),
            filters: Vec::new(),
            clip: None,
            matrix: Some([1.0, 0.0, 0.0, 0.0, scale_y, 0.0, 0.0, 0.0, 1.0]),
            mask: None,
        })));
        list.push(DisplayCommand::SolidColor {
            rect: Rect::new(0.0, 10.0, 50.0, 30.0),
            color: Rgba::new(0, 0, 255, 255),
        });
        list.push(DisplayCommand::PopLayer);
        list.push(DisplayCommand::FixedEnd);
        if let Some(bands) = nirvana_gfx::canvas::overlay_bands(&list, 0.0, 0.0, 1.0, 100) {
            for (top, bottom) in bands {
                assert!(top <= bottom, "band {top}..{bottom} is inverted");
            }
        }
    }
}

#[test]
fn a_huge_backdrop_filter_does_not_overflow_the_tile_margin() {
    // A backdrop-filter box far bigger than any screen used to push the tile margin
    // past u32 (`2 * reach + 2`), which panicked in debug and wrapped to 0 in release.
    let mut canvas = Canvas::new(64, 64);
    let mut list = DisplayList::new();
    list.push(DisplayCommand::SolidColor {
        rect: Rect::new(0.0, 0.0, 64.0, 64.0),
        color: Rgba::new(0, 0, 255, 255),
    });
    list.push(DisplayCommand::BackdropFilter {
        rect: Rect::new(0.0, 0.0, 1.0e12, 1.0e12),
        radius: nirvana_core::Radii::ZERO,
        filters: vec![nirvana_style::effects::FilterOp::Invert(1.0)],
        opacity: 1.0,
    });
    canvas.render_display_list_with_scale(&list, 0.0, 0.0, 1.0);
    // The page still renders; the filter covers the whole canvas.
    assert_ne!(canvas.pixel_at(10, 10), Rgba::new(0, 0, 0, 0));
}

#[test]
fn a_clip_path_fill_rule_with_multibyte_text_does_not_panic() {
    // The `evenodd` / `nonzero` prefix check sliced the arguments by bytes.
    use nirvana_gfx::paint_controls_svg::ClipPathShape;
    for v in ["path(even\u{1cde}odd, 'M0 0')", "path(\u{e9}\u{e9}\u{e9}\u{e9}, 'M0 0')", "path(nonz\u{e9}ro 'M0 0')"] {
        let _ = ClipPathShape::parse(v);
    }
}

#[test]
fn a_backdrop_blur_far_wider_than_its_box_leaves_the_box_average() {
    // `blur(100000px)` on a small box used to fill and blur a 1024x1024 buffer for every
    // such box (300 of them took 11 s). The blur is now capped at 1.5 box sizes, which
    // already leaves only the box's average colour, at full opacity.
    let mut canvas = Canvas::new(64, 64);
    let mut list = DisplayList::new();
    list.push(DisplayCommand::SolidColor { rect: Rect::new(0.0, 0.0, 32.0, 64.0), color: Rgba::new(255, 0, 0, 255) });
    list.push(DisplayCommand::SolidColor { rect: Rect::new(32.0, 0.0, 32.0, 64.0), color: Rgba::new(0, 0, 255, 255) });
    list.push(DisplayCommand::BackdropFilter {
        rect: Rect::new(16.0, 16.0, 32.0, 16.0),
        radius: nirvana_core::Radii::ZERO,
        filters: vec![nirvana_style::effects::FilterOp::Blur(1.0e5)],
        opacity: 1.0,
    });
    canvas.render_display_list_with_scale(&list, 0.0, 0.0, 1.0);
    for (x, y) in [(17, 17), (32, 24), (46, 30)] {
        let p = canvas.pixel_at(x, y);
        assert!(p.r.abs_diff(128) <= 2 && p.b.abs_diff(128) <= 2 && p.g == 0 && p.a == 255, "pixel ({x}, {y}) is {p:?}");
    }
    // Outside the box nothing changes.
    assert_eq!(canvas.pixel_at(4, 4), Rgba::new(255, 0, 0, 255));
}

#[test]
fn filters_after_a_box_wide_backdrop_blur_apply_to_the_average() {
    // A leading blur that only leaves the box's average is painted as that average, and
    // the rest of the list still runs on it.
    let mut canvas = Canvas::new(64, 64);
    let mut list = DisplayList::new();
    list.push(DisplayCommand::SolidColor { rect: Rect::new(0.0, 0.0, 32.0, 64.0), color: Rgba::new(255, 0, 0, 255) });
    list.push(DisplayCommand::SolidColor { rect: Rect::new(32.0, 0.0, 32.0, 64.0), color: Rgba::new(0, 0, 255, 255) });
    list.push(DisplayCommand::BackdropFilter {
        rect: Rect::new(16.0, 16.0, 32.0, 16.0),
        radius: nirvana_core::Radii::ZERO,
        filters: vec![nirvana_style::effects::FilterOp::Blur(1.0e5), nirvana_style::effects::FilterOp::Invert(1.0)],
        opacity: 1.0,
    });
    canvas.render_display_list_with_scale(&list, 0.0, 0.0, 1.0);
    let p = canvas.pixel_at(30, 20);
    assert!(p.r.abs_diff(127) <= 2 && p.g == 255 && p.b.abs_diff(127) <= 2 && p.a == 255, "{p:?}");
}
