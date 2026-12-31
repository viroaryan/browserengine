//! Constraint validation, the input/textarea selection API and `form.reset()`.
//! All three were fakes: every control was always valid, selection setters did nothing
//! (start and end always read `value.length`), and `reset()` did nothing.

use std::cell::RefCell;
use std::rc::Rc;

use nirvana_html::parse_html;
use nirvana_js::runtime::JsRuntime;

fn run(body: &str, code: &str) -> String {
    let mut rt = JsRuntime::new();
    rt.set_url("https://example.com/page");
    rt.bind_dom(Rc::new(RefCell::new(parse_html(&format!("<html><body>{body}</body></html>")))))
        .unwrap();
    rt.eval(code).unwrap_or_else(|e| panic!("eval failed: {e}\ncode: {code}"))
}

#[test]
fn required_fields_are_missing_until_filled() {
    let out = run(
        r#"<form id=f><input id=a required><input id=b type=checkbox required><select id=s required><option value="">-</option><option>x</option></select></form>"#,
        "var a = document.getElementById('a'), b = document.getElementById('b'), s = document.getElementById('s');
         var r = [a.validity.valueMissing, a.validity.valid, b.validity.valueMissing, s.validity.valueMissing, a.validationMessage];
         a.value = 'hi'; b.checked = true;
         r.push(a.validity.valid, b.validity.valid, document.getElementById('f').checkValidity());
         r.join('|')",
    );
    assert_eq!(out, "true|false|true|true|Please fill out this field.|true|true|false");
}

#[test]
fn types_patterns_lengths_and_ranges() {
    let out = run(
        r#"<input id=e type=email><input id=u type=url><input id=p pattern="[0-9]{3}" title="three digits">
           <input id=n type=number min=1 max=10 step=2><input id=l minlength=3 maxlength=5>"#,
        "function v(id, val) { var el = document.getElementById(id); el.value = val; var s = el.validity;
           return ['typeMismatch','patternMismatch','tooShort','tooLong','rangeUnderflow','rangeOverflow','stepMismatch','badInput']
             .filter(function (k) { return s[k]; }).join('+') || 'ok'; }
         [v('e', 'a@b.co'), v('e', 'nope'), v('u', 'https://x.org/'), v('u', 'x y'), v('p', '123'), v('p', '12a'),
          v('n', '5'), v('n', '0'), v('n', '11'), v('n', '4'), v('l', 'ab'), v('l', 'abcdef'), v('l', 'abcd'),
          document.getElementById('p').validationMessage].join('|')",
    );
    assert_eq!(
        out,
        "ok|typeMismatch|ok|typeMismatch|ok|patternMismatch|ok|rangeUnderflow+stepMismatch|rangeOverflow|stepMismatch|tooShort|tooLong|ok|Please match the requested format: three digits"
    );
}

#[test]
fn custom_validity_and_invalid_events() {
    let out = run(
        "<form id=f><input id=a></form>",
        "var a = document.getElementById('a'), fired = 0;
         a.addEventListener('invalid', function () { fired++; });
         a.setCustomValidity('Taken');
         var r = [a.validity.customError, a.validationMessage, a.checkValidity(), fired];
         a.setCustomValidity('');
         r.push(a.checkValidity(), fired, a.validationMessage === '');
         r.join('|')",
    );
    assert_eq!(out, "true|Taken|false|1|true|1|true");
}

#[test]
fn barred_controls_do_not_validate() {
    let out = run(
        r#"<input id=h type=hidden required><input id=d disabled required><input id=r readonly required>
           <button id=b type=button></button><fieldset disabled><input id=f required></fieldset>"#,
        "['h','d','r','b','f'].map(function (id) { var el = document.getElementById(id); return el.willValidate + ':' + el.validity.valid; }).join(' ')",
    );
    assert_eq!(out, "false:true false:true false:true false:true false:true");
}

#[test]
fn request_submit_stops_on_invalid_controls_unless_novalidate() {
    let out = run(
        r#"<form id=f action="/go"><input id=a name=q required></form>
           <form id=g action="/go" novalidate><input name=q required></form>"#,
        "var f = document.getElementById('f'), g = document.getElementById('g'), subs = [];
         f.addEventListener('submit', function (e) { subs.push('f'); e.preventDefault(); });
         g.addEventListener('submit', function (e) { subs.push('g'); e.preventDefault(); });
         f.requestSubmit(); g.requestSubmit();
         document.getElementById('a').value = 'x'; f.requestSubmit();
         subs.join(',')",
    );
    assert_eq!(out, "g,f");
}

