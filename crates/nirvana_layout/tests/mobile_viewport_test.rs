use nirvana_core::geometry::{Point, Rect, Size};
use nirvana_css::parser::parse_css;
use nirvana_dom::{DomTree, NodeId, NodeType};
use nirvana_html::parse_html;
use nirvana_layout::box_type::{BoxType, LayoutBox};
use nirvana_layout::dimensions::{Dimensions, EdgeSizes};
use nirvana_layout::layout_document_with_context;
use nirvana_layout::mobile_viewport::{
    dismantle_layout_tree_iterative, select_responsive_image_candidate, AxisLockConfig,
    AxisLockGestureArbiter, AxisLockState, CssViewportUnit, DeviceViewportEnvironment,
    EdgeGestureConfig, EdgeGestureConflictResolver, EdgeGestureDecision, FixedStickyViewportGuard,
    FragmentScrollTargetSolver, ImeOcclusionState, InteractiveWidgetMode, KeyboardAvoidanceSolver,
    MetaViewportSpec, MobileDeviceProfile, MobileScrollIndicatorSolver, MobileTextAutosizer,
    MobileViewportGuard, MobileViewportPipeline, ResponsiveViewportResolver, SafeAreaEnvResolver,
    SafeAreaInsets, ScreenOrientation, ScrollBounds, ScrollChainRegistry, ScrollInputDelta,
    ScrollIntoViewOptions, ScrollLogicalPosition, ScrollSnapMode, ScrollViewportSyncState,
    TapTargetIssueKind, TextAutosizeConfig, TouchTargetAnalyzer, ViewportContainmentConfig,
    ViewportFit, ViewportLengthSpec, ViewportScaleSpec, ViewportTransitionAction,
    ViewportUnitTable, ViewportZoomState, plan_viewport_revalidation,
    resolve_horizontal_snap_target,
};
use nirvana_layout::tree_builder::LayoutContext;
use nirvana_style::compute::{compute_styles_with_viewport, StyleTree};
use nirvana_style::user_agent::user_agent_stylesheet;
use nirvana_style::values::Direction;

fn find_first_tag(dom: &DomTree, tag: &str) -> NodeId {
    let mut stack = vec![dom.root_id()];
    while let Some(id) = stack.pop() {
        if dom.node_type(id) == Some(NodeType::Element)
            && dom
                .tag_name(id)
                .is_some_and(|t| t.eq_ignore_ascii_case(tag))
        {
            return id;
        }
        for c in dom.children(id).into_iter().rev() {
            stack.push(c);
        }
    }
    panic!("element <{tag}> not found in DOM");
}

fn find_by_id_attr(dom: &DomTree, id_attr: &str) -> NodeId {
    let mut stack = vec![dom.root_id()];
    while let Some(id) = stack.pop() {
        if dom.node_type(id) == Some(NodeType::Element)
            && dom.get_attribute(id, "id") == Some(id_attr)
        {
            return id;
        }
        for c in dom.children(id).into_iter().rev() {
            stack.push(c);
        }
    }
    panic!("element with id=\"{id_attr}\" not found in DOM");
}

fn find_layout_box_by_node(root: &LayoutBox, node_id: NodeId) -> Option<&LayoutBox> {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.node_id() == Some(node_id)
            && !matches!(node.box_type, BoxType::PseudoElement { .. })
        {
            return Some(node);
        }
        for c in node.children.iter().rev() {
            stack.push(c);
        }
    }
    None
}

fn layout_html_mobile(
    html: &str,
    extra_css: &str,
    viewport: Size,
    ctx_setup: impl FnOnce(&DomTree, &mut LayoutContext),
) -> (DomTree, StyleTree, LayoutBox) {
    let dom = parse_html(html);
    let ua = user_agent_stylesheet();
    let style_tree = if extra_css.trim().is_empty() {
        compute_styles_with_viewport(&dom, &[ua], viewport.width, viewport.height)
    } else {
        let sheet = parse_css(extra_css);
        compute_styles_with_viewport(&dom, &[ua, &sheet], viewport.width, viewport.height)
    };
    let mut ctx = LayoutContext {
        viewport_width: viewport.width,
        ..LayoutContext::default()
    };
    ctx_setup(&dom, &mut ctx);
    let layout_root =
        layout_document_with_context(&dom, &style_tree, viewport, &ctx).expect("layout root");
    (dom, style_tree, layout_root)
}

#[test]
fn test_real_html_css_2000px_image_aspect_ratio_clamped() {
    let html = r#"
        <html>
          <head><meta name="viewport" content="width=device-width, initial-scale=1.0"></head>
          <body style="margin: 0;">
            <div><img id="hero" src="hero.jpg" style="width: 2000px;"></div>
          </body>
        </html>
    "#;
    let vp = Size::new(390.0, 844.0);
    let (dom, style_tree, mut root) = layout_html_mobile(html, "", vp, |d, ctx| {
        let img = find_by_id_attr(d, "hero");
        ctx.image_dimensions.insert(img, (2000.0, 1000.0));
    });

    let guard = MobileViewportGuard::for_viewport(390.0, 844.0);
    let audit = guard.analyze(&dom, &style_tree, &root).expect("audit");
    assert!(audit.extent.max_scroll_x > 1000.0);

    let report = guard
        .enforce_and_measure(&dom, &style_tree, &mut root)
        .expect("enforce");
    assert_eq!(report.extent.max_scroll_x, 0.0);
    assert!(report.extent.doc_w <= 390.0);
    assert!(report.horizontal_locked_to_viewport);
    assert!(report.class_histogram.unconstrained_replaced >= 1);

    let img_id = find_by_id_attr(&dom, "hero");
    let img_box = find_layout_box_by_node(&root, img_id).expect("img box");
    let bb = img_box.dimensions.border_box();
    assert!(bb.right() <= 390.0 + 0.01);
    assert!((bb.width() - 390.0).abs() < 0.5);
    // 2:1 aspect ratio preserved: 390 -> 195 height.
    assert!((bb.height() - 195.0).abs() < 0.5);
}

#[test]
fn test_real_html_css_video_iframe_svg_replaced_media_contained() {
    let html = r#"
        <html><body style="margin: 0;">
            <video id="vid" style="width: 1280px; height: 720px;"></video>
            <iframe id="frame" style="width: 1000px; height: 500px;"></iframe>
            <svg id="vec" width="900" height="300"></svg>
        </body></html>
    "#;
    let vp = Size::new(360.0, 800.0);
    let (dom, style_tree, mut root) = layout_html_mobile(html, "", vp, |_, _| {});

    let guard = MobileViewportGuard::for_viewport(360.0, 800.0);
    let report = guard
        .enforce_and_measure(&dom, &style_tree, &mut root)
        .expect("enforce");
    assert_eq!(report.extent.max_scroll_x, 0.0);
    assert_eq!(report.extent.doc_w, 360.0);

    for id_name in ["vid", "frame", "vec"] {
        let nid = find_by_id_attr(&dom, id_name);
        let b = find_layout_box_by_node(&root, nid).expect("replaced box");
        assert!(
            b.dimensions.border_box().right() <= 360.01,
            "{id_name} exceeded viewport: {:?}",
            b.dimensions.border_box()
        );
    }
}

