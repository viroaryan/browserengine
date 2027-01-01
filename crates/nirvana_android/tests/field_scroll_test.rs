//! Long text in a text box: the box scrolls sideways so the caret (and what is being
//! typed) stays in view, as in every browser; a tap lands on the character under the
//! finger in the scrolled text; in a textarea a tap lands on the line under the finger.

use nirvana_engine::engine::NirvanaEngine;

fn engine(body: &str) -> NirvanaEngine {
    let mut e = NirvanaEngine::new(400, 600);
    e.set_scale_factor(1.0);
    e.load_html(&format!(r#"<body style="margin:0">{body}</body>"#), None);
    e.render();
    e
}

#[test]
fn typing_past_the_box_keeps_the_caret_in_view() {
    let mut e = engine(r#"<input id="q" style="width:200px;height:30px;font-size:16px;border:0;padding:0">"#);
    e.handle_click(10.0, 15.0);
    let long = "https://www.example.com/a/very/long/address/that/keeps/going";
    e.insert_text(long);
    let scroll = e.focused_field_scroll();
    assert!(scroll > 100.0, "the text scrolled left: {scroll}");
    // Tapping near the box's right edge lands on the end of the text, which is shown there.
    e.handle_click(198.0, 15.0);
    assert_eq!(e.focused_caret(), Some(long.chars().count()));
    // Tapping the left edge lands in the middle of the text, not at its start.
    e.handle_click(1.0, 15.0);
    let at = e.focused_caret().unwrap();
    assert!(at > 10 && at < long.chars().count(), "{at}");
    // The caret at the start again scrolls back to show it.
    e.set_cursor_index(0);
    e.render();
    assert_eq!(e.focused_field_scroll(), 0.0);
}

#[test]
fn a_tap_in_a_textarea_lands_on_the_line_under_the_finger() {
    let mut e = engine(
        r#"<textarea id="t" style="width:380px;height:200px;font-size:16px;line-height:20px;padding:0;border:0">first line here
second line
third</textarea>"#,
    );
    e.handle_click(2.0, 25.0);
    assert_eq!(e.focused_caret(), Some(16), "start of the second line");
    e.handle_click(300.0, 45.0);
    assert_eq!(e.focused_caret(), Some(33), "past the end of the third line is its end");
    e.handle_click(300.0, 5.0);
    assert_eq!(e.focused_caret(), Some(15), "end of the first line, before its line break");
}
