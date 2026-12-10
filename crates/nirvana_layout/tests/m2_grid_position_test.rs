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

#[test]
fn abs_positioned_auto_width_shrinks_to_fit_and_anchors_right() {
    let dom = parse_html(
        r#"<html><body style="margin:0">
          <div style="position:relative; width:412px; height:64px;">
            <a id="search" style="position:absolute; top:0; right:40px; display:block; padding-left:8px; padding-right:8px;">
              <svg width="24" height="24"></svg>
            </a>
            <div id="badge" style="position:absolute; bottom:0; left:0; display:grid; min-width:24px;">
              <div style="width:20px; height:20px;"></div>
            </div>
          </div>
        </body></html>"#,
    );
    let sheet = parse_css("");
    let styles = compute_styles(&dom, &[&sheet]);
    let root = layout_document(&dom, &styles, Size::new(412.0, 800.0)).unwrap();

    let search = find_by_id(&root, &dom, "search").unwrap().dimensions.border_box();
    let badge = find_by_id(&root, &dom, "badge").unwrap().dimensions.border_box();
    // Search link should shrink to 8 + 24 + 8 = 40px and anchor at 412 - 40 - 40 = 332px
    assert!(search.width() <= 45.0, "search should shrink-to-fit, got w={}", search.width());
    assert!(search.x() >= 325.0, "search should anchor right, got x={}", search.x());
    assert!(badge.width() <= 30.0, "badge should shrink to ~24px, got w={}", badge.width());
}

#[test]
fn fixed_header_clearance_ignores_invisible_skip_and_preserves_footer_with_fixed_child() {
    let dom = parse_html(
        r#"<html><body style="margin:0">
          <a id="invisible-fixed" style="position:fixed; top:4px; right:8px; left:0; height:26px; opacity:0;">Skip</a>
          <div id="header" style="height:64px;">Header</div>
          <main id="main" style="height:200px;">Main</main>
        </body></html>"#,
    );
    let sheet = parse_css("");
    let styles = compute_styles(&dom, &[&sheet]);
    let root = layout_document(&dom, &styles, Size::new(412.0, 800.0)).unwrap();
    let header = find_by_id(&root, &dom, "header").unwrap().dimensions.border_box();
    assert!(header.y() < 1.0, "opacity:0 fixed element must not shift page down, header.y={}", header.y());

    // When a real visible fixed bar triggers clearance, a parent footer containing a fixed child
    // must still shift along with siblings above it so it doesn't overlap `main`.
    let dom2 = parse_html(
        r#"<html><body style="margin:0">
          <div style="position:fixed; top:0; left:0; right:0; height:40px; background-color:#123456;">NavBar</div>
          <main id="m2" style="height:200px;">Hero text</main>
          <footer id="f2" style="height:80px;"><button style="position:fixed; bottom:8px; right:8px;">Top</button></footer>
        </body></html>"#,
    );
    let styles2 = compute_styles(&dom2, &[&sheet]);
    let root2 = layout_document(&dom2, &styles2, Size::new(412.0, 800.0)).unwrap();
    let m2 = find_by_id(&root2, &dom2, "m2").unwrap().dimensions.border_box();
    let f2 = find_by_id(&root2, &dom2, "f2").unwrap().dimensions.border_box();
    assert!(m2.y() >= 40.0, "m2 should clear visible fixed nav bar, m2.y={}", m2.y());
    assert!(f2.y() >= m2.bottom() - 0.5, "footer with fixed child must not overlap m2: m2.bottom={}, f2.y={}", m2.bottom(), f2.y());
}

#[test]
fn flex_percent_width_with_min_width_zero_shrinks_without_overflow() {
    let dom = parse_html(
        r#"<html><body style="margin:0">
          <form style="display:flex; width:412px;">
            <input id="inp" style="width:100%; min-width:0px; height:36px;">
            <button id="btn" style="width:48px; height:36px; flex-shrink:0;">Go</button>
          </form>
        </body></html>"#,
    );
    let sheet = parse_css("");
    let styles = compute_styles(&dom, &[&sheet]);
    let root = layout_document(&dom, &styles, Size::new(412.0, 800.0)).unwrap();

    let inp = find_by_id(&root, &dom, "inp").unwrap().dimensions.border_box();
    let btn = find_by_id(&root, &dom, "btn").unwrap().dimensions.border_box();
    assert!(inp.width() <= 365.0, "input must shrink below 100%, got w={}", inp.width());
    assert!(btn.right() <= 413.0, "button must stay inside 412px form, right={}", btn.right());
}