#[test]
fn test_real_html_css_100vw_plus_padding_and_border_bloat_eliminated() {
    let html = r#"
        <html><body style="margin: 0;">
            <section id="hero" style="width: 100vw; padding: 24px; border: 6px solid #111;">
                Full bleed mobile banner with content-box padding bloat
            </section>
        </body></html>
    "#;
    let vp = Size::new(390.0, 844.0);
    let (dom, style_tree, mut root) = layout_html_mobile(html, "", vp, |_, _| {});

    let hero_id = find_by_id_attr(&dom, "hero");
    let raw_bb = find_layout_box_by_node(&root, hero_id)
        .unwrap()
        .dimensions
        .border_box();
    // 390 + 48 + 12 = 450px before containment!
    assert!(raw_bb.width() > 440.0);

    let guard = MobileViewportGuard::for_viewport(390.0, 844.0);
    let report = guard
        .enforce_and_measure(&dom, &style_tree, &mut root)
        .expect("enforce");

    assert_eq!(report.extent.max_scroll_x, 0.0);
    assert_eq!(report.extent.doc_w, 390.0);
    assert!(report.class_histogram.viewport_unit_padding_bloat >= 1);

    let clamped_bb = find_layout_box_by_node(&root, hero_id)
        .unwrap()
        .dimensions
        .border_box();
    assert!(clamped_bb.width() <= 390.0 + 0.01);
    assert!(clamped_bb.right() <= 390.0 + 0.01);
}

#[test]
fn test_real_html_css_negative_left_sr_only_and_clip_excluded_from_scroll_extent() {
    let css = r#"
        .sr-offscreen {
            position: absolute;
            left: -600px;
            width: 900px;
            height: 40px;
            overflow: hidden;
        }
        .indent-hidden {
            text-indent: -9999px;
            overflow: hidden;
            width: 800px;
            height: 24px;
            white-space: nowrap;
        }
        .clipped-skip {
            position: absolute;
            width: 1200px;
            height: 40px;
            clip-path: inset(50%);
            left: 0px;
        }
    "#;
    let html = r##"
        <html><body style="margin: 0;">
            <a id="skip" class="sr-offscreen" href="#main">Skip directly to main article content with very long accessible description</a>
            <div id="indentbox" class="indent-hidden">Long screen-reader-only indented label that overflows horizontally</div>
            <div id="clipbox" class="clipped-skip">Hidden decorative element</div>
            <main style="padding: 16px;">Normal mobile body text</main>
        </body></html>
    "##;
    let vp = Size::new(390.0, 844.0);
    let (dom, style_tree, mut root) = layout_html_mobile(html, css, vp, |_, _| {});

    let guard = MobileViewportGuard::for_viewport(390.0, 844.0);
    let report = guard
        .enforce_and_measure(&dom, &style_tree, &mut root)
        .expect("enforce");

    assert_eq!(report.extent.max_scroll_x, 0.0);
    assert_eq!(report.extent.min_scroll_x, 0.0);
    assert_eq!(report.extent.doc_w, 390.0);
    assert!(report.offscreen_decorative_ignored >= 2);
    assert!(report.class_histogram.offscreen_decorative >= 2);
}

#[test]
fn test_real_html_css_explicit_overflow_x_auto_carousel_preserved_while_page_locked() {
    let css = r#"
        .carousel {
            overflow-x: auto;
            width: 100%;
            display: block;
        }
        .track {
            display: flex;
            width: 1400px;
        }
        .card {
            width: 260px;
            height: 120px;
            flex-shrink: 0;
        }
    "#;
    let html = r#"
        <html><body style="margin: 0;">
            <header>Mobile News</header>
            <div id="carousel" class="carousel">
                <div class="track">
                    <div class="card">Card 1</div>
                    <div class="card">Card 2</div>
                    <div class="card">Card 3</div>
                    <div class="card">Card 4</div>
                    <div class="card">Card 5</div>
                </div>
            </div>
            <article style="height: 1600px;">Long vertical article body</article>
        </body></html>
    "#;
    let vp = Size::new(390.0, 844.0);
    let (dom, style_tree, mut root) = layout_html_mobile(html, css, vp, |_, _| {});

    let guard = MobileViewportGuard::for_viewport(390.0, 844.0);
    let report = guard
        .enforce_and_measure(&dom, &style_tree, &mut root)
        .expect("enforce");

    assert_eq!(report.extent.max_scroll_x, 0.0);
    assert_eq!(report.extent.doc_w, 390.0);
    assert!(report.extent.max_scroll_y > 800.0);
    assert_eq!(report.inner_scrollers.len(), 1);

    let carousel_id = find_by_id_attr(&dom, "carousel");
    let scroller = &report.inner_scrollers[0];
    assert_eq!(scroller.node_id, Some(carousel_id));
    assert!(scroller.allows_x_scroll);
    assert!(scroller.viewport_frame.width() <= 390.01);
    assert!(scroller.content_scroll_width >= 1300.0);
    assert!(scroller.max_scroll_x >= 900.0);
}

#[test]
fn test_real_html_css_wide_multi_column_table_contained_with_inner_scroll() {
    let html = r#"
        <html><body style="margin: 0;">
            <table id="stats">
                <tr>
                    <td style="width: 260px;">Col 1</td>
                    <td style="width: 260px;">Col 2</td>
                    <td style="width: 260px;">Col 3</td>
                    <td style="width: 260px;">Col 4</td>
                    <td style="width: 260px;">Col 5</td>
                    <td style="width: 260px;">Col 6</td>
                    <td style="width: 260px;">Col 7</td>
                </tr>
            </table>
        </body></html>
    "#;
    let vp = Size::new(390.0, 844.0);
    let (dom, style_tree, mut root) = layout_html_mobile(html, "", vp, |_, _| {});

    let guard = MobileViewportGuard::for_viewport(390.0, 844.0);
    let report = guard
        .enforce_and_measure(&dom, &style_tree, &mut root)
        .expect("enforce");

    assert_eq!(report.extent.max_scroll_x, 0.0);
    assert_eq!(report.extent.doc_w, 390.0);
    let table_id = find_by_id_attr(&dom, "stats");
    let table_box = find_layout_box_by_node(&root, table_id).unwrap();
    assert!(table_box.dimensions.border_box().width() <= 390.01);
}

