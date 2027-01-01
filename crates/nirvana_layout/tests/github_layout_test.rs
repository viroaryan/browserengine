//! Two layout bugs on live GitHub, compared with Chrome at a 500px phone width:
//! - the branch button (`width: 100% !important` inside two content-sized flex boxes)
//!   was as wide as the whole row, pushing the "..." button off the screen; a percentage
//!   width on a box nested in the one being measured acts as `auto` (CSS Sizing 3
//!   §5.2.1);
//! - commit titles wrapped at half the row: the row grid's empty actions column,
//!   `minmax(0, max-content)`, was read as `1fr` and shared the space with the titles.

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
fn full_width_button_in_a_content_sized_flex_row_keeps_its_label_width() {
    let b = boxes(
        r#"<div class=row><div class=left id=left><div class=wrap id=wrap><button id=btn class=full>main</button></div></div>
           <div id=right><button>Code</button><button>...</button></div></div>"#,
        ".row{display:flex;justify-content:space-between;width:468px} .left{display:flex;gap:8px}
         .wrap{position:relative} .full{width:100%!important;display:flex;padding:0 12px}",
        &["left", "wrap", "btn", "right"],
    );
    assert!(b[0].2 < 120.0, "the left group is as wide as its button: {:?}", b[0]);
    assert_eq!(b[1].2, b[2].2, "the button fills its wrapper");
    assert_eq!(b[3].0 + b[3].2, 468.0, "the right group ends at the row's edge: {:?}", b[3]);
}

#[test]
fn a_top_level_percentage_width_still_resolves_against_the_flex_container() {
    let b = boxes(
        r#"<div class=row><div id=half class=half>x</div><div>y</div></div>"#,
        ".row{display:flex;width:400px} .half{width:50%}",
        &["half"],
    );
    assert_eq!(b[0].2, 200.0, "{:?}", b[0]);
}

#[test]
fn an_empty_minmax_max_content_column_leaves_the_fr_column_the_row() {
    let b = boxes(
        r#"<div id=li class=li><div class=t id=t>Pages open through a network proxy; data: URLs work in fetch and XHR</div>
           <div class=m id=m>claude committed</div></div>"#,
        ".li{display:grid;width:468px;grid-template-rows:repeat(3,auto);
              grid-template-areas:\"selection status primary actions\"\"selection status metadata actions\"\"selection status main-content actions\";
              --core:min-content min-content minmax(30%, 1fr) minmax(0, max-content);--last:min-content;
              grid-template-columns:var(--core) var(--last)}
         .t{grid-area:primary} .m{grid-area:main-content}",
        &["t", "m"],
    );
    assert_eq!(b[0].2, 468.0, "title column: {:?}", b[0]);
    assert_eq!(b[1].2, 468.0, "metadata column: {:?}", b[1]);
}

#[test]
fn auto_fill_with_a_keyword_maximum_keeps_its_minimum() {
    let b = boxes(
        r#"<div id=g class=g><div id=a>a</div><div id=b>b</div><div id=c>c</div></div>"#,
        ".g{display:grid;width:400px;grid-template-columns:repeat(auto-fill, minmax(120px, auto))}",
        &["a", "b", "c"],
    );
    assert_eq!(b[1].1, b[0].1, "three 120px columns fit in 400px, so a and b share a row: {:?}", b);
    assert_eq!(b[2].1, b[0].1, "{:?}", b);
}
