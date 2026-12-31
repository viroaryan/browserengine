//! CSS Overflow 4 §5: where `line-clamp` puts its clamp point and its ellipsis, and the
//! font-relative `ch` unit (CSS Values 4 §6.1.1) it is often sized with.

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

fn texts(b: &LayoutBox, out: &mut Vec<String>) {
    out.extend(b.text_runs.iter().map(|r| r.text.clone()));
    for c in &b.children {
        texts(c, out);
    }
}

fn shown(b: &LayoutBox) -> String {
    let mut out = Vec::new();
    texts(b, &mut out);
    out.concat()
}

#[test]
fn ch_is_the_advance_of_zero_in_the_elements_own_font() {
    let (dom, root) = layout(
        r#"<!DOCTYPE html><body style="margin:0"><div id=m style="font-family:monospace;width:10ch"><span id=z>0000000000</span></div>"#,
    );
    let w = find(&dom, &root, "m").expect("div").dimensions.content.width();
    let zeros = find(&dom, &root, "z").expect("span").dimensions.content.width();
    assert!((w - zeros).abs() < 0.5, "10ch is {w}px, ten zeros are {zeros}px");
    assert!((w - 80.0).abs() > 1.0, "not the old 0.5em guess: {w}px");
}

#[test]
fn the_ellipsis_takes_the_place_of_the_words_that_no_longer_fit() {
    let (dom, root) = layout(
        r#"<!DOCTYPE html><body style="margin:0"><div id=c style="line-clamp:1;width:13ch;font:16px/20px monospace">Line three hidden more words</div>"#,
    );
    let c = find(&dom, &root, "c").expect("clamp");
    assert_eq!(shown(c).trim(), "Line three\u{2026}");
    assert!((c.dimensions.content.height() - 20.0).abs() < 0.5);
}

#[test]
fn line_clamp_auto_clamps_to_the_height_and_counts_nested_end_padding() {
    let (dom, root) = layout(
        r#"<!DOCTYPE html><body style="margin:0"><div id=c style="line-clamp:auto;height:100px;font:16px/20px monospace;white-space:pre"><div style="padding-bottom:30px">1
2
3
4
5
6</div></div>"#,
    );
    let c = find(&dom, &root, "c").expect("clamp");
    // Four lines and the 30px end padding make 110px: three lines (60 + 30) fit.
    assert_eq!(shown(c).replace('\n', ""), "123\u{2026}");
    assert!((c.dimensions.content.height() - 100.0).abs() < 0.5, "the set height stays");
}

#[test]
fn line_clamp_auto_shows_nothing_when_no_line_fits() {
    let (dom, root) = layout(
        r#"<!DOCTYPE html><body style="margin:0"><div id=c style="line-clamp:auto;max-height:0;font:16px/20px monospace;white-space:pre">1
2</div>"#,
    );
    let c = find(&dom, &root, "c").expect("clamp");
    assert_eq!(shown(c), "");
    assert_eq!(c.dimensions.content.height(), 0.0);
}

#[test]
fn a_clamp_point_after_a_block_of_its_own_context_gets_no_ellipsis() {
    let (dom, root) = layout(
        r#"<!DOCTYPE html><body style="margin:0"><div id=c style="line-clamp:auto;max-height:60px;font:16px/20px monospace;white-space:pre">1
2<div style="display:flow-root">3</div><div style="display:flow-root">4</div>5</div>"#,
    );
    let c = find(&dom, &root, "c").expect("clamp");
    assert_eq!(shown(c).replace('\n', ""), "123");
}

#[test]
fn a_float_after_a_forced_break_sits_on_its_own_line() {
    let (dom, root) = layout(
        r#"<!DOCTYPE html><body style="margin:0"><div style="font:16px/32px serif;white-space:pre">L1
L2
<div id=f style="float:left;width:50px;height:50px"></div>L3</div>"#,
    );
    let f = find(&dom, &root, "f").expect("float");
    assert_eq!(f.dimensions.content.y(), 64.0, "on the third line, not hoisted to the top");
}

#[test]
fn a_float_kept_before_the_clamp_point_is_cut_at_the_block_edge() {
    let (dom, root) = layout(
        r#"<!DOCTYPE html><body style="margin:0"><div id=c style="line-clamp:2;font:16px/32px serif;white-space:pre">L1
L2<div id=f style="float:left;width:50px;height:50px"></div>
L3</div>"#,
    );
    let c = find(&dom, &root, "c").expect("clamp");
    let f = find(&dom, &root, "f").expect("float");
    let bottom = c.dimensions.content.y() + c.dimensions.content.height();
    let fb = f.dimensions.border_box();
    assert!(fb.y() < bottom && (fb.y() + fb.height() - bottom).abs() < 0.5, "float {fb:?} ends at {bottom}");
}
