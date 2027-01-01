//! Tables as Chromium lays them out: a `<caption>` is a table caption, centred and
//! placed above the table's border box at the border box's width (CSS 2.1 §17.4), and a
//! table's `width` includes its border (Chromium's `table { box-sizing: border-box }`).
//! Before the fix a caption was an inline box inside the border, left-aligned, and a
//! bordered `width: 100%` table was 2px wider than the phone screen.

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
    let author = parse_css(&format!("body{{margin:0}} {css}"));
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


const TABLE: &str = r#"<div id="before">x</div><table id="t"><caption id="c">Republic of India</caption>
<tr><td id="a">Capital</td><td>New Delhi</td></tr></table><div id="after">y</div>"#;

#[test]
fn caption_sits_above_the_border_box_and_spans_it() {
    let got = boxes(TABLE, "table{width:100%;border:1px solid;padding:3px}", &["t", "c", "a", "before", "after"]);
    let (t, c, a) = (got[0], got[1], got[2]);
    assert!((t.2 - 412.0).abs() < 0.5, "width:100% table with a border is {}px wide", t.2);
    assert!((c.0 - t.0).abs() < 0.5 && (c.2 - t.2).abs() < 0.5, "caption {c:?} spans the border box {t:?}");
    assert!((c.1 + c.3 - t.1).abs() < 0.5, "caption {c:?} ends where the border box {t:?} starts");
    assert!(a.1 > t.1, "the first cell {a:?} is inside the border box {t:?}");
    // Nothing before or after the table moves.
    assert!((got[3].1 + got[3].3 - c.1).abs() < 0.5, "caption starts right after the previous block");
    assert!((got[4].1 - (t.1 + t.3)).abs() < 0.5, "next block {:?} starts after the table {t:?}", got[4]);
}

#[test]
fn caption_text_is_centred() {
    let dom = parse_html(&format!("<html><body>{TABLE}</body></html>"));
    let ua = nirvana_style::user_agent::user_agent_stylesheet();
    let author = parse_css("body{margin:0} table{width:100%}");
    let styles = compute_styles(&dom, &[ua, &author]);
    let root = layout_document(&dom, &styles, Size::new(412.0, 800.0)).unwrap();
    let c = find_box(&root, by_id(&dom, "c")).unwrap();
    let mut runs = Vec::new();
    let mut stack = vec![c];
    while let Some(b) = stack.pop() {
        runs.extend(b.text_runs.iter().map(|r| r.rect));
        stack.extend(b.children.iter());
    }
    let r = runs.first().expect("caption text run");
    let mid = r.x() + r.width() / 2.0;
    assert!((mid - 206.0).abs() < 1.0, "caption text middle at {mid}");
}

#[test]
fn a_table_without_a_caption_keeps_its_margin() {
    let got = boxes(r#"<table id="t" style="margin-top:10px"><tr><td>a</td></tr></table>"#, "", &["t"]);
    assert!((got[0].1 - 10.0).abs() < 0.5, "table starts at {}", got[0].1);
}
