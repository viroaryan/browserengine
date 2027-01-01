//! A tap whose handler opens a search box and focuses it (Wikipedia's search button, most
//! site search icons) leaves the box focused, so the keyboard opens and typing goes in.
//! The engine used to blur after any tap on something that is not a text field, taking
//! the focus the page had just given the box.

use nirvana_engine::engine::NirvanaEngine;

const PAGE: &str = r#"<!doctype html><body style="margin:0">
<button id="open" style="display:block;width:200px;height:60px">Search</button>
<div id="overlay" style="display:none"><input id="q" style="display:block;width:300px;height:40px"></div>
<div id="plain" style="height:60px">plain text</div>
<script>
document.getElementById('open').addEventListener('click', function () {
  document.getElementById('overlay').style.display = 'block';
  document.getElementById('q').focus();
});
</script></body>"#;

fn engine() -> NirvanaEngine {
    let mut e = NirvanaEngine::new(400, 800);
    e.set_scale_factor(1.0);
    e.load_html(PAGE, None);
    e.render();
    e
}

#[test]
fn a_box_the_tap_handler_focuses_keeps_the_focus() {
    let mut e = engine();
    e.handle_click(100.0, 30.0);
    e.render();
    assert_eq!(e.evaluate_js("document.activeElement.id").unwrap(), "q");
    assert!(e.is_input_focused(), "the keyboard opens for it");
    e.insert_text("delhi");
    assert_eq!(e.evaluate_js("document.getElementById('q').value").unwrap(), "delhi");
}

#[test]
fn a_tap_elsewhere_still_takes_the_focus_away() {
    let mut e = engine();
    e.handle_click(100.0, 30.0);
    e.render();
    assert!(e.is_input_focused());
    // Plain text below the box: nothing there focuses, so the box loses focus as before.
    let y = (60..400).map(|y| y as f32).find(|&y| e.hit_test(20.0, y).is_some_and(|h| h.tag == "div")).unwrap();
    e.handle_click(20.0, y + 5.0);
    e.render();
    assert!(!e.is_input_focused());
    assert_eq!(e.evaluate_js("document.activeElement.tagName").unwrap(), "BODY");
}
