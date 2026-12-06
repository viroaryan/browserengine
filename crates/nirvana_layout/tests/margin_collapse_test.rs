//! CSS 2.1 §8.3.1 vertical margin collapsing in block flow.

use nirvana_core::geometry::Size;
use nirvana_css::parser::parse_css;
use nirvana_dom::{DomTree, NodeId, NodeType};
use nirvana_html::parse_html;
use nirvana_layout::box_type::LayoutBox;
use nirvana_layout::layout_document;
use nirvana_style::compute::compute_styles;

fn by_id(dom: &DomTree, id: &str) -> NodeId {
    let mut stack = vec![dom.root_id()];
    while let Some(n) = stack.pop() {
        if dom.node_type(n) == Some(NodeType::Element) && dom.get_attribute(n, "id") == Some(id) {
            return n;
        }
        stack.extend(dom.children(n));
    }
    panic!("#{id} not found");
}

fn find(b: &LayoutBox, id: NodeId) -> Option<&LayoutBox> {
    if b.node_id() == Some(id) {
        return Some(b);
    }
    b.children.iter().find_map(|c| find(c, id))
}

/// Border-box top of each element id, in document order of the arguments.
fn tops(html: &str, css: &str, ids: &[&str]) -> Vec<f32> {
    let dom = parse_html(html);
    let ua = nirvana_style::user_agent::user_agent_stylesheet();
    let sheet = parse_css(css);
    let styles = compute_styles(&dom, &[ua, &sheet]);
    let root = layout_document(&dom, &styles, Size::new(400.0, 600.0)).unwrap();
    ids.iter()
        .map(|id| {
            find(&root, by_id(&dom, id))
                .map(|b| b.dimensions.border_box().y())
                .unwrap_or_else(|| panic!("no box for #{id}"))
        })
        .collect()
}

const RESET: &str = "html, body { margin: 0; padding: 0 } div { height: 10px }";

#[test]
fn adjacent_sibling_margins_collapse_to_the_larger() {
    let t = tops(
        r#"<div id="a"></div><div id="b"></div>"#,
        &format!("{RESET} #a {{ margin-bottom: 20px }} #b {{ margin-top: 30px }}"),
        &["a", "b"],
    );
    assert_eq!(t[1] - (t[0] + 10.0), 30.0);
}

#[test]
fn negative_margins_collapse_with_positive_ones() {
    let t = tops(
        r#"<div id="a"></div><div id="b"></div>"#,
        &format!("{RESET} #a {{ margin-bottom: 20px }} #b {{ margin-top: -5px }}"),
        &["a", "b"],
    );
    assert_eq!(t[1] - (t[0] + 10.0), 15.0);
}

#[test]
fn first_child_margin_escapes_the_parent() {
    // The child's 25px margin and the parent's 10px collapse: both start at 25.
    let t = tops(
        r#"<section id="p"><div id="c"></div></section>"#,
        &format!("{RESET} #p {{ margin-top: 10px }} #c {{ margin-top: 25px }}"),
        &["p", "c"],
    );
    assert_eq!(t, vec![25.0, 25.0]);
}

#[test]
fn padding_keeps_parent_and_child_margins_apart() {
    let t = tops(
        r#"<section id="p"><div id="c"></div></section>"#,
        &format!("{RESET} #p {{ margin-top: 10px; padding-top: 1px }} #c {{ margin-top: 25px }}"),
        &["p", "c"],
    );
    assert_eq!(t, vec![10.0, 36.0]);
}

#[test]
fn overflow_hidden_parent_does_not_collapse_with_its_child() {
    let t = tops(
        r#"<section id="p"><div id="c"></div></section>"#,
        &format!("{RESET} #p {{ margin-top: 10px; overflow: hidden }} #c {{ margin-top: 25px }}"),
        &["p", "c"],
    );
    assert_eq!(t, vec![10.0, 35.0]);
}

#[test]
fn last_child_margin_escapes_an_auto_height_parent() {
    let t = tops(
        r#"<section id="p"><div id="c"></div></section><div id="next"></div>"#,
        &format!("{RESET} #c {{ margin-bottom: 40px }} #next {{ margin-top: 15px }}"),
        &["p", "next"],
    );
    // Parent is only as tall as the child (10px); the 40px margin sits below it.
    assert_eq!(t[1], 50.0);
}

#[test]
fn empty_block_lets_margins_collapse_through_it() {
    let t = tops(
        r#"<div id="a"></div><p id="e"></p><div id="b"></div>"#,
        &format!("{RESET} #a {{ margin-bottom: 10px }} #e {{ margin: 30px 0; height: 0 }} #b {{ margin-top: 20px }}"),
        &["a", "b"],
    );
    assert_eq!(t[1] - (t[0] + 10.0), 30.0);
}

#[test]
fn body_margin_collapses_with_a_leading_heading_like_chrome() {
    // Chrome places the h1 at 21.44px: body's 8px and the h1's 0.67em (21.44px) collapse.
    let t = tops("<body><h1 id=\"h\">Title</h1></body>", "", &["h"]);
    assert!((t[0] - 21.44).abs() < 0.05, "h1 top {}", t[0]);
}
