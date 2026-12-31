//! Tapping a date, time or colour input asks the app for its picker. Before, such a tap
//! opened the text keyboard and nothing else, so a page's date or colour fields could
//! not be filled on the phone. The pick comes back as a string, is checked against the
//! input type's format and fires `input` then `change`.

use nirvana_engine::engine::NirvanaEngine;

const PAGE: &str = r##"<!DOCTYPE html><html><head><style>
html, body { margin: 0; } input, button { display: block; width: 200px; height: 40px; margin: 0; border: 0; padding: 0; }
</style></head><body>
<input id=d type=date value="2026-12-31" min="2026-01-01" max="2027-12-31">
<input id=c type=color value="#FF0000">
<input id=ro type=time readonly>
<button id=b>pick</button>
<input id=t type=time style="display:none">
<script>
var log = [];
['d', 'c', 't'].forEach(function (id) {
  var e = document.getElementById(id);
  e.addEventListener('input', function () { log.push('input:' + id + '=' + e.value); });
  e.addEventListener('change', function () { log.push('change:' + id + '=' + e.value); });
});
document.getElementById('b').addEventListener('click', function () {
  document.getElementById('t').showPicker();
});
</script></body></html>"##;

fn js(engine: &mut NirvanaEngine, code: &str) -> String {
    engine.evaluate_js(code).unwrap().trim_matches('"').to_string()
}

