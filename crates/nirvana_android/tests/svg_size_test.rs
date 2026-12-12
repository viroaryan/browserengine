//! Default size of inline `<svg>` boxes (CSS Images 3 §4.1, SVG 2 §8.2).

use nirvana_engine::NirvanaEngine;

fn size(body: &str) -> (f64, f64) {
    let html = format!(r#"<html><body style="margin:0">{body}</body></html>"#);
    let mut e = NirvanaEngine::new(800, 600);
    e.load_html(&html, None);
    e.render();
    let v = e
        .evaluate_js("var r=document.getElementById('a').getBoundingClientRect(); r.width+'x'+r.height")
        .expect("script runs");
    let v = v.trim_matches('"').to_string();
    let (w, h) = v.split_once('x').expect("WxH");
    (w.parse().unwrap(), h.parse().unwrap())
}

#[test]
fn an_svg_with_no_size_is_300_by_150() {
    assert_eq!(size(r#"<svg id="a"><rect width="10" height="10"/></svg>"#), (300.0, 150.0));
}

#[test]
fn a_missing_side_takes_the_default_size() {
    assert_eq!(size(r#"<svg id="a" height="50"><rect width="10" height="10"/></svg>"#), (300.0, 50.0));
    assert_eq!(size(r#"<svg id="a" width="100"><rect width="10" height="10"/></svg>"#), (100.0, 150.0));
    assert_eq!(size(r#"<svg id="a" width="40" height="30"></svg>"#), (40.0, 30.0));
}

#[test]
fn a_sizeless_svg_can_shrink_in_a_flex_row() {
    let (w, _) = size(r#"<div style="display:flex;width:100px;height:100px"><svg id="a" style="flex-grow:1"></svg></div>"#);
    assert!((w - 100.0).abs() < 0.5, "the svg shrinks to the 100px row, got {w}");
}
