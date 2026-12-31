//! A finger dragging on the page reaches its script: `pointerdown`/`touchstart`, then
//! `pointermove`/`touchmove`, then `pointerup`/`touchend`, with pointer capture.
//! Cancelling the touch events, or `touch-action: none`, gives the gesture to the page so
//! the app does not scroll; otherwise the app scrolls and the page gets `pointercancel`.
//! Before, only taps reached the page, so sliders, drawing canvases and swipe carousels
//! never moved, and setPointerCapture was a stub.

use nirvana_engine::engine::NirvanaEngine;

const PAGE: &str = r#"<!DOCTYPE html><html><head><style>
html, body { margin: 0; } #slider { width: 300px; height: 60px; touch-action: none; }
#list { height: 100px; } #plain { height: 100px; }
</style></head><body>
<div id="slider"></div><div id="list"></div><div id="plain"></div>
<script>
var log = [];
var s = document.getElementById('slider'), l = document.getElementById('list');
['pointerdown', 'pointermove', 'pointerup', 'pointercancel', 'gotpointercapture', 'lostpointercapture'].forEach(function (t) {
  document.addEventListener(t, function (e) { log.push(t + ':' + e.target.id + (e.clientX !== undefined && /move|up/.test(t) ? '@' + Math.round(e.clientX) : '')); });
});
s.addEventListener('pointerdown', function (e) { s.setPointerCapture(e.pointerId); });
l.addEventListener('touchmove', function (e) { log.push('touchmove:list'); });
</script></body></html>"#;

fn js(engine: &mut NirvanaEngine, code: &str) -> String {
    engine.evaluate_js(code).unwrap().trim_matches('"').to_string()
}

fn page() -> NirvanaEngine {
    let mut engine = NirvanaEngine::new(400, 300);
    engine.load_html(PAGE, None);
    engine.render();
    engine
}

#[test]
fn touch_action_none_gives_the_drag_to_the_page_with_capture() {
    let mut engine = page();
    // Down on the slider, drag right and off it, then lift.
    assert_eq!(engine.drag_start(20.0, 30.0, 40.0, 32.0), 2, "touch-action: none, the page owns it");
    assert!(engine.drag_move(150.0, 200.0), "still the page's");
    engine.drag_end(160.0, 210.0, false);
    assert_eq!(
        js(&mut engine, "log.join(' ')"),
        "pointerdown:slider gotpointercapture:slider pointermove:slider@40 pointermove:slider@150 pointerup:slider@160 lostpointercapture:slider"
    );
    assert_eq!(js(&mut engine, "s.hasPointerCapture(1)"), "false", "released when the finger lifts");
}

#[test]
fn a_page_that_follows_but_does_not_cancel_lets_the_app_scroll() {
    let mut engine = page();
    assert_eq!(engine.drag_start(20.0, 120.0, 20.0, 100.0), 1, "the page follows, the app scrolls");
    assert!(!engine.drag_move(20.0, 80.0));
    engine.drag_end(20.0, 70.0, false);
    assert_eq!(
        js(&mut engine, "log.join(' ')"),
        "pointerdown:list pointermove:list@20 touchmove:list pointercancel:list touchmove:list"
    );
}

#[test]
fn cancelling_touchmove_takes_the_gesture() {
    let mut engine = page();
    js(&mut engine, "l.addEventListener('touchmove', function (e) { e.preventDefault(); });");
    assert_eq!(engine.drag_start(20.0, 120.0, 20.0, 100.0), 2);
    engine.drag_end(20.0, 90.0, false);
    assert!(js(&mut engine, "log.join(' ')").ends_with("pointerup:list@20"));
}

#[test]
fn capture_errors_and_quiet_pages() {
    let mut engine = page();
    assert_eq!(
        js(&mut engine, "try { s.setPointerCapture(1); 'no' } catch (e) { e.name }"),
        "NotFoundError",
        "no finger is down"
    );
    let mut quiet = NirvanaEngine::new(400, 300);
    quiet.load_html("<!DOCTYPE html><body style='margin:0'><div style='height:900px'>text</div></body>", None);
    quiet.render();
    assert_eq!(quiet.drag_start(20.0, 120.0, 20.0, 100.0), 0, "nothing listens: no script per move");
}
