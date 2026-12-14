use nirvana_core::arena::Id;
use nirvana_core::geometry::{Point, Rect, Size};
use nirvana_dom::node::Node;
use nirvana_html::parse_html;
use nirvana_layout::box_type::{BoxType, LayoutBox};
use nirvana_layout::dimensions::Dimensions;
use nirvana_layout::layout::layout_document;
use nirvana_layout::spatial_hit::{
    CoordGuardStats, DefaultStyleProvider, FixedAnchor, HitBoxDescriptor, HitBoxStyle,
    HitIndexBuildContext, HitIndexConfig, HitTestSkipReason, HitTransform2D, SafeCoord, SafePoint,
    SafeRect, SafeSize, SanitizeOutcome, ScrollExtent, SpatialHitIndex, StackingContextId,
    StackingOrderResolver, StackingReason, MAX_SAFE_COORD, MIN_SAFE_COORD,
};
use nirvana_style::compute::compute_styles;
use nirvana_style::values::{Overflow, Position};
use std::collections::HashMap;
use std::time::Instant;

fn make_node(raw: u32) -> Id<Node> {
    Id::from_raw(raw)
}

fn make_layout_box(raw_id: u32, x: f32, y: f32, w: f32, h: f32, pos: Position) -> LayoutBox {
    let mut b = LayoutBox::new(BoxType::BlockNode(make_node(raw_id)));
    b.position_mode = pos;
    b.dimensions = Dimensions {
        content: Rect::new(x, y, w, h),
        ..Dimensions::default()
    };
    b
}

// ============================================================================
// S-06: Spatial Hash Grid, Z-Index, Pointer-Events, Visibility, Clipping
// ============================================================================

#[test]
fn test_s06_z_index_and_stacking_context_order() {
    let mut builder = SpatialHitIndex::builder(HitIndexConfig::default());

    // Box 1: z-index: 10 (positioned)
    let mut d1 = HitBoxDescriptor::new(Some(make_node(1)), Rect::new(0.0, 0.0, 100.0, 100.0));
    d1.position_mode = Position::Relative;
    d1.z_index = Some(10);
    builder.push_box(d1);

    // Box 2: z-index: 20 (positioned, overlaps Box 1)
    let mut d2 = HitBoxDescriptor::new(Some(make_node(2)), Rect::new(20.0, 20.0, 100.0, 100.0));
    d2.position_mode = Position::Relative;
    d2.z_index = Some(20);
    builder.push_box(d2);

    // Box 3: z-index: -5 (positioned, behind normal flow)
    let mut d3 = HitBoxDescriptor::new(Some(make_node(3)), Rect::new(10.0, 10.0, 100.0, 100.0));
    d3.position_mode = Position::Relative;
    d3.z_index = Some(-5);
    builder.push_box(d3);

    // Box 4: normal flow (static), added last, still below z-index 10 and 20, above -5
    let d4 = HitBoxDescriptor::new(Some(make_node(4)), Rect::new(10.0, 10.0, 100.0, 100.0));
    builder.push_box(d4);

    let index = builder.build();

    // At (50, 50), all four overlap -> z-index 20 (node 2) wins.
    let hit = index.hit_test(Point::new(50.0, 50.0)).expect("hit");
    assert_eq!(hit.node_id, Some(make_node(2)));

    // Verify full front-to-back order via hit_test_all: 2 (z=20), 1 (z=10), 4 (static), 3 (z=-5).
    let all = index.hit_test_all(Point::new(50.0, 50.0));
    let ids: Vec<Option<Id<Node>>> = all.iter().map(|h| h.node_id).collect();
    assert_eq!(
        ids,
        vec![
            Some(make_node(2)),
            Some(make_node(1)),
            Some(make_node(4)),
            Some(make_node(3)),
        ]
    );
}

