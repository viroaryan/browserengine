//! Regression tests for generated-content boxes, shrink-to-fit buttons, phantom inline
//! line boxes and named CSS Grid lines.

use nirvana_core::geometry::Size;
use nirvana_css::parser::parse_css;
use nirvana_html::parse_html;
use nirvana_layout::box_type::{BoxType, LayoutBox};
use nirvana_layout::layout_document;
use nirvana_style::compute::compute_styles;

fn find_by_id<'a>(lbox: &'a LayoutBox, dom: &nirvana_dom::DomTree, id: &str) -> Option<&'a LayoutBox> {
    if matches!(lbox.box_type, BoxType::BlockNode(_) | BoxType::InlineNode(_))
        && let Some(nid) = lbox.node_id()
        && dom.get_attribute(nid, "id") == Some(id)
    {
        return Some(lbox);
    }
    lbox.children.iter().find_map(|c| find_by_id(c, dom, id))
}

fn layout(html: &str, css: &str, width: f32) -> (nirvana_dom::DomTree, LayoutBox) {
    let dom = parse_html(html);
    let sheet = parse_css(css);
    let styles = compute_styles(&dom, &[&sheet]);
    let root = layout_document(&dom, &styles, Size::new(width, 800.0)).unwrap();
    (dom, root)
}

fn pseudo_child(b: &LayoutBox) -> Option<&LayoutBox> {
    b.children.iter().find(|c| matches!(c.box_type, BoxType::PseudoElement { .. }))
}

#[test]
fn empty_block_pseudo_generates_a_sized_box() {
    let (dom, root) = layout(
        r#"<html><body style="margin:0"><div id="a" class="a">A</div></body></html>"#,
        ".a:before { content: ''; display: block; width: 20px; height: 30px; background: red; }",
        400.0,
    );
    let a = find_by_id(&root, &dom, "a").unwrap();
    let p = pseudo_child(a).expect("::before box");
    let bb = p.dimensions.border_box();
    assert!((bb.width() - 20.0).abs() < 0.5 && (bb.height() - 30.0).abs() < 0.5, "{bb:?}");
    // The block pseudo pushes the text below it.
    assert!(a.dimensions.content.height() >= 30.0 + 10.0, "a height {}", a.dimensions.content.height());
}

#[test]
fn empty_pseudo_in_flex_container_is_a_flex_item() {
    let (dom, root) = layout(
        r#"<html><body style="margin:0"><div id="f" class="f">F</div></body></html>"#,
        ".f { display: flex; } .f:before { content: ''; width: 16px; height: 16px; }",
        400.0,
    );
    let f = find_by_id(&root, &dom, "f").unwrap();
    let p = pseudo_child(f).expect("::before flex item");
    assert!((p.dimensions.border_box().width() - 16.0).abs() < 0.5);
}

#[test]
fn pseudo_does_not_inherit_host_box_properties() {
    let (dom, root) = layout(
        r#"<html><body style="margin:0"><div id="h" class="h">x</div></body></html>"#,
        ".h { display: flex; padding: 20px; border: 3px solid black; } .h:before { content: ''; width: 10px; height: 10px; }",
        400.0,
    );
    let h = find_by_id(&root, &dom, "h").unwrap();
    let p = pseudo_child(h).unwrap();
    assert_eq!(p.dimensions.padding.left, 0.0);
    assert_eq!(p.dimensions.border.left, 0.0);
    assert!((p.dimensions.border_box().width() - 10.0).abs() < 0.5);
}

#[test]
fn block_pseudo_with_text_keeps_its_text() {
    let (dom, root) = layout(
        r#"<html><body style="margin:0"><div id="h" class="h">H</div></body></html>"#,
        ".h:before { content: 'BLOCK'; display: block; }",
        400.0,
    );
    let h = find_by_id(&root, &dom, "h").unwrap();
    let p = pseudo_child(h).unwrap();
    assert!(p.is_block_level());
    let text = p.children.first().and_then(|c| c.text_content.as_deref());
    assert_eq!(text, Some("BLOCK"));
}

#[test]
fn flex_button_shrinks_to_fit_and_centres_with_auto_margins() {
    let (dom, root) = layout(
        r#"<html><body style="margin:0"><button id="b">
              Search
            </button></body></html>"#,
        "#b { display: flex; margin: 0 auto; padding: 0 10px; font-size: 16px; }",
        400.0,
    );
    let b = find_by_id(&root, &dom, "b").unwrap().dimensions.border_box();
    assert!(b.width() < 150.0, "button should shrink to fit, got {}", b.width());
    let centre = b.x() + b.width() / 2.0;
    assert!((centre - 200.0).abs() < 2.0, "button should be centred, centre={centre}");
}

#[test]
fn empty_inline_between_blocks_makes_no_line_box() {
    let (dom, root) = layout(
        r#"<html><body style="margin:0"><div id="w"><div style="height:10px"></div>
            <x-empty> <span></span> </x-empty>
            <div id="after" style="height:10px"></div></div></body></html>"#,
        "",
        400.0,
    );
    let after = find_by_id(&root, &dom, "after").unwrap().dimensions.border_box();
    assert!((after.y() - 10.0).abs() < 0.5, "empty inline added height: after.y={}", after.y());
}

#[test]
fn grid_named_lines_place_items() {
    let (dom, root) = layout(
        r#"<html><body style="margin:0"><div style="display:grid; width:300px;
              grid-template-columns: [full-start] 50px [content-start] 1fr [content-end] 50px [full-end];">
              <div id="c" style="grid-column: content; height:10px"></div>
              <div id="f" style="grid-column: full; height:10px"></div>
            </div></body></html>"#,
        "",
        300.0,
    );
    let c = find_by_id(&root, &dom, "c").unwrap().dimensions.border_box();
    let f = find_by_id(&root, &dom, "f").unwrap().dimensions.border_box();
    assert!((c.x() - 50.0).abs() < 1.0 && (c.width() - 200.0).abs() < 1.0, "content {c:?}");
    assert!((f.x()).abs() < 1.0 && (f.width() - 300.0).abs() < 1.0, "full {f:?}");
}

#[test]
fn grid_minmax_with_length_maximum() {
    let (dom, root) = layout(
        r#"<html><body style="margin:0"><div style="display:grid; width:400px;
              grid-template-columns: minmax(50px, 120px) 1fr;">
              <div id="a" style="height:10px"></div><div id="b" style="height:10px"></div>
            </div></body></html>"#,
        "",
        400.0,
    );
    let a = find_by_id(&root, &dom, "a").unwrap().dimensions.border_box();
    assert!(a.width() <= 120.5 && a.width() >= 49.5, "minmax track width {}", a.width());
}