#[test]
fn test_real_html_css_narrow_table_proportionally_scaled() {
    let html = r#"
        <html><body style="margin: 0;">
            <table id="mini" style="width: 480px;">
                <tr>
                    <td style="width: 160px;">A</td>
                    <td style="width: 160px;">B</td>
                    <td style="width: 160px;">C</td>
                </tr>
            </table>
        </body></html>
    "#;
    let vp = Size::new(390.0, 844.0);
    let (dom, style_tree, mut root) = layout_html_mobile(html, "", vp, |_, _| {});

    let guard = MobileViewportGuard::for_viewport(390.0, 844.0);
    let report = guard
        .enforce_and_measure(&dom, &style_tree, &mut root)
        .expect("enforce");

    assert_eq!(report.extent.max_scroll_x, 0.0);
    assert!(report.inner_scrollers.is_empty());
    let table_id = find_by_id_attr(&dom, "mini");
    let table_box = find_layout_box_by_node(&root, table_id).unwrap();
    assert!(table_box.dimensions.border_box().right() <= 390.01);
}

#[test]
fn test_real_html_css_wide_pre_and_code_blocks_contained() {
    let long_code = "fn super_long_mobile_overflow_function_name_without_breaks(arg_one: usize, arg_two: usize, arg_three: usize, arg_four: usize, arg_five: usize) -> usize { arg_one + arg_two + arg_three + arg_four + arg_five }";
    let html = format!(
        r#"<html><body style="margin: 0;">
            <pre id="snippet"><code>{long_code}</code></pre>
        </body></html>"#
    );
    let vp = Size::new(360.0, 800.0);
    let (dom, style_tree, mut root) = layout_html_mobile(&html, "", vp, |_, _| {});

    let guard = MobileViewportGuard::for_viewport(360.0, 800.0);
    let report = guard
        .enforce_and_measure(&dom, &style_tree, &mut root)
        .expect("enforce");

    assert_eq!(report.extent.max_scroll_x, 0.0);
    assert_eq!(report.extent.doc_w, 360.0);
    let pre_id = find_by_id_attr(&dom, "snippet");
    let pre_box = find_layout_box_by_node(&root, pre_id).unwrap();
    assert!(pre_box.dimensions.border_box().width() <= 360.01);
}

#[test]
fn test_real_html_css_non_wrapping_button_and_anchor_wrapped() {
    let html = r#"
        <html><body style="margin: 0;">
            <button id="cta" style="white-space: nowrap; padding: 12px 16px;">
                Continue to Secure Mobile Checkout and Confirm Subscription Preferences Today
            </button>
            <a id="link" style="white-space: nowrap; display: inline-block;" href="/docs">
                VeryLongUnwrappedNavigationLinkTitleThatWouldOtherwiseOverflowAMobilePhoneScreen
            </a>
        </body></html>
    "#;
    let vp = Size::new(360.0, 800.0);
    let (dom, style_tree, mut root) = layout_html_mobile(html, "", vp, |_, _| {});

    let guard = MobileViewportGuard::for_viewport(360.0, 800.0);
    let report = guard
        .enforce_and_measure(&dom, &style_tree, &mut root)
        .expect("enforce");

    assert_eq!(report.extent.max_scroll_x, 0.0);
    assert_eq!(report.extent.doc_w, 360.0);

    for id_name in ["cta", "link"] {
        let nid = find_by_id_attr(&dom, id_name);
        let b = find_layout_box_by_node(&root, nid).unwrap();
        assert!(b.dimensions.border_box().right() <= 360.01);
        for run in &b.text_runs {
            assert!(run.rect.right() <= 360.01);
        }
    }
}

#[test]
fn test_real_html_css_unwrapped_flex_row_reflowed_within_mobile_bounds() {
    let css = r#"
        .row { display: flex; gap: 12px; }
        .pill { width: 160px; height: 48px; flex-shrink: 0; }
    "#;
    let html = r#"
        <html><body style="margin: 0;">
            <div id="flexrow" class="row">
                <div class="pill">Alpha</div>
                <div class="pill">Beta</div>
                <div class="pill">Gamma</div>
                <div class="pill">Delta</div>
                <div class="pill">Epsilon</div>
            </div>
        </body></html>
    "#;
    let vp = Size::new(390.0, 844.0);
    let (dom, style_tree, mut root) = layout_html_mobile(html, css, vp, |_, _| {});

    let row_id = find_by_id_attr(&dom, "flexrow");
    let before_h = find_layout_box_by_node(&root, row_id)
        .unwrap()
        .dimensions
        .border_box()
        .height();

    let guard = MobileViewportGuard::for_viewport(390.0, 844.0);
    let report = guard
        .enforce_and_measure(&dom, &style_tree, &mut root)
        .expect("enforce");

    assert_eq!(report.extent.max_scroll_x, 0.0);
    assert_eq!(report.extent.doc_w, 390.0);
    assert!(report.class_histogram.unwrapped_flex_row >= 1);

    let row_box = find_layout_box_by_node(&root, row_id).unwrap();
    assert!(row_box.dimensions.border_box().right() <= 390.01);
    assert!(row_box.dimensions.border_box().height() > before_h);
    for child in &row_box.children {
        assert!(child.dimensions.border_box().right() <= 390.01);
    }
}

#[test]
fn test_real_html_css_wide_grid_tracks_contained() {
    let html = r#"
        <html><body style="margin: 0;">
            <div id="grid" style="display: grid; grid-template-columns: 280px 280px 280px;">
                <div>G1</div>
                <div>G2</div>
                <div>G3</div>
            </div>
        </body></html>
    "#;
    let vp = Size::new(390.0, 844.0);
    let (dom, style_tree, mut root) = layout_html_mobile(html, "", vp, |_, _| {});

    let guard = MobileViewportGuard::for_viewport(390.0, 844.0);
    let report = guard
        .enforce_and_measure(&dom, &style_tree, &mut root)
        .expect("enforce");

    assert_eq!(report.extent.max_scroll_x, 0.0);
    assert_eq!(report.extent.doc_w, 390.0);
    let grid_id = find_by_id_attr(&dom, "grid");
    let grid_box = find_layout_box_by_node(&root, grid_id).unwrap();
    assert!(grid_box.dimensions.border_box().right() <= 390.01);
    for c in &grid_box.children {
        assert!(c.dimensions.border_box().right() <= 390.01);
    }
}

