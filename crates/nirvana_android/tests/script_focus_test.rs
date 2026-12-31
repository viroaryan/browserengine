//! A focus change made by script is the engine's focus: typing goes into the element that
//! `focus()` picked, and `document.activeElement` follows the engine.

use nirvana_engine::engine::NirvanaEngine;

#[test]
fn typing_goes_into_the_field_script_focused() {
    let mut e = NirvanaEngine::new(400, 300);
    e.load_html(r#"<html><body><input id="a"><input id="b"></body></html>"#, None);
    e.render();
    e.evaluate_js("document.getElementById('b').focus()").unwrap();
    e.insert_text("hi");
    e.render();
    let a = e.evaluate_js("document.getElementById('a').value").unwrap();
    let b = e.evaluate_js("document.getElementById('b').value").unwrap();
    assert!(a.trim_matches('"').is_empty(), "a stays empty: {a}");
    assert_eq!(b.trim_matches('"'), "hi");
    e.evaluate_js("document.getElementById('b').blur()").unwrap();
    assert!(!e.is_input_focused(), "blur() takes the caret away");
}
