//! Events through shadow trees (DOM §2.9, §4.9): shadow roots have their own listeners,
//! composed events reach the host with the target retargeted, non-composed ones stop at
//! the shadow root, and slotted nodes go through their slot.

use std::cell::RefCell;
use std::rc::Rc;

use nirvana_html::parse_html;
use nirvana_js::JsRuntime;

const SETUP: &str = r#"
    var host = document.getElementById('host'), sr = host.attachShadow({ mode: 'open' });
    sr.innerHTML = '<div id="wrap"><button id="in">in</button><slot></slot></div>';
    var b = sr.getElementById('in'), r = [];
    function note(s) { r.push(s); }
"#;

fn runtime() -> (Rc<RefCell<nirvana_dom::DomTree>>, JsRuntime) {
    let dom = Rc::new(RefCell::new(parse_html(
        "<html><body><div id='outer'><div id='host'><span id='light'>light</span></div></div></body></html>",
    )));
    let mut rt = JsRuntime::with_dom(dom.clone());
    rt.eval(SETUP).unwrap();
    (dom, rt)
}

fn node(dom: &Rc<RefCell<nirvana_dom::DomTree>>, id: &str) -> nirvana_dom::NodeId {
    let d = dom.borrow();
    d.nodes().find(|&n| d.get_attribute(n, "id") == Some(id)).unwrap()
}

#[test]
fn composed_click_reaches_host_retargeted() {
    let (_dom, mut rt) = runtime();
    let out = rt
        .eval(
            r#"
            sr.addEventListener('click', function (e) { note('sr:' + e.target.id + ':' + e.eventPhase); });
            sr.addEventListener('click', function (e) { note('sr-cap:' + e.target.id); }, true);
            host.addEventListener('click', function (e) { note('host:' + e.target.id + ':' + e.eventPhase); });
            document.getElementById('outer').addEventListener('click', function (e) { note('outer:' + e.target.id + ':' + e.composedPath().length); });
            document.addEventListener('click', function (e) { note('doc:' + e.target.id); });
            b.click();
            r.join(',');
            "#,
        )
        .unwrap();
    assert_eq!(out, "sr-cap:in,sr:in:3,host:host:2,outer:host:9,doc:host");
}

#[test]
fn non_composed_event_stops_at_the_shadow_root() {
    let (_dom, mut rt) = runtime();
    let out = rt
        .eval(
            r#"
            sr.addEventListener('ping', function (e) { note('sr:' + e.target.id); });
            host.addEventListener('ping', function () { note('host'); });
            b.dispatchEvent(new Event('ping', { bubbles: true }));
            b.dispatchEvent(new CustomEvent('ping', { bubbles: true, composed: true }));
            r.join(',');
            "#,
        )
        .unwrap();
    assert_eq!(out, "sr:in,sr:in,host");
}

#[test]
fn slotted_node_goes_through_its_slot_and_keeps_its_target() {
    let (_dom, mut rt) = runtime();
    let out = rt
        .eval(
            r#"
            sr.getElementById('wrap').addEventListener('click', function (e) { note('wrap:' + e.target.id); });
            sr.querySelector('slot').addEventListener('click', function (e) { note('slot:' + e.target.id); });
            host.addEventListener('click', function (e) { note('host:' + e.target.id); });
            document.getElementById('light').click();
            r.join(',');
            "#,
        )
        .unwrap();
    assert_eq!(out, "slot:light,wrap:light,host:light");
}

#[test]
fn shadow_root_listener_options_and_removal() {
    let (_dom, mut rt) = runtime();
    let out = rt
        .eval(
            r#"
            function f() { note('f'); }
            sr.addEventListener('click', function () { note('once'); }, { once: true });
            sr.addEventListener('click', f);
            sr.addEventListener('click', f);
            b.click(); b.click();
            sr.removeEventListener('click', f);
            b.click();
            host.addEventListener('click', function (e) { e.stopPropagation(); note('host'); });
            document.addEventListener('click', function () { note('doc'); });
            b.click();
            r.join(',');
            "#,
        )
        .unwrap();
    assert_eq!(out, "once,f,f,host");
}

#[test]
fn engine_tap_on_a_shadow_button_reaches_listeners_outside() {
    let (dom, mut rt) = runtime();
    rt.eval(
        r#"
        sr.addEventListener('click', function (e) { note('sr:' + e.target.id + ':' + e.isTrusted); });
        host.addEventListener('click', function (e) { note('host:' + e.target.id); });
        document.addEventListener('click', function (e) { note('doc:' + e.target.id); e.preventDefault(); });
        host.addEventListener('change', function () { note('change-leaked'); });
        "#,
    )
    .unwrap();
    let inner = node(&dom, "in");
    let allowed = rt.dispatch_event(inner, "click").unwrap();
    assert!(!allowed, "preventDefault outside the shadow tree is seen");
    rt.dispatch_event(inner, "change").unwrap();
    assert_eq!(rt.eval("r.join(',')").unwrap(), "sr:in:true,host:host,doc:host");
}