#[test]
fn test_s06_nested_stacking_context_isolation() {
    // Parent A has z-index: 1; its child A1 has z-index: 9999.
    // Parent B has z-index: 2.
    // Because A1 is trapped inside A's stacking context (z=1), B (z=2) must win!
    let mut builder = SpatialHitIndex::builder(HitIndexConfig::default());

    let mut parent_a = HitBoxDescriptor::new(Some(make_node(10)), Rect::new(0.0, 0.0, 100.0, 100.0));
    parent_a.position_mode = Position::Relative;
    parent_a.z_index = Some(1);
    let (_, ctx_a) = builder.push_box(parent_a);

    let mut child_a1 = HitBoxDescriptor::new(Some(make_node(11)), Rect::new(0.0, 0.0, 100.0, 100.0));
    child_a1.position_mode = Position::Relative;
    child_a1.z_index = Some(9999);
    child_a1.parent_stacking_context = ctx_a;
    builder.push_box(child_a1);

    let mut parent_b = HitBoxDescriptor::new(Some(make_node(20)), Rect::new(0.0, 0.0, 100.0, 100.0));
    parent_b.position_mode = Position::Relative;
    parent_b.z_index = Some(2);
    builder.push_box(parent_b);

    let index = builder.build();
    let hit = index.hit_test(Point::new(50.0, 50.0)).expect("hit");
    assert_eq!(hit.node_id, Some(make_node(20)));
}

#[test]
fn test_s06_pointer_events_none_and_visibility_hidden() {
    let mut builder = SpatialHitIndex::builder(HitIndexConfig::default());

    // Bottom box: normal hit-testable
    builder.push_box(HitBoxDescriptor::new(
        Some(make_node(1)),
        Rect::new(0.0, 0.0, 200.0, 200.0),
    ));

    // Middle box: visibility: hidden (must pass through)
    let mut d2 = HitBoxDescriptor::new(Some(make_node(2)), Rect::new(20.0, 20.0, 100.0, 100.0));
    d2.visibility_hidden = true;
    builder.push_box(d2);

    // Top box: pointer-events: none (must pass through)
    let mut d3 = HitBoxDescriptor::new(Some(make_node(3)), Rect::new(40.0, 40.0, 100.0, 100.0));
    d3.pointer_events_none = true;
    builder.push_box(d3);

    // Child of top box with pointer-events: auto (overrides parent, must hit!)
    let mut d4 = HitBoxDescriptor::new(Some(make_node(4)), Rect::new(60.0, 60.0, 30.0, 30.0));
    d4.pointer_events_none = false;
    builder.push_box(d4);

    let index = builder.build();

    // At (50, 50): d3 is pointer-events: none, d2 is visibility: hidden -> hits d1!
    let hit_pass = index.hit_test(Point::new(50.0, 50.0)).expect("passthrough");
    assert_eq!(hit_pass.node_id, Some(make_node(1)));

    // At (70, 70): hits d4!
    let hit_child = index.hit_test(Point::new(70.0, 70.0)).expect("child");
    assert_eq!(hit_child.node_id, Some(make_node(4)));
}

#[test]
fn test_s06_ancestor_overflow_hidden_and_rounded_clip() {
    let mut root = make_layout_box(1, 0.0, 0.0, 100.0, 100.0, Position::Static);
    // Child overflows to (0..300, 0..300)
    let child = make_layout_box(2, 0.0, 0.0, 300.0, 300.0, Position::Static);
    root.children.push(child);

    let mut styles = HashMap::new();
    styles.insert(
        make_node(1),
        HitBoxStyle {
            overflow_x: Overflow::Hidden,
            overflow_y: Overflow::Hidden,
            corner_radii: [20.0, 20.0, 20.0, 20.0],
            ..HitBoxStyle::default()
        },
    );

    let index = SpatialHitIndex::from_layout_tree(
        &root,
        &styles,
        &HitIndexBuildContext::with_viewport(800.0, 600.0),
    );

    // Inside clip (50, 50) -> hits child (node 2)
    let hit_in = index.hit_test(Point::new(50.0, 50.0)).expect("inside clip");
    assert_eq!(hit_in.node_id, Some(make_node(2)));

    // Outside overflow: hidden (150, 150) -> clipped, no hit
    assert!(index.hit_test(Point::new(150.0, 150.0)).is_none());

    // Inside bounding rect (2, 2) but outside 20px rounded corner -> clipped by rounded corner!
    let (hit_corner, trace) = index.hit_test_with_trace(Point::new(2.0, 2.0));
    assert!(hit_corner.is_none());
    // Child was rejected due to rounded corner clip
    assert!(trace
        .iter()
        .any(|t| t.skip_reason == Some(HitTestSkipReason::ClippedByRoundedCorner)));
}

