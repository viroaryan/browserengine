use std::cell::RefCell;
use std::rc::Rc;

use nirvana_html::parse_html;
use nirvana_js::JsRuntime;

#[test]
fn wrapper_identity_preserves_framework_expandos_across_events() {
    let dom = Rc::new(RefCell::new(parse_html(
        "<html><body><div id='root'><button id='btn'><span>Tap</span></button></div></body></html>",
    )));
    let btn_id = {
        let d = dom.borrow();
        d.nodes()
            .find(|&n| d.get_attribute(n, "id") == Some("btn"))
            .unwrap()
    };

    let mut rt = JsRuntime::with_dom(dom);
    let same = rt
        .eval(
            r#"
            var a = document.getElementById('btn');
            var b = document.querySelector('#btn');
            a.__reactFiber$test = { name: 'AdminBtn' };
            globalThis.seenFiber = null;
            document.getElementById('root').addEventListener('click', function(e) {
                globalThis.seenFiber = e.target.__reactFiber$test ? e.target.__reactFiber$test.name : 'MISSING';
            });
            a === b;
            "#,
        )
        .unwrap();
    assert_eq!(same, "true");

    rt.dispatch_event(btn_id, "click").unwrap();
    assert_eq!(rt.eval("globalThis.seenFiber").unwrap(), "AdminBtn");
}

#[test]
fn three_phase_capture_target_bubble_and_remove_once() {
    let dom = Rc::new(RefCell::new(parse_html(
        "<html><body><div id='outer'><button id='btn'>Go</button></div></body></html>",
    )));
    let btn_id = {
        let d = dom.borrow();
        d.nodes()
            .find(|&n| d.get_attribute(n, "id") == Some("btn"))
            .unwrap()
    };

    let mut rt = JsRuntime::with_dom(dom);
    rt.eval(
        r#"
        globalThis.trace = [];
        window.addEventListener('click', function() { trace.push('win-cap'); }, true);
        document.addEventListener('click', function() { trace.push('doc-cap'); }, true);
        var outer = document.getElementById('outer');
        outer.addEventListener('click', function() { trace.push('outer-cap'); }, true);
        var btn = document.getElementById('btn');
        var removedFn = function() { trace.push('SHOULD-NOT-RUN'); };
        btn.addEventListener('click', removedFn);
        btn.removeEventListener('click', removedFn);
        btn.addEventListener('click', function() { trace.push('btn-once'); }, { once: true });
        outer.addEventListener('click', function() { trace.push('outer-bub'); }, false);
        document.addEventListener('click', function() { trace.push('doc-bub'); }, false);
        window.addEventListener('click', function() { trace.push('win-bub'); }, false);
        "#,
    )
    .unwrap();

    rt.dispatch_event(btn_id, "click").unwrap();
    assert_eq!(
        rt.eval("trace.join(',')").unwrap(),
        "win-cap,doc-cap,outer-cap,btn-once,outer-bub,doc-bub,win-bub"
    );

    // Second click must NOT fire `btn-once` again
    rt.eval("trace = []").unwrap();
    rt.dispatch_event(btn_id, "click").unwrap();
    assert_eq!(
        rt.eval("trace.join(',')").unwrap(),
        "win-cap,doc-cap,outer-cap,outer-bub,doc-bub,win-bub"
    );
}

#[test]
fn inline_onclick_bubbles_from_child_svg_and_flushes_microtasks() {
    let dom = Rc::new(RefCell::new(parse_html(
        r#"<html><body><button id="b" onclick="Promise.resolve().then(function(){ document.getElementById('out').textContent = 'CLICKED'; });"><span id="icon">X</span></button><div id="out">init</div></body></html>"#,
    )));
    let icon_id = {
        let d = dom.borrow();
        d.nodes()
            .find(|&n| d.get_attribute(n, "id") == Some("icon"))
            .unwrap()
    };

    let mut rt = JsRuntime::with_dom(dom);
    rt.dispatch_event(icon_id, "click").unwrap();
    assert_eq!(
        rt.eval("document.getElementById('out').textContent").unwrap(),
        "CLICKED"
    );
}

#[test]
fn document_ready_insert_before_url_and_dataset() {
    let dom = Rc::new(RefCell::new(parse_html(
        "<html><body><ul id='list'><li id='second' data-item-key='k2'>Two</li></ul></body></html>",
    )));
    let mut rt = JsRuntime::with_dom(dom);
    rt.set_url("https://www.arivna.com/");
    rt.eval(
        r#"
        globalThis.events = [];
        document.addEventListener('DOMContentLoaded', function() {
            events.push('dcl:' + document.readyState);
            var first = document.createElement('li');
            first.id = 'first';
            first.textContent = 'One';
            var list = document.getElementById('list');
            var second = document.getElementById('second');
            list.insertBefore(first, second);
        });
        window.addEventListener('load', function() {
            events.push('load:' + document.readyState);
        });
        "#,
    )
    .unwrap();

    rt.dispatch_document_ready(None);
    assert_eq!(
        rt.eval("events.join(',')").unwrap(),
        "dcl:interactive,load:complete"
    );
    assert_eq!(
        rt.eval("document.getElementById('list').firstChild.id").unwrap(),
        "first"
    );
    assert_eq!(
        rt.eval("document.getElementById('second').dataset.itemKey").unwrap(),
        "k2"
    );
    assert_eq!(
        rt.eval("new URL('/admin?x=1', 'https://www.arivna.com/').pathname").unwrap(),
        "/admin"
    );
}

#[test]
fn window_onload_and_document_onreadystatechange_property_handlers_fire() {
    let dom = Rc::new(RefCell::new(parse_html("<html><body>ok</body></html>")));
    let mut rt = JsRuntime::with_dom(dom);
    rt.eval(
        r#"
        globalThis.readyLog = [];
        document.onreadystatechange = function() {
            readyLog.push('rsc:' + document.readyState);
        };
        window.onload = function(ev) {
            readyLog.push('win:' + ev.type + ':' + document.readyState);
        };
        "#,
    )
    .unwrap();

    rt.dispatch_document_ready(None);
    assert_eq!(
        rt.eval("readyLog.join(',')").unwrap(),
        "rsc:interactive,rsc:complete,win:load:complete"
    );
}
