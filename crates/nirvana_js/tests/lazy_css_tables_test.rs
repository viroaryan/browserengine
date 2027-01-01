//! Two CSS tables are built when a page first needs them rather than for every page:
//! the ~1,200 `CSSStyleDeclaration` property accessors (made with the first declaration:
//! a stylesheet rule's `style` or `getComputedStyle`) and the set of CSS property names
//! behind `'opacity' in el.style`. Both must work as before once used.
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
fn css_tables_work_when_first_used() {
    let out = eval(
        "<html><head><style>p { color: red; margin-top: 4px }</style></head><body><p id=p>x</p></body></html>",
        r#"
        var r = [];
        var el = document.getElementById('p');
        r.push('opacity' in el.style, 'webkitTransform' in el.style, 'WebkitTransform' in el.style,
               'backgroundColor' in el.style, 'fooBar' in el.style);
        var rule = document.styleSheets[0].cssRules[0];
        r.push(rule.style.color, rule.style.marginTop, 'backgroundColor' in CSSStyleDeclaration.prototype);
        rule.style.backgroundColor = 'blue';
        r.push(rule.style.getPropertyValue('background-color'));
        var cs = getComputedStyle(el);
        r.push(typeof cs.color, typeof cs.marginTop);
        r.join(',')
        "#,
    );
    assert_eq!(out, "true,true,true,true,false,red,4px,true,blue,string,string");
}

#[test]
fn computed_style_alone_defines_the_accessors() {
    let out = eval(
        "<html><body><div id=d style='width: 10px'></div></body></html>",
        "var cs = getComputedStyle(document.getElementById('d')); [typeof Object.getOwnPropertyDescriptor(CSSStyleDeclaration.prototype, 'width').get, cs.width].join(',')",
    );
    assert_eq!(out, "function,10px");
}

/// The native node methods live on `Node.prototype` only: the element prototypes' own
/// copies are removed (in one pass over each prototype), and a subclass override that
/// asks to stay (`HTMLMediaElement`'s `src`) stays.
#[test]
fn native_node_methods_sit_on_node_prototype() {
    let out = eval(
        "<html><body><div id=d></div><video id=v></video></body></html>",
        r#"
        var r = [];
        r.push(Object.prototype.hasOwnProperty.call(Node.prototype, 'appendChild'),
               Object.prototype.hasOwnProperty.call(HTMLDivElement.prototype, 'appendChild'),
               Object.prototype.hasOwnProperty.call(Element.prototype, 'appendChild'),
               typeof Object.getOwnPropertyDescriptor(Node.prototype, 'nodeValue').get,
               typeof Object.getOwnPropertyDescriptor(CharacterData.prototype, 'data').get);
        var d = document.getElementById('d');
        d.appendChild(document.createTextNode('hi'));
        r.push(d.textContent, d.firstChild.nodeValue, String(d.nodeValue));
        r.join(',')
        "#,
    );
    assert_eq!(out, "true,false,false,function,function,hi,hi,null");
}
