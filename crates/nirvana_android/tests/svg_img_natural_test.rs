//! An `<img>` of a small SVG lays out at the SVG's own size, and reports it to scripts.

use nirvana_engine::NirvanaEngine;

#[test]
fn a_16px_svg_icon_is_16px_not_48px() {
    let svg = "%3C!--%20icon%20--%3E%3Csvg%20xmlns%3D'http%3A%2F%2Fwww.w3.org%2F2000%2Fsvg'%20width%3D'16'%20height%3D'16'%3E%3Crect%20width%3D'16'%20height%3D'16'%20fill%3D'red'%2F%3E%3C%2Fsvg%3E";
    let html = format!(r#"<html><body style="margin:0"><img id="a" src="data:image/svg+xml,{svg}"></body></html>"#);
    let mut e = NirvanaEngine::new(800, 600);
    e.load_html(&html, None);
    e.render();
    let v = e
        .evaluate_js("var i=document.getElementById('a'); var r=i.getBoundingClientRect(); r.width+'x'+r.height+' n='+i.naturalWidth+'x'+i.naturalHeight")
        .expect("script runs");
    assert_eq!(v.trim_matches('"'), "16x16 n=16x16");
}