#[test]
fn test_subpixel_bleed_tolerance_snaps_max_scroll_x_to_zero() {
    let dom = parse_html("<html><body><div></div></body></html>");
    let style_tree = StyleTree::default();

    let mut root = LayoutBox::new(BoxType::BlockNode(find_first_tag(&dom, "html")));
    root.dimensions.content = Rect::new(0.0, 0.0, 390.0, 844.0);

    let mut child = LayoutBox::new(BoxType::BlockNode(find_first_tag(&dom, "div")));
    // Accidental 0.75px rounding overhang beyond 390.0.
    child.dimensions.content = Rect::new(0.0, 0.0, 390.75, 100.0);
    root.children.push(child);

    let guard = MobileViewportGuard::new(ViewportContainmentConfig {
        viewport_width: 390.0,
        viewport_height: 844.0,
        bleed_tolerance_px: 1.0,
        ..ViewportContainmentConfig::default()
    });

    // Analyze without mutation: tolerance still snaps accidental subpixel bleed to 0.0.
    let audit = guard.analyze(&dom, &style_tree, &root).expect("audit");
    assert_eq!(audit.extent.max_scroll_x, 0.0);
    assert_eq!(audit.extent.doc_w, 390.0);
    assert!((audit.extent.snapped_bleed_px - 0.75).abs() < 0.01);

    // Enforcement also snaps the box itself cleanly back to 390.0.
    let enforced = guard
        .enforce_and_measure(&dom, &style_tree, &mut root)
        .expect("enforce");
    assert_eq!(enforced.extent.max_scroll_x, 0.0);
    assert!(root.children[0].dimensions.border_box().right() <= 390.001);
}

#[test]
fn test_root_html_body_overflow_x_hidden_clip_honored() {
    let html = r#"
        <html>
          <body style="margin: 0; overflow-x: hidden;">
            <div style="width: 1400px; height: 2200px;">Clipped wide hero</div>
          </body>
        </html>
    "#;
    let vp = Size::new(390.0, 844.0);
    let (dom, style_tree, root) = layout_html_mobile(html, "", vp, |_, _| {});

    let guard = MobileViewportGuard::for_viewport(390.0, 844.0);
    let audit = guard.analyze(&dom, &style_tree, &root).expect("audit");
    assert_eq!(audit.extent.max_scroll_x, 0.0);
    assert_eq!(audit.extent.doc_w, 390.0);
    assert!(audit.extent.doc_h >= 2200.0);
    assert!(audit.extent.max_scroll_y >= 1356.0);
}

#[test]
fn test_rtl_document_and_rtl_inner_scroller_bounds_and_clamping() {
    let html = r#"
        <html dir="rtl">
          <body style="margin: 0; direction: rtl;">
            <div id="rtl_carousel" style="overflow-x: auto; direction: rtl; width: 390px; height: 120px;">
              <div style="width: 900px; height: 80px;">RTL content</div>
            </div>
          </body>
        </html>
    "#;
    let vp = Size::new(390.0, 844.0);
    let (dom, style_tree, mut root) = layout_html_mobile(html, "", vp, |_, _| {});

    let guard = MobileViewportGuard::new(ViewportContainmentConfig {
        viewport_width: 390.0,
        viewport_height: 844.0,
        direction: Direction::Rtl,
        ..ViewportContainmentConfig::default()
    });
    let report = guard
        .enforce_and_measure(&dom, &style_tree, &mut root)
        .expect("enforce");
    assert_eq!(report.extent.direction, Direction::Rtl);
    assert_eq!(report.extent.min_scroll_x, 0.0);
    assert_eq!(report.extent.max_scroll_x, 0.0);

    // Verify RTL ScrollBounds & AxisLockGestureArbiter clamping `[min_x, 0.0]`.
    let rtl_bounds = ScrollBounds::rtl(-640.0, 1200.0);
    assert_eq!(rtl_bounds.clamp_offset(120.0, 10.0), Point::new(0.0, 10.0));
    assert_eq!(
        rtl_bounds.clamp_offset(-999.0, 50.0),
        Point::new(-640.0, 50.0)
    );

    let mut arbiter = AxisLockGestureArbiter::default();
    let mut pos = Point::ZERO;
    arbiter.process_delta(ScrollInputDelta::touch_begin(200.0, 200.0), &rtl_bounds, pos);
    // Swiping rightward past 0.0 clamps cleanly at 0.0.
    let s1 = arbiter.process_delta(
        ScrollInputDelta::touch(80.0, 0.0, 280.0, 200.0),
        &rtl_bounds,
        pos,
    );
    assert_eq!(s1.new_offset.x, 0.0);
    assert!(s1.hit_right_edge);

    // Swiping leftward moves into negative RTL scroll space.
    arbiter.reset_gesture();
    let s2 = arbiter.process_delta(
        ScrollInputDelta::touch(-250.0, 2.0, 50.0, 200.0),
        &rtl_bounds,
        pos,
    );
    pos = s2.new_offset;
    assert_eq!(s2.axis_lock, AxisLockState::LockedHorizontal);
    assert_eq!(pos.x, -250.0);
    assert_eq!(pos.y, 0.0);

    // Verify RTL horizontal thumb starts near right edge at offset 0 and moves left as offset -> min_x.
    let solver = MobileScrollIndicatorSolver::default();
    let ind_start = solver.compute(Rect::new(0.0, 0.0, 390.0, 844.0), &rtl_bounds, Point::ZERO, None);
    let ind_mid = solver.compute(Rect::new(0.0, 0.0, 390.0, 844.0), &rtl_bounds, Point::new(-320.0, 0.0), None);
    assert!(ind_start.horizontal.visible);
    assert!(ind_mid.horizontal.thumb_rect.x() < ind_start.horizontal.thumb_rect.x());
}

#[test]
fn test_meta_viewport_standard_and_dom_multi_tag_merge() {
    let html = r#"
        <html>
          <head>
            <meta name="viewport" content="width=device-width, initial-scale=1.0">
            <meta name="viewport" content="viewport-fit=cover; interactive-widget=resizes-content, minimum-scale=1.0, maximum-scale=3.0">
          </head>
          <body></body>
        </html>
    "#;
    let dom = parse_html(html);
    let env = MobileDeviceProfile::StandardPhonePortrait.to_environment();
    let resolver = ResponsiveViewportResolver::new();
    let metrics = resolver.resolve_from_dom(&dom, &env);

    // StandardPhonePortrait: 1170 / 3.0 = 390 DIP width, 2532 / 3.0 = 844 DIP height.
    assert!((metrics.layout_viewport_width - 390.0).abs() < 0.01);
    assert_eq!(metrics.viewport_fit, ViewportFit::Cover);
    assert_eq!(
        metrics.interactive_widget,
        InteractiveWidgetMode::ResizesContent
    );
    assert_eq!(metrics.effective_safe_area.top, 47.0);
    assert_eq!(metrics.effective_safe_area.bottom, 34.0);
    assert!((metrics.initial_scale - 1.0).abs() < 0.001);
    assert!((metrics.max_scale - 3.0).abs() < 0.001);
    assert!(metrics.css_svh_px < metrics.css_lvh_px);
    assert!((metrics.css_vw_px - 3.9).abs() < 0.01);
}

