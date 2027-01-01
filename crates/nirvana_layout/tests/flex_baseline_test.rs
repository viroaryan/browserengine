//! `align-items: baseline` in a flex row (CSS Flexbox §8.3). Before the fix it placed
//! items at the top, so a pricing card's "/month" sat level with the top of the big price.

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
    let author = parse_css(&format!("*{{box-sizing:border-box}} body{{margin:0}} {css}"));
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


fn first_text_bottom(root: &LayoutBox, dom: &DomTree, id: &str) -> f32 {
    let b = find_box(root, by_id(dom, id)).unwrap();
    let mut stack = vec![b];
    while let Some(x) = stack.pop() {
        if let Some(r) = x.text_runs.first() {
            return r.rect.y() + r.rect.height();
        }
        stack.extend(x.children.iter().rev());
    }
    panic!("no text in #{id}");
}

#[test]
fn big_and_small_text_share_a_baseline() {
    let got = boxes(
        r#"<div id="p"><b id="big">499</b><span id="small">/month</span></div>"#,
        "#p{display:flex;align-items:baseline;gap:4px} #big{font:40px/40px sans-serif} #small{font:16px/16px sans-serif}",
        &["p", "big", "small"],
    );
    let (p, big, small) = (got[0], got[1], got[2]);
    // Same font family and tight line heights: the baselines match when the boxes' bottoms
    // sit at the same distance under each baseline, about 0.2em of each font.
    let big_base = big.1 + big.3 * 0.8;
    let small_base = small.1 + small.3 * 0.8;
    assert!((big_base - small_base).abs() < 2.5, "baselines {big_base} and {small_base}: {big:?} {small:?}");
    assert!(small.1 > big.1 + 10.0, "the small text moved down: {small:?}");
    assert!(p.3 >= big.3 - 0.5, "the row still holds the big text: {p:?}");
}

#[test]
fn baseline_alignment_follows_the_first_line_of_text() {
    let dom = parse_html(r#"<html><body><div id="p"><div id="a" style="padding-top:30px">A</div><div id="b">B</div></div></body></html>"#);
    let ua = nirvana_style::user_agent::user_agent_stylesheet();
    let author = parse_css("body{margin:0} #p{display:flex;align-items:baseline;font:16px/20px sans-serif}");
    let styles = compute_styles(&dom, &[ua, &author]);
    let root = layout_document(&dom, &styles, Size::new(412.0, 800.0)).unwrap();
    let (a, b) = (first_text_bottom(&root, &dom, "a"), first_text_bottom(&root, &dom, "b"));
    assert!((a - b).abs() < 0.5, "text lines end at {a} and {b}");
}

#[test]
fn an_item_with_its_own_align_self_is_left_alone() {
    let got = boxes(
        r#"<div id="p"><b id="big">499</b><span id="small">/mo</span></div>"#,
        "#p{display:flex;align-items:baseline} #big{font:40px/40px sans-serif} #small{font:16px/16px sans-serif;align-self:flex-start}",
        &["big", "small"],
    );
    assert!((got[1].1 - got[0].1).abs() < 0.5, "flex-start item moved: {:?}", got[1]);
}
