//! The children of a flex or grid container are blockified (CSS Display 3 §2.7). Before
//! the fix a link or span in a nav bar or story carousel kept `display: inline`: when its
//! text wrapped it was painted line by line, with a broken border and no box background,
//! and the container's height ignored its padding.

use nirvana_core::geometry::Size;
use nirvana_css::parser::parse_css;
use nirvana_dom::{DomTree, NodeId, NodeType};
use nirvana_html::parse_html;
use nirvana_layout::{BoxType, LayoutBox, layout_document};
use nirvana_style::compute::compute_styles;
use nirvana_style::values::Display;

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

const PAGE: &str = r##"<nav id="nav"><a id="a" href="#">Why Mars has two moons and Earth has only one of them</a><span id="s">A short label</span></nav>
<div id="g"><span id="gs">grid item</span><b id="gb">bold</b></div>
<p id="p"><a id="pa" href="#">inline link</a></p>"##;
const CSS: &str = "body{margin:0} nav{display:flex;gap:8px} nav>*{flex:0 0 150px;padding:10px;border:2px solid red} \
                   #g{display:inline-grid} #p a{padding:10px}";

#[test]
fn flex_and_grid_children_compute_to_block() {
    let dom = parse_html(&format!("<html><body>{PAGE}</body></html>"));
    let ua = nirvana_style::user_agent::user_agent_stylesheet();
    let author = parse_css(CSS);
    let styles = compute_styles(&dom, &[ua, &author]);
    let display = |id: &str| styles.get_style(by_id(&dom, id)).unwrap().display;
    assert_eq!(display("a"), Display::Block);
    assert_eq!(display("s"), Display::Block);
    assert_eq!(display("gs"), Display::Block, "inline-grid children are blockified too");
    assert_eq!(display("gb"), Display::Block);
    assert_eq!(display("pa"), Display::Inline, "a link in a paragraph stays inline");
}

#[test]
fn a_wrapping_link_in_a_flex_row_is_one_box() {
    let dom = parse_html(&format!("<html><body>{PAGE}</body></html>"));
    let ua = nirvana_style::user_agent::user_agent_stylesheet();
    let author = parse_css(CSS);
    let styles = compute_styles(&dom, &[ua, &author]);
    let root = layout_document(&dom, &styles, Size::new(412.0, 800.0)).unwrap();
    let a = find_box(&root, by_id(&dom, "a")).unwrap();
    let s = find_box(&root, by_id(&dom, "s")).unwrap();
    let nav = find_box(&root, by_id(&dom, "nav")).unwrap();
    assert!(matches!(a.box_type, BoxType::BlockNode(_)), "link box is {:?}", a.box_type);
    let (ab, sb, nb) = (a.dimensions.border_box(), s.dimensions.border_box(), nav.dimensions.border_box());
    // 150px content plus 10px padding and 2px border on each side.
    assert!((ab.width() - 174.0).abs() < 0.5, "link is {}px wide", ab.width());
    assert!(ab.height() > 60.0, "the wrapped link should be several lines tall, is {}", ab.height());
    // The row is as tall as its tallest item, padding and border included, and both
    // items stretch to it.
    assert!((nb.height() - ab.height()).abs() < 0.5, "nav {} vs link {}", nb.height(), ab.height());
    assert!((sb.height() - ab.height()).abs() < 0.5, "span {} vs link {}", sb.height(), ab.height());
}