#[test]
fn test_meta_viewport_pathological_nan_inf_negative_extreme_values() {
    let pathological = "width=-500, height=NaN, initial-scale=9999, minimum-scale=4.5, maximum-scale=0.3, user-scalable=banana, viewport-fit=invalid, interactive-widget=bogus, unknown-prop=123";
    let spec = MetaViewportSpec::parse(pathological);
    assert_eq!(spec.width, ViewportLengthSpec::Auto);
    assert_eq!(spec.height, ViewportLengthSpec::Auto);
    assert_eq!(spec.initial_scale, ViewportScaleSpec::Value(10.0));
    assert!(!spec.diagnostics.is_empty());

    let env = MobileDeviceProfile::CompactPhonePortrait.to_environment();
    let resolver = ResponsiveViewportResolver::new();
    let metrics = resolver.resolve(&spec, &env);

    assert!(metrics.layout_viewport_width.is_finite() && metrics.layout_viewport_width > 0.0);
    assert!(metrics.layout_viewport_height.is_finite() && metrics.layout_viewport_height > 0.0);
    assert!(metrics.visual_viewport_width.is_finite() && metrics.visual_viewport_width > 0.0);
    assert!(metrics.visual_viewport_height.is_finite() && metrics.visual_viewport_height > 0.0);
    assert!(metrics.min_scale <= metrics.max_scale);
    assert!(metrics.initial_scale >= metrics.min_scale && metrics.initial_scale <= metrics.max_scale);
    assert!(metrics.clamped_by_guard);

    // Also test extreme giant numeric width `999999999` and `0`.
    let extreme = resolver.resolve_from_content("width=999999999, initial-scale=0.00001", &env);
    assert!(extreme.layout_viewport_width <= 10_000.0);
    assert!(extreme.initial_scale >= 0.25);

    let zero_spec = resolver.resolve_from_content("width=0, height=-10", &env);
    assert!(zero_spec.layout_viewport_width >= 120.0);
    assert!(zero_spec.layout_viewport_height >= 120.0);
}

#[test]
fn test_meta_viewport_fit_contain_vs_cover_and_ime_modes() {
    let mut env = MobileDeviceProfile::LargePhonePortrait.to_environment();
    env.ime = ImeOcclusionState {
        visible: true,
        keyboard_height_px: 300.0,
        floating: false,
    };

    let resolver = ResponsiveViewportResolver::new();

    let vis_mode = resolver.resolve_from_content(
        "width=device-width, initial-scale=1.0, viewport-fit=contain, interactive-widget=resizes-visual",
        &env,
    );
    assert_eq!(vis_mode.effective_safe_area, SafeAreaInsets::default());
    // Visual height shrunk by IME, layout height unshrunk!
    assert!(vis_mode.visual_viewport_height < vis_mode.layout_viewport_height - 200.0);

    let content_mode = resolver.resolve_from_content(
        "width=device-width, initial-scale=1.0, viewport-fit=cover, interactive-widget=resizes-content",
        &env,
    );
    assert_eq!(content_mode.effective_safe_area.top, 59.0);
    assert!((content_mode.layout_viewport_height - content_mode.visual_viewport_height).abs() < 1.0);

    let overlay_mode = resolver.resolve_from_content(
        "width=device-width, initial-scale=1.0, viewport-fit=cover, interactive-widget=overlays-content",
        &env,
    );
    assert!(overlay_mode.visual_viewport_height > vis_mode.visual_viewport_height + 200.0);

    let env_resolver = SafeAreaEnvResolver::from_metrics(&overlay_mode, env.ime);
    assert_eq!(env_resolver.resolve_env("safe-area-inset-top", None), 59.0);
    assert_eq!(env_resolver.resolve_env("keyboard-inset-height", None), 300.0);

    let unit_table = ViewportUnitTable::from_metrics(&overlay_mode, false);
    assert!((unit_table.resolve(100.0, CssViewportUnit::Vw) - 430.0).abs() < 0.5);
    assert_eq!(
        unit_table.clamp_full_viewport_width_with_chrome(100.0, 40.0, 430.0),
        390.0
    );
}

#[test]
fn test_axis_lock_diagonal_finger_wobble_never_slides_page_horizontally() {
    let bounds = ScrollBounds::ltr(0.0, 2400.0);
    let mut arbiter = AxisLockGestureArbiter::default();
    let mut offset = Point::ZERO;

    arbiter.process_delta(ScrollInputDelta::touch_begin(195.0, 500.0), &bounds, offset);

    // Brutal diagonal finger wobble deltas on a vertically scrollable mobile page.
    let deltas = [
        (3.0, 4.0),
        (-6.0, 12.0),
        (14.0, 18.0),
        (-28.0, 35.0),
        (55.0, 5.0),
        (-40.0, 42.0),
    ];

    for (dx, dy) in deltas {
        let res = arbiter.process_delta(
            ScrollInputDelta::touch(dx, dy, 195.0, 450.0),
            &bounds,
            offset,
        );
        offset = res.new_offset;
        assert_eq!(res.applied_dx, 0.0, "horizontal delta leaked on wobble ({dx}, {dy})");
        assert_eq!(offset.x, 0.0, "page slid horizontally!");
        assert_ne!(res.axis_lock, AxisLockState::LockedHorizontal);
    }
    assert!(offset.y > 100.0);
}

#[test]
fn test_axis_lock_bidirectional_slop_and_hysteresis_locks_dominant_axis() {
    let bounds = ScrollBounds::ltr(500.0, 1200.0);
    let mut arbiter = AxisLockGestureArbiter::new(AxisLockConfig {
        touch_slop_px: 10.0,
        ..AxisLockConfig::default()
    });
    let mut offset = Point::new(100.0, 100.0);

    arbiter.process_delta(ScrollInputDelta::touch_begin(150.0, 300.0), &bounds, offset);
    // Inside 10px slop: holds position cleanly.
    let slop_step = arbiter.process_delta(
        ScrollInputDelta::touch(2.0, 4.0, 152.0, 304.0),
        &bounds,
        offset,
    );
    assert_eq!(slop_step.axis_lock, AxisLockState::Unlocked);
    assert_eq!(slop_step.applied_dx, 0.0);
    assert_eq!(slop_step.applied_dy, 0.0);

    // Crosses slop predominantly vertically (cumulative dx=5, dy=18): locks Vertical!
    let lock_step = arbiter.process_delta(
        ScrollInputDelta::touch(3.0, 14.0, 155.0, 318.0),
        &bounds,
        offset,
    );
    offset = lock_step.new_offset;
    assert_eq!(lock_step.axis_lock, AxisLockState::LockedVertical);
    assert_eq!(lock_step.applied_dx, 0.0);
    assert!((offset.y - 118.0).abs() < 0.01);

    // Subsequent large horizontal wobble stays locked vertically!
    let wobble = arbiter.process_delta(
        ScrollInputDelta::touch(45.0, 12.0, 200.0, 330.0),
        &bounds,
        offset,
    );
    assert_eq!(wobble.axis_lock, AxisLockState::LockedVertical);
    assert_eq!(wobble.applied_dx, 0.0);
    assert!((wobble.applied_dy - 12.0).abs() < 0.01);
}

