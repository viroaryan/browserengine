use nirvana_core::geometry::Size;
use nirvana_css::parser::parse_css;
use nirvana_html::parse_html;
use nirvana_layout::box_type::LayoutBox;
use nirvana_layout::layout_document;
use nirvana_style::compute::compute_styles;

fn find_by_id<'a>(
    lbox: &'a LayoutBox,
    dom: &nirvana_dom::DomTree,
    id: &str,
) -> Option<&'a LayoutBox> {
    if let Some(nid) = lbox.node_id()
        && dom.get_attribute(nid, "id") == Some(id)
    {
        return Some(lbox);
    }
    for c in &lbox.children {
        if let Some(found) = find_by_id(c, dom, id) {
            return Some(found);
        }
    }
    None
}

#[test]
fn css_grid_fr_tracks_and_col_span_resolve_exact_widths() {
    let dom = parse_html(
        r#"<html><body style="margin:0">
          <div id="g" style="display:grid; grid-template-columns: 100px 1fr 2fr; column-gap: 10px; row-gap: 20px; width: 420px;">
            <div id="c1" style="height:30px;">A</div>
            <div id="c2" style="height:30px;">B</div>
            <div id="c3" style="height:30px;">C</div>
            <div id="c4" style="grid-column: span 2; height:30px;">Span2</div>
          </div>
        </body></html>"#,
    );
    let sheet = parse_css("");
    let styles = compute_styles(&dom, &[&sheet]);
    let root = layout_document(&dom, &styles, Size::new(420.0, 800.0)).unwrap();

    // Available after 2*10px gaps = 400px; fixed=100px -> remaining 300px split 1fr (100px) & 2fr (200px)
    let c1 = find_by_id(&root, &dom, "c1").unwrap().dimensions.border_box();
    let c2 = find_by_id(&root, &dom, "c2").unwrap().dimensions.border_box();
    let c3 = find_by_id(&root, &dom, "c3").unwrap().dimensions.border_box();
    let c4 = find_by_id(&root, &dom, "c4").unwrap().dimensions.border_box();

    assert!((c1.width() - 100.0).abs() < 1.5, "c1 width={}", c1.width());
    assert!((c2.width() - 100.0).abs() < 1.5, "c2 width={}", c2.width());
    assert!((c3.width() - 200.0).abs() < 1.5, "c3 width={}", c3.width());
    assert!((c4.width() - 210.0).abs() < 1.5, "c4 span2 width={}", c4.width());
    assert!((c4.y() - 50.0).abs() < 1.5, "c4 row2 y={}", c4.y());
}

#[test]
fn css_grid_autofit_minmax_adapts_columns_to_viewport() {
    let dom = parse_html(
        r#"<html><body style="margin:0">
          <div style="display:grid; grid-template-columns: repeat(auto-fit, minmax(150px, 1fr)); gap: 10px; width: 320px;">
            <div id="a" style="height:40px;">1</div>
            <div id="b" style="height:40px;">2</div>
            <div id="c" style="height:40px;">3</div>
          </div>
        </body></html>"#,
    );
    let sheet = parse_css("");
    let styles = compute_styles(&dom, &[&sheet]);
    let root = layout_document(&dom, &styles, Size::new(320.0, 800.0)).unwrap();

    // 320px fits 2 columns of 155px (155 + 10 + 155 = 320); 3rd item wraps to row 2
    let a = find_by_id(&root, &dom, "a").unwrap().dimensions.border_box();
    let b = find_by_id(&root, &dom, "b").unwrap().dimensions.border_box();
    let c = find_by_id(&root, &dom, "c").unwrap().dimensions.border_box();
    assert!((a.y() - b.y()).abs() < 1.0);
    assert!(b.x() > a.right());
    assert!(c.y() >= a.bottom() + 9.0);
}

#[test]
fn two_pass_absolute_containing_block_supports_bottom_right_and_inset_zero() {
    let dom = parse_html(
        r#"<html><body style="margin:0">
          <div id="card" style="position:relative; width:300px;">
            <div style="height:200px;">Body</div>
            <div id="overlay" style="position:absolute; inset: 0;"></div>
            <div id="badge" style="position:absolute; right: 10px; bottom: 12px; width: 60px; height: 24px;">Live</div>
          </div>
        </body></html>"#,
    );
    let sheet = parse_css("");
    let styles = compute_styles(&dom, &[&sheet]);
    let root = layout_document(&dom, &styles, Size::new(360.0, 800.0)).unwrap();

    let overlay = find_by_id(&root, &dom, "overlay").unwrap().dimensions.border_box();
    let badge = find_by_id(&root, &dom, "badge").unwrap().dimensions.border_box();

    assert!((overlay.width() - 300.0).abs() < 1.5, "overlay w={}", overlay.width());
    assert!((overlay.height() - 200.0).abs() < 1.5, "overlay h={}", overlay.height());
    assert!((badge.x() - 230.0).abs() < 1.5, "badge x={}", badge.x());
    assert!((badge.y() - 164.0).abs() < 1.5, "badge y={}", badge.y());
}

#[test]
fn flexbox_order_and_space_evenly_work_accurately() {
    let dom = parse_html(
        r#"<html><body style="margin:0">
          <div style="display:flex; justify-content:space-evenly; width:300px;">
            <div id="first" style="order:2; width:50px; height:20px;">2nd</div>
            <div id="second" style="order:1; width:50px; height:20px;">1st</div>
          </div>
        </body></html>"#,
    );
    let sheet = parse_css("");
    let styles = compute_styles(&dom, &[&sheet]);
    let root = layout_document(&dom, &styles, Size::new(300.0, 800.0)).unwrap();

    let first = find_by_id(&root, &dom, "first").unwrap().dimensions.border_box();
    let second = find_by_id(&root, &dom, "second").unwrap().dimensions.border_box();
    // Free space = 200px split across 3 equal gaps (~66.67px each): second at ~66.7, first at ~183.3
    assert!(second.x() < first.x(), "order:1 must precede order:2");
    assert!((second.x() - 66.67).abs() < 2.0, "second.x={}", second.x());
    assert!((first.x() - 183.33).abs() < 2.0, "first.x={}", first.x());
}
