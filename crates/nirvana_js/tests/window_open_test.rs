//! `window.open` opens a new tab when the user just tapped, and is a blocked popup
//! (null) otherwise. It always returned null before, and `navigator.userActivation`
//! was always false.

use std::cell::RefCell;
use std::rc::Rc;

use nirvana_dom::NodeId;
use nirvana_html::parse_html;
use nirvana_js::JsRuntime;

fn page() -> (JsRuntime, NodeId) {
    let dom = Rc::new(RefCell::new(parse_html("<button id=b>open</button>")));
    let mut rt = JsRuntime::with_dom(dom.clone());
    rt.set_url("https://site.example/list/");
    let button = {
        let d = dom.borrow();
        d.nodes().find(|&n| d.get_attribute(n, "id") == Some("b")).expect("button")
    };
    (rt, button)
}

fn tap(rt: &mut JsRuntime, node: NodeId) {
    for ev in ["pointerdown", "pointerup", "click"] {
        let _ = rt.dispatch_pointer_event(node, ev, (5.0, 5.0), (5.0, 5.0));
    }
}

#[test]
fn a_tap_lets_the_page_open_one_new_tab() {
    let (mut rt, b) = page();
    rt.eval(
        "globalThis.__r = [];
         document.getElementById('b').addEventListener('click', function () {
           __r.push(navigator.userActivation.isActive);
           var w = window.open('item/7?x=1', '_blank');
           __r.push(w !== null && w.closed === false);
           __r.push(window.open('https://ads.example/') === null); // the tap was used up
         });",
    )
    .unwrap();
    assert_eq!(rt.eval("[window.open('https://x.example/') === null, navigator.userActivation.hasBeenActive].join()").unwrap().trim_matches('"'), "true,false");
    assert!(rt.take_new_tab_requests().is_empty(), "no popup without a tap");
    tap(&mut rt, b);
    assert_eq!(rt.eval("__r.join()").unwrap().trim_matches('"'), "true,true,true");
    assert_eq!(rt.take_new_tab_requests(), vec!["https://site.example/list/item/7?x=1".to_string()]);
    assert_eq!(rt.eval("navigator.userActivation.hasBeenActive").unwrap(), "true");
}

#[test]
fn self_targets_navigate_and_bad_urls_are_refused() {
    let (mut rt, b) = page();
    rt.eval(
        "globalThis.__r = [];
         document.getElementById('b').onclick = function () {
           __r.push(window.open('javascript:alert(1)') === null);
         };",
    )
    .unwrap();
    tap(&mut rt, b);
    assert_eq!(rt.eval("__r.join()").unwrap().trim_matches('"'), "true");
    rt.eval("document.getElementById('b').onclick = function () { __r.push(window.open('/home', '_self') === window); };").unwrap();
    tap(&mut rt, b);
    assert_eq!(rt.take_pending_navigation().as_deref(), Some("https://site.example/home"));
    assert!(rt.take_new_tab_requests().is_empty());
}
