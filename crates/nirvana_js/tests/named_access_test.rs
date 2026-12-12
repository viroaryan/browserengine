//! Named access on Window: `<div id="menu">` is reachable as the global `menu`.

use std::cell::RefCell;
use std::rc::Rc;

use nirvana_html::parse_html;
use nirvana_js::runtime::JsRuntime;

fn runtime_with(html: &str) -> JsRuntime {
    let mut rt = JsRuntime::new();
    rt.set_url("https://example.com/");
    rt.bind_dom(Rc::new(RefCell::new(parse_html(html)))).unwrap();
    rt
}

fn eval(rt: &mut JsRuntime, code: &str) -> String {
    rt.eval(code).unwrap_or_else(|e| panic!("eval failed: {e}\ncode: {code}"))
}

#[test]
fn element_ids_are_globals() {
    let mut rt = runtime_with("<html><body><div id=menu>m</div><p id=intro></p></body></html>");
    assert_eq!(eval(&mut rt, "menu === document.getElementById('menu')"), "true");
    assert_eq!(eval(&mut rt, "intro.tagName + ',' + ('intro' in window) + ',' + window.intro.id"), "P,true,intro");
    assert_eq!(eval(&mut rt, "typeof nothing_here"), "undefined");
    assert_eq!(eval(&mut rt, "try { nothing_here; 'no' } catch (e) { e.name }"), "ReferenceError");
    // Not enumerable, like browsers ([LegacyUnenumerableNamedProperties]).
    assert_eq!(eval(&mut rt, "Object.keys(window).indexOf('menu')"), "-1");
}

#[test]
fn page_globals_shadow_named_elements() {
    let mut rt = runtime_with("<html><body><div id=alert></div><div id=thing></div><div id=x></div></body></html>");
    // Built-in globals win over an element with the same id.
    assert_eq!(eval(&mut rt, "typeof alert"), "function");
    assert_eq!(eval(&mut rt, "var thing = 5; thing"), "5");
    assert_eq!(eval(&mut rt, "x = 7; x + ',' + document.getElementById('x').tagName"), "7,DIV");
}

#[test]
fn names_follow_dom_changes() {
    let mut rt = runtime_with("<html><body><div id=a></div></body></html>");
    eval(&mut rt, "var n = document.createElement('span'); n.id = 'later'; document.body.appendChild(n);");
    assert_eq!(eval(&mut rt, "later.tagName"), "SPAN");
    eval(&mut rt, "a.remove(); later.id = 'renamed';");
    assert_eq!(eval(&mut rt, "[typeof a, typeof later, renamed.tagName].join(',')"), "undefined,undefined,SPAN");
}

#[test]
fn name_attribute_on_forms_and_images_first_in_tree_order_wins() {
    let mut rt = runtime_with(
        "<html><body><form name=login></form><img name=logo src=x.png><div name=notme></div>\
         <p id=dup>1</p><span id=dup>2</span></body></html>",
    );
    assert_eq!(eval(&mut rt, "[login.tagName, logo.tagName, typeof notme, dup.tagName].join(',')"), "FORM,IMG,undefined,P");
}

#[test]
fn timers_see_named_elements() {
    let mut rt = runtime_with("<html><body><div id=box></div></body></html>");
    eval(&mut rt, "setTimeout(function () { box.setAttribute('data-done', '1'); }, 10);");
    rt.step_timers(20);
    assert_eq!(eval(&mut rt, "document.getElementById('box').getAttribute('data-done')"), "1");
}