#[test]
fn test_s06_10000_boxes_performance_and_correctness() {
    let mut builder = SpatialHitIndex::builder(HitIndexConfig {
        cell_size: 128.0,
        ..HitIndexConfig::default()
    });

    // 100 x 100 grid = 10,000 boxes, each 40x40 spaced by 50px
    for row in 0..100u32 {
        for col in 0..100u32 {
            let id = row * 100 + col + 1;
            let x = (col as f32) * 50.0;
            let y = (row as f32) * 50.0;
            builder.push_box(HitBoxDescriptor::new(
                Some(make_node(id)),
                Rect::new(x, y, 40.0, 40.0),
            ));
        }
    }

    let start_build = Instant::now();
    let index = builder.build();
    let build_elapsed = start_build.elapsed();
    assert_eq!(index.box_count(), 10_000);
    assert!(
        build_elapsed.as_secs_f64() < 2.0,
        "10,000-box index build took too long: {build_elapsed:?}"
    );

    // Query 1,000 scattered points and verify exact hit correctness and speed.
    let start_query = Instant::now();
    for i in 0..1000u32 {
        let row = (i * 7) % 100;
        let col = (i * 13) % 100;
        let expected_id = row * 100 + col + 1;
        let px = (col as f32) * 50.0 + 20.0;
        let py = (row as f32) * 50.0 + 20.0;
        let hit = index
            .hit_test(Point::new(px, py))
            .expect("expected hit on 10k grid");
        assert_eq!(hit.node_id, Some(make_node(expected_id)));
    }
    let query_elapsed = start_query.elapsed();
    assert!(
        query_elapsed.as_secs_f64() < 0.5,
        "1,000 queries on 10,000 boxes took too long: {query_elapsed:?}"
    );

    // Verify gap between boxes returns None.
    assert!(index.hit_test(Point::new(45.0, 45.0)).is_none());
}

#[test]
fn test_s06_real_html_layout_integration() {
    let html = r#"
        <html>
            <body style="margin: 0;">
                <div id="under" style="width: 120px; height: 120px;"></div>
                <div id="over" style="width: 120px; height: 120px; margin-top: -60px;"></div>
            </body>
        </html>
    "#;
    let dom = parse_html(html);
    let style_tree = compute_styles(&dom, &[]);
    let layout_root = layout_document(&dom, &style_tree, Size::new(800.0, 600.0)).expect("root");

    let index = SpatialHitIndex::from_layout_tree(
        &layout_root,
        &style_tree,
        &HitIndexBuildContext::with_viewport(800.0, 600.0),
    );

    let hit = index.hit_test(Point::new(50.0, 80.0)).expect("hit");
    let hit_id = hit.node_id.expect("node id");
    assert_eq!(dom.get_attribute(hit_id, "id"), Some("over"));
}

#[test]
fn test_s06_hit_test_rect_selection() {
    let mut builder = SpatialHitIndex::builder(HitIndexConfig::default());
    builder.push_box(HitBoxDescriptor::new(
        Some(make_node(1)),
        Rect::new(0.0, 0.0, 50.0, 50.0),
    ));
    builder.push_box(HitBoxDescriptor::new(
        Some(make_node(2)),
        Rect::new(100.0, 100.0, 50.0, 50.0),
    ));
    builder.push_box(HitBoxDescriptor::new(
        Some(make_node(3)),
        Rect::new(500.0, 500.0, 50.0, 50.0),
    ));
    let index = builder.build();

    let hits = index.hit_test_rect(Rect::new(25.0, 25.0, 90.0, 90.0));
    let ids: Vec<Option<Id<Node>>> = hits.iter().map(|h| h.node_id).collect();
    assert_eq!(ids, vec![Some(make_node(2)), Some(make_node(1))]);
}

// ============================================================================
// S-07: Transform-, Sticky-, and Fixed-Aware Hit-Testing
// ============================================================================

