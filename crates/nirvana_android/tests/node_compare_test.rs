//! WHATWG DOM §4.4: compareDocumentPosition, isEqualNode and the namespace lookups.

use nirvana_engine::engine::NirvanaEngine;

fn engine(body: &str) -> NirvanaEngine {
    let html = format!("<!DOCTYPE html><body>{body}</body>");
    let mut e = NirvanaEngine::new(800, 600);
    e.load_html(&html, None);
    e.render();
    e
}

fn js(e: &mut NirvanaEngine, expr: &str) -> String {
    e.evaluate_js(expr).expect("script runs")
}

#[test]
fn tree_order_and_containment_bits() {
    let mut e = engine("<div id=a><p id=p>t</p></div><div id=b></div>");
    assert_eq!(js(&mut e, "a.compareDocumentPosition(b)"), "4");
    assert_eq!(js(&mut e, "b.compareDocumentPosition(a)"), "2");
    assert_eq!(js(&mut e, "a.compareDocumentPosition(p)"), "20");
    assert_eq!(js(&mut e, "p.compareDocumentPosition(a)"), "10");
    assert_eq!(js(&mut e, "p.firstChild.compareDocumentPosition(b)"), "4");
    assert_eq!(js(&mut e, "document.compareDocumentPosition(p)"), "20");
    assert_eq!(js(&mut e, "a.compareDocumentPosition(a)"), "0");
}

#[test]
fn the_doctype_is_the_documents_first_child() {
    let mut e = engine("<div id=a></div>");
    assert_eq!(js(&mut e, "document.doctype.compareDocumentPosition(a)"), "4");
    assert_eq!(js(&mut e, "a.compareDocumentPosition(document.doctype)"), "2");
    assert_eq!(js(&mut e, "document.compareDocumentPosition(document.doctype)"), "20");
    assert_eq!(js(&mut e, "document.doctype.compareDocumentPosition(document)"), "10");
}

#[test]
fn disconnected_nodes_are_ordered_consistently() {
    let mut e = engine("<div id=a></div>");
    js(&mut e, "var x = document.createElement('x'), y = document.createElement('y')");
    let xy: u32 = js(&mut e, "x.compareDocumentPosition(y)").parse().unwrap();
    let yx: u32 = js(&mut e, "y.compareDocumentPosition(x)").parse().unwrap();
    assert_eq!(xy & 33, 33);
    assert_eq!(yx & 33, 33);
    assert_eq!((xy & 6) ^ (yx & 6), 6, "the two answers must disagree on the order");
    let ax: u32 = js(&mut e, "a.compareDocumentPosition(x)").parse().unwrap();
    assert_eq!(ax & 33, 33);
    assert_eq!(js(&mut e, "Node.DOCUMENT_POSITION_IMPLEMENTATION_SPECIFIC"), "32");
}

#[test]
fn attributes_compare_through_their_owner() {
    let mut e = engine("<div id=a title=t></div><div id=b></div>");
    assert_eq!(js(&mut e, "a.attributes[0].compareDocumentPosition(a)"), "10");
    assert_eq!(js(&mut e, "a.compareDocumentPosition(a.attributes[0])"), "20");
    assert_eq!(js(&mut e, "a.attributes[0].compareDocumentPosition(b)"), "4");
    // `id` comes before `title` in the attribute list, so `title` follows `id`.
    assert_eq!(js(&mut e, "a.attributes[0].compareDocumentPosition(a.attributes[1])"), "36");
    assert_eq!(js(&mut e, "a.attributes[1].compareDocumentPosition(a.attributes[0])"), "34");
}

#[test]
fn attr_objects_are_real_nodes_with_a_stable_identity() {
    let mut e = engine("<div id=a title=t></div><div id=b></div>");
    assert_eq!(js(&mut e, "a.attributes[1] === a.getAttributeNode('title')"), "true");
    assert_eq!(js(&mut e, "var t = a.getAttributeNode('title'); t instanceof Attr && t instanceof Node && t.nodeType"), "2");
    assert_eq!(js(&mut e, "t.value = 'u', a.getAttribute('title')"), "u");
    assert_eq!(js(&mut e, "a.removeAttributeNode(t) === t && t.ownerElement === null && t.value"), "u");
    assert_eq!(js(&mut e, "b.setAttributeNode(t), b.getAttribute('title') + '|' + (t.ownerElement === b)"), "u|true");
    assert_eq!(js(&mut e, "(function(){try{a.setAttributeNode(t);return 'no'}catch(x){return x.name}})()"), "InUseAttributeError");
    assert_eq!(js(&mut e, "var c = document.createAttribute('Data-X'); c.value = 'v'; c.name + '|' + c.value + '|' + c.ownerElement"), "data-x|v|null");
}

#[test]
fn is_equal_node_compares_structure() {
    let mut e = engine("<div id=a class=c><b>x</b><!--n--></div><div id=a class=c><b>x</b><!--n--></div><div id=a class=c><b>y</b><!--n--></div>");
    js(&mut e, "var d = document.querySelectorAll('div')");
    assert_eq!(js(&mut e, "d[0].isEqualNode(d[1])"), "true");
    assert_eq!(js(&mut e, "d[0].isEqualNode(d[2])"), "false");
    assert_eq!(js(&mut e, "d[0].isEqualNode(null)"), "false");
    assert_eq!(js(&mut e, "document.createTextNode('q').isEqualNode(document.createTextNode('q'))"), "true");
    assert_eq!(js(&mut e, "document.createComment('q').isEqualNode(document.createTextNode('q'))"), "false");
    assert_eq!(js(&mut e, "d[0].isSameNode(d[0]) && !d[0].isSameNode(d[1])"), "true");
    assert_eq!(js(&mut e, "(function(){try{d[0].isEqualNode(1);return 'no'}catch(x){return x.name}})()"), "TypeError");
}

