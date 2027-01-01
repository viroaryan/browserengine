//! Event types are case-sensitive (DOM §2.7): a "Click" listener is not a "click" listener.
//! Document carries the GlobalEventHandlers (`document.onclick`), which libraries probe
//! with `"on" + type in node` before choosing how to listen (Preact does).
use std::cell::RefCell;
use std::rc::Rc;

use nirvana_html::parse_html;
use nirvana_js::runtime::JsRuntime;

fn eval(html: &str, code: &str) -> String {
    let mut rt = JsRuntime::new();
    rt.set_url("https://example.com/");
    rt.bind_dom(Rc::new(RefCell::new(parse_html(html)))).unwrap();
    rt.eval(code).unwrap_or_else(|e| panic!("eval failed: {e}"))
}

#[test]
fn event_types_match_case_sensitively() {
    let out = eval(
        "<html><body><button id=b>b</button></body></html>",
        r#"
        var b = document.getElementById('b'), r = [];
        b.addEventListener('Click', function () { r.push('Click'); });
        b.addEventListener('click', function () { r.push('click'); });
        b.click();
        b.dispatchEvent(new Event('Click'));
        b.removeEventListener('CLICK', function () {});
        b.dispatchEvent(new Event('click'));
        r.join(',')
        "#,
    );
    assert_eq!(out, "click,Click,click");
}

#[test]
fn document_has_event_handler_properties() {
    let out = eval(
        "<html><body><button id=b onclick=\"window.n = (window.n || 0) + 1\">b</button></body></html>",
        r#"
        var b = document.getElementById('b'), r = [];
        r.push('onclick' in document, document.onclick === null, 'onkeydown' in document, 'onclick' in b);
        var hits = 0;
        document.onclick = function (e) { hits++; };
        b.click();
        r.push(window.n, hits, typeof document.onclick);
        document.onclick = 5;
        r.push(document.onclick === null);
        r.join(',')
        "#,
    );
    assert_eq!(out, "true,true,true,true,1,1,function,true");
}
