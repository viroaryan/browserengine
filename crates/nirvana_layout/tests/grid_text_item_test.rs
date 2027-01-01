//! Each run of text directly inside a grid container is wrapped in an anonymous grid item
//! that inherits from the container (CSS Grid §6.1). Before the fix the bare "+" of a
//! `display: grid; place-items: center` floating button was sized with default values
//! and drawn low and to the right.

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
fn bare_text_in_a_centred_grid_is_centred() {
    let dom_body = r#"<div id="g">+</div><div id="s"><span id="sp">+</span></div>"#;
    let css = "#g,#s{display:grid;place-items:center;width:56px;height:56px;font:28px/32px sans-serif}";
    let got = boxes(dom_body, css, &["g", "s", "sp"]);
    let dom = parse_html(&format!("<html><body>{dom_body}</body></html>"));
    let ua = nirvana_style::user_agent::user_agent_stylesheet();
    let author = parse_css(&format!("body{{margin:0}} {css}"));
    let styles = compute_styles(&dom, &[ua, &author]);
    let root = layout_document(&dom, &styles, Size::new(412.0, 800.0)).unwrap();
    let g = find_box(&root, by_id(&dom, "g")).unwrap();
    assert_eq!(g.children.len(), 1, "one grid item");
    let item = g.children[0].dimensions.border_box();
    let span = got[2];
    // The anonymous item sits where the span does in the same button.
    assert!((item.y() - got[0].1 - (span.1 - got[1].1)).abs() < 0.5, "text item at y {} (span at {})", item.y() - got[0].1, span.1 - got[1].1);
    assert!((item.height() - 32.0).abs() < 0.5, "text item is {}px tall (inherits the 32px line height)", item.height());
    let mid = item.y() + item.height() / 2.0;
    assert!((mid - (got[0].1 + 28.0)).abs() < 0.5, "text middle at {mid}");
}

#[test]
fn text_runs_between_elements_each_become_one_item() {
    let got = boxes(
        r#"<div id="g">first<b id="b">bold</b>second</div>"#,
        "#g{display:grid;grid-template-columns:repeat(3,100px)}",
        &["g", "b"],
    );
    // Three items: "first", <b>, "second" fill the three columns, so <b> is the second.
    assert!((got[1].0 - 100.0).abs() < 0.5, "<b> starts at x {}", got[1].0);
}

#[test]
fn text_of_a_grid_pseudo_element_is_laid_out() {
    // `li::before { content: "✓"; display: grid; place-items: center }`: the check mark
    // was never laid out, so the circle was drawn empty.
    let dom = parse_html(r#"<html><body><div id="d">Feature</div></body></html>"#);
    let ua = nirvana_style::user_agent::user_agent_stylesheet();
    let author = parse_css(r#"body{margin:0} #d::before{content:"X";display:grid;place-items:center;width:20px;height:20px;font:12px/14px sans-serif}"#);
    let styles = compute_styles(&dom, &[ua, &author]);
    let root = layout_document(&dom, &styles, Size::new(412.0, 800.0)).unwrap();
    let d = find_box(&root, by_id(&dom, "d")).unwrap();
    let mut stack = vec![d];
    let mut found = None;
    while let Some(b) = stack.pop() {
        if let Some(r) = b.text_runs.iter().find(|r| r.text.contains('X')) {
            found = Some(r.rect);
        }
        stack.extend(b.children.iter());
    }
    let r = found.expect("the pseudo-element's text has a laid-out run");
    let mid = (r.x() + r.width() / 2.0, r.y() + r.height() / 2.0);
    // Horizontally within 2px: the width estimate gives text runs 2px of slack
    // (`estimate_flex_item_natural_width`), which shifts centred text by about 1px.
    assert!((mid.0 - 10.0).abs() < 2.0 && (mid.1 - 10.0).abs() < 1.0, "X centred at {mid:?}");
}