#[test]
fn namespace_lookup_walks_up_to_the_html_namespace() {
    let mut e = engine("<div id=a><span id=s></span></div>");
    let html = "http://www.w3.org/1999/xhtml";
    assert_eq!(js(&mut e, "s.lookupNamespaceURI(null)"), html);
    assert_eq!(js(&mut e, "document.lookupNamespaceURI(null)"), html);
    assert_eq!(js(&mut e, "s.isDefaultNamespace('http://www.w3.org/1999/xhtml')"), "true");
    assert_eq!(js(&mut e, "s.isDefaultNamespace('')"), "false");
    assert_eq!(js(&mut e, "s.lookupNamespaceURI('xml')"), "http://www.w3.org/XML/1998/namespace");
    assert_eq!(js(&mut e, "String(s.lookupPrefix('http://www.w3.org/1999/xhtml'))"), "null");
    assert_eq!(js(&mut e, "s.setAttribute('xmlns:foo', 'urn:f'), s.lookupPrefix('urn:f') + '|' + s.lookupNamespaceURI('foo')"), "foo|urn:f");
    assert_eq!(js(&mut e, "String(document.doctype.lookupNamespaceURI(null))"), "null");
}

fn throws(e: &mut NirvanaEngine, body: &str) -> String {
    js(e, &format!("(function () {{ try {{ {body}; return 'no throw'; }} catch (x) {{ return x.name; }} }})()"))
}

#[test]
fn create_element_checks_the_name() {
    let mut e = engine("");
    for bad in ["''", "'1foo'", "'fo o'", "'}foo'", "'<foo'", "'foo>'", "'-foo'"] {
        assert_eq!(throws(&mut e, &format!("document.createElement({bad})")), "InvalidCharacterError", "{bad}");
    }
    for ok in ["'f<oo'", "':'", "'\\u0300foo'", "'foo:bar'", "null"] {
        assert_eq!(throws(&mut e, &format!("document.createElement({ok})")), "no throw", "{ok}");
    }
    assert_eq!(js(&mut e, "var x = document.createElement('FOO'); x.tagName + '|' + x.localName"), "FOO|foo");
}

#[test]
fn create_element_ns_keeps_namespace_prefix_and_case() {
    let mut e = engine("");
    assert_eq!(
        js(&mut e, "var r = document.createElementNS('http://www.w3.org/2000/svg', 'svg:linearGradient'); [r.namespaceURI, r.prefix, r.localName, r.tagName].join('|')"),
        "http://www.w3.org/2000/svg|svg|linearGradient|svg:linearGradient"
    );
    assert_eq!(js(&mut e, "var n = document.createElementNS(null, 'Foo'); String(n.namespaceURI) + '|' + String(n.prefix) + '|' + n.localName + '|' + n.tagName"), "null|null|Foo|Foo");
    assert_eq!(js(&mut e, "var h = document.createElementNS('http://www.w3.org/1999/xhtml', 'x:Bar'); h.tagName + '|' + h.localName"), "X:BAR|Bar");
    assert_eq!(js(&mut e, "h.cloneNode().tagName + '|' + h.cloneNode().prefix"), "X:BAR|x");
    assert_eq!(throws(&mut e, "document.createElementNS(null, 'a:b')"), "NamespaceError");
    assert_eq!(throws(&mut e, "document.createElementNS('urn:x', 'xml:b')"), "NamespaceError");
    assert_eq!(throws(&mut e, "document.createElementNS('urn:x', 'xmlns')"), "NamespaceError");
    assert_eq!(throws(&mut e, "document.createElementNS('urn:x', 'a:1b')"), "InvalidCharacterError");
    assert_eq!(js(&mut e, "document.createElementNS('http://www.w3.org/2000/svg', 'rect').tagName"), "rect");
}

#[test]
fn attribute_names_are_checked() {
    let mut e = engine("<div id=a></div>");
    assert_eq!(throws(&mut e, "a.setAttribute('a b', '1')"), "InvalidCharacterError");
    assert_eq!(throws(&mut e, "a.setAttribute('a=b', '1')"), "InvalidCharacterError");
    assert_eq!(throws(&mut e, "a.toggleAttribute('')"), "InvalidCharacterError");
    assert_eq!(throws(&mut e, "document.createAttribute('x>')"), "InvalidCharacterError");
    assert_eq!(throws(&mut e, "a.setAttribute('data-ok', '1')"), "no throw");
}

#[test]
fn create_event_accepts_only_the_listed_interfaces() {
    let mut e = engine("");
    assert_eq!(js(&mut e, "document.createEvent('HTMLEvents') instanceof Event"), "true");
    assert_eq!(js(&mut e, "document.createEvent('mouseevents') instanceof MouseEvent"), "true");
    assert_eq!(js(&mut e, "document.createEvent('CustomEvent') instanceof CustomEvent"), "true");
    assert_eq!(throws(&mut e, "document.createEvent('FooEvent')"), "NotSupportedError");
    assert_eq!(throws(&mut e, "document.createEvent('WheelEvent')"), "NotSupportedError");
    assert_eq!(throws(&mut e, "document.createEvent()"), "TypeError");
}
