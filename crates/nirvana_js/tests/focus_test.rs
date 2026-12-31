//! `focus()` / `blur()` and `document.activeElement`. All three were fakes: focus and blur
//! did nothing and activeElement was always `<body>`.

use std::cell::RefCell;
use std::rc::Rc;

use nirvana_html::parse_html;
use nirvana_js::runtime::JsRuntime;

fn run(body: &str, code: &str) -> String {
    let mut rt = JsRuntime::new();
    rt.set_url("https://example.com/");
    rt.bind_dom(Rc::new(RefCell::new(parse_html(&format!("<html><body>{body}</body></html>")))))
        .unwrap();
    rt.eval(code).unwrap_or_else(|e| panic!("eval failed: {e}\ncode: {code}"))
}

#[test]
fn focus_moves_active_element_and_fires_events_in_order() {
    let out = run(
        "<input id=a><input id=b>",
        "var a = document.getElementById('a'), b = document.getElementById('b'), log = [];
         ['focus','blur','focusin','focusout'].forEach(function (t) {
           a.addEventListener(t, function (e) { log.push('a:' + t + (e.relatedTarget ? '>' + e.relatedTarget.id : '')); });
           b.addEventListener(t, function () { log.push('b:' + t); });
         });
         var r = [document.activeElement === document.body];
         a.focus(); r.push(document.activeElement === a, a.matches(':focus'));
         b.focus(); r.push(document.activeElement === b);
         b.blur(); r.push(document.activeElement === document.body);
         r.join() + '|' + log.join(',')",
    );
    assert_eq!(out, "true,true,true,true,true|a:focus,a:focusin,a:blur>b,a:focusout>b,b:focus,b:focusin,b:blur,b:focusout");
}

#[test]
fn only_focusable_elements_take_focus() {
    let out = run(
        "<div id=d></div><div id=t tabindex=-1></div><input id=x disabled><input id=h type=hidden><a id=l href=#>l</a><span id=e contenteditable></span>",
        "['d','t','x','h','l','e'].map(function (id) {
           var el = document.getElementById(id); el.focus(); return id + ':' + (document.activeElement === el);
         }).join(' ')",
    );
    assert_eq!(out, "d:false t:true x:false h:false l:true e:true");
}

#[test]
fn bubbling_focusin_reaches_ancestors_and_blur_of_other_is_ignored() {
    let out = run(
        "<form id=f><input id=a></form><input id=b>",
        "var n = 0; document.getElementById('f').addEventListener('focusin', function () { n++; });
         var a = document.getElementById('a'), b = document.getElementById('b');
         a.focus(); b.blur(); [n, document.activeElement === a].join()",
    );
    assert_eq!(out, "1,true");
}