#[test]
fn replaced_image_honors_css_aspect_ratio() {
    let dom = parse_html(
        r#"<html><body style="margin:0">
          <div><img id="img-inline" src="ph.png" width="100" height="100" style="width:320px; height:auto; aspect-ratio:16/9;"></div>
          <img id="img-block" src="ph.png" width="100" height="100" style="display:block; width:320px; height:auto; aspect-ratio:16/9;">
        </body></html>"#,
    );
    let sheet = parse_css("");
    let styles = compute_styles(&dom, &[&sheet]);
    let root = layout_document(&dom, &styles, Size::new(400.0, 800.0)).unwrap();

    let inline_bb = find_by_id(&root, &dom, "img-inline").unwrap().dimensions.border_box();
    let block_bb = find_by_id(&root, &dom, "img-block").unwrap().dimensions.border_box();
    assert!((inline_bb.width() - 320.0).abs() < 1.5);
    assert!((inline_bb.height() - 180.0).abs() < 2.0, "inline img h={}", inline_bb.height());
    assert!((block_bb.width() - 320.0).abs() < 1.5);
    assert!((block_bb.height() - 180.0).abs() < 2.0, "block img h={}", block_bb.height());
}

#[test]
fn grid_auto_columns_var_and_single_colon_after_pseudo_work() {
    let css = r#"
        .carousel { display: grid; grid-auto-flow: column; grid-auto-columns: var(--cols); overflow-x: var(--sx); overflow-y: hidden; }
        .slide { height: 180px; }
        #more:after { content: "\226B"; font-size: 16px; line-height: 24px; }
    "#;
    let dom = parse_html(
        r#"<html><body style="margin:0">
          <div id="c" class="carousel" style="--cols:100%; --sx:auto;">
            <div id="s0" class="slide">A</div>
            <div id="s1" class="slide">B</div>
            <div id="s2" class="slide">C</div>
          </div>
          <div style="overflow:hidden;">
            <a id="more" style="float:right; display:block;"><span>More</span></a>
          </div>
        </body></html>"#,
    );
    let sheet = parse_css(css);
    let styles = compute_styles(&dom, &[&sheet]);
    let c_nid = find_by_id(&layout_document(&dom, &styles, Size::new(392.0, 800.0)).unwrap(), &dom, "c")
        .unwrap()
        .node_id()
        .unwrap();
    let c_style = styles.get_style(c_nid).unwrap();
    assert!(c_style.overflow_hidden && c_style.overflow_x_scroll, "overflow-x: var(--sx) failed");

    let root = layout_document(&dom, &styles, Size::new(392.0, 800.0)).unwrap();
    let s0 = find_by_id(&root, &dom, "s0").unwrap().dimensions.border_box();
    let s1 = find_by_id(&root, &dom, "s1").unwrap().dimensions.border_box();
    let more = find_by_id(&root, &dom, "more").unwrap().dimensions.border_box();
    assert!((s0.width() - 392.0).abs() < 2.0, "slide 0 w={}", s0.width());
    assert!(s1.x() >= 390.0 && (s1.width() - 392.0).abs() < 2.0, "slide 1 x={} w={}", s1.x(), s1.width());
    assert!(more.height() >= 12.0, "single-colon :after must yield non-zero height, got {}", more.height());
}

#[test]
fn grid_negative_lines_dense_packing_and_align_self() {
    let dom = parse_html(
        r#"<html><body style="margin:0">
          <div style="display:grid; grid-template-columns: repeat(3, 100px); grid-auto-flow: dense; width:300px;">
            <div id="wide" style="grid-column: 1 / -1; height:20px;">Full</div>
            <div id="skip" style="grid-column: 2 / span 2; height:40px;">Right</div>
            <div id="fill" style="height:20px; align-self: center;">Backfill</div>
            <div id="bot" style="height:20px; align-self: end;">Bottom</div>
          </div>
        </body></html>"#,
    );
    let sheet = parse_css("");
    let styles = compute_styles(&dom, &[&sheet]);
    let root = layout_document(&dom, &styles, Size::new(300.0, 400.0)).unwrap();

    let wide = find_by_id(&root, &dom, "wide").unwrap().dimensions.border_box();
    let skip = find_by_id(&root, &dom, "skip").unwrap().dimensions.border_box();
    let fill = find_by_id(&root, &dom, "fill").unwrap().dimensions.border_box();
    assert!((wide.width() - 300.0).abs() < 1.5, "1 / -1 spans all 3 cols: {wide:?}");
    assert!((skip.x() - 100.0).abs() < 1.5 && (skip.y() - 20.0).abs() < 1.5, "skip: {skip:?}");
    // Dense packing puts `fill` back into empty col 0 of row 1, centered vertically in 40px row -> y = 20 + 10 = 30
    assert!(fill.x() < 2.0, "dense backfill should move to col 0: {fill:?}");
    assert!((fill.y() - 30.0).abs() < 1.5, "align-self center inside 40px row: {fill:?}");
}

