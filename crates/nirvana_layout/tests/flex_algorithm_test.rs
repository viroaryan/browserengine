//! CSS Flexbox §9 layout algorithm. Expected boxes are what Chromium lays out for the
//! same markup (measured with getBoundingClientRect), rounded to whole pixels.

use nirvana_core::geometry::Size;
use nirvana_dom::{DomTree, NodeType};
use nirvana_html::parse_html;
use nirvana_layout::box_type::LayoutBox;
use nirvana_layout::layout_document;
use nirvana_style::compute::compute_styles;

fn find<'a>(b: &'a LayoutBox, dom: &DomTree, id: &str) -> Option<&'a LayoutBox> {
    if let Some(n) = b.node_id()
        && dom.node_type(n) == Some(NodeType::Element)
        && dom.get_attribute(n, "id") == Some(id)
    {
        return Some(b);
    }
    b.children.iter().find_map(|c| find(c, dom, id))
}

/// Lays out `body` and returns (x, y, width, height) of each id's border box, relative
/// to the element with id `c`.
fn boxes(body: &str, ids: &[&str]) -> Vec<(f32, f32, f32, f32)> {
    let html = format!(r#"<html><body style="margin:0;font:16px Arial">{body}</body></html>"#);
    let dom = parse_html(&html);
    let ua = nirvana_style::user_agent::user_agent_stylesheet();
    let styles = compute_styles(&dom, &[ua]);
    let root = layout_document(&dom, &styles, Size::new(412.0, 900.0)).unwrap();
    let c = find(&root, &dom, "c").expect("container").dimensions.border_box();
    ids.iter()
        .map(|id| {
            let b = find(&root, &dom, id).unwrap_or_else(|| panic!("no #{id}")).dimensions.border_box();
            (b.x() - c.x(), b.y() - c.y(), b.width(), b.height())
        })
        .collect()
}

fn near(got: f32, want: f32, what: &str) {
    assert!((got - want).abs() <= 1.0, "{what}: got {got}, want {want}");
}

#[test]
fn grow_shares_free_space_by_ratio() {
    let b = boxes(
        r#"<div id="c" style="display:flex;width:400px"><div id="a" style="flex:1">a</div><div id="b" style="flex:2">b</div><div id="z" style="width:50px">c</div></div>"#,
        &["a", "b", "z"],
    );
    near(b[0].2, 117.0, "flex:1 width");
    near(b[1].2, 233.0, "flex:2 width");
    near(b[1].0, 117.0, "flex:2 x");
    near(b[2].0, 350.0, "fixed x");
}

#[test]
fn shrink_is_weighted_by_base_size() {
    let b = boxes(
        r#"<div id="c" style="display:flex;width:400px"><div id="a" style="width:300px;flex-shrink:2">a</div><div id="b" style="width:300px">b</div></div>"#,
        &["a", "b"],
    );
    near(b[0].2, 167.0, "shrink 2");
    near(b[1].2, 233.0, "shrink 1");
}

#[test]
fn max_width_violation_freezes_and_redistributes() {
    let b = boxes(
        r#"<div id="c" style="display:flex;width:400px"><div id="a" style="flex:0 0 30%;padding:0 10px">p</div><div id="b" style="flex:1;max-width:100px">m</div><div id="z" style="flex:1">r</div></div>"#,
        &["a", "b", "z"],
    );
    near(b[0].2, 140.0, "30% basis + padding");
    near(b[1].2, 100.0, "clamped to max-width");
    near(b[2].2, 160.0, "takes the rest");
}

#[test]
fn auto_margin_pushes_item_to_the_end() {
    let b = boxes(r#"<div id="c" style="display:flex;width:400px"><div id="a" style="width:100px;margin-left:auto">x</div></div>"#, &["a"]);
    near(b[0].0, 300.0, "margin-left:auto x");
}

#[test]
fn wrapped_lines_grow_independently() {
    let b = boxes(
        r#"<div id="c" style="display:flex;flex-wrap:wrap;gap:10px;width:400px"><div id="a" style="flex:1 1 150px;height:20px"></div><div id="b" style="flex:1 1 150px;height:20px"></div><div id="z" style="flex:1 1 150px;height:20px"></div></div>"#,
        &["a", "b", "z"],
    );
    near(b[0].2, 195.0, "line 1 item width");
    near(b[1].0, 205.0, "line 1 second x");
    near(b[2].1, 30.0, "line 2 y");
    near(b[2].2, 400.0, "line 2 single item fills");
}

#[test]
fn row_reverse_starts_at_the_right() {
    let b = boxes(
        r#"<div id="c" style="display:flex;flex-direction:row-reverse;width:400px"><div id="a" style="width:60px">1</div><div id="b" style="width:60px">2</div></div>"#,
        &["a", "b"],
    );
    near(b[0].0, 340.0, "first item x");
    near(b[1].0, 280.0, "second item x");
}

#[test]
fn stretch_and_align_self_in_definite_height() {
    let b = boxes(
        r#"<div id="c" style="display:flex;height:80px;width:400px"><div id="a" style="width:50px">s</div><div id="b" style="width:50px;align-self:flex-end;height:20px">e</div><div id="z" style="width:50px;height:20px">f</div></div>"#,
        &["a", "b", "z"],
    );
    near(b[0].3, 80.0, "stretched height");
    near(b[1].1, 60.0, "flex-end y");
    near(b[2].3, 20.0, "fixed height not stretched");
}

/// archive.org's top nav: a 40px-high single-line row whose hidden dropdown is much
/// taller. The line stays 40px, so the logo is centred in the bar, not below it.
#[test]
fn single_line_with_definite_height_keeps_that_cross_size() {
    let b = boxes(
        r#"<div id="c" style="display:flex;height:40px;width:400px"><div id="tall" style="width:50px;height:120px"></div><div id="logo" style="display:flex;align-items:center"><span id="s" style="display:block;height:30px;width:30px"></span></div></div>"#,
        &["logo", "s"],
    );
    near(b[0].3, 40.0, "line cross size");
    near(b[1].1, 5.0, "centred child y");
}

#[test]
fn column_grow_and_space_between() {
    let b = boxes(
        r#"<div id="c" style="display:flex;flex-direction:column;height:120px;width:400px"><div id="h">head</div><div id="m" style="flex:1">body</div><div id="f">foot</div></div>"#,
        &["h", "m", "f"],
    );
    near(b[2].1 + b[2].3, 120.0, "footer ends at the bottom");
    near(b[1].3, 120.0 - b[0].3 - b[2].3, "middle takes the rest");
    let b = boxes(
        r#"<div id="c" style="display:flex;flex-direction:column;height:120px;justify-content:space-between;width:400px"><div id="t">top</div><div id="u">bottom</div></div>"#,
        &["t", "u"],
    );
    near(b[1].1 + b[1].3, 120.0, "space-between last item at the end");
}

/// `align-content` spreads lines; it must not centre the items of a single-line row.
#[test]
fn align_content_does_not_align_single_line_items() {
    let b = boxes(
        r#"<div id="c" style="display:flex;align-content:center;height:50px;width:400px"><div id="a" style="width:50px">ac</div></div>"#,
        &["a"],
    );
    near(b[0].1, 0.0, "item y");
    near(b[0].3, 50.0, "item stretched");
}

#[test]
fn flex_percent_width_wrapper_with_nowrap_child_shrinks_below_full_width() {
    let b = boxes(
        r#"<div id="c" style="display:flex;width:368px;align-items:center">
             <div id="brand" style="width:150px;flex-shrink:0">Wiki</div>
             <form id="sf" style="display:flex;width:100%;flex:1">
               <button id="btn" style="white-space:nowrap;min-width:44px">Go</button>
             </form>
             <div id="user" style="width:60px;flex-shrink:0">U</div>
           </div>"#,
        &["brand", "sf", "user"],
    );
    near(b[1].2, 158.0, "100%-width form shrinks to remaining 368 - 150 - 60 px");
    near(b[2].0, 308.0, "user icon stays inside 368px header");
}
