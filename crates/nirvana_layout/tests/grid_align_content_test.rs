//! CSS Box Alignment 3 §5.3: `align-content` spreads grid rows in a container taller
//! than them.

use nirvana_core::geometry::Size;
use nirvana_dom::DomTree;
use nirvana_html::parse_html;
use nirvana_layout::box_type::LayoutBox;
use nirvana_layout::layout::layout_document;
use nirvana_style::compute::compute_styles;

fn layout(html: &str) -> (DomTree, LayoutBox) {
    let dom = parse_html(html);
    let styles = compute_styles(&dom, &[]);
    let root = layout_document(&dom, &styles, Size::new(800.0, 600.0)).expect("layout");
    (dom, root)
}

fn find<'a>(dom: &DomTree, b: &'a LayoutBox, id: &str) -> Option<&'a LayoutBox> {
    if b.node_id().is_some_and(|n| dom.get_attribute(n, "id") == Some(id)) {
        return Some(b);
    }
    b.children.iter().find_map(|c| find(dom, c, id))
}

#[test]
fn align_content_space_evenly_spreads_grid_rows_with_equal_gaps() {
    let (dom, root) = layout(
        r#"<!DOCTYPE html><body style="margin:0"><div style="display:grid;height:200px;grid-template-rows:25px 25px;align-content:space-evenly"><div id=a>a</div><div id=b>b</div></div>"#,
    );
    let a = find(&dom, &root, "a").expect("a").dimensions.border_box().y();
    let b = find(&dom, &root, "b").expect("b").dimensions.border_box().y();
    // 150px free over three equal gaps: 50px before, between and after.
    assert!((a - 50.0).abs() < 0.5 && (b - 125.0).abs() < 0.5, "rows at {a} and {b}");
}
