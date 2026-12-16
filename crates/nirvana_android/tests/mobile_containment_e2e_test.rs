use nirvana_engine::engine::NirvanaEngine;

#[test]
fn engine_contains_wide_elements_to_mobile_viewport_and_locks_horizontal_scroll() {
    let mut engine = NirvanaEngine::new(360, 800);
    engine.set_scale_factor(1.0);
    engine.set_desktop_mode(false);

    let html = r#"
    <!DOCTYPE html>
    <html>
      <head>
        <meta name="viewport" content="width=device-width, initial-scale=1">
        <style>
          body { margin: 0; font-family: sans-serif; }
          .bloat-card { width: 100vw; padding: 24px; border: 4px solid #333; height: 80px; }
          .wide-box { width: 1400px; height: 60px; background: #eee; }
          pre.wide-pre { white-space: pre; width: 1200px; }
          .carousel { display: flex; overflow-x: auto; width: 340px; height: 90px; }
          .carousel-item { flex: 0 0 220px; height: 80px; margin-right: 12px; }
        </style>
      </head>
      <body>
        <div class="bloat-card">100vw + padding card</div>
        <div class="wide-box">Forced 1400px block</div>
        <pre class="wide-pre">const longLine = "a_very_long_unwrapped_code_token_that_used_to_blow_out_mobile_width";</pre>
        <div class="carousel">
          <div class="carousel-item">Item 1</div>
          <div class="carousel-item">Item 2</div>
          <div class="carousel-item">Item 3</div>
        </div>
        <div style="height: 1600px;">Tall content</div>
      </body>
    </html>
    "#;

    engine.load_html(html, None);
    engine.render();

    let (max_x, max_y) = engine.max_scroll();
    assert_eq!(max_x, 0.0, "mobile viewport must lock max_scroll_x to 0.0, got {max_x}");
    assert!(max_y > 500.0, "vertical scroll height should remain tall, got {max_y}");

    let report = engine
        .last_containment_report()
        .expect("mobile render must produce ContainmentReport");
    assert!(
        report.extent.is_horizontally_locked(),
        "ContainmentReport extent must lock horizontal axis"
    );
    assert!(
        report.extent.clamped_boxes > 0,
        "expected wide/bloat boxes to be clamped"
    );

    // Simulate diagonal vertical swipe: vertical scroll moves, horizontal stays locked at 0.0.
    engine.begin_scroll_gesture(180.0, 500.0);
    engine.scroll_by(18.0, 140.0);
    let (sx, sy) = engine.scroll_offset();
    assert_eq!(sx, 0.0, "diagonal vertical swipe must never drift sideways");
    assert!(sy > 100.0, "vertical scroll must apply smoothly, got {sy}");
}

#[test]
fn desktop_mode_still_allows_horizontal_panning_with_axis_lock() {
    let mut engine = NirvanaEngine::new(360, 800);
    engine.set_scale_factor(1.0);
    engine.set_desktop_mode(true);

    let html = r#"
    <!DOCTYPE html>
    <html>
      <body style="margin: 0;">
        <div style="width: 1800px; height: 1500px; background: #ccc;">Desktop Canvas</div>
      </body>
    </html>
    "#;

    engine.load_html(html, None);
    engine.render();

    let (max_x, max_y) = engine.max_scroll();
    assert!(max_x > 100.0, "desktop mode should preserve horizontal scroll when wide, got {max_x}");
    assert!(max_y > 100.0, "desktop mode should preserve vertical scroll");

    // Vertical-dominant swipe locks out horizontal wobble even when max_x > 0.
    engine.begin_scroll_gesture(100.0, 200.0);
    engine.scroll_by(8.0, 60.0);
    let (sx, sy) = engine.scroll_offset();
    assert_eq!(sx, 0.0, "vertical-dominant swipe must reject horizontal wobble even on wide desktop canvas");
    assert!(sy > 40.0);
}
