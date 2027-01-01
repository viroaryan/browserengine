//! Layout bugs found through WPT reftests that had started failing on main, each also
//! visible on ordinary pages:
//! - a check box, text field or button in a column flex box kept its own narrow width
//!   instead of stretching across (stacked login forms);
//! - `contain: layout` on a baseline-aligned flex item was ignored;
//! - `grid-area: 2 / 2` (line numbers) was dropped, so the item went to the wrong cell;
//! - `&nbsp;` counted as collapsible space: a cell holding only `&nbsp;` was 0 wide and
//!   `10&nbsp;km` could break between the number and the unit;
//! - an empty grid item in a 0-wide column was drawn 1px wide.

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


#[test]
fn controls_stretch_across_a_column_flex_box() {
    let b = boxes(
        r#"<form id=f><input id=email><input id=cb type=checkbox><button id=go>Sign in</button>
           <input id=narrow style="max-width:100px"><input id=own style="width:80px"></form>"#,
        "#f{display:flex;flex-direction:column;width:300px}",
        &["email", "cb", "go", "narrow", "own"],
    );
    assert_eq!(b[0].2, 300.0, "text field {:?}", b[0]);
    // The UA sheet's check box margin (3px 3px 3px 4px) still applies.
    assert_eq!((b[1].0, b[1].2), (4.0, 293.0), "check box {:?}", b[1]);
    assert_eq!(b[2].2, 300.0, "button {:?}", b[2]);
    assert_eq!(b[3].2, 100.0, "max-width still caps it {:?}", b[3]);
    assert_eq!(b[4].2, 80.0, "a set width is kept {:?}", b[4]);
}

#[test]
fn centred_column_flex_controls_keep_their_width() {
    let b = boxes(
        r#"<div id=f><input id=cb type=checkbox></div>"#,
        "#f{display:flex;flex-direction:column;align-items:center;width:300px}",
        &["cb"],
    );
    assert_eq!(b[0].2, 13.0, "{:?}", b[0]);
}

#[test]
fn layout_contained_flex_item_aligns_on_its_bottom_edge() {
    let b = boxes(
        r#"<div id=f><div id=box></div><div id=item>item</div></div>"#,
        "#f{display:flex;align-items:baseline} #box{width:50px;height:100px} #item{contain:layout;width:50px;height:100px}",
        &["box", "item"],
    );
    assert_eq!(b[0].1, b[1].1, "both tops level: {:?} {:?}", b[0], b[1]);
}

#[test]
fn grid_area_line_numbers_place_the_item() {
    let b = boxes(
        r#"<div id=g><div id=a style="grid-area:1/1">x</div><div id=b style="grid-area:2/2">x</div>
           <div id=c style="grid-area: 1 / 2 / 2 / 4">x</div></div>"#,
        "#g{display:grid;grid-template-columns:100px 100px 100px}",
        &["a", "b", "c"],
    );
    assert_eq!((b[0].0, b[0].1), (0.0, 0.0), "{:?}", b[0]);
    assert_eq!((b[1].0, b[1].1), (100.0, b[0].3), "row 2, column 2: {:?}", b[1]);
    assert_eq!((b[2].0, b[2].1, b[2].2), (100.0, 0.0, 200.0), "columns 2 to 4: {:?}", b[2]);
}

#[test]
fn nbsp_only_cell_has_the_width_of_a_space() {
    let b = boxes(
        r#"<div id=g><div id=s>&nbsp;</div><div id=w>x</div></div>"#,
        "#g{display:grid;grid-template-columns:min-content max-content;font-size:50px}",
        &["s", "w"],
    );
    assert!(b[0].2 > 8.0, "the &nbsp; column is not empty: {:?}", b[0]);
    assert_eq!(b[1].0, b[0].2, "{:?} {:?}", b[0], b[1]);
}

#[test]
fn nbsp_keeps_a_number_and_its_unit_together() {
    let mut wrapped = false;
    for width in (60..=320).step_by(10) {
        let html = format!(r#"<p id=p style="width:{width}px;font-size:20px">Distance: 10&nbsp;km</p>"#);
        let dom = parse_html(&format!("<html><body>{html}</body></html>"));
        let ua = nirvana_style::user_agent::user_agent_stylesheet();
        let author = parse_css("body{margin:0} p{margin:0}");
        let styles = compute_styles(&dom, &[ua, &author]);
        let root = layout_document(&dom, &styles, Size::new(412.0, 800.0)).unwrap();
        let mut runs = Vec::new();
        fn walk(b: &LayoutBox, out: &mut Vec<(String, f32)>) {
            for r in &b.text_runs {
                out.push((r.text.clone(), r.rect.y()));
            }
            for c in &b.children {
                walk(c, out);
            }
        }
        walk(find_box(&root, by_id(&dom, "p")).unwrap(), &mut runs);
        wrapped |= runs.iter().any(|r| r.1 > runs[0].1);
        let line_of = |needle: &str| runs.iter().find(|(t, _)| t.contains(needle)).map(|r| r.1);
        assert_eq!(line_of("10"), line_of("km"), "at {width}px, 10 and km share a line: {runs:?}");
    }
    assert!(wrapped, "some width wraps the text");
}

#[test]
fn empty_item_in_a_zero_column_is_zero_wide() {
    let b = boxes(
        r#"<div id=g><div id=e></div><div id=t>x</div></div>"#,
        "#g{display:grid;grid-template-columns:max-content max-content}",
        &["e", "t"],
    );
    assert_eq!(b[0].2, 0.0, "{:?}", b[0]);
    assert_eq!(b[1].0, 0.0, "{:?}", b[1]);
}
