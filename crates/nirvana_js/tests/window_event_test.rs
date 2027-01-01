//! `window.event` is the event being dispatched, for old scripts and inline handlers that
//! read it (`onclick="go(event)"` aside, many call `window.event.preventDefault()`), and
//! reads as `undefined` outside a dispatch, as in browsers.
use std::cell::RefCell;
use std::rc::Rc;

use nirvana_html::parse_html;
use nirvana_js::JsRuntime;

#[test]
fn window_event_during_script_and_tap_dispatch() {
    let dom = Rc::new(RefCell::new(parse_html("<html><body><button id='b'>b</button></body></html>")));
    let b = {
        let d = dom.borrow();
        d.nodes().find(|&n| d.get_attribute(n, "id") == Some("b")).unwrap()
    };
    let mut rt = JsRuntime::with_dom(dom);
    let out = rt
        .eval(
            r#"
            var r = [typeof event, 'event' in window];
            var btn = document.getElementById('b');
            btn.addEventListener('click', function (e) {
              r.push(window.event === e, event.type);
              // A dispatch inside a dispatch sees its own event, then the outer one again.
              if (!window.inner) { window.inner = 1; btn.dispatchEvent(new Event('focus')); r.push(window.event === e); }
            });
            btn.addEventListener('focus', function (e) { r.push('inner:' + (window.event === e)); });
            btn.click();
            r.push(typeof window.event);
            r.join(',')
            "#,
        )
        .unwrap();
    assert_eq!(out, "undefined,true,true,click,inner:true,true,undefined");
    rt.eval("r = []; window.inner = 1;").unwrap();
    rt.dispatch_event(b, "click").unwrap();
    assert_eq!(rt.eval("r.join(',') + ',' + typeof window.event").unwrap(), "true,click,undefined");
}
