//! Editing in a text field as on a phone: a long press selects the word under the finger
//! and offers Cut, Copy, Paste and Select all; backspace removes a selection; password
//! fields are never copied out. The page sees each edit as the user's own (`input` with
//! `deleteByCut` or `insertFromPaste`).

use nirvana_engine::engine::NirvanaEngine;

const PAGE: &str = r#"<!doctype html><body style="margin:0">
<input id="q" value="hello big world" style="display:block;width:380px;height:40px;font-size:16px">
<input id="pw" type="password" value="secret" style="display:block;width:380px;height:40px">
<input id="ro" readonly value="fixed" style="display:block;width:380px;height:40px">
<script>var log = []; document.addEventListener('input', function (e) { log.push(e.inputType); });</script>
</body>"#;

fn engine() -> NirvanaEngine {
    let mut e = NirvanaEngine::new(400, 800);
    e.set_scale_factor(1.0);
    e.load_html(PAGE, None);
    e.render();
    e
}

/// Screen x where `text`'s first letter sits in field `id`.
fn x_of(e: &mut NirvanaEngine, id: &str, prefix_len: usize) -> (f32, f32) {
    let r = e
        .evaluate_js(&format!(
            "var f=document.getElementById('{id}'), b=f.getBoundingClientRect(); [b.left, b.top + b.height/2].join(',')"
        ))
        .unwrap();
    let v: Vec<f32> = r.split(',').map(|s| s.parse().unwrap()).collect();
    // About 8px a letter at 16px; the engine picks the character under the point.
    let s = e.render_scale();
    ((v[0] + 3.0 + prefix_len as f32 * 8.0) * s, v[1] * s)
}

#[test]
fn long_press_selects_the_word_and_cut_copy_paste_work() {
    let mut e = engine();
    let (x, y) = x_of(&mut e, "q", 7);
    let menu = e.field_long_press(x, y).expect("a field");
    assert!(menu.contains(r#""selected":true"#) && menu.contains(r#""copy":true"#), "{menu}");
    assert_eq!(e.field_selected_text().as_deref(), Some("big"));
    assert_eq!(e.evaluate_js("document.activeElement.id").unwrap(), "q");

    assert_eq!(e.field_cut().as_deref(), Some("big"));
    assert_eq!(e.focused_text().as_deref(), Some("hello  world"));
    e.field_paste("small\nred");
    assert_eq!(e.focused_text().as_deref(), Some("hello small red world"), "a line break is a space in one-line fields");
    assert_eq!(e.evaluate_js("document.getElementById('q').value").unwrap(), "hello small red world");
    assert_eq!(e.evaluate_js("log.join(',')").unwrap(), "deleteByCut,insertFromPaste");

    // Select all, then backspace empties the field.
    let menu = e.field_select_all().unwrap();
    assert!(menu.contains(r#""selected":true"#));
    assert_eq!(e.field_selected_text().as_deref(), Some("hello small red world"));
    e.delete_backward();
    assert_eq!(e.focused_text().as_deref(), Some(""));
}

#[test]
fn passwords_are_not_copied_and_read_only_fields_get_no_menu() {
    let mut e = engine();
    let (x, y) = x_of(&mut e, "pw", 2);
    let menu = e.field_long_press(x, y).expect("the password field takes typing");
    assert!(menu.contains(r#""copy":false"#), "{menu}");
    e.field_select_all();
    assert_eq!(e.field_selected_text(), None);
    assert_eq!(e.field_cut(), None);
    assert_eq!(e.focused_text().as_deref(), Some("secret"), "nothing was cut");

    let (x, y) = x_of(&mut e, "ro", 1);
    assert!(e.field_long_press(x, y).is_none());
}
