//! Percentage-dependent math lengths resolved against the containing block.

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

fn width_of(css: &str) -> f32 {
    let html = r#"<div id="outer"><div id="t">x</div></div>"#;
    let dom = parse_html(html);
    let sheet = parse_css(&format!("html, body {{ margin: 0 }} #outer {{ width: 300px }} {css}"));
    let styles = compute_styles(&dom, &[&sheet]);
    let root = layout_document(&dom, &styles, Size::new(400.0, 600.0)).unwrap();
    find(&root, by_id(&dom, "t")).unwrap().dimensions.content.width()
}

#[test]
fn calc_percent_uses_the_containing_block_not_the_viewport() {
    assert_eq!(width_of("#t { width: calc(100% - 20px) }"), 280.0);
}

#[test]
fn min_caps_at_the_container() {
    assert_eq!(width_of("#t { width: min(100%, 1200px) }"), 300.0);
    assert_eq!(width_of("#t { width: min(100%, 120px) }"), 120.0);
}

#[test]
fn calc_margins_resolve_against_the_container_width() {
    let html = r#"<div id="outer"><div id="t">x</div></div>"#;
    let dom = parse_html(html);
    let sheet = parse_css("html, body { margin: 0 } #outer { width: 300px } #t { margin-left: calc(10% + 5px) }");
    let styles = compute_styles(&dom, &[&sheet]);
    let root = layout_document(&dom, &styles, Size::new(400.0, 600.0)).unwrap();
    let t = find(&root, by_id(&dom, "t")).unwrap();
    assert_eq!(t.dimensions.margin.left, 35.0);
    assert_eq!(t.dimensions.content.width(), 265.0);
}
