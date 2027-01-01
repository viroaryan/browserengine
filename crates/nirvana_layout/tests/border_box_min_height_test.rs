//! `min-height` under `box-sizing: border-box` sizes the border box (CSS Sizing 3 §3.1).
//! Before the fix block and flex layout took it as the content height, so a settings row
//! with `min-height: 52px; padding: 12px` was 76px tall and a `min-height: 100vh` hero
//! with padding was taller than the screen.

use nirvana_core::geometry::Size;
use nirvana_css::parser::parse_css;
use nirvana_dom::{DomTree, NodeId, NodeType};
use nirvana_html::parse_html;
use nirvana_layout::{LayoutBox, layout_document};
use nirvana_style::compute::compute_styles;

fn by_id(dom: &DomTree, id: &str) -> NodeId {
    let mut stack = vec![dom.root_id()];
    while let Some(n) = stack.pop() {
        if dom.node_type(n) == Some(NodeType::Element) && dom.get_attribute(n, "id") == Some(id) {
            return n;
        }
        stack.extend(dom.children(n));
    }
    panic!("no element #{id}");
}

fn find_box(b: &LayoutBox, id: NodeId) -> Option<&LayoutBox> {
    if b.node_id() == Some(id) {
        return Some(b);
    }
    b.children.iter().find_map(|c| find_box(c, id))
}

/// Border boxes (x, y, width, height) of each id, laid out at a 412px phone width.
fn boxes(body: &str, css: &str, ids: &[&str]) -> Vec<(f32, f32, f32, f32)> {
    let dom = parse_html(&format!("<html><body>{body}</body></html>"));
    let ua = nirvana_style::user_agent::user_agent_stylesheet();
    let author = parse_css(&format!("body{{margin:0}} {css}"));
    let styles = compute_styles(&dom, &[ua, &author]);
    let root = layout_document(&dom, &styles, Size::new(412.0, 800.0)).unwrap();
    ids.iter()
        .map(|id| {
            let b = find_box(&root, by_id(&dom, id)).unwrap_or_else(|| panic!("no box for #{id}"));
            let bb = b.dimensions.border_box();
            (bb.x(), bb.y(), bb.width(), bb.height())
        })
        .collect()
}


#[test]
fn border_box_min_height_includes_padding_and_border() {
    let got = boxes(
        r#"<div id="b"></div><div id="f"></div><div id="c"></div>"#,
        "#b,#f,#c{min-height:52px;padding:12px 16px;border-bottom:1px solid} #b,#f{box-sizing:border-box} #f{display:flex;align-items:center}",
        &["b", "f", "c"],
    );
    assert!((got[0].3 - 52.0).abs() < 0.5, "border-box block is {}px tall", got[0].3);
    assert!((got[1].3 - 52.0).abs() < 0.5, "border-box flex row is {}px tall", got[1].3);
    assert!((got[2].3 - 77.0).abs() < 0.5, "content-box block is {}px tall", got[2].3);
}

#[test]
fn content_still_grows_a_border_box_min_height() {
    let got = boxes(
        r#"<div id="f"><span id="i"></span></div>"#,
        "#f{display:flex;box-sizing:border-box;min-height:40px;padding:10px} #i{display:block;width:10px;height:60px}",
        &["f", "i"],
    );
    assert!((got[0].3 - 80.0).abs() < 0.5, "row with a 60px item is {}px tall", got[0].3);
}

#[test]
fn full_screen_hero_with_padding_fits_the_screen() {
    let got = boxes(
        r#"<section id="h">Welcome</section>"#,
        "#h{box-sizing:border-box;min-height:800px;padding:40px 20px}",
        &["h"],
    );
    assert!((got[0].3 - 800.0).abs() < 0.5, "hero is {}px tall on an 800px screen", got[0].3);
}
