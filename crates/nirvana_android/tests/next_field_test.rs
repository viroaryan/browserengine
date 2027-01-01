//! The keyboard's Next key moves through a form's text fields, as in phone browsers: it
//! skips checkboxes, disabled, read-only and hidden fields, stays in the form, and
//! scrolls the next field above the keyboard. The keyboard is told whether there is a
//! next or previous field, so it can show "Next" in place of "Go".

use nirvana_engine::engine::NirvanaEngine;

const PAGE: &str = r#"<!doctype html><body style="margin:0">
<form id="signup">
  <input id="name" placeholder="Name" style="display:block;width:300px;height:40px">
  <input type="checkbox" id="news">
  <input id="off" disabled style="display:block;height:40px">
  <input id="ro" readonly style="display:block;height:40px">
  <input type="hidden" id="token" value="x">
  <input id="gone" style="display:none">
  <input id="email" type="email" style="display:block;width:300px;height:40px">
  <div style="height:2000px"></div>
  <textarea id="bio" style="display:block;width:300px;height:80px"></textarea>
</form>
<input id="search" type="search" style="display:block;height:40px">
<input id="pin" form="signup" style="display:block;height:40px">
</body>"#;

fn focused_id(e: &mut NirvanaEngine) -> String {
    e.evaluate_js("document.activeElement ? document.activeElement.id : ''").unwrap()
}

fn tap_first_field(e: &mut NirvanaEngine) {
    e.render();
    let y = (0..200).map(|y| y as f32).find(|&y| e.hit_test(20.0, y).is_some_and(|h| h.tag == "input")).expect("a field on screen");
    e.handle_click(20.0, y + 2.0);
}

#[test]
fn next_walks_the_forms_text_fields_and_scrolls_to_them() {
    let mut e = NirvanaEngine::new(400, 800);
    e.load_html(PAGE, None);
    tap_first_field(&mut e);
    assert_eq!(focused_id(&mut e), "name");
    let info = e.focused_input_info().unwrap();
    assert!(info.contains(r#""has_next":true,"has_previous":false"#), "{info}");

    assert!(e.focus_adjacent_field(true));
    assert_eq!(focused_id(&mut e), "email", "checkbox, disabled, read-only and hidden fields are skipped");
    assert!(e.focus_adjacent_field(true));
    assert_eq!(focused_id(&mut e), "bio");
    assert!(e.evaluate_js("String(scrollY > 1000)").unwrap() == "true", "the far field is scrolled into view");
    // The form's own field outside it (form="signup") is next; the search box is not.
    assert!(e.focus_adjacent_field(true));
    assert_eq!(focused_id(&mut e), "pin");
    assert!(e.focused_input_info().unwrap().contains(r#""has_next":false,"has_previous":true"#));
    assert!(!e.focus_adjacent_field(true), "the last field has no next");
    assert_eq!(focused_id(&mut e), "pin");

    assert!(e.focus_adjacent_field(false));
    assert_eq!(focused_id(&mut e), "bio");
    e.insert_text("hi");
    assert_eq!(e.focused_text().as_deref(), Some("hi"), "typing goes to the new field");
}

#[test]
fn moving_on_fires_the_page_focus_and_change_events() {
    let mut e = NirvanaEngine::new(400, 800);
    e.load_html(PAGE, None);
    e.evaluate_js("window.log = []; ['focus','blur','change'].forEach(function(t){ document.addEventListener(t, function(ev){ log.push(t + ':' + ev.target.id); }, true); }); 1").unwrap();
    tap_first_field(&mut e);
    e.insert_text("Aryan");
    assert!(e.focus_adjacent_field(true));
    assert_eq!(
        e.evaluate_js("log.join(' ')").unwrap(),
        "focus:name change:name blur:name focus:email"
    );
}
