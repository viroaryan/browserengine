//! Grid items stretch to fill their grid area (CSS Grid §6.2, CSS Box Alignment §6.1).
//! Before the fix a short card in a two-column product grid kept its content height, so
//! the grid's background showed under it, and buttons in a `1fr 1fr` bar shrank to their
//! labels instead of filling their halves.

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
    let author = parse_css(&format!("*{{margin:0;padding:0;box-sizing:border-box}} body{{margin:0}} {css}"));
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

const TWO_CARDS: &str = r#"<div class="g"><div id="a">one<br>two<br>three</div><div id="b">short</div></div>"#;

#[test]
fn short_card_fills_the_row() {
    let got = boxes(TWO_CARDS, ".g{display:grid;grid-template-columns:1fr 1fr;gap:4px} .g>div{padding:8px}", &["a", "b"]);
    assert!(got[0].3 > 40.0, "tall card is {}px", got[0].3);
    assert!((got[0].3 - got[1].3).abs() < 0.5, "cards {:?} and {:?} differ in height", got[0], got[1]);
    assert!((got[0].1 - got[1].1).abs() < 0.5);
}

#[test]
fn positioned_and_nested_items_stretch_too() {
    let got = boxes(
        r#"<div class="g"><div id="a">one<br>two<br>three</div><div id="b"><h4>Title</h4><span>x</span></div></div>"#,
        ".g{display:grid;grid-template-columns:1fr 1fr} .g>div{position:relative;padding:8px}",
        &["a", "b"],
    );
    assert!((got[0].3 - got[1].3).abs() < 0.5, "{:?} vs {:?}", got[0], got[1]);
}

#[test]
fn buttons_fill_their_grid_cells() {
    let got = boxes(
        r#"<div class="bar"><button id="l">Add to cart</button><button id="r">Buy now</button></div>"#,
        ".bar{display:grid;grid-template-columns:1fr 1fr} .bar button{height:52px;border:0}",
        &["l", "r"],
    );
    assert!((got[0].2 - 206.0).abs() < 0.5, "left button is {}px wide", got[0].2);
    assert!((got[1].2 - 206.0).abs() < 0.5, "right button is {}px wide", got[1].2);
    assert!((got[1].0 - 206.0).abs() < 0.5, "right button starts at {}", got[1].0);
    assert!((got[0].3 - 52.0).abs() < 0.5, "a set height is kept: {}", got[0].3);
}

#[test]
fn alignment_other_than_stretch_keeps_the_content_size() {
    for css in [
        ".g{display:grid;grid-template-columns:1fr 1fr;align-items:start}",
        ".g{display:grid;grid-template-columns:1fr 1fr} #b{align-self:center}",
        ".g{display:grid;grid-template-columns:1fr 1fr} #b{margin:auto 0}",
        ".g{display:grid;grid-template-columns:1fr 1fr} #b{height:20px}",
    ] {
        let got = boxes(TWO_CARDS, css, &["a", "b"]);
        assert!(got[1].3 < got[0].3 - 10.0, "{css}: short card became {}px (tall one {}px)", got[1].3, got[0].3);
    }
}

#[test]
fn max_height_caps_the_stretch() {
    let got = boxes(TWO_CARDS, ".g{display:grid;grid-template-columns:1fr 1fr} #b{max-height:30px}", &["a", "b"]);
    assert!((got[1].3 - 30.0).abs() < 0.5, "capped card is {}px", got[1].3);
}

#[test]
fn an_image_keeps_its_ratio_in_a_stretching_grid() {
    let got = boxes(
        r#"<div class="g"><div id="a">one<br>two<br>three<br>four<br>five<br>six<br>seven<br>eight<br>nine</div><canvas id="c" width="100" height="50"></canvas></div>"#,
        ".g{display:grid;grid-template-columns:1fr 100px}",
        &["a", "c"],
    );
    assert!((got[1].3 - 50.0).abs() < 0.5, "canvas is {}px tall in a {}px row", got[1].3, got[0].3);
}