#[test]
fn absolute_box_uses_nearest_positioned_ancestor_across_static_wrappers() {
    let dom = parse_html(
        r#"<html><body style="margin:0">
          <div id="rel" style="position:relative; width:400px; height:120px;">
            <div style="width:150px; padding:10px;">
              <span>Hello <button id="abs" style="position:absolute; right:0; top:0; width:40px; height:30px;">X</button></span>
            </div>
          </div>
        </body></html>"#,
    );
    let sheet = parse_css("");
    let styles = compute_styles(&dom, &[&sheet]);
    let root = layout_document(&dom, &styles, Size::new(400.0, 800.0)).unwrap();

    let abs = find_by_id(&root, &dom, "abs").unwrap().dimensions.border_box();
    // Must anchor right:0 to #rel (right edge = 400), not the 150px static wrapper or inline span.
    assert!((abs.right() - 400.0).abs() < 1.5, "abs right={} expected 400", abs.right());
    assert!(abs.y().abs() < 1.5, "abs y={} expected 0", abs.y());
}

#[test]
fn grid_justify_self_end_shrinks_and_right_aligns_item() {
    let dom = parse_html(
        r#"<html><body style="margin:0">
          <div style="display:grid; grid-template-columns: repeat(4, 1fr); width:400px;">
            <div id="menu" style="grid-column: 1 / -1; justify-self: end; display:flex;">
              <span style="display:inline-block; width:40px; height:40px;">M</span>
            </div>
          </div>
        </body></html>"#,
    );
    let sheet = parse_css("");
    let styles = compute_styles(&dom, &[&sheet]);
    let root = layout_document(&dom, &styles, Size::new(400.0, 800.0)).unwrap();

    let menu = find_by_id(&root, &dom, "menu").unwrap().dimensions.border_box();
    assert!((menu.width() - 40.0).abs() < 1.5, "menu width={} expected 40", menu.width());
    assert!((menu.x() - 360.0).abs() < 1.5, "menu x={} expected 360", menu.x());
}

#[test]
fn absolute_auto_insets_keep_flex_and_grid_static_origin() {
    let dom = parse_html(
        r#"<html><body style="margin:0">
          <div style="height:100px;">Header</div>
          <div id="row" style="display:flex; position:relative; width:400px;">
            <div style="width:120px; height:40px;">First</div>
            <div style="display:flex; flex-direction:column; width:100px; height:40px;">
              <div id="abs_in_flex_item" style="position:absolute; width:50px; height:20px;">Label</div>
            </div>
            <div id="abs_direct_flex" style="position:absolute; width:50px; height:20px;">Direct</div>
          </div>
          <div id="grid" style="display:grid; position:relative; width:400px; grid-template-columns: 1fr;">
            <div id="abs_direct_grid" style="position:absolute; width:50px; height:20px;">GridAbs</div>
          </div>
        </body></html>"#,
    );
    let sheet = parse_css("");
    let styles = compute_styles(&dom, &[&sheet]);
    let root = layout_document(&dom, &styles, Size::new(400.0, 800.0)).unwrap();

    let item_abs = find_by_id(&root, &dom, "abs_in_flex_item").unwrap().dimensions.border_box();
    let direct_flex = find_by_id(&root, &dom, "abs_direct_flex").unwrap().dimensions.border_box();
    let direct_grid = find_by_id(&root, &dom, "abs_direct_grid").unwrap().dimensions.border_box();
    assert!((item_abs.x() - 120.0).abs() < 1.5, "item_abs x={} expected 120", item_abs.x());
    assert!((item_abs.y() - 100.0).abs() < 1.5, "item_abs y={} expected 100", item_abs.y());
    assert!((direct_flex.y() - 100.0).abs() < 1.5, "direct_flex y={} expected 100", direct_flex.y());
    assert!((direct_grid.y() - 140.0).abs() < 1.5, "direct_grid y={} expected 140", direct_grid.y());
}