#[test]
fn tapping_date_and_colour_inputs_opens_their_pickers() {
    let mut engine = NirvanaEngine::new(400, 300);
    engine.load_html(PAGE, None);
    engine.render();
    assert!(engine.take_value_picker().is_none(), "no picker before a tap");

    engine.handle_click(50.0, 20.0);
    assert_eq!(
        engine.take_value_picker().as_deref(),
        Some(r#"{"type":"date","value":"2026-12-31","min":"2026-01-01","max":"2027-12-31","step":""}"#)
    );
    assert!(engine.take_value_picker().is_none(), "one picker per tap");
    assert!(!engine.choose_picker_value("31/12/2026"), "a value in the wrong format is ignored");
    assert_eq!(js(&mut engine, "log.join()"), "");

    engine.handle_click(50.0, 20.0);
    engine.take_value_picker().unwrap();
    assert!(engine.choose_picker_value("2027-02-14"));
    assert_eq!(js(&mut engine, "log.join() + '|' + d.valueAsDate.toISOString().slice(0,10)"), "input:d=2027-02-14,change:d=2027-02-14|2027-02-14");
    assert!(!engine.choose_picker_value("2027-03-01"), "the answer only counts once");

    engine.handle_click(50.0, 60.0);
    let json = engine.take_value_picker().unwrap();
    assert!(json.starts_with(r##"{"type":"color","value":"#ff0000""##), "{json}");
    assert!(engine.choose_picker_value("#00AAff"));
    assert_eq!(js(&mut engine, "c.value"), "#00aaff");
}

#[test]
fn values_are_sanitized_and_numbers_and_steps_work() {
    let mut engine = NirvanaEngine::new(400, 300);
    engine.load_html(r##"<!DOCTYPE html><body>
<input id=n type=number value=" 12 "><input id=r type=range min=0 max=10 step=2 value=7>
<input id=dt type=date value="2026-02-30"><input id=w type=week value="1970-W01">
<input id=m type=month value="2026-03"><input id=tm type=time value="09:30:00">
<input id=s type=number min=1 max=10 step=3 value=4>
<form id=f action="/x"><input name=c type=color value="#ABCDEF"><input name=d type=date value="nope"></form>
</body>"##, None);
    let v = |e: &mut NirvanaEngine, c: &str| js(e, c);
    assert_eq!(v(&mut engine, "n.value + '|' + n.valueAsNumber"), "12|12", "a number is trimmed");
    assert_eq!(v(&mut engine, "r.value"), "8", "a range is clamped to a step");
    assert_eq!(v(&mut engine, "dt.value + '|' + dt.valueAsDate"), "|null", "an impossible date is empty");
    assert_eq!(v(&mut engine, "w.valueAsNumber"), "-259200000", "1970-W01 starts on Monday 1969-12-29");
    assert_eq!(v(&mut engine, "m.valueAsNumber + '|' + m.valueAsDate.toISOString()"), "674|2026-03-01T00:00:00.000Z");
    assert_eq!(v(&mut engine, "tm.value + '|' + tm.valueAsNumber"), "09:30|34200000");
    assert_eq!(v(&mut engine, "n.value = 'abc'; n.value + '|' + isNaN(n.valueAsNumber)"), "|true");
    assert_eq!(v(&mut engine, "dt.valueAsDate = new Date(Date.UTC(2027, 0, 5)); dt.value"), "2027-01-05");
    assert_eq!(v(&mut engine, "dt.valueAsNumber = 0; dt.value"), "1970-01-01");
    assert_eq!(v(&mut engine, "s.stepUp(); s.value"), "7");
    assert_eq!(v(&mut engine, "s.stepUp(5); s.value"), "10", "stepUp stops at max");
    assert_eq!(v(&mut engine, "s.stepDown(2); s.value"), "4");
    assert_eq!(v(&mut engine, "dt.stepUp(3); dt.value"), "1970-01-04");
    assert_eq!(v(&mut engine, "try { f.elements.c.valueAsNumber = 1; 'no' } catch (e) { e.name }"), "InvalidStateError");
    assert_eq!(v(&mut engine, "try { f.elements.c.stepUp(); 'no' } catch (e) { e.name }"), "InvalidStateError");
    assert_eq!(v(&mut engine, "typeof f.c + typeof f.elements.c"), "objectobject", "form named access");
    assert_eq!(v(&mut engine, "new URLSearchParams(new FormData(f)).toString()"), "c=%23abcdef&d=");
}

#[test]
fn readonly_cancel_and_show_picker() {
    let mut engine = NirvanaEngine::new(400, 300);
    engine.load_html(PAGE, None);
    engine.render();
    engine.handle_click(50.0, 100.0);
    assert!(engine.take_value_picker().is_none(), "a readonly input opens no picker");

    engine.handle_click(50.0, 60.0);
    engine.take_value_picker().unwrap();
    engine.cancel_value_picker();
    assert!(!engine.choose_picker_value("#000000"), "nothing to answer after cancel");
    assert_eq!(js(&mut engine, "c.value"), "#ff0000");

    // A button's script calls showPicker() on a hidden time input.
    engine.handle_click(50.0, 140.0);
    let json = engine.take_value_picker().expect("showPicker during a tap opens the picker");
    assert!(json.starts_with(r#"{"type":"time""#), "{json}");
    assert!(engine.choose_picker_value("09:30"));
    assert_eq!(js(&mut engine, "log.join()"), "input:t=09:30,change:t=09:30");
    // Without a tap, showPicker throws.
    let mut fresh = NirvanaEngine::new(400, 300);
    fresh.load_html(PAGE, None);
    assert_eq!(js(&mut fresh, "try { t.showPicker(); 'no' } catch (e) { e.name }"), "NotAllowedError");
}

#[test]
fn form_named_controls_and_url_search_params() {
    let mut engine = NirvanaEngine::new(400, 300);
    engine.load_html(r#"<!DOCTYPE html><body>
<form id=f><input name=email value=a@b.c><input type=radio name=size value=s><input type=radio name=size value=m checked>
<input name=submit value=x></form><input form=f name=outside value=o>
</body>"#, None);
    let v = |e: &mut NirvanaEngine, c: &str| js(e, c);
    assert_eq!(v(&mut engine, "f.email.value"), "a@b.c");
    assert_eq!(v(&mut engine, "f.outside.value + f.elements.length"), "o5", "form=\"f\" puts a control in the form");
    assert_eq!(v(&mut engine, "f.size.length + '|' + f.size.value"), "2|m");
    assert_eq!(v(&mut engine, "f.size.value = 's'; f.querySelector('[value=s]').checked"), "true");
    assert_eq!(v(&mut engine, "f.submit.tagName"), "INPUT", "a field named submit hides form.submit, as in browsers");
    // Added later: visible to the next script.
    assert_eq!(v(&mut engine, "var i = document.createElement('input'); i.name = 'late'; f.appendChild(i); 1"), "1");
    assert_eq!(v(&mut engine, "typeof f.late"), "object");
    assert_eq!(v(&mut engine, "f.querySelector('[name=late]').remove(); 1"), "1");
    assert_eq!(v(&mut engine, "typeof f.late"), "undefined");
    assert_eq!(v(&mut engine, "new URLSearchParams(new Map([['a', '1']])).toString()"), "a=1");
    assert_eq!(v(&mut engine, "new URLSearchParams('q=100%&x=%E2%82%AC').get('q') + new URLSearchParams('x=%E2%82%AC').get('x')"), "100%€");
    assert_eq!(v(&mut engine, "try { new URLSearchParams([['a']]); 'no' } catch (e) { e.name }"), "TypeError");
}
