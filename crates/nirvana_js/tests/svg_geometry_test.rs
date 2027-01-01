//! SVG DOM geometry worked out from attributes: getBBox, getCTM / getScreenCTM,
//! getTotalLength / getPointAtLength, createSVG* factories, viewBox, animated lengths and
//! the SVG element interfaces. Leaflet needs `createSVGRect` to draw vector layers.
//! Expected values are Chrome's for the same markup.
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

const SVG: &str = r#"<html><body><svg id="s" width="200" height="100" viewBox="0 0 400 200"><g id="g" transform="translate(10,20)"><rect id="r" x="5" y="5" width="20" height="10"/><circle id="c" cx="50" cy="50" r="10"/><path id="p" d="M0 0 L30 40 h10 v-5 Z"/><path id="q" d="M0,0 C 0,50 100,50 100,0"/><rect id="rr" x="0" y="0" width="40" height="20" rx="5" transform="rotate(90)"/></g><line id="l" x1="0" y1="0" x2="30" y2="40"/><polygon id="pg" points="0,0 10,0 5,8"/><path id="a" d="M10 10 a 10 10 0 0 0 20 0"/></svg></body></html>"#;

#[test]
fn bounding_boxes_lengths_and_interfaces() {
    let out = eval(
        SVG,
        r#"
        function b(id) { var x = document.getElementById(id).getBBox(); return [x.x, x.y, x.width, x.height].map(function (v) { return Math.round(v * 10) / 10; }).join(' '); }
        var s = document.getElementById('s'), r = [];
        r.push(typeof s.createSVGRect, typeof s.createSVGPoint().matrixTransform, document.getElementById('p') instanceof SVGPathElement,
               document.getElementById('r') instanceof SVGGeometryElement, document.getElementById('g') instanceof SVGGElement, s instanceof SVGGraphicsElement);
        r.push(b('r'), b('c'), b('p'), b('q'), b('g'), b('s'), b('pg'), b('a'));
        r.push(document.getElementById('l').getTotalLength(), Math.round(document.getElementById('q').getTotalLength()), Math.round(document.getElementById('c').getTotalLength() * 10) / 10);
        var pt = document.getElementById('l').getPointAtLength(25); r.push(pt.x + ',' + pt.y);
        var m = document.getElementById('r').getCTM(); r.push([m.a, m.e, m.f].join(','));
        r.push(s.viewBox.baseVal.width, document.getElementById('r').width.baseVal.value, document.getElementById('c').r.baseVal.value);
        r.push(document.getElementById('r').ownerSVGElement === s, document.getElementById('pg').isPointInFill(new DOMPoint(5, 2)));
        r.join(' | ')
        "#,
    );
    assert_eq!(
        out,
        "function | function | true | true | true | true | 5 5 20 10 | 40 40 20 20 | 0 0 40 40 | 0 0 100 37.5 | -20 0 120 60 | -10 0 120 80 | 0 0 10 8 | 10 10 20 10 | 50 | 139 | 62.8 | 15,20 | 0.5,5,10 | 400 | 20 | 10 | true | true"
    );
}

#[test]
fn transform_list_consolidates() {
    let out = eval(
        SVG,
        r#"
        var g = document.getElementById('g'), list = g.transform.baseVal;
        var n = list.numberOfItems, m = list.consolidate().matrix;
        [n, m.e, m.f].join(',')
        "#,
    );
    assert_eq!(out, "1,10,20");
}