#[test]
fn inline_block_whitespace_and_absolute_after_pseudo_work() {
    let dom = parse_html(
        r#"<html><body style="margin:0">
          <div id="sel_wrap" class="frm__select">
            <select style="display:block; width:160px; height:38px; margin:0; padding:0; border:0;">
              <option>All</option>
            </select>
          </div>
        </body></html>"#,
    );
    let sheet = parse_css(
        r#"
        .frm__select { display: inline-block; position: relative; width: 145px; overflow: hidden; }
        .frm__select::after { content: "v"; position: absolute; right: 10px; top: 10px; font-size: 12px; }
        "#,
    );
    let styles = compute_styles(&dom, &[&sheet]);
    let root = layout_document(&dom, &styles, Size::new(400.0, 800.0)).unwrap();

    let wrap = find_by_id(&root, &dom, "sel_wrap").unwrap();
    // Wrapper should not invent leading/trailing line boxes inside inline-block around block child.
    assert!(
        (wrap.dimensions.border_box().height() - 38.0).abs() < 2.0,
        "wrap height={} expected ~38",
        wrap.dimensions.border_box().height()
    );
    let after_box = wrap
        .children
        .iter()
        .find(|c| matches!(c.box_type, nirvana_layout::box_type::BoxType::PseudoElement { after: true, .. }))
        .expect("after pseudo box");
    let ab = after_box.dimensions.border_box();
    assert!((ab.right() - 135.0).abs() < 2.5, "after right={} expected ~135 (right:10px of 145)", ab.right());
    assert!((ab.y() - 10.0).abs() < 2.5, "after y={} expected ~10", ab.y());
}

#[test]
fn grid_svg_percent_height_scales_from_viewbox() {
    let dom = parse_html(
        r#"<html><body style="margin:0">
          <div style="display:grid; height:18px; width:200px;">
            <svg id="logo" viewBox="0 0 104 27" style="display:block; height:100%; width:auto; justify-self:center;">
              <path d="M0 0h104v27H0z"/>
            </svg>
          </div>
        </body></html>"#,
    );
    let sheet = parse_css("");
    let styles = compute_styles(&dom, &[&sheet]);
    let root = layout_document(&dom, &styles, Size::new(400.0, 800.0)).unwrap();

    let svg = find_by_id(&root, &dom, "logo").unwrap().dimensions.border_box();
    let expected_w = 18.0 * (104.0 / 27.0);
    assert!((svg.height() - 18.0).abs() < 1.0, "svg height={} expected 18", svg.height());
    assert!((svg.width() - expected_w).abs() < 1.5, "svg width={} expected {}", svg.width(), expected_w);
}

#[test]
fn absolute_child_in_centered_flex_column_uses_flex_static_center() {
    let dom = parse_html(
        r#"<html><body style="margin:0">
          <div id="col" style="display:flex; flex-direction:column; align-items:center; width:120px; height:60px; position:relative;">
            <span id="lbl" style="position:absolute; bottom:-8px;">For You</span>
          </div>
        </body></html>"#,
    );
    let sheet = parse_css("");
    let styles = compute_styles(&dom, &[&sheet]);
    let root = layout_document(&dom, &styles, Size::new(400.0, 800.0)).unwrap();

    let lbl = find_by_id(&root, &dom, "lbl").unwrap().dimensions.border_box();
    let center_x = lbl.x() + lbl.width() * 0.5;
    assert!((center_x - 60.0).abs() < 2.0, "expected horizontal center ~60, got {center_x} (x={}, w={})", lbl.x(), lbl.width());
    assert!((lbl.bottom() - 68.0).abs() < 2.0, "expected bottom ~68 (60 - (-8)), got {}", lbl.bottom());
}

#[test]
fn button_empty_block_before_and_inline_with_absolute_child_layout_correctly() {
    let dom = parse_html(
        r##"<html><body style="margin:0; width:400px;">
            <nav style="display:grid; grid-template-columns:1fr min-content; width:400px;">
              <div>Logo</div>
              <button id="menu" style="padding:10px; border:0;"></button>
            </nav>
            <h3 style="margin:0; font-size:20px; width:400px;">
              <a id="lnk" href="#"><span id="s1">RFC 10096:</span><span style="position:absolute; right:10px; width:14px; height:14px;"></span></a>
              <span id="s2">Hello World</span>
            </h3>
        </body></html>"##,
    );
    let sheet = parse_css(
        "#menu::before { content: ''; display: block; width: 24px; height: 24px; }",
    );
    let styles = compute_styles(&dom, &[&sheet]);
    let root = layout_document(&dom, &styles, Size::new(400.0, 800.0)).unwrap();

    // Button with empty display:block ::before must include the 24px icon + 20px padding = 44px
    let menu = find_by_id(&root, &dom, "menu").unwrap().dimensions.border_box();
    assert!(menu.width() >= 43.0, "expected menu button width >= 44px, got {}", menu.width());

    // Out-of-flow absolute child inside inline <a> must NOT force following <span> onto a new line
    let s1 = find_by_id(&root, &dom, "s1").unwrap().dimensions.border_box();
    let s2 = find_by_id(&root, &dom, "s2").unwrap().dimensions.border_box();
    assert!((s1.y() - s2.y()).abs() < 4.0, "expected s1 and s2 on same line, got y1={} y2={}", s1.y(), s2.y());
}
