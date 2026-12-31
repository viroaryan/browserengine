//! CSS 2.1 §17.2.1: table parts that are not where a table expects them get anonymous
//! rows and cells, captions and columns are recognised, and columns measure their text
//! in the font it is drawn with.

use nirvana_core::geometry::Size;
use nirvana_dom::DomTree;
use nirvana_html::parse_html;
use nirvana_layout::box_type::{BoxType, LayoutBox};
use nirvana_layout::layout::layout_document;
use nirvana_style::compute::compute_styles;
use nirvana_style::values::Display;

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

fn kinds(b: &LayoutBox) -> Vec<(bool, Display)> {
    b.children.iter().map(|c| (c.box_type == BoxType::AnonymousBlock, c.display_mode)).collect()
}

#[test]
fn a_block_in_a_row_gets_an_anonymous_cell() {
    let (dom, root) = layout(
        r#"<!DOCTYPE html><body style="margin:0"><div id=r style="display:table-row"><span style="display:table-cell">a</span><span style="display:block">b</span><span style="display:table-cell">c</span></div>"#,
    );
    let row = find(&dom, &root, "r").expect("row");
    assert_eq!(
        kinds(row),
        vec![(false, Display::TableCell), (true, Display::TableCell), (false, Display::TableCell)],
        "three cells, the middle one anonymous"
    );
}

#[test]
fn stray_cells_in_a_row_group_share_one_anonymous_row_and_white_space_makes_no_box() {
    let (dom, root) = layout(
        r#"<!DOCTYPE html><body style="margin:0"><div style="display:table"><div id=g style="display:table-row-group">
          <div style="display:table-row"><span style="display:table-cell">1</span></div>
          <span style="display:table-cell">2</span> <span style="display:table-cell">3</span>
          <div style="display:table-row"><span style="display:table-cell">4</span></div>
        </div></div>"#,
    );
    let g = find(&dom, &root, "g").expect("group");
    assert_eq!(kinds(g), vec![(false, Display::TableRow), (true, Display::TableRow), (false, Display::TableRow)]);
    assert_eq!(g.children[1].children.len(), 2, "both stray cells in the one anonymous row");
}

#[test]
fn columns_make_no_box_and_captions_stay_captions() {
    let (dom, root) = layout(
        r#"<!DOCTYPE html><body style="margin:0"><div id=t style="display:table"><span style="display:table-caption">cap</span><span style="display:table-column"></span><span style="display:table-cell">x</span></div>"#,
    );
    let t = find(&dom, &root, "t").expect("table");
    assert_eq!(kinds(t), vec![(false, Display::Block), (true, Display::TableRow)], "the caption, then one anonymous row");
}

#[test]
fn nowrap_text_sets_the_column_minimum_in_its_own_font() {
    let (dom, root) = layout(
        r#"<!DOCTYPE html><body style="margin:0; font: 32px monospace; white-space: nowrap"><div style="width:200px"><table id=t cellspacing=0 cellpadding=0><tr><td>Row 333, Col 1</td><td>Row 333, Col 2</td></tr></table></div>"#,
    );
    let t = find(&dom, &root, "t").expect("table");
    let w = t.dimensions.content.width();
    assert!(w > 400.0, "two unbreakable 14-character cells at 32px overflow the 200px box: {w}");
}