#[test]
fn test_nested_inner_carousel_handoff_and_overscroll_chaining() {
    let css = r#"
        .carousel { overflow-x: auto; width: 390px; height: 150px; }
        .track { width: 1200px; height: 140px; }
    "#;
    let html = r#"
        <html><body style="margin: 0;">
            <div style="height: 100px;">Header</div>
            <div id="carousel" class="carousel">
                <div class="track">Wide Carousel Items</div>
            </div>
            <div style="height: 1600px;">Page Content Below</div>
        </body></html>
    "#;
    let vp = Size::new(390.0, 844.0);
    let (dom, style_tree, mut root) = layout_html_mobile(html, css, vp, |_, _| {});
    let carousel_id = find_by_id_attr(&dom, "carousel");

    let guard = MobileViewportGuard::for_viewport(390.0, 844.0);
    let report = guard
        .enforce_and_measure(&dom, &style_tree, &mut root)
        .expect("enforce");
    assert_eq!(report.extent.max_scroll_x, 0.0);

    let mut registry = ScrollChainRegistry::from_report(&report, vp);
    let mut arbiter = AxisLockGestureArbiter::default();

    // 1. Horizontal swipe starting inside carousel frame (y = 160): scrolls carousel!
    arbiter.process_delta_with_chain(ScrollInputDelta::touch_begin(200.0, 160.0), &mut registry);
    let h_step = arbiter.process_delta_with_chain(
        ScrollInputDelta::touch(180.0, 4.0, 380.0, 164.0),
        &mut registry,
    );
    assert_eq!(h_step.target_scroller_id, Some(carousel_id));
    assert_eq!(h_step.axis_lock, AxisLockState::LockedHorizontal);
    assert!((h_step.new_offset.x - 180.0).abs() < 0.01);
    assert_eq!(registry.root().offset, Point::ZERO);

    // 2. Vertical swipe starting inside that SAME carousel (max_scroll_y == 0):
    // hands off immediately to outer root document!
    arbiter.reset_gesture();
    arbiter.process_delta_with_chain(ScrollInputDelta::touch_begin(200.0, 160.0), &mut registry);
    let v_step = arbiter.process_delta_with_chain(
        ScrollInputDelta::touch(5.0, 220.0, 205.0, 380.0),
        &mut registry,
    );
    assert!(v_step.handed_off_to_ancestor);
    assert_eq!(v_step.target_scroller_index, Some(0));
    assert_eq!(v_step.applied_dx, 0.0);
    assert!((v_step.applied_dy - 220.0).abs() < 0.01);
    assert!((registry.root().offset.y - 220.0).abs() < 0.01);

    // 3. Pushing carousel past right edge NEVER leaks horizontal scroll onto root!
    arbiter.reset_gesture();
    arbiter.process_delta_with_chain(ScrollInputDelta::touch_begin(200.0, 160.0), &mut registry);
    let overflow_carousel = arbiter.process_delta_with_chain(
        ScrollInputDelta::touch(2500.0, 0.0, 390.0, 160.0),
        &mut registry,
    );
    assert!(overflow_carousel.hit_right_edge);
    assert_eq!(registry.root().offset.x, 0.0);

    // Snap-target alignment inside carousel.
    let c_bounds = registry.get(1).unwrap().bounds;
    let snapped = resolve_horizontal_snap_target(
        210.0,
        &[0.0, 260.0, 520.0, 780.0],
        &c_bounds,
        ScrollSnapMode::Mandatory,
        40.0,
    );
    assert_eq!(snapped, 260.0);
}

#[test]
fn test_axis_lock_fling_decay_and_boundary_impact_clamping() {
    let bounds = ScrollBounds::ltr(0.0, 600.0);
    let mut arbiter = AxisLockGestureArbiter::default();
    let mut pos = Point::new(0.0, 100.0);

    arbiter.process_delta(ScrollInputDelta::touch_begin(180.0, 400.0), &bounds, pos);
    let drag = arbiter.process_delta(
        ScrollInputDelta::touch(12.0, 40.0, 192.0, 440.0),
        &bounds,
        pos,
    );
    pos = drag.new_offset;
    assert_eq!(drag.axis_lock, AxisLockState::LockedVertical);

    arbiter.process_delta(
        ScrollInputDelta::touch_end(192.0, 440.0, 800.0, 2400.0),
        &bounds,
        pos,
    );
    // Horizontal velocity stripped because LockedVertical & max_scroll_x == 0!
    assert_eq!(arbiter.fling_velocity().0, 0.0);
    assert!(arbiter.fling_velocity().1 > 2000.0);

    for _ in 0..60 {
        let tick = arbiter.step_fling(16.6, &bounds, pos);
        pos = tick.new_offset;
        assert_eq!(pos.x, 0.0);
        assert!(pos.y <= 600.0);
    }
    assert_eq!(pos.y, 600.0);
    assert_eq!(arbiter.fling_velocity(), (0.0, 0.0));
}

#[test]
fn test_fixed_and_sticky_viewport_pinning_and_safe_area_guard() {
    let html = r#"
        <html><body style="margin: 0;">
            <header id="top_bar" style="position: fixed; top: 0; left: 0; width: 650px; height: 56px;">Fixed Cookie Banner</header>
            <aside id="drawer" style="position: fixed; top: 0; left: -500px; width: 280px; height: 800px;">Offscreen Drawer</aside>
            <div id="sticky_hdr" style="position: sticky; top: 0; width: 500px; height: 40px;">Sticky Section</div>
        </body></html>
    "#;
    let vp = Size::new(390.0, 844.0);
    let (dom, style_tree, mut root) = layout_html_mobile(html, "", vp, |_, _| {});
    let dom_cache = nirvana_layout::mobile_viewport::DomSemanticCache::build(&dom, 10_000);

    let guard = FixedStickyViewportGuard {
        viewport_width: 390.0,
        viewport_height: 844.0,
        safe_area: SafeAreaInsets::new(44.0, 0.0, 34.0, 0.0),
        excessive_coverage_ratio: 0.75,
    };
    let report = guard.enforce_pins(&mut root, &style_tree, &dom_cache);

    assert!(report.clamped_count >= 2);
    let top_id = find_by_id_attr(&dom, "top_bar");
    let top_box = find_layout_box_by_node(&root, top_id).unwrap();
    assert!(top_box.dimensions.border_box().right() <= 390.01);

    let sticky_id = find_by_id_attr(&dom, "sticky_hdr");
    let sticky_box = find_layout_box_by_node(&root, sticky_id).unwrap();
    assert!(sticky_box.dimensions.border_box().right() <= 390.01);

    // Sticky Y clamping with safe-area top = 44.0.
    let sticky_y = guard.compute_sticky_y_offset(
        200.0,
        40.0,
        Rect::new(0.0, 200.0, 390.0, 400.0),
        Some(10.0),
        None,
        300.0,
    );
    assert!((sticky_y - 344.0).abs() < 0.01);
}

