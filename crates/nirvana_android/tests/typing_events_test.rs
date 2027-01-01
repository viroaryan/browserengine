//! Typing from the on-screen keyboard reaches page script as a browser sends it:
//! focus, keydown, beforeinput, input, keyup, change; Enter submits the form.

use nirvana_engine::engine::NirvanaEngine;

fn page(html: &str) -> NirvanaEngine {
    let mut e = NirvanaEngine::new(400, 600);
    e.load_html(html, None);
    e.render();
    e
}

fn js(e: &mut NirvanaEngine, code: &str) -> String {
    e.evaluate_js(code).expect("script runs")
}

/// Taps the middle of the element with `id`.
fn tap(e: &mut NirvanaEngine, id: &str) {
    let r = js(e, &format!("var r = document.getElementById('{id}').getBoundingClientRect(); (r.left + r.width / 2) + ',' + (r.top + r.height / 2)"));
    let (x, y) = r.split_once(',').unwrap();
    e.handle_click(x.parse().unwrap(), y.parse().unwrap());
}

const LOG: &str = "<script>var log = []; ['focus','blur','keydown','keypress','keyup','beforeinput','input','change','submit'].forEach(function (t) {
  document.addEventListener(t, function (ev) {
    log.push(t + (ev.inputType ? ':' + ev.inputType : '') + (ev.data ? ':' + ev.data : '') + (ev.key ? ':' + ev.key : '') + (ev.isTrusted ? '' : ':untrusted'));
    if (t === 'submit') ev.preventDefault();
  }, true);
});</script>";

#[test]
fn typing_sends_key_and_input_events_and_leaving_sends_change() {
    let mut e = page(&format!("<input id=a style='width:200px;height:30px'><input id=b style='width:200px;height:30px'>{LOG}"));
    tap(&mut e, "a");
    e.insert_text("hi");
    e.delete_backward();
    tap(&mut e, "b");
    assert_eq!(
        js(&mut e, "log.join(' ')"),
        "focus keydown:Unidentified beforeinput:insertText:hi input:insertText:hi keyup:Unidentified \
keydown:Unidentified beforeinput:deleteContentBackward input:deleteContentBackward keyup:Unidentified \
change blur focus"
    );
    assert_eq!(js(&mut e, "document.getElementById('a').value + '|' + document.activeElement.id"), "h|b");
}

#[test]
fn a_cancelled_beforeinput_stops_the_edit_and_script_can_rewrite_the_value() {
    let mut e = page(
        "<input id=a style='width:200px;height:30px'><script>
var a = document.getElementById('a');
a.addEventListener('beforeinput', function (ev) { if (ev.data === 'x') ev.preventDefault(); });
a.addEventListener('input', function () { a.value = a.value.toUpperCase(); });
</script>",
    );
    tap(&mut e, "a");
    e.insert_text("x");
    e.insert_text("ab");
    e.insert_text("c");
    // The page upper-cases on every input; typing continues after the rewritten value.
    assert_eq!(js(&mut e, "a.value"), "ABC");
    assert_eq!(e.focused_text().as_deref(), Some("ABC"));
}

#[test]
fn maxlength_caps_typing() {
    let mut e = page("<input id=a maxlength=4 style='width:200px;height:30px'>");
    tap(&mut e, "a");
    e.insert_text("abc");
    e.insert_text("defg");
    assert_eq!(js(&mut e, "document.getElementById('a').value"), "abcd");
}

#[test]
fn enter_submits_the_form_through_its_default_button() {
    let mut e = page(&format!(
        "<form id=f action='/search'><input id=q name=q style='width:200px;height:30px'><button id=go>Go</button></form>\
<script>document.getElementById('go').addEventListener('click', function () {{ log.push('button-click'); }});</script>{LOG}"
    ));
    tap(&mut e, "q");
    e.insert_text("rust");
    assert!(e.press_enter(), "Enter submitted the form");
    assert_eq!(
        js(&mut e, "log.slice(log.indexOf('keyup:Unidentified') + 1).join(' ')"),
        "keydown:Enter keypress:Enter change button-click submit keyup:Enter"
    );
}

#[test]
fn enter_in_a_lone_field_submits_and_in_a_textarea_adds_a_line() {
    let mut e = page(
        "<form id=f action='https://example.com/find'><input id=q name=q style='width:200px;height:30px'></form>\
<textarea id=t style='width:200px;height:60px'></textarea>",
    );
    tap(&mut e, "q");
    e.insert_text("nirvana");
    assert!(e.press_enter());
    assert_eq!(e.take_script_navigation().as_deref(), Some("https://example.com/find?q=nirvana"));

    tap(&mut e, "t");
    e.insert_text("one");
    assert!(!e.press_enter(), "a textarea does not submit");
    e.insert_text("two");
    assert_eq!(js(&mut e, "document.getElementById('t').value"), "one\ntwo");
}

