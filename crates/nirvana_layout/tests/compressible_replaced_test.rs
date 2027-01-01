//! A replaced box sized in percentages is compressible: it adds nothing to the
//! min-content width of the boxes around it (CSS Sizing 3 §5.2.2). Before the fix a
//! two-column checkout form (`grid-template-columns: 1fr 1fr`, `input { width: 100% }`)
//! made each column as wide as an input's default size, so the second input stuck out of
//! the card.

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


#[test]
fn percent_width_inputs_do_not_widen_fr_columns() {
    for wrap in [false, true] {
        let cell = |id: &str| if wrap { format!(r#"<div><input id="{id}"></div>"#) } else { format!(r#"<input id="{id}">"#) };
        let got = boxes(
            &format!(r#"<div id="g">{}{}</div>"#, cell("a"), cell("b")),
            "#g{display:grid;grid-template-columns:1fr 1fr;gap:12px;width:300px} input{width:100%}",
            &["g", "a", "b"],
        );
        let (g, a, b) = (got[0], got[1], got[2]);
        assert!((a.2 - 144.0).abs() < 0.5 && (b.2 - 144.0).abs() < 0.5, "wrapped={wrap}: inputs {a:?} {b:?}");
        assert!(b.0 + b.2 <= g.0 + g.2 + 0.5, "wrapped={wrap}: second input ends past the grid: {b:?} vs {g:?}");
    }
}

#[test]
fn a_fixed_width_input_still_sets_the_column_minimum() {
    let got = boxes(
        r#"<div id="g"><input id="a" style="width:250px"><span id="b">x</span></div>"#,
        "#g{display:grid;grid-template-columns:1fr 1fr;width:300px}",
        &["a", "b"],
    );
    assert!((got[0].2 - 250.0).abs() < 0.5, "input is {:?}", got[0]);
    assert!(got[1].0 >= 250.0 - 0.5, "second column starts at {}", got[1].0);
}
