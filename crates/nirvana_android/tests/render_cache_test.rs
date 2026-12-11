//! A render whose inputs did not change reuses the previous style and layout trees.
//! Anything that can change what is painted must still show up in the pixels.

use nirvana_engine::engine::NirvanaEngine;

const PAGE: &str = r#"<!DOCTYPE html>
<html><head><style>
  html, body { margin: 0; padding: 0; }
  #box { width: 120px; height: 40px; background: rgb(200, 30, 30); }
  input { display: block; width: 200px; height: 30px; font-size: 20px; }
  .tall { height: 2000px; background: linear-gradient(red, blue); }
</style></head>
<body>
  <input id="field" value="">
  <div id="box">x</div>
  <div class="tall"></div>
</body></html>"#;

fn snapshot(engine: &NirvanaEngine) -> Vec<u8> {
    engine.pixels().to_vec()
}

#[test]
fn unchanged_render_reuses_style_and_layout() {
    let mut engine = NirvanaEngine::new(400, 300);
    engine.load_html(PAGE, None);
    engine.render();
    let first = snapshot(&engine);
    let m = engine.frame_metrics();
    assert!(!m.style_reused && !m.layout_reused, "first render must compute everything");

    engine.render();
    let m = engine.frame_metrics();
    assert!(m.style_reused, "second render with no change should reuse styles");
    assert!(m.layout_reused, "second render with no change should reuse layout");
    assert_eq!(first, snapshot(&engine), "reused render must paint the same pixels");
}

#[test]
fn resize_recomputes() {
    let mut engine = NirvanaEngine::new(400, 300);
    engine.load_html(PAGE, None);
    engine.render();
    let wide = snapshot(&engine);
    // `resize` renders the new frame itself.
    engine.resize(320, 300);
    let m = engine.frame_metrics();
    assert!(!m.layout_reused, "a new viewport width needs a new layout");
    assert_ne!(wide.len(), snapshot(&engine).len());
    engine.render();
    assert!(engine.frame_metrics().layout_reused);
}

#[test]
fn typing_still_repaints_with_cached_layout() {
    let mut engine = NirvanaEngine::new(400, 300);
    engine.load_html(PAGE, None);
    engine.render();
    let hit = engine.handle_click(20.0, 15.0).expect("input hit");
    engine.focus(hit.node_id, 0);
    engine.render();
    let before = snapshot(&engine);

    engine.insert_text("WWWW");
    assert_eq!(engine.focused_text().as_deref(), Some("WWWW"));
    engine.render();
    assert_ne!(before, snapshot(&engine), "typed text must reach the screen");
}

#[test]
fn js_mutation_invalidates_cache() {
    let mut engine = NirvanaEngine::new(400, 300);
    let html = r#"<!DOCTYPE html><html><head><style>
      html, body { margin: 0; }
      #b { width: 100px; height: 100px; background: rgb(0, 0, 255); }
    </style></head><body><div id="b"></div>
    <script>
      document.getElementById('b').addEventListener('click', function () {
        this.style.width = '300px';
        this.style.background = 'rgb(0, 200, 0)';
      });
    </script></body></html>"#;
    engine.load_html(html, None);
    engine.render();
    engine.render();
    assert!(engine.frame_metrics().layout_reused);
    let before = snapshot(&engine);

    engine.handle_click(50.0, 50.0);
    engine.render();
    let after = snapshot(&engine);
    assert_ne!(before, after, "a style change made by JS must be painted");

    // Pixel at x=200 is now inside the widened green box.
    let w = 400usize;
    let idx = (50 * w + 200) * 4;
    let px = &after[idx..idx + 4];
    assert!(px[1] > 150 && px[0] < 60 && px[2] < 60, "expected green at (200,50), got {px:?}");
}

#[test]
fn scroll_reuses_layout_but_moves_pixels() {
    let mut engine = NirvanaEngine::new(400, 300);
    engine.load_html(PAGE, None);
    engine.render();
    let top = snapshot(&engine);
    engine.scroll_by(0.0, 500.0);
    engine.render();
    assert!(engine.frame_metrics().layout_reused);
    assert_ne!(top, snapshot(&engine));
}
