//! The document's own children: `document.firstElementChild` is <html> (GitHub's scroll
//! code read its classList and threw), and the doctype is the document's first child with
//! <html> as its next sibling.

use std::cell::RefCell;
use std::rc::Rc;

use nirvana_html::parse_html;
use nirvana_js::JsRuntime;

#[test]
fn document_element_children_and_doctype_links() {
    let dom = Rc::new(RefCell::new(parse_html("<!doctype html><html><head></head><body><p>x</p></body></html>")));
    let mut rt = JsRuntime::with_dom(dom);
    let out = rt
        .eval(
            r#"
            var dt = document.doctype, h = document.documentElement;
            JSON.stringify([
              document.firstElementChild === h, document.lastElementChild === h,
              document.childElementCount, document.children.length, document.children[0] === h,
              document.firstChild === dt, document.lastChild === h, document.childNodes.length,
              dt.parentNode === document, dt.nextSibling === h, dt.previousSibling, dt.isConnected,
              document.firstElementChild.classList.contains('x')
            ]);
            "#,
        )
        .unwrap();
    assert_eq!(out, "[true,true,1,1,true,true,true,2,true,true,null,true,false]");
}