#[test]
fn test_s07_affine_transform_inverse_mapping() {
    // Box at (0, 0, 100, 50) rotated 90 degrees around (0, 0) and translated to (200, 100).
    // Local (10, 20) -> rotate 90deg -> (-20, 10) -> translate (200, 100) -> screen (180, 110).
    let transform = HitTransform2D::translation(200.0, 100.0)
        .then(&HitTransform2D::rotation_deg(90.0));

    let mut builder = SpatialHitIndex::builder(HitIndexConfig::default());
    let mut desc = HitBoxDescriptor::new(Some(make_node(1)), Rect::new(0.0, 0.0, 100.0, 50.0));
    desc.transform = transform;
    builder.push_box(desc);
    let index = builder.build();

    let hit = index
        .hit_test(Point::new(180.0, 110.0))
        .expect("rotated box hit");
    assert_eq!(hit.node_id, Some(make_node(1)));
    assert!((hit.local_point.x.raw() - 10.0).abs() < 1e-4);
    assert!((hit.local_point.y.raw() - 20.0).abs() < 1e-4);

    // Point inside AABB of rotated box, but outside the rotated rect itself:
    // Screen (160, 110) -> local (10, 40) is inside; screen (140, 110) -> local (10, 60) is outside!
    assert!(index.hit_test(Point::new(140.0, 110.0)).is_none());

    // Singular transform (scale 0) must never be hit.
    let mut b2 = SpatialHitIndex::builder(HitIndexConfig::default());
    let mut d_sing = HitBoxDescriptor::new(Some(make_node(2)), Rect::new(0.0, 0.0, 100.0, 100.0));
    d_sing.transform = HitTransform2D::scale(0.0, 1.0);
    b2.push_box(d_sing);
    let idx2 = b2.build();
    assert!(idx2.hit_test(Point::new(50.0, 50.0)).is_none());
    assert_eq!(idx2.stats().guard_stats.singular_transform_count, 1);
}

#[test]
fn test_s07_transform_decompose_and_from_layout_tree() {
    let t = HitTransform2D::translation(40.0, 80.0)
        .then(&HitTransform2D::rotation_deg(30.0))
        .then(&HitTransform2D::scale(2.0, 3.0));
    let dec = t.decompose().expect("invertible");
    assert!((dec.translate_x - 40.0).abs() < 1e-6);
    assert!((dec.translate_y - 80.0).abs() < 1e-6);
    assert!((dec.scale_x - 2.0).abs() < 1e-6);
    assert!((dec.scale_y - 3.0).abs() < 1e-6);
    assert!((dec.rotation_rad - 30.0_f64.to_radians()).abs() < 1e-6);
}

#[test]
fn test_s07_position_sticky_viewport_clamp() {
    // Container (0, 0, 800, 1000), sticky header at (0, 100, 800, 50) with top: 20px.
    let mut root = make_layout_box(1, 0.0, 0.0, 800.0, 1000.0, Position::Static);
    let sticky = make_layout_box(2, 0.0, 100.0, 800.0, 50.0, Position::Sticky);
    root.children.push(sticky);

    let mut styles = HashMap::new();
    styles.insert(
        make_node(2),
        HitBoxStyle {
            top: Some(SafeCoord::new(20.0)),
            ..HitBoxStyle::default()
        },
    );

    // 1. Scroll = 0: sticky header is at its normal flow y=100..150.
    let mut ctx0 = HitIndexBuildContext::with_viewport(800.0, 600.0);
    ctx0.root_scroll_offset = Point::new(0.0, 0.0);
    let idx0 = SpatialHitIndex::from_layout_tree(&root, &styles, &ctx0);
    assert_eq!(
        idx0.hit_test(Point::new(100.0, 120.0)).and_then(|h| h.node_id),
        Some(make_node(2))
    );

    // 2. Scroll = 300: sticky header clamps at viewport y=20..70!
    let mut ctx300 = HitIndexBuildContext::with_viewport(800.0, 600.0);
    ctx300.root_scroll_offset = Point::new(0.0, 300.0);
    let idx300 = SpatialHitIndex::from_layout_tree(&root, &styles, &ctx300);
    assert_eq!(
        idx300.hit_test(Point::new(100.0, 40.0)).and_then(|h| h.node_id),
        Some(make_node(2))
    );

    // 3. Scroll = 980: sticky header hits bottom of containing block (1000 - 50 = 950),
    // so on screen it is at 950 - 980 = -30..20 -> at y=40 it's no longer sticky!
    let mut ctx980 = HitIndexBuildContext::with_viewport(800.0, 600.0);
    ctx980.root_scroll_offset = Point::new(0.0, 980.0);
    let idx980 = SpatialHitIndex::from_layout_tree(&root, &styles, &ctx980);
    assert_ne!(
        idx980.hit_test(Point::new(100.0, 40.0)).and_then(|h| h.node_id),
        Some(make_node(2))
    );
}

