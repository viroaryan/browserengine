//! `aspect-ratio` on a non-replaced box (CSS Sizing 4 §5.1). Before the fix a flex
//! container sized by its ratio aligned its items as if it were only as tall as its
//! content (a banner's centred or bottom-aligned title sat at the top), and with
//! `box-sizing: border-box` the ratio was taken from the content box, so a padded
//! 9:16 "Shorts" card came out 14px short.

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
fn flex_items_align_inside_the_ratio_height() {
    let got = boxes(
        r#"<div id="a"><span id="at">bottom</span></div><div id="b"><span id="bt">centred</span></div>"#,
        "#a,#b{display:flex;aspect-ratio:1/1;width:100px} #a{align-items:flex-end} #b{align-items:center;justify-content:center}",
        &["a", "at", "b", "bt"],
    );
    let (a, at, b, bt) = (got[0], got[1], got[2], got[3]);
    assert!((a.3 - 100.0).abs() < 0.5, "box is {}px tall", a.3);
    assert!((at.1 + at.3 - (a.1 + a.3)).abs() < 0.5, "bottom-aligned text ends at {}, box at {}", at.1 + at.3, a.1 + a.3);
    let mid = bt.1 + bt.3 / 2.0;
    assert!((mid - (b.1 + 50.0)).abs() < 1.0, "centred text middle at {mid}, box middle at {}", b.1 + 50.0);
}

#[test]
fn content_taller_than_the_ratio_still_grows_the_box() {
    let got = boxes(
        r#"<div id="a"><div id="t">one<br>two<br>three<br>four<br>five<br>six<br>seven<br>eight</div></div>"#,
        "#a{display:flex;align-items:flex-end;aspect-ratio:4/1;width:200px;font:16px/20px sans-serif}",
        &["a", "t"],
    );
    assert!(got[0].3 >= got[1].3 - 0.5, "box {} is shorter than its content {}", got[0].3, got[1].3);
}

#[test]
fn border_box_ratio_counts_padding_and_border() {
    let got = boxes(
        r#"<div id="b"></div><div id="c"></div><div id="f"></div>"#,
        "#b,#c,#f{width:180px;padding:8px;border:2px solid;aspect-ratio:1/2} #b,#f{box-sizing:border-box} #f{display:flex}",
        &["b", "c", "f"],
    );
    assert!((got[0].2 - 180.0).abs() < 0.5 && (got[0].3 - 360.0).abs() < 0.5, "border-box card is {:?}", got[0]);
    // content-box: the 180px content box is 1:2, so 360px of content plus 20px of chrome.
    assert!((got[1].3 - 380.0).abs() < 0.5, "content-box card is {:?}", got[1]);
    assert!((got[2].3 - 360.0).abs() < 0.5, "border-box flex card is {:?}", got[2]);
}

#[test]
fn a_grid_item_with_a_ratio_keeps_it_in_a_taller_row() {
    let got = boxes(
        r#"<div class="g"><div id="a">one<br>two<br>three<br>four<br>five<br>six<br>seven<br>eight<br>nine<br>ten</div><div id="r"></div></div>"#,
        ".g{display:grid;grid-template-columns:100px 100px;font:16px/20px sans-serif} #r{aspect-ratio:1/1}",
        &["a", "r"],
    );
    assert!((got[1].3 - 100.0).abs() < 0.5, "square item is {}px tall in a {}px row", got[1].3, got[0].3);
}
