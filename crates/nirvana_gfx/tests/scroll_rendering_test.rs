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