#[test]
fn a_page_that_handles_enter_itself_keeps_it() {
    let mut e = page(
        "<form action='https://example.com/x'><input id=q name=q style='width:200px;height:30px'></form><script>
document.getElementById('q').addEventListener('keydown', function (ev) { if (ev.key === 'Enter') { ev.preventDefault(); window.sent = this.value; } });
</script>",
    );
    tap(&mut e, "q");
    e.insert_text("hello");
    assert!(!e.press_enter());
    assert_eq!(js(&mut e, "window.sent"), "hello");
    assert_eq!(e.take_script_navigation(), None);
}

#[test]
fn the_keyboard_is_told_what_the_field_wants() {
    let mut e = page(
        "<form><input id=p type=password style='width:200px;height:30px'><input id=n inputmode=numeric enterkeyhint=send style='width:200px;height:30px'></form>\
<textarea id=t style='width:200px;height:30px'></textarea>",
    );
    assert_eq!(e.focused_input_info(), None);
    tap(&mut e, "p");
    assert_eq!(
        e.focused_input_info().as_deref(),
        Some(r#"{"tag":"input","type":"password","inputmode":"","enterkeyhint":"","autocomplete":"","multiline":false,"in_form":true,"has_next":true,"has_previous":false}"#)
    );
    tap(&mut e, "n");
    let info = e.focused_input_info().unwrap();
    assert!(info.contains(r#""type":"text","inputmode":"numeric","enterkeyhint":"send""#), "{info}");
    tap(&mut e, "t");
    let info = e.focused_input_info().unwrap();
    assert!(info.contains(r#""tag":"textarea""#) && info.contains(r#""multiline":true,"in_form":false"#), "{info}");
}

#[test]
fn a_predictive_keyboards_word_shows_as_it_is_typed() {
    let mut e = page(&format!(
        "<input id=a value='I ' style='width:200px;height:30px'>{LOG}<script>
['compositionstart','compositionupdate','compositionend'].forEach(function (t) {{
  document.addEventListener(t, function (ev) {{ log.push(t + ':' + ev.data); }}, true);
}});
document.addEventListener('input', function (ev) {{ log.push('value=' + ev.target.value + (ev.isComposing ? ' composing' : '')); }});
</script>"
    ));
    tap(&mut e, "a");
    e.set_composing_text("h");
    assert_eq!(e.focused_text().as_deref(), Some("I h"), "the word shows while it is composed");
    e.set_composing_text("he");
    e.set_composing_text("hel");
    // The keyboard commits its correction of the word, then a space.
    e.commit_text("help");
    e.commit_text(" ");
    assert_eq!(e.focused_text().as_deref(), Some("I help "));
    assert_eq!(e.focused_caret(), Some(7));
    let log = js(&mut e, "log.filter(function (l) { return /^(composition|value=)/.test(l); }).join(' | ')");
    assert_eq!(
        log,
        "compositionstart: | compositionupdate:h | value=I h composing | compositionupdate:he | value=I he composing | \
compositionupdate:hel | value=I hel composing | compositionupdate:help | value=I help composing | compositionend:help | value=I help "
    );
}

#[test]
fn leaving_a_field_keeps_the_word_in_progress() {
    let mut e = page("<input id=a style='width:200px;height:30px'><input id=b style='width:200px;height:30px'>");
    tap(&mut e, "a");
    e.set_composing_text("hello");
    tap(&mut e, "b");
    e.set_composing_text("x");
    assert_eq!(js(&mut e, "document.getElementById('a').value + '|' + document.getElementById('b').value"), "hello|x");
    // Deleting the whole word in progress leaves nothing behind.
    e.set_composing_text("");
    assert_eq!(js(&mut e, "document.getElementById('b').value"), "");
}

#[test]
fn the_word_in_progress_is_underlined_until_it_is_committed() {
    let mut e = page("<input id=a style='width:300px;height:40px;font:20px sans-serif;border:0;padding:0;outline:none;caret-color:transparent'>");
    tap(&mut e, "a");
    let dark_rows = |e: &NirvanaEngine| -> Vec<u32> {
        let (w, h) = e.dimensions();
        let px = e.pixels();
        (0..h.min(60))
            .filter(|&y| (0..w.min(300)).filter(|&x| px[((y * w + x) * 4) as usize] < 100).count() > 30)
            .collect()
    };
    e.set_composing_text("mmmm");
    e.render();
    let composing = dark_rows(&e);
    e.commit_text("mmmm");
    e.render();
    let committed = dark_rows(&e);
    // Underlined: one or more rows below the letters are dark across the word.
    let extra: Vec<u32> = composing.iter().copied().filter(|y| !committed.contains(y)).collect();
    assert!(!extra.is_empty(), "an underline row: composing {composing:?} vs committed {committed:?}");
    assert!(extra.iter().all(|y| committed.iter().all(|c| y > c)), "the underline is below the letters: {extra:?}");
}
