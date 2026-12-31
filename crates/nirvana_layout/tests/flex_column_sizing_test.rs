//! Column flex containers and wrapped atomic inlines: a shrink-to-fit column flexbox
//! is as wide as its widest item (items stack, they do not sit on one line), a growing
//! column honours its items' min and max heights, and an inline-block that wraps starts
//! its line where the line above ends. Also XHTML documents parsed as XML, and table
//! columns with percentage widths.

use nirvana_core::geometry::Size;
use nirvana_dom::DomTree;
use nirvana_html::parse_html;
use nirvana_layout::box_type::LayoutBox;
use nirvana_layout::layout::layout_document;
use nirvana_style::compute::compute_styles;

fn layout_dom(dom: &DomTree) -> LayoutBox {
    let styles = compute_styles(dom, &[]);
    layout_document(dom, &styles, Size::new(800.0, 600.0)).expect("layout")
}

fn layout(html: &str) -> (DomTree, LayoutBox) {
    let dom = parse_html(html);
    let root = layout_dom(&dom);
    (dom, root)
}

fn find<'a>(dom: &DomTree, b: &'a LayoutBox, id: &str) -> Option<&'a LayoutBox> {
    if b.node_id().is_some_and(|n| dom.get_attribute(n, "id") == Some(id)) {
        return Some(b);
    }
    b.children.iter().find_map(|c| find(dom, c, id))
}

fn border_box(dom: &DomTree, root: &LayoutBox, id: &str) -> nirvana_core::geometry::Rect {
    find(dom, root, id).unwrap_or_else(|| panic!("#{id}")).dimensions.border_box()
}

#[test]
fn a_floated_column_flexbox_is_as_wide_as_its_widest_item() {
    let (dom, root) = layout(
        r#"<!DOCTYPE html><body style="margin:0"><div id=f style="display:flex; flex-direction:column; float:left; height:100px">
        <span style="display:inline-block; width:20px; height:10px"></span><span style="display:inline-block; width:30px; height:10px"></span>
        </div>"#,
    );
    let w = border_box(&dom, &root, "f").width();
    assert!((w - 30.0).abs() < 0.6, "column items stack, so the width is the widest one: {w}");
}

#[test]
fn a_growing_column_respects_min_and_max_heights() {
    let (dom, root) = layout(
        r#"<!DOCTYPE html><body style="margin:0"><div style="display:flex; flex-direction:column; height:200px">
        <div id=a style="height:33px; flex:2 auto"></div>
        <div id=b style="height:13px; max-height:90px; flex:3 auto"></div></div>
        <div style="display:flex; flex-direction:column; height:200px">
        <div id=c style="height:33px; flex:2 auto"></div>
        <div id=d style="height:13px; min-height:150px; flex:3 auto"></div></div>"#,
    );
    let (a, b) = (border_box(&dom, &root, "a").height(), border_box(&dom, &root, "b").height());
    assert!((b - 90.0).abs() < 0.6 && (a - 110.0).abs() < 0.6, "max-height caps b and a takes the rest: {a} {b}");
    let (c, d) = (border_box(&dom, &root, "c").height(), border_box(&dom, &root, "d").height());
    assert!((d - 150.0).abs() < 0.6 && (c - 50.0).abs() < 0.6, "min-height holds d and c takes the rest: {c} {d}");
}

#[test]
fn a_wrapped_inline_block_starts_where_the_line_above_ends() {
    let (dom, root) = layout(
        r#"<!DOCTYPE html><body style="margin:0"><div style="width:22px; line-height:0">
        <span id=a style="display:inline-block; width:20px; height:50px"></span><span id=b style="display:inline-block; width:20px; height:100px"></span></div>"#,
    );
    let a = border_box(&dom, &root, "a");
    let b = border_box(&dom, &root, "b");
    assert!((b.y() - a.bottom()).abs() < 0.6, "b's line starts at a's bottom: {} vs {}", b.y(), a.bottom());
}

#[test]
fn xhtml_empty_element_tags_lay_out_as_separate_boxes() {
    let (dom, _) = nirvana_html::parse_xml_document(
        r#"<html xmlns="http://www.w3.org/1999/xhtml"><body style="margin:0"><div style="display:flex; width:200px">
        <div id="a" style="flex:0 10px; height:10px"/><div id="b" style="flex:0 50px; height:10px"/></div></body></html>"#,
        usize::MAX,
    )
    .expect("well-formed");
    let root = layout_dom(&dom);
    let a = border_box(&dom, &root, "a");
    let b = border_box(&dom, &root, "b");
    assert!((a.width() - 10.0).abs() < 0.6 && (b.width() - 50.0).abs() < 0.6, "{a:?} {b:?}");
    assert!((b.x() - a.right()).abs() < 0.6, "b follows a in the row");
}

#[test]
fn a_percentage_column_keeps_its_share_beside_a_spanning_cell() {
    let (dom, root) = layout(
        r#"<!DOCTYPE html><body style="margin:0"><table style="border-collapse:collapse; width:400px">
        <tr><td id=a style="width:90%; padding:0; border:1px solid"><div style="height:20px"></div></td><td style="padding:0; border:1px solid"></td></tr>
        <tr><td colspan=2 style="white-space:nowrap; padding:0; border:1px solid">Lorem ipsum dolor sit amet</td></tr></table>"#,
    );
    let a = border_box(&dom, &root, "a").width();
    assert!((a - 360.0).abs() < 1.5, "90% of a 400px table: {a}");
}

#[test]
fn an_inline_block_keeps_its_min_content_width_unless_size_contained() {
    let (dom, root) = layout(
        r#"<!DOCTYPE html><body style="margin:0"><div style="width:100px">x<span id=a style="display:inline-block"><div style="width:200px; height:10px"></div></span>z</div>
        <div style="width:100px">x<span id=b style="display:inline-block; contain:inline-size"><div style="width:200px; height:10px"></div></span>z</div>"#,
    );
    let a = border_box(&dom, &root, "a").width();
    assert!((a - 200.0).abs() < 0.6, "overflows the line at its content's width: {a}");
    let b = border_box(&dom, &root, "b").width();
    assert!(b <= 100.5, "a size-contained box is measured as empty: {b}");
}