#[test]
fn test_mobile_text_autosizer_and_tap_target_usability_audit() {
    let html = r#"
        <html><body style="margin: 0;">
            <p id="para" style="width: 350px;">Long desktop paragraph text that triggers mobile text autosizing when rendered on a narrow phone screen without viewport meta.</p>
            <button id="tiny1" style="display: inline-block; width: 16px; height: 16px;">X</button>
            <button id="tiny2" style="display: inline-block; width: 16px; height: 16px;">Y</button>
            <button id="good_btn" style="display: block; margin-top: 24px; width: 200px; height: 48px;">Tap Me</button>
        </body></html>
    "#;
    let vp = Size::new(390.0, 844.0);
    let (dom, style_tree, mut root) = layout_html_mobile(html, "", vp, |_, _| {});

    let autosizer = MobileTextAutosizer::new(TextAutosizeConfig {
        enabled: true,
        device_width_dip: 390.0,
        layout_width_px: 980.0,
        min_cluster_text_chars: 40,
        ..TextAutosizeConfig::default()
    });
    let auto_report = autosizer.apply(&mut root, &style_tree, 390.0);
    assert!(auto_report.multiplier_applied > 2.0);
    assert!(auto_report.clusters_boosted >= 1 || auto_report.runs_resized >= 1);

    let analyzer = TouchTargetAnalyzer::for_viewport(390.0);
    let tap_report = analyzer.audit(&dom, &style_tree, &root);
    assert_eq!(tap_report.interactive_targets_scanned, 3);
    assert!(tap_report
        .issues
        .iter()
        .any(|i| i.kind == TapTargetIssueKind::BelowMinimumSize));
    assert!(tap_report.passing_targets >= 1);
}

#[test]
fn test_srcset_sizes_selector_keyboard_avoidance_and_scroll_into_view() {
    // 1. Srcset + sizes candidate selection for mobile portrait 390w @ 2x = 780px target.
    let sel = select_responsive_image_candidate(
        "small.jpg 320w, medium.jpg 800w, giant.jpg 2400w",
        Some("(max-width: 600px) 100vw, 50vw"),
        "fallback.jpg",
        390.0,
        2.0,
    );
    assert_eq!(sel.selected_url, "medium.jpg");
    assert_eq!(sel.target_pixel_width, 780.0);

    // 2. Virtual keyboard avoidance keeps focused input visible without horizontal drift.
    let env = DeviceViewportEnvironment {
        physical_width_px: 390.0,
        physical_height_px: 844.0,
        device_pixel_ratio: 1.0,
        ime: ImeOcclusionState {
            visible: true,
            keyboard_height_px: 320.0,
            floating: false,
        },
        ..DeviceViewportEnvironment::default()
    };
    let resolver = ResponsiveViewportResolver::new();
    let metrics = resolver.resolve_from_content("width=device-width, initial-scale=1.0", &env);
    let bounds = ScrollBounds::ltr(0.0, 1500.0);
    let kb_solver = KeyboardAvoidanceSolver::default();
    let adj = kb_solver.compute_scroll_adjustment(
        Rect::new(20.0, 680.0, 350.0, 44.0),
        Point::ZERO,
        &bounds,
        &metrics,
        None,
    );
    assert!(adj.scroll_needed);
    assert!(adj.input_fully_visible);
    assert_eq!(adj.target_scroll_offset.x, 0.0);
    assert!(adj.target_scroll_offset.y > 150.0);

    // 3. Revalidation plan for rotation & zoom state.
    let mut env_land = env.clone();
    env_land.physical_width_px = 844.0;
    env_land.physical_height_px = 390.0;
    let metrics_land =
        resolver.resolve_from_content("width=device-width, initial-scale=1.0", &env_land);
    let plan = plan_viewport_revalidation(&metrics, &metrics_land);
    assert!(plan.orientation_changed);
    assert_eq!(plan.new_orientation, ScreenOrientation::Landscape);
    assert_eq!(
        plan.action,
        ViewportTransitionAction::FullStyleAndLayoutRecalc
    );

    let zoom_metrics =
        resolver.resolve_from_content("width=device-width, initial-scale=1.0, maximum-scale=4.0", &env);
    let mut zoom = ViewportZoomState::from_metrics(&zoom_metrics);
    zoom.apply_pinch(2.0, Point::new(195.0, 200.0), &zoom_metrics);
    assert!((zoom.scale - 2.0).abs() < 0.01);

    // 4. Fragment scroll-into-view inside nested horizontal carousel.
    let css = ".carousel { overflow-x: auto; width: 390px; height: 100px; } .track { width: 1200px; display: flex; }";
    let html = r#"<html><body style="margin:0;"><div class="carousel"><div class="track"><div style="width:700px;height:80px;flex-shrink:0;">A</div><div id="target_tab" style="width:120px;height:80px;flex-shrink:0;">Tab</div></div></div><div style="height:1400px;">Body</div></body></html>"#;
    let vp = Size::new(390.0, 844.0);
    let (dom, style_tree, mut root) = layout_html_mobile(html, css, vp, |_, _| {});
    let pipeline = MobileViewportPipeline::default();
    let snap = pipeline
        .contain_and_bind(&dom, &style_tree, &mut root, &metrics)
        .expect("contain");
    let target_id = find_by_id_attr(&dom, "target_tab");
    let frag = FragmentScrollTargetSolver::new().resolve_for_node(
        &root,
        target_id,
        &snap,
        ScrollIntoViewOptions {
            block: ScrollLogicalPosition::Start,
            inline: ScrollLogicalPosition::Center,
            top_header_clearance_px: 0.0,
            scroll_margin_px: 8.0,
        },
    );
    assert!(frag.found);
    assert_eq!(frag.root_scroll_target.x, 0.0);
    assert!(frag.inner_scroller_index.is_some());
    assert!(frag.inner_scroll_target.unwrap().x > 300.0);
}

