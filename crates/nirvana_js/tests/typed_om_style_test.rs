//! Script-level tests for CSS Typed OM style values and property maps, and for
//! `CSS.supports()`: what a page sees through `element.attributeStyleMap`,
//! `CSSStyleValue.parse()`, the transform and color value classes, and feature queries.

use nirvana_dom::DomTree;
use nirvana_js::runtime::JsRuntime;
use std::cell::RefCell;
use std::rc::Rc;

/// A runtime bound to an `<html><head></head><body><div id=d></div></body></html>` page.
fn page() -> JsRuntime {
    let dom = Rc::new(RefCell::new(DomTree::new()));
    let root = dom.borrow().root_id();
    let html = dom.borrow_mut().create_element("html");
    let head = dom.borrow_mut().create_element("head");
    let body = dom.borrow_mut().create_element("body");
    let div = dom.borrow_mut().create_element("div");
    let _ = dom.borrow_mut().set_attribute(div, "id", "d");
    let _ = dom.borrow_mut().append_child(root, html);
    let _ = dom.borrow_mut().append_child(html, head);
    let _ = dom.borrow_mut().append_child(html, body);
    let _ = dom.borrow_mut().append_child(body, div);
    let mut rt = JsRuntime::new();
    rt.bind_dom(dom).expect("bind_dom");
    rt
}

fn eval(rt: &mut JsRuntime, src: &str) -> String {
    rt.eval(&format!("(function () {{ try {{ return String((function () {{ {src} }})()); }} catch (e) {{ return 'threw ' + e.name; }} }})()"))
        .expect("script ran")
}

#[test]
fn css_supports_uses_the_property_grammar() {
    let mut rt = page();
    assert_eq!(eval(&mut rt, "return CSS.supports('display', 'grid')"), "true");
    assert_eq!(eval(&mut rt, "return CSS.supports('display', 'sideways')"), "false");
    assert_eq!(eval(&mut rt, "return CSS.supports('width', '10deg')"), "false");
    assert_eq!(eval(&mut rt, "return CSS.supports('(display: flex) and (not (color: 3px))')"), "true");
    assert_eq!(eval(&mut rt, "return CSS.supports('color: red')"), "true");
    assert_eq!(eval(&mut rt, "return CSS.supports('selector(a:hover)')"), "true");
    assert_eq!(eval(&mut rt, "return CSS.supports('selector(a:nope)')"), "false");
    assert_eq!(eval(&mut rt, "return CSS.supports()"), "threw TypeError");
}

#[test]
fn keyword_unparsed_and_variable_values() {
    let mut rt = page();
    assert_eq!(eval(&mut rt, "return new CSSKeywordValue('auto').value"), "auto");
    assert_eq!(eval(&mut rt, "return new CSSKeywordValue('')"), "threw TypeError");
    assert_eq!(
        eval(&mut rt, "return new CSSUnparsedValue(['foo', 'bar ', new CSSVariableReferenceValue('--A')]).toString()"),
        "foo/**/bar var(--A)"
    );
    assert_eq!(eval(&mut rt, "var u = new CSSUnparsedValue([]); u[0] = 'x'; return u.length + u[0]"), "1x");
    assert_eq!(eval(&mut rt, "var u = new CSSUnparsedValue([]); u[3] = 'x'"), "threw RangeError");
    assert_eq!(eval(&mut rt, "return new CSSVariableReferenceValue('nope')"), "threw TypeError");
    assert_eq!(eval(&mut rt, "return Object.prototype.toString.call(new CSSKeywordValue('a'))"), "[object CSSKeywordValue]");
}

#[test]
fn transform_values_serialize_and_make_matrices() {
    let mut rt = page();
    assert_eq!(
        eval(&mut rt, "return new CSSTransformValue([new CSSTranslate(CSS.px(1), CSS.percent(2)), new CSSRotate(CSS.deg(90)), new CSSScale(1, 2, 3)]).toString()"),
        "translate(1px, 2%) rotate(90deg) scale3d(1, 2, 3)"
    );
    assert_eq!(eval(&mut rt, "return new CSSTranslate(CSS.deg(1), CSS.px(0))"), "threw TypeError");
    assert_eq!(eval(&mut rt, "var m = new CSSTranslate(CSS.px(10), CSS.px(20)).toMatrix(); return m.e + ',' + m.f + ',' + m.is2D"), "10,20,true");
    assert_eq!(eval(&mut rt, "return new CSSTranslate(CSS.em(1), CSS.px(0)).toMatrix()"), "threw TypeError");
    assert_eq!(eval(&mut rt, "return new CSSSkew(CSS.deg(90), CSS.turn(0)).toString()"), "skew(90deg)");
    assert_eq!(eval(&mut rt, "return new CSSPerspective('none').toString()"), "perspective(none)");
}

