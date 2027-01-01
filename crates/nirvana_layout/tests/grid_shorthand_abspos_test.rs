//! CSS Grid 1: the `grid` shorthand (§7.8), grid areas as the containing block of
//! absolutely positioned children (§9.1), fit-content sizing of items that are not
//! stretched (§6.6), and `justify-content: start` leaving `auto` tracks their size.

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

fn rect(html: &str, id: &str) -> (f32, f32, f32, f32) {
    let (dom, root) = layout(html);
    let r = find(&dom, &root, id).unwrap_or_else(|| panic!("no #{id}")).dimensions.border_box();
    (r.x(), r.y(), r.width(), r.height())
}

#[test]
fn grid_shorthand_sets_rows_and_columns() {
    let (x, y, w, h) = rect(
        r#"<body style="margin:0"><div style="display:grid;grid:150px 100px / 200px 300px"><div>a</div><div>b</div><div>c</div><div id=d>d</div></div>"#,
        "d",
    );
    assert_eq!((x, y, w, h), (200.0, 150.0, 300.0, 100.0));
}

#[test]
fn grid_shorthand_areas_form_names_areas_and_row_heights() {
    let (x, y, w, h) = rect(
        r#"<body style="margin:0"><div style="display:grid;grid:'a b' 40px 'c d' 60px / 100px 200px"><div id=d style="grid-area:d">d</div></div>"#,
        "d",
    );
    assert_eq!((x, y, w, h), (100.0, 40.0, 200.0, 60.0));
}

#[test]
fn grid_shorthand_auto_flow_rows() {
    let (x, y, _, h) = rect(
        r#"<body style="margin:0"><div style="display:grid;grid:auto-flow 50px / 100px 100px"><div>a</div><div>b</div><div id=c>c</div></div>"#,
        "c",
    );
    assert_eq!((x, y, h), (0.0, 50.0, 50.0));
}

#[test]
fn grid_shorthand_auto_flow_columns() {
    let (x, y, w, _) = rect(
        r#"<body style="margin:0"><div style="display:grid;grid:30px / auto-flow 80px"><div>a</div><div id=b>b</div></div>"#,
        "b",
    );
    assert_eq!((x, y, w), (80.0, 0.0, 80.0));
}

#[test]
fn abspos_child_sits_in_its_grid_area() {
    let page = |item: &str| {
        format!(
            r#"<body style="margin:0"><div style="display:grid;position:relative;grid-template:100px 100px / 200px 300px;padding:10px"><div id=i style="position:absolute;{item}">x</div></div>"#
        )
    };
    // Auto insets: the static position is the area's start corner.
    let (x, y, _, _) = rect(&page("grid-column:2/3;grid-row:2/3"), "i");
    assert_eq!((x, y), (210.0, 110.0));
    // `inset: 0` fills the area.
    let (x, y, w, h) = rect(&page("grid-column:2/3;grid-row:2/3;inset:0"), "i");
    assert_eq!((x, y, w, h), (210.0, 110.0, 300.0, 100.0));
    // No grid lines named: the padding box is the containing block as usual.
    let (x, y, w, h) = rect(&page("inset:0"), "i");
    assert_eq!((x, y, w, h), (0.0, 0.0, 800.0, 220.0));
}

#[test]
fn non_stretched_item_is_not_squeezed_below_its_content() {
    let (_, _, w, _) = rect(
        r#"<body style="margin:0"><div style="display:grid;grid:10px / 10px"><div id=i style="justify-self:start;align-self:start"><div style="width:100px;height:100px"></div></div></div>"#,
        "i",
    );
    assert_eq!(w, 100.0);
}

#[test]
fn justify_content_start_leaves_auto_columns_their_size() {
    let (dom, root) = layout(
        r#"<body style="margin:0"><div style="display:grid;width:600px;grid-template-columns:auto auto;justify-content:start"><div id=a><div style="width:50px;height:10px"></div></div><div id=b><div style="width:70px;height:10px"></div></div></div>"#,
    );
    let a = find(&dom, &root, "a").expect("a").dimensions.border_box();
    let b = find(&dom, &root, "b").expect("b").dimensions.border_box();
    assert_eq!((a.width(), b.x(), b.width()), (50.0, 50.0, 70.0));
}

#[test]
fn grid_is_as_tall_as_its_rows() {
    // Items aligned to the start of taller rows, and a grid with no items at all.
    let (_, _, _, h) = rect(
        r#"<body style="margin:0"><div id=g style="display:grid;grid-template-rows:100px 100px;align-items:start"><div>a</div><div>b</div></div>"#,
        "g",
    );
    assert_eq!(h, 200.0);
    let (_, _, _, h) = rect(r#"<body style="margin:0"><div id=g style="display:grid;grid-template-rows:60px"></div>"#, "g");
    assert_eq!(h, 60.0);
}

#[test]
fn grid_auto_rows_sizes_implicit_rows_in_turn() {
    let (dom, root) = layout(
        r#"<body style="margin:0"><div style="display:grid;grid-auto-rows:30px 50px"><div>a</div><div id=b>b</div><div id=c>c</div></div>"#,
    );
    let b = find(&dom, &root, "b").expect("b").dimensions.border_box();
    let c = find(&dom, &root, "c").expect("c").dimensions.border_box();
    assert_eq!((b.y(), b.height(), c.y(), c.height()), (30.0, 50.0, 80.0, 30.0));
}

#[test]
fn abspos_child_is_aligned_in_its_grid_area() {
    let page = |item: &str| {
        format!(
            r#"<body style="margin:0"><div style="display:grid;position:relative;grid:100px 100px / 200px 300px"><div id=i style="position:absolute;grid-area:2/2;width:40px;height:20px;{item}"></div></div>"#
        )
    };
    assert_eq!(rect(&page("place-self:center"), "i").0, 330.0);
    assert_eq!(rect(&page("place-self:center"), "i").1, 140.0);
    assert_eq!(rect(&page("justify-self:end;align-self:end"), "i").0, 460.0);
    assert_eq!(rect(&page("justify-self:end;align-self:end"), "i").1, 180.0);
    // `safe`: too wide for the area, so it stays at the start.
    assert_eq!(rect(&page("width:350px;justify-self:safe end"), "i").0, 200.0);
    assert_eq!(rect(&page("width:350px;justify-self:end"), "i").0, 150.0);
}

#[test]
fn abspos_child_finds_a_named_grid_area() {
    let (x, y, _, _) = rect(
        r#"<body style="margin:0"><div style="display:grid;position:relative;grid:'head head' 50px 'side main' 100px / 150px 1fr"><div id=i style="position:absolute;grid-area:main;width:20px;height:20px;place-self:center"></div></div>"#,
        "i",
    );
    // The main area runs from x 150 to 800 and y 50 to 150.
    assert_eq!((x, y), (465.0, 90.0));
}

#[test]
fn percentage_width_inside_a_shrinking_flex_item_does_not_take_the_row() {
    // YouTube's channel row: the avatar grows, the buttons keep their size, and the
    // subscribe button inside them is `width: 100%` of the buttons.
    let (dom, root) = layout(
        r#"<body style="margin:0"><div style="display:flex;width:400px"><div id=head style="flex-grow:1;min-width:0;height:20px"></div><div id=btns style="display:flex;flex-shrink:0"><div style="width:100%"><div style="width:90px;height:20px"></div></div></div></div>"#,
    );
    let head = find(&dom, &root, "head").expect("head").dimensions.border_box();
    let btns = find(&dom, &root, "btns").expect("btns").dimensions.border_box();
    assert_eq!((head.width(), btns.x(), btns.width()), (310.0, 310.0, 90.0));
}