#[test]
fn selection_range_round_trips() {
    let out = run(
        "<input id=a value=hello><textarea id=t>abc</textarea><input id=n type=number>",
        "var a = document.getElementById('a'), t = document.getElementById('t'), n = document.getElementById('n');
         var r = [a.selectionStart, a.selectionEnd];
         a.setSelectionRange(1, 3, 'backward'); r.push(a.selectionStart, a.selectionEnd, a.selectionDirection);
         a.setSelectionRange(4, 2); r.push(a.selectionStart + '-' + a.selectionEnd);
         a.select(); r.push(a.selectionStart + '-' + a.selectionEnd);
         a.value = 'hi'; r.push(a.selectionStart + '-' + a.selectionEnd);
         t.setSelectionRange(0, 99); r.push(t.selectionEnd);
         var threw = false; try { n.setSelectionRange(0, 1); } catch (e) { threw = e.name; }
         r.push(String(n.selectionStart), threw);
         r.join('|')",
    );
    assert_eq!(out, "5|5|1|3|backward|2-2|0-5|2-2|3|null|InvalidStateError");
}

#[test]
fn set_range_text_replaces_and_moves_the_selection() {
    let out = run(
        "<input id=a value=abcdef>",
        "var a = document.getElementById('a'), r = [];
         a.setSelectionRange(2, 4); a.setRangeText('XY'); r.push(a.value, a.selectionStart + '-' + a.selectionEnd);
         a.setRangeText('Q', 0, 1, 'select'); r.push(a.value, a.selectionStart + '-' + a.selectionEnd);
         a.setRangeText('--', 6, 6, 'end'); r.push(a.value, a.selectionStart + '-' + a.selectionEnd);
         var e; try { a.setRangeText('z', 3, 1); } catch (x) { e = x.name; } r.push(e);
         r.join('|')",
    );
    assert_eq!(out, "abXYef|2-4|QbXYef|0-1|QbXYef--|8-8|IndexSizeError");
}

#[test]
fn reset_restores_defaults_and_can_be_cancelled() {
    let out = run(
        r#"<form id=f><input id=a value=one><input id=c type=checkbox checked><textarea id=t>base</textarea></form>"#,
        "var f = document.getElementById('f'), a = document.getElementById('a'), c = document.getElementById('c'), t = document.getElementById('t');
         a.value = 'two'; c.checked = false; t.value = 'edited';
         var stop = true; f.addEventListener('reset', function (e) { if (stop) e.preventDefault(); });
         f.reset(); var r = [a.value, c.checked, t.value];
         stop = false; f.reset(); r.push(a.value, c.checked, t.value);
         r.join('|')",
    );
    assert_eq!(out, "two|false|edited|one|true|base");
}

#[test]
fn value_and_checked_are_control_state_not_attributes() {
    let out = run(
        r#"<form><input id=a value=def><input id=c type=checkbox><input id=r1 type=radio name=g checked><input id=r2 type=radio name=g>
           <input id=h type=hidden value=x><textarea id=t>orig</textarea></form>"#,
        "var a = document.getElementById('a'), c = document.getElementById('c'), r1 = document.getElementById('r1'),
             r2 = document.getElementById('r2'), h = document.getElementById('h'), t = document.getElementById('t'), r = [];
         a.value = 'typed'; r.push(a.value, a.getAttribute('value'), a.defaultValue);
         c.checked = true; r.push(c.checked, c.hasAttribute('checked'), document.querySelectorAll(':checked').length);
         r2.checked = true; r.push(r1.checked, r2.checked, r1.hasAttribute('checked'));
         h.value = 'y'; r.push(h.getAttribute('value'));
         t.value = 'new'; r.push(t.value, t.textContent);
         a.value = 'a\\nb'; r.push(a.value);
         r.join('|')",
    );
    assert_eq!(out, "typed|def|def|true|false|2|false|true|true|y|new|orig|ab");
}