#[test]
fn style_maps_read_and_write_the_inline_style() {
    let mut rt = page();
    let r = eval(
        &mut rt,
        "var d = document.getElementById('d'); d.attributeStyleMap.set('width', CSS.px(12));
         var w = d.attributeStyleMap.get('width');
         return d.style.width + '|' + w.constructor.name + '|' + w.value + w.unit",
    );
    assert_eq!(r, "12px|CSSUnitValue|12px");
    // A value of the wrong type, and an unknown property, are TypeErrors.
    assert_eq!(eval(&mut rt, "document.getElementById('d').attributeStyleMap.set('width', CSS.s(1))"), "threw TypeError");
    assert_eq!(eval(&mut rt, "document.getElementById('d').attributeStyleMap.set('lemon', 'ade')"), "threw TypeError");
    // Out-of-range values are kept inside calc().
    let r = eval(
        &mut rt,
        "var m = document.getElementById('d').attributeStyleMap; m.set('width', CSS.em(-2));
         return m.get('width').constructor.name",
    );
    assert_eq!(r, "CSSMathSum");
    // List-valued properties keep each item.
    let r = eval(
        &mut rt,
        "var m = document.getElementById('d').attributeStyleMap; m.set('transition-duration', CSS.s(1), '2s');
         return m.getAll('transition-duration').map(String).join(' ')",
    );
    assert_eq!(r, "1s 2s");
    assert_eq!(eval(&mut rt, "return document.getElementById('d').attributeStyleMap.get('margin-top')"), "undefined");
    let r = eval(&mut rt, "var m = document.getElementById('d').attributeStyleMap; m.clear(); return m.size");
    assert_eq!(r, "0");
}

#[test]
fn parse_reifies_by_property() {
    let mut rt = page();
    assert_eq!(eval(&mut rt, "return CSSStyleValue.parse('width', '10px').constructor.name"), "CSSUnitValue");
    assert_eq!(eval(&mut rt, "return CSSStyleValue.parse('width', 'auto').constructor.name"), "CSSKeywordValue");
    assert_eq!(eval(&mut rt, "return CSSStyleValue.parse('margin', '1px 2px').constructor.name"), "CSSStyleValue");
    assert_eq!(eval(&mut rt, "return CSSStyleValue.parse('color', 'red').constructor.name"), "CSSStyleValue");
    assert_eq!(eval(&mut rt, "return CSSStyleValue.parse('transform', 'translate(1px, 2px)')[0].constructor.name"), "CSSTranslate");
    assert_eq!(eval(&mut rt, "return CSSStyleValue.parse('width', 'calc(1px + 2em)').constructor.name"), "CSSMathSum");
    assert_eq!(eval(&mut rt, "return CSSStyleValue.parse('width', '10deg')"), "threw TypeError");
    assert_eq!(eval(&mut rt, "return CSSStyleValue.parseAll('transition-duration', '1s, 2s').length"), "2");
}

#[test]
fn color_values() {
    let mut rt = page();
    assert_eq!(eval(&mut rt, "var c = CSSColorValue.parse('blue'); return c.constructor.name + ' ' + c.b.value"), "CSSRGB 255");
    assert_eq!(eval(&mut rt, "var c = CSSColorValue.parse('hsl(195, 100%, 50%)'); return c.h.unit + ' ' + c.s.value"), "deg 100");
    assert_eq!(eval(&mut rt, "return CSSColorValue.parse('Canvas').constructor.name"), "CSSKeywordValue");
    assert_eq!(eval(&mut rt, "return CSSColorValue.parse('abcdef')"), "threw SyntaxError");
    assert_eq!(eval(&mut rt, "return new CSSRGB(0.5, 0, 0).r.value"), "50");
    assert_eq!(eval(&mut rt, "return new CSSRGB(0, 0, 0, CSS.number(1))"), "threw SyntaxError");
    assert_eq!(eval(&mut rt, "return new CSSHWB(180, 0, 0)"), "threw TypeError");
}