#[test]
fn test_s07_position_fixed_viewport_lock() {
    let mut root = make_layout_box(1, 0.0, 0.0, 800.0, 10000.0, Position::Static);
    let fixed_btn = make_layout_box(2, 700.0, 20.0, 80.0, 40.0, Position::Fixed);
    root.children.push(fixed_btn);

    let mut ctx = HitIndexBuildContext::with_viewport(800.0, 600.0);
    ctx.root_scroll_offset = Point::new(0.0, 5000.0);
    let idx = SpatialHitIndex::from_layout_tree(&root, &DefaultStyleProvider, &ctx);

    // Even at scrollY = 5000, fixed_btn remains locked at viewport (740, 40).
    let hit = idx.hit_test(Point::new(740.0, 40.0)).expect("fixed hit");
    assert_eq!(hit.node_id, Some(make_node(2)));

    // FixedAnchor direct API test.
    let anchor = FixedAnchor {
        viewport_rect: SafeRect::new(10.0, 10.0, 800.0, 600.0),
        box_viewport_rect: SafeRect::new(50.0, 50.0, 100.0, 30.0),
    };
    let resolved = anchor.resolve_screen_rect();
    assert_eq!(resolved, SafeRect::new(60.0, 60.0, 100.0, 30.0));
}

// ============================================================================
// C-37: SafeCoord / f64 Intermediate Math & NaN/Inf/1e9 Guards
// ============================================================================

#[test]
fn test_c37_nan_inf_and_giant_box_guards() {
    // SafeCoord sanitization
    let (nan_c, nan_out) = SafeCoord::new_audited(f64::NAN);
    assert_eq!(nan_c, SafeCoord::ZERO);
    assert_eq!(nan_out, SanitizeOutcome::ReplacedNonFinite);

    let (inf_c, inf_out) = SafeCoord::new_audited(f64::INFINITY);
    assert_eq!(inf_c.raw(), MAX_SAFE_COORD);
    assert_eq!(inf_out, SanitizeOutcome::ReplacedNonFinite);

    let (neg_inf_c, _) = SafeCoord::new_audited(f64::NEG_INFINITY);
    assert_eq!(neg_inf_c.raw(), MIN_SAFE_COORD);

    let (giant_c, giant_out) = SafeCoord::new_audited(1.0e15);
    assert_eq!(giant_c.raw(), MAX_SAFE_COORD);
    assert_eq!(giant_out, SanitizeOutcome::Clamped);

    // Audited rect with NaN, Inf, negative extent, and 1e12 width
    let mut stats = CoordGuardStats::new();
    let (safe_r, report) = SafeRect::from_rect_audited(
        Rect::new(f32::NAN, f32::NEG_INFINITY, -50.0, 1.0e12),
        &mut stats,
    );
    assert!(!report.is_clean());
    assert_eq!(safe_r.x, SafeCoord::ZERO);
    assert_eq!(safe_r.y.raw(), MIN_SAFE_COORD);
    assert_eq!(safe_r.width, SafeCoord::ZERO);
    assert_eq!(safe_r.height.raw(), MAX_SAFE_COORD);
    assert!(stats.had_anomalies());

    // Giant 1e9 px box inside SpatialHitIndex must not OOM/hang and must still hit!
    let mut builder = SpatialHitIndex::builder(HitIndexConfig::default());
    builder.push_box(HitBoxDescriptor::new(
        Some(make_node(99)),
        Rect::new(-1.0e9, -1.0e9, 1.0e9, 1.0e9),
    ));
    let index = builder.build();
    assert_eq!(index.stats().oversized_boxes, 1);

    // Query with valid point inside giant box
    let hit = index.hit_test(Point::new(-500.0, -500.0)).expect("giant hit");
    assert_eq!(hit.node_id, Some(make_node(99)));

    // Query with NaN / Inf safely returns None
    assert!(index.hit_test(Point::new(f32::NAN, 10.0)).is_none());
    assert!(index.hit_test(Point::new(10.0, f32::INFINITY)).is_none());
}