#[test]
fn test_5000_node_deep_layout_tree_containment_stack_safe() {
    const DEPTH: usize = 5_000;
    let mut dom = DomTree::new();
    let html_id = dom.create_element("html");
    let _ = dom.append_child(dom.root_id(), html_id);

    let mut leaf = LayoutBox::new(BoxType::InlineNode(dom.create_element("img")));
    leaf.intrinsic_size = Some(Size::new(2400.0, 1200.0));
    leaf.dimensions = Dimensions {
        content: Rect::new(0.0, 0.0, 2400.0, 1200.0),
        padding: EdgeSizes::default(),
        border: EdgeSizes::default(),
        margin: EdgeSizes::default(),
    };

    let mut cur = leaf;
    for idx in 1..DEPTH {
        let mut parent = LayoutBox::new(BoxType::AnonymousBlock);
        let w = if idx % 1000 == 0 { 900.0 } else { 390.0 };
        parent.dimensions = Dimensions {
            content: Rect::new(0.0, 0.0, w, 40.0),
            padding: EdgeSizes::default(),
            border: EdgeSizes::default(),
            margin: EdgeSizes::default(),
        };
        parent.children.push(cur);
        cur = parent;
    }

    let mut root = LayoutBox::new(BoxType::BlockNode(html_id));
    root.dimensions = Dimensions {
        content: Rect::new(0.0, 0.0, 390.0, 844.0),
        padding: EdgeSizes::default(),
        border: EdgeSizes::default(),
        margin: EdgeSizes::default(),
    };
    root.children.push(cur);

    let style_tree = StyleTree::default();
    let guard = MobileViewportGuard::for_viewport(390.0, 844.0);

    let audit = guard.analyze(&dom, &style_tree, &root).expect("deep audit");
    assert_eq!(audit.total_boxes_visited, DEPTH + 1);
    assert_eq!(audit.max_depth_reached, DEPTH);
    assert!(audit.extent.max_scroll_x > 1000.0);

    let enforced = guard
        .enforce_and_measure(&dom, &style_tree, &mut root)
        .expect("deep enforce");
    assert_eq!(enforced.total_boxes_visited, DEPTH + 1);
    assert_eq!(enforced.extent.max_scroll_x, 0.0);
    assert_eq!(enforced.extent.doc_w, 390.0);
    assert!(enforced.extent.clamped_boxes >= 1);

    dismantle_layout_tree_iterative(root);
}

#[test]
fn test_end_to_end_mobile_viewport_pipeline_and_edge_gesture_arbiter() {
    let css = r#"
        .sr-only { position: absolute; left: -9999px; width: 1px; height: 1px; overflow: hidden; }
        .bloat { width: 100vw; padding: 20px; border: 2px solid #222; }
        .carousel { overflow-x: auto; width: 100%; height: 140px; }
        .carousel-track { display: flex; width: 1100px; height: 120px; }
        .card { width: 250px; height: 120px; flex-shrink: 0; }
    "#;
    let html = r##"
        <html>
          <head><meta name="viewport" content="width=device-width, initial-scale=1.0"></head>
          <body style="margin: 0;">
            <a class="sr-only" href="#content">Skip to content</a>
            <div class="bloat">100vw + padding box</div>
            <img id="banner" src="banner.png">
            <div id="scroller" class="carousel">
                <div class="carousel-track">
                    <div class="card">1</div><div class="card">2</div>
                    <div class="card">3</div><div class="card">4</div>
                </div>
            </div>
            <div style="height: 2000px;">Long mobile article</div>
          </body>
        </html>
    "##;

    let env = MobileDeviceProfile::StandardPhonePortrait.to_environment();
    let pipeline = MobileViewportPipeline::default();
    let dom = parse_html(html);
    let metrics = pipeline.resolve_viewport(&dom, &env);
    assert!((metrics.layout_viewport_width - 390.0).abs() < 0.01);

    let ua = user_agent_stylesheet();
    let sheet = parse_css(css);
    let style_tree = compute_styles_with_viewport(
        &dom,
        &[ua, &sheet],
        metrics.layout_viewport_width,
        metrics.layout_viewport_height,
    );
    let mut ctx = LayoutContext {
        viewport_width: metrics.layout_viewport_width,
        ..LayoutContext::default()
    };
    ctx.image_dimensions.insert(find_by_id_attr(&dom, "banner"), (2000.0, 800.0));
    let mut root = layout_document_with_context(&dom, &style_tree, metrics.layout_size(), &ctx)
        .expect("layout");

    let mut snapshot = pipeline
        .contain_and_bind(&dom, &style_tree, &mut root, &metrics)
        .expect("pipeline bind");

    assert!(snapshot.is_horizontally_contained());
    assert_eq!(snapshot.containment.extent.max_scroll_x, 0.0);
    assert_eq!(snapshot.inner_scroller_count(), 1);
    assert!(!snapshot.audit_findings.is_empty());

    // Scroll vertically and verify toolbar collapse & dvh transition.
    let mut arbiter = pipeline.create_arbiter();
    let mut sync = ScrollViewportSyncState::new(&snapshot.metrics, env.chrome);
    let initial_dvh = sync.current_dynamic_height_px(snapshot.metrics.dip_screen_size.height);

    snapshot.dispatch_scroll(&mut arbiter, ScrollInputDelta::touch_begin(200.0, 600.0));
    let v_scroll = snapshot.dispatch_scroll(
        &mut arbiter,
        ScrollInputDelta::touch(18.0, 80.0, 218.0, 680.0),
    );
    assert_eq!(v_scroll.applied_dx, 0.0);
    assert_eq!(v_scroll.applied_dy, 80.0);
    sync.update_from_scroll(&v_scroll);
    assert!(sync.current_dynamic_height_px(snapshot.metrics.dip_screen_size.height) > initial_dvh);

    // Edge gesture conflict arbiter: when scrolled horizontally inside carousel,
    // left-edge swipe belongs to content scroll rather than browser back-swipe!
    arbiter.reset_gesture();
    let c_y = snapshot.containment.inner_scrollers[0].viewport_frame.y() + 20.0;
    snapshot.dispatch_scroll(&mut arbiter, ScrollInputDelta::touch_begin(180.0, c_y));
    snapshot.dispatch_scroll(&mut arbiter, ScrollInputDelta::touch(200.0, 0.0, 380.0, c_y));

    let edge_resolver = EdgeGestureConflictResolver::new(EdgeGestureConfig::default());
    let left_edge_swipe = ScrollInputDelta::touch(-30.0, 0.0, 10.0, c_y);
    assert_eq!(
        edge_resolver.arbitrate(&left_edge_swipe, &snapshot.scroll_registry, 390.0),
        EdgeGestureDecision::ContentScroll
    );

    // Left-edge swipe on main body (scroll_x == 0, non-carousel) yields browser back nav.
    let back_swipe = ScrollInputDelta::touch(-30.0, 0.0, 10.0, 700.0);
    assert_eq!(
        edge_resolver.arbitrate(&back_swipe, &snapshot.scroll_registry, 390.0),
        EdgeGestureDecision::BrowserHistoryNavigation { forward: false }
    );
}
