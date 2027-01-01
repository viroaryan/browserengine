//! Events the engine delivers (taps, keys) are real instances of their interfaces, as in
//! browsers: Turbo and GitHub's link handling ignore a click that is not a MouseEvent.
//! And promise jobs a timer starts get the normal microtask allowance.

use std::cell::RefCell;
use std::rc::Rc;

use nirvana_html::parse_html;
use nirvana_js::JsRuntime;

fn setup() -> (Rc<RefCell<nirvana_dom::DomTree>>, JsRuntime, nirvana_dom::NodeId) {
    let dom = Rc::new(RefCell::new(parse_html(
        "<html><body><div id='wrap'><a id='link' href='/next'>next</a></div></body></html>",
    )));
    let link = {
        let d = dom.borrow();
        d.nodes().find(|&n| d.get_attribute(n, "id") == Some("link")).unwrap()
    };
    let rt = JsRuntime::with_dom(dom.clone());
    (dom, rt, link)
}

#[test]
fn engine_click_is_a_pointer_event() {
    let (_dom, mut rt, link) = setup();
    rt.eval(
        r#"
        globalThis.seen = null;
        document.addEventListener('click', function (e) {
          seen = [e instanceof PointerEvent, e instanceof MouseEvent, e instanceof UIEvent, e instanceof Event,
                  e.constructor.name, e.which, e.button, e.isTrusted, e.view === window, e.getModifierState('Shift'),
                  e.composedPath().map(function (n) { return n === window ? 'window' : n === document ? 'document' : n.nodeName; }).join('>'),
                  e.defaultPrevented].join(',');
          e.preventDefault();
        });
        "#,
    )
    .unwrap();
    let allowed = rt.dispatch_pointer_event(link, "click", (10.0, 10.0), (10.0, 10.0)).unwrap();
    assert!(!allowed, "preventDefault from the document listener is seen");
    assert_eq!(
        rt.eval("seen").unwrap(),
        "true,true,true,true,PointerEvent,1,0,true,true,false,A>DIV>BODY>HTML>document>window,false"
    );
}

#[test]
fn engine_key_and_focus_events_have_their_interfaces() {
    let (_dom, mut rt, link) = setup();
    rt.eval(
        r#"
        globalThis.kinds = [];
        ['keydown', 'focus', 'input', 'change', 'mousedown'].forEach(function (t) {
          document.getElementById('link').addEventListener(t, function (e) { kinds.push(t + ':' + e.constructor.name); });
        });
        "#,
    )
    .unwrap();
    for t in ["keydown", "focus", "input", "change", "mousedown"] {
        rt.dispatch_event(link, t).unwrap();
    }
    assert_eq!(
        rt.eval("kinds.join(',')").unwrap(),
        "keydown:KeyboardEvent,focus:FocusEvent,input:InputEvent,change:Event,mousedown:MouseEvent"
    );
}

#[test]
fn promise_jobs_started_by_a_timer_are_not_cut_short() {
    let (_dom, mut rt, _link) = setup();
    rt.eval(
        r#"
        globalThis.finished = 0;
        setTimeout(function () {
          Promise.resolve().then(function () {
            var t = Date.now();
            while (Date.now() - t < 1500) {}
            finished = 1;
          });
        }, 0);
        "#,
    )
    .unwrap();
    for _ in 0..5 {
        rt.step_timers(16);
    }
    assert_eq!(rt.eval("finished").unwrap(), "1");
}
