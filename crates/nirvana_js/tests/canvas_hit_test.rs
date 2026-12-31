//! `isPointInPath` / `isPointInStroke` hit tests and the real conic gradient token.
//! Both used to be fakes (always `false`, and a radial gradient standing in for conic).

use std::cell::RefCell;
use std::rc::Rc;

use nirvana_html::parse_html;
use nirvana_js::runtime::JsRuntime;

fn run(code: &str) -> String {
    let mut rt = JsRuntime::new();
    rt.set_url("https://example.com/");
    rt.bind_dom(Rc::new(RefCell::new(parse_html(
        "<html><body><canvas id=c width=200 height=200></canvas></body></html>",
    ))))
    .unwrap();
    let setup = "var x = document.getElementById('c').getContext('2d');";
    rt.eval(&format!("{setup}{code}")).unwrap_or_else(|e| panic!("eval failed: {e}\ncode: {code}"))
}

#[test]
fn point_in_rect_path_and_edges() {
    let out = run("x.beginPath(); x.rect(10, 10, 50, 30);
        [x.isPointInPath(20, 20), x.isPointInPath(5, 5), x.isPointInPath(10, 15), x.isPointInPath(61, 20)].join()");
    assert_eq!(out, "true,false,true,false");
}

#[test]
fn point_in_circle_uses_the_flattened_curve() {
    let out = run("x.beginPath(); x.arc(100, 100, 40, 0, Math.PI * 2);
        [x.isPointInPath(100, 100), x.isPointInPath(125, 125), x.isPointInPath(135, 135), x.isPointInPath(100, 139)].join()");
    assert_eq!(out, "true,true,false,true");
}

#[test]
fn fill_rules_differ_for_a_hole() {
    // Two same-direction squares: nonzero fills the inner one, evenodd leaves a hole.
    let out = run("var p = new Path2D(); p.rect(0, 0, 100, 100); p.rect(25, 25, 50, 50);
        [x.isPointInPath(p, 50, 50), x.isPointInPath(p, 50, 50, 'evenodd'), x.isPointInPath(p, 10, 10, 'evenodd')].join()");
    assert_eq!(out, "true,false,true");
}

#[test]
fn path2d_follows_the_current_transform_and_svg_strings() {
    let out = run("var p = new Path2D('M0 0 L20 0 L20 20 L0 20 Z'); x.translate(100, 100);
        [x.isPointInPath(p, 110, 110), x.isPointInPath(p, 10, 10)].join()");
    assert_eq!(out, "true,false");
}

#[test]
fn point_in_stroke_respects_line_width() {
    let out = run("x.beginPath(); x.moveTo(10, 50); x.lineTo(190, 50); x.lineWidth = 10;
        [x.isPointInStroke(100, 54), x.isPointInStroke(100, 57), x.isPointInStroke(100, 50), x.isPointInPath(100, 30)].join()");
    assert_eq!(out, "true,false,true,false");
}

#[test]
fn bad_arguments_are_false() {
    let out = run("x.rect(0, 0, 10, 10); [x.isPointInPath(NaN, 1), x.isPointInStroke(1, Infinity)].join()");
    assert_eq!(out, "false,false");
}

#[test]
fn conic_gradient_records_a_conic_token() {
    let out = run("var g = x.createConicGradient(0.5, 100, 100); g.addColorStop(0, 'red'); g.addColorStop(1, 'blue');
        x.fillStyle = g; x.fillRect(0, 0, 200, 200);
        var d = decodeURIComponent(__nirvanaCanvasFlush()); [d.indexOf('k:0.5,100,100:') > 0, d.indexOf('r:') < 0].join()");
    assert_eq!(out, "true,true");
}
