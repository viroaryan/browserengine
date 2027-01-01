//! A parsed `<template>`'s children are its contents (HTML §4.12.3): scripts see them in
//! `template.content` only, never as the template's own children, even before anything
//! reads `.content`. Alpine's x-for walked into them and set up the inner elements as
//! live ones ("t is not defined" errors).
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
fn template_children_are_in_content_only() {
    let out = eval(
        "<html><body><ul id=u><template id=t><li class=x>a</li><li class=x>b</li></template></ul></body></html>",
        r#"
        var r = [];
        // Walk the way Alpine does, before anything reads `.content`.
        var seen = [];
        (function walk(el) { seen.push(el.nodeName); for (var n = el.firstElementChild; n; n = n.nextElementSibling) walk(n); })(document.getElementById('u'));
        var t = document.getElementById('t');
        r.push(seen.join('>'), t.childNodes.length, t.children.length, t.firstChild === null, t.hasChildNodes());
        r.push(t.content.childNodes.length, t.content.querySelectorAll('.x').length, document.querySelectorAll('.x').length);
        var clone = document.importNode(t.content, true);
        r.push(clone.firstElementChild.textContent, t.content.childNodes.length);
        var t2 = t.cloneNode(true);
        r.push(t2.content.childNodes.length, t2.childNodes.length);
        t.innerHTML = '<p>z</p>';
        r.push(t.content.firstChild.nodeName, t.childNodes.length, t.innerHTML);
        r.join(',')
        "#,
    );
    assert_eq!(out, "UL>TEMPLATE,0,0,true,false,2,2,0,a,2,2,0,P,0,<p>z</p>");
}
