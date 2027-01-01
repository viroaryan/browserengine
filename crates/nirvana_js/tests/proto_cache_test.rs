//! Element wrappers get their prototype from a per-realm cache keyed by node type and tag
//! (after the first element of each pair); the answer must match the uncached one.
use std::cell::RefCell;
use std::rc::Rc;

use nirvana_html::parse_html;
use nirvana_js::runtime::JsRuntime;

#[test]
fn repeated_tags_keep_their_own_prototypes() {
    let mut rt = JsRuntime::new();
    rt.set_url("https://example.com/");
    rt.bind_dom(Rc::new(RefCell::new(parse_html("<html><body><svg><rect/><title>t</title></svg></body></html>")))).unwrap();
    let out = rt
        .eval(
            r#"
            var r = [];
            for (var i = 0; i < 2; i++) {
              r.push(document.createElement('div') instanceof HTMLDivElement,
                     document.createElement('a').constructor.name,
                     document.createElement('INPUT').constructor.name,
                     document.createElement('custom-thing').constructor.name,
                     document.createTextNode('x') instanceof Text,
                     document.createComment('c') instanceof Comment,
                     document.createDocumentFragment() instanceof DocumentFragment);
            }
            var rect = document.querySelector('rect'), svg = document.querySelector('svg');
            r.push(svg instanceof SVGSVGElement, rect instanceof SVGGraphicsElement, document.querySelectorAll('rect')[0] === rect);
            r.join(',')
            "#,
        )
        .unwrap();
    let once = "true,HTMLAnchorElement,HTMLInputElement,HTMLElement,true,true,true";
    assert_eq!(out, format!("{once},{once},true,true,true"));
}