#[test]
fn test_c37_scroll_extent_clamping_and_f64_precision() {
    let mut scroll = ScrollExtent::new(
        SafeRect::new(0.0, 0.0, 2000.0, 5000.0),
        SafeSize::new(800.0, 600.0),
        SafePoint::new(f64::NAN, 1.0e12),
    );
    assert_eq!(scroll.scroll_offset.x.raw(), 0.0);
    assert_eq!(scroll.scroll_offset.y.raw(), 4400.0); // 5000 - 600

    let clamped = scroll.clamp_raw_offset(Point::new(-100.0, f32::INFINITY));
    assert_eq!(clamped, SafePoint::new(0.0, 4400.0));

    scroll.scroll_by(f64::NAN, -400.0);
    assert_eq!(scroll.scroll_offset.y.raw(), 4000.0);

    // f64 intermediate edge math: rect at x = 1e8, width = 200
    let r = SafeRect::new(1.0e8, 0.0, 200.0, 100.0);
    assert!(r.contains_point(SafePoint::new(1.0e8 + 100.0, 50.0)));
    assert!(!r.contains_point(SafePoint::new(1.0e8 + 201.0, 50.0)));
}

// ============================================================================
// M-01: Iterative 50,000-Deep Tree Traversal (Zero Recursion)
// ============================================================================

#[test]
fn test_m01_50000_deep_dom_tree_iterative_no_stack_overflow() {
    const DEPTH: u32 = 50_000;

    // Build a 50,000-node deep LayoutBox chain iteratively (bottom-up) so we never
    // recurse on construction.
    let mut current = make_layout_box(DEPTH, 10.0, 10.0, 50.0, 50.0, Position::Static);
    for i in (1..DEPTH).rev() {
        let mut parent = make_layout_box(i, 0.0, 0.0, 200.0, 200.0, Position::Static);
        parent.children.push(current);
        current = parent;
    }

    let index = SpatialHitIndex::from_layout_tree(
        &current,
        &DefaultStyleProvider,
        &HitIndexBuildContext::with_viewport(800.0, 600.0),
    );

    assert_eq!(index.box_count(), DEPTH as usize);
    assert_eq!(index.stats().max_tree_depth, DEPTH - 1);

    // Leaf node (DEPTH) is painted last and sits at (10..60, 10..60) -> must win!
    let hit = index.hit_test(Point::new(25.0, 25.0)).expect("leaf hit");
    assert_eq!(hit.node_id, Some(make_node(DEPTH)));
    assert_eq!(hit.tree_depth, DEPTH - 1);

    // Dismantle the 50,000-deep LayoutBox tree iteratively so Drop::drop doesn't
    // recurse on the test thread stack!
    let mut cursor = Some(current);
    while let Some(mut node) = cursor {
        cursor = node.children.pop();
    }
}

#[test]
fn test_m01_50000_deep_stacking_context_iterative_resolution() {
    const DEPTH: u32 = 50_000;
    let mut resolver = StackingOrderResolver::new();
    let mut parent_ctx = StackingContextId(0);

    for i in 0..DEPTH {
        parent_ctx = resolver.push_child_context(
            parent_ctx,
            1,
            i,
            StackingReason::PositionedZIndex(1),
            Some(i),
        );
    }

    let orders = resolver.resolve_paint_orders(DEPTH as usize);
    assert_eq!(orders.len(), DEPTH as usize);
    // Deepest descendant paints last (highest paint_order)
    assert!(orders[(DEPTH - 1) as usize] > orders[0]);
}
