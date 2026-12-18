//! Integration tests for Phase 7/10 Part A — Modern CSS Layout (`C-11..C-24`).
//!
//! Covers all 7 subsystems in `nirvana_layout::modern_css_layout`:
//! 1. CSS Grid Level 2 `subgrid`
//! 2. `flex-basis: content` & `aspect-ratio` Flex Sizing
//! 3. Multi-Axis `position: sticky`
//! 4. `display: contents` Box Splicer
//! 5. CSS `text-wrap: balance` & `text-wrap: pretty`
//! 6. CSS `<ruby>` Layout
//! 7. `f64` Overflow-Safe Layout Audit (`LayoutF64Auditor`)

#![forbid(unsafe_code)]

use nirvana_layout::modern_css_layout::{
    AspectRatioSpec, AuditIssueKind, AuditThresholds, AuditableLayoutNode, BalancedLineBreaker,
    BoxEdges, CounterDirective, DisplayContentsSplicer, DisplayMode, FlexAlignContent,
    FlexBasisContentSolver, FlexBasisSpec, FlexContainerSpec, FlexDirection, FlexItemSpec,
    FlexJustifyContent, FlexWrap, FormattingContextKind, GridAxisPlacement, LayoutF64Auditor,
    LayoutRect, LayoutSize,
    LineBreakConfig, LineBreakMode, LogicalBoxNode, ModernCssLayoutEngine, MultiAxisStickyResolver,
    ParentGridTracks, RubyAlign, RubyContainerConfig, RubyLayoutEngine, RubyOverhangMode, RubyPair,
    RubyPosition, RubyTextRun, ScrollContainerClip, StickyBoxRole, StickyBoxSpec, StickyInsets,
    SubgridAxisMode, SubgridDefinition, SubgridItem, SubgridSolver, WordToken,
};

const EPS: f64 = 1.0e-4;

fn approx_eq(a: f64, b: f64) -> bool {
    (a - b).abs() <= EPS
}

// ============================================================================
// 1. CSS Grid Level 2 `subgrid` Tests
// ============================================================================

#[test]
fn test_subgrid_inherits_tracks_and_merges_named_lines_with_repeat() {
    let mut parent = ParentGridTracks::from_sizes(&[100.0, 150.0, 200.0, 120.0], &[60.0, 80.0], 10.0, 8.0);
    parent.add_column_line_name(2, "parent-main-start");
    parent.add_column_line_name(5, "parent-main-end");

    let mut def = SubgridDefinition::new(10, (1, 4), (0, 2));
    def.col_mode = SubgridAxisMode::Subgrid {
        extra_line_names: vec![vec!["sub-start".into()], vec!["mid".into()]],
        repeat_line_names: vec![vec!["rep-col".into()]],
    };

    let mut item = SubgridItem::new(101, LayoutSize::new(50.0, 20.0), LayoutSize::new(100.0, 40.0));
    item.column = GridAxisPlacement::named("parent-main-start", "rep-col");
    item.row = GridAxisPlacement::lines(1, 2);
    def.items.push(item);

    let solver = SubgridSolver::new();
    let resolved = solver.solve(&parent, &def).expect("subgrid solve");

    assert_eq!(resolved.col_tracks.len(), 3);
    assert_eq!(resolved.row_tracks.len(), 2);
    assert!(approx_eq(resolved.col_tracks[0].size, 150.0));
    assert!(approx_eq(resolved.col_tracks[1].size, 200.0));
    assert!(approx_eq(resolved.col_tracks[2].size, 120.0));

    // Merged line names should contain both parent and subgrid + repeat names.
    assert_eq!(
        resolved.merged_col_lines.resolve_named_line("parent-main-start", 1),
        Some(1)
    );
    assert_eq!(
        resolved.merged_col_lines.resolve_named_line("sub-start", 1),
        Some(1)
    );
    assert_eq!(
        resolved.merged_col_lines.resolve_named_line("rep-col", 1),
        Some(3)
    );
    assert_eq!(
        resolved.merged_col_lines.resolve_named_line("parent-main-end", 1),
        Some(4)
    );

    let placed = resolved.find_item(101).expect("item 101 placed");
    assert_eq!(placed.col_range, (0, 2));
    assert_eq!(placed.row_range, (0, 1));
    assert!(approx_eq(placed.local_rect.width, 150.0 + 10.0 + 200.0));
}

#[test]
fn test_subgrid_mbe_edge_deductions_and_gap_override() {
    let parent = ParentGridTracks::from_sizes(&[100.0, 100.0, 100.0], &[80.0], 10.0, 0.0);
    let mut def = SubgridDefinition::new(20, (0, 3), (0, 1));
    def.margin = BoxEdges::new(4.0, 10.0, 4.0, 10.0);
    def.padding = BoxEdges::new(6.0, 5.0, 6.0, 5.0);
    // Override column gap from 10.0 to 20.0 -> gap_delta_half = +5.0 on each interior edge.
    def.column_gap_override = Some(20.0);

    let solver = SubgridSolver::new();
    let resolved = solver.solve(&parent, &def).expect("subgrid solve");

    assert!(approx_eq(resolved.effective_column_gap, 20.0));
    // Track 0: 100 - 15 (left MBE) - 5 (end gap delta) = 80
    assert!(approx_eq(resolved.col_tracks[0].size, 80.0));
    // Track 1: 100 - 5 (start gap delta) - 5 (end gap delta) = 90
    assert!(approx_eq(resolved.col_tracks[1].size, 90.0));
    // Track 2: 100 - 5 (start gap delta) - 15 (right MBE) = 80
    assert!(approx_eq(resolved.col_tracks[2].size, 80.0));
    // Edge MBE contributions should be reported back to parent tracks 0 and 2.
    assert!(approx_eq(resolved.parent_col_contributions[0].mbe_contribution, 15.0));
    assert!(approx_eq(resolved.parent_col_contributions[1].mbe_contribution, 0.0));
    assert!(approx_eq(resolved.parent_col_contributions[2].mbe_contribution, 15.0));
}

#[test]
fn test_nested_subgrid_and_intrinsic_feedback() {
    let parent = ParentGridTracks::from_sizes(&[120.0, 120.0, 120.0, 120.0], &[60.0, 60.0], 12.0, 8.0);
    let mut outer = SubgridDefinition::new(30, (0, 4), (0, 2));
    outer.padding = BoxEdges::new(0.0, 8.0, 0.0, 8.0);

    let mut inner = SubgridDefinition::new(31, (1, 3), (0, 2));
    inner.padding = BoxEdges::new(0.0, 6.0, 0.0, 6.0);
    let mut deep_item = SubgridItem::new(301, LayoutSize::new(90.0, 30.0), LayoutSize::new(110.0, 40.0));
    deep_item.column = GridAxisPlacement::lines(1, 2);
    deep_item.row = GridAxisPlacement::lines(1, 2);
    inner.items.push(deep_item);
    outer.nested_subgrids.push(inner);

    let solver = SubgridSolver::new();
    let resolved = solver.solve(&parent, &outer).expect("nested subgrid solve");

    assert_eq!(resolved.nesting_depth, 0);
    let nested = resolved.find_nested(31).expect("nested subgrid 31");
    assert_eq!(nested.nesting_depth, 1);
    assert_eq!(nested.col_tracks.len(), 2);
    // Inner track 0 has 120 - 6 (inner left padding) = 114
    assert!(approx_eq(nested.col_tracks[0].size, 114.0));
    // Intrinsic contribution from deep_item (90 min + 6 inner padding = 96) propagates up to outer parent track 1.
    assert!(resolved.parent_col_contributions[1].min_content_contribution >= 96.0 - EPS);
}

#[test]
fn test_subgrid_span_out_of_bounds_returns_error() {
    let parent = ParentGridTracks::from_sizes(&[100.0, 100.0], &[50.0], 0.0, 0.0);
    let def = SubgridDefinition::new(40, (0, 5), (0, 1));
    let err = SubgridSolver::new().solve(&parent, &def).unwrap_err();
    assert!(matches!(err, nirvana_layout::ModernLayoutError::SubgridSpanOutOfBounds { .. }));
}

// ============================================================================
// 2. `flex-basis: content` & `aspect-ratio` Flex Sizing Tests
// ============================================================================

#[test]
fn test_flex_basis_content_with_aspect_ratio_transfer() {
    let container = FlexContainerSpec {
        direction: FlexDirection::Row,
        wrap: FlexWrap::NoWrap,
        main_size: 600.0,
        main_size_definite: true,
        cross_size: Some(150.0),
        main_gap: 10.0,
        ..FlexContainerSpec::default()
    };

    // Item 1: `flex-basis: content`, definite cross size 150 (stretched), `aspect-ratio: 2/1`
    // -> transferred flex base size = 150 * 2 = 300.
    let mut item1 = FlexItemSpec::content_sized(1, 50.0, 80.0, 50.0);
    item1.aspect_ratio = AspectRatioSpec::Ratio(2.0);
    item1.flex_grow = 0.0;

    // Item 2: `flex-basis: content`, max-content = 120, `flex-grow: 1` -> absorbs remaining 600 - 300 - 10 = 290.
    let mut item2 = FlexItemSpec::content_sized(2, 60.0, 120.0, 100.0);
    item2.flex_grow = 1.0;

    let solver = FlexBasisContentSolver::new();
    let result = solver.solve(&container, &[item1, item2]);
    assert_eq!(result.lines.len(), 1);

    let r1 = result.find_item(1).expect("item 1");
    let r2 = result.find_item(2).expect("item 2");
    assert!(r1.used_aspect_ratio);
    assert!(approx_eq(r1.flex_base_size, 300.0));
    assert!(approx_eq(r1.resolved_main_size, 300.0));
    assert!(approx_eq(r2.resolved_main_size, 290.0));
    assert!(approx_eq(r2.border_box_rect.x, 310.0));
}

#[test]
fn test_flex_freezing_loop_min_width_auto_and_max_clamping() {
    let container = FlexContainerSpec {
        direction: FlexDirection::Row,
        wrap: FlexWrap::NoWrap,
        main_size: 300.0,
        main_size_definite: true,
        main_gap: 0.0,
        ..FlexContainerSpec::default()
    };

    // Two items with large max-content shrinking into 300px:
    // Item 1 has min-content 180 and `min-width: auto` -> must clamp at 180 and freeze!
    // Item 2 has min-content 40 -> absorbs the remaining shrink down to 120.
    let mut item1 = FlexItemSpec::content_sized(10, 180.0, 300.0, 40.0);
    item1.flex_shrink = 1.0;
    item1.min_main_auto = true;

    let mut item2 = FlexItemSpec::content_sized(11, 40.0, 300.0, 40.0);
    item2.flex_shrink = 1.0;
    item2.min_main_auto = true;

    let result = FlexBasisContentSolver::new().solve(&container, &[item1, item2]);
    let line = &result.lines[0];
    assert!(line.freeze_iterations >= 2);

    let r1 = result.find_item(10).expect("item 10");
    let r2 = result.find_item(11).expect("item 11");
    assert!(r1.frozen_at_min);
    assert!(approx_eq(r1.resolved_main_size, 180.0));
    assert!(approx_eq(r2.resolved_main_size, 120.0));
}

#[test]
fn test_flex_multiline_wrap_with_main_and_cross_gaps() {
    let container = FlexContainerSpec {
        direction: FlexDirection::Row,
        wrap: FlexWrap::Wrap,
        main_size: 250.0,
        main_size_definite: true,
        main_gap: 20.0,
        cross_gap: 15.0,
        justify_content: FlexJustifyContent::FlexStart,
        align_content: FlexAlignContent::FlexStart,
        ..FlexContainerSpec::default()
    };

    // Each item is 100px wide: 100 + 20 + 100 = 220 <= 250 fits 2 per line, 3rd wraps to line 2.
    let items: Vec<FlexItemSpec> = (1..=3)
        .map(|id| {
            let mut it = FlexItemSpec::content_sized(id, 100.0, 100.0, 40.0);
            it.flex_basis = FlexBasisSpec::Length(100.0);
            it
        })
        .collect();

    let result = FlexBasisContentSolver::new().solve(&container, &items);
    assert_eq!(result.lines.len(), 2);
    assert_eq!(result.lines[0].items.len(), 2);
    assert_eq!(result.lines[1].items.len(), 1);
    assert!(approx_eq(result.lines[1].cross_position, 40.0 + 15.0));
    assert!(approx_eq(result.container_inner_cross, 40.0 + 15.0 + 40.0));
}

// ============================================================================
// 3. Multi-Axis `position: sticky` Tests
// ============================================================================

#[test]
fn test_sticky_simultaneous_top_left_and_containing_block_clamping() {
    let mut resolver = MultiAxisStickyResolver::new();
    resolver.register_scroller(ScrollContainerClip::new(
        1,
        LayoutRect::new(0.0, 0.0, 400.0, 300.0),
        120.0,
        250.0,
    ));

    let spec = StickyBoxSpec::new(
        50,
        1,
        LayoutRect::new(50.0, 100.0, 500.0, 400.0), // CB: x=[50..550], y=[100..500]
        LayoutRect::new(60.0, 120.0, 100.0, 50.0),  // normal flow
        StickyInsets::top_left(10.0, 20.0),
    );

    let res = resolver.resolve_one(&spec).expect("sticky resolve");
    // Scrollport x=[120..520], left=20 -> desired x = 140 (inside CB [50..450]).
    // Scrollport y=[250..550], top=10 -> desired y = 260 (inside CB [100..450]).
    assert!(res.is_stuck);
    assert!(approx_eq(res.resolved_rect.x, 140.0));
    assert!(approx_eq(res.resolved_rect.y, 260.0));

    // Now scroll way past the containing block bottom (scroll_y = 600):
    // sticky box must clamp at CB bottom - height = 500 - 50 = 450, NEVER escaping CB!
    resolver.set_scroll_offset(1, 120.0, 600.0);
    let clamped = resolver.resolve_one(&spec).expect("sticky clamped");
    assert!(clamped.y_detail.clamped_cb_end);
    assert!(approx_eq(clamped.resolved_rect.y, 450.0));
}

#[test]
fn test_sticky_nested_scroll_containers_and_table_corner_cell() {
    let mut resolver = MultiAxisStickyResolver::new();
    // Outer page scroller scrolled down by 200px.
    resolver.register_scroller(ScrollContainerClip::new(
        1,
        LayoutRect::new(0.0, 0.0, 800.0, 600.0),
        0.0,
        200.0,
    ));
    // Inner scrollable table wrapper positioned at y=150 in outer scroller, scrolled internally by (80, 50).
    let mut inner = ScrollContainerClip::new(
        2,
        LayoutRect::new(0.0, 150.0, 500.0, 300.0),
        80.0,
        50.0,
    );
    inner.parent_scroll_id = Some(1);
    resolver.register_scroller(inner);

    // Table corner header cell sticking to both `top: 0` and `left: 0`.
    let mut corner = StickyBoxSpec::new(
        60,
        2,
        LayoutRect::new(0.0, 0.0, 1000.0, 800.0),
        LayoutRect::new(0.0, 0.0, 120.0, 40.0),
        StickyInsets::top_left(0.0, 0.0),
    );
    corner.role = StickyBoxRole::TableCornerCell;
    corner.table_box_rect = Some(LayoutRect::new(0.0, 0.0, 1000.0, 800.0));

    let res = resolver.resolve_one(&corner).expect("nested sticky resolve");
    assert_eq!(res.contributing_scrollers, vec![2, 1]);
    // Outer scroller cuts off the top 50px of inner viewport (200 - 150 = 50), so effective
    // top in inner content coords is 50 (inner scroll_y) + 50 (outer clip) = 100.
    assert!(approx_eq(res.resolved_rect.x, 80.0));
    assert!(approx_eq(res.resolved_rect.y, 100.0));
}

#[test]
fn test_sticky_simultaneous_opposing_top_and_bottom_insets() {
    let mut resolver = MultiAxisStickyResolver::new();
    resolver.register_scroller(ScrollContainerClip::new(
        1,
        LayoutRect::new(0.0, 0.0, 500.0, 400.0),
        0.0,
        0.0,
    ));

    // Normal flow y=500 is below the initial viewport [0..400].
    // With bottom=20, box height=40 -> pulled up to 400 - 20 - 40 = 340.
    let spec = StickyBoxSpec::new(
        70,
        1,
        LayoutRect::new(0.0, 0.0, 500.0, 1000.0),
        LayoutRect::new(0.0, 500.0, 200.0, 40.0),
        StickyInsets::new(Some(20.0), None, Some(20.0), None),
    );

    let res = resolver.resolve_one(&spec).expect("opposing insets");
    assert!(res.y_detail.stuck_end);
    assert!(approx_eq(res.resolved_rect.y, 340.0));
}

// ============================================================================
// 4. `display: contents` Box Splicer Tests
// ============================================================================

#[test]
fn test_display_contents_splices_into_flex_preserving_inheritance_and_counters() {
    let mut root = LogicalBoxNode::element(1, "div", DisplayMode::Flex);
    root.style.font_size_px = Some(16.0);
    root.counters.push(CounterDirective::Reset("item".into(), 0));

    // Wrapper with `display: contents` sets color and increments counter!
    let mut wrapper = LogicalBoxNode::element(2, "section", DisplayMode::Contents);
    wrapper.style.color_rgba = Some(0xFF00_AAFF);
    wrapper.style.custom_properties.insert("--accent".into(), "teal".into());
    wrapper.counters.push(CounterDirective::Increment("item".into(), 1));

    let mut grand1 = LogicalBoxNode::element(3, "span", DisplayMode::Inline);
    grand1.counters.push(CounterDirective::Increment("item".into(), 1));
    grand1.flex_grow = Some(1.0);

    let mut grand2 = LogicalBoxNode::element(4, "span", DisplayMode::Inline);
    grand2.counters.push(CounterDirective::Increment("item".into(), 1));

    wrapper.children.push(grand1);
    wrapper.children.push(grand2);
    root.children.push(wrapper);

    let splicer = DisplayContentsSplicer::new();
    let report = splicer.splice(&root).expect("splice");

    assert_eq!(report.root_context, FormattingContextKind::Flex);
    assert_eq!(report.eliminated_contents_ids, vec![2]);
    assert_eq!(report.children.len(), 2);

    // Both grandchildren are directly spliced into flex parent 1 and blockified from Inline -> Block.
    let c1 = &report.children[0];
    let c2 = &report.children[1];
    assert_eq!(c1.node_id, 3);
    assert_eq!(c1.formatting_parent_id, 1);
    assert_eq!(c1.spliced_through, vec![2]);
    assert_eq!(c1.effective_display, DisplayMode::Block);
    assert_eq!(c1.inherited_style.color_rgba, Some(0xFF00_AAFF));
    assert_eq!(c1.inherited_style.font_size_px, Some(16.0));
    assert_eq!(
        c1.inherited_style.custom_properties.get("--accent").map(String::as_str),
        Some("teal")
    );
    // Counter order: wrapper (+1 => 1), grand1 (+1 => 2), grand2 (+1 => 3).
    assert_eq!(c1.counter_snapshot.get("item"), Some(&2));
    assert_eq!(c2.counter_snapshot.get("item"), Some(&3));
}

#[test]
fn test_display_contents_replaced_element_fallback_and_pseudo_elements() {
    let mut root = LogicalBoxNode::element(1, "div", DisplayMode::Grid);

    // Replaced <img> with `display: contents` must behave as `display: none`.
    let img = LogicalBoxNode::element(2, "img", DisplayMode::Contents);

    // Nested `display: contents` with ::before and ::after pseudo-elements.
    let mut contents = LogicalBoxNode::element(3, "div", DisplayMode::Contents);
    contents.pseudo_before = Some(Box::new(LogicalBoxNode::element(4, "::before", DisplayMode::Inline)));
    contents.children.push(LogicalBoxNode::element(5, "p", DisplayMode::Block));
    contents.pseudo_after = Some(Box::new(LogicalBoxNode::element(6, "::after", DisplayMode::Inline)));

    root.children.push(img);
    root.children.push(contents);

    let report = DisplayContentsSplicer::new().splice(&root).expect("splice");
    assert_eq!(report.replaced_contents_fallback_ids, vec![2]);
    let ids: Vec<u64> = report.children.iter().map(|c| c.node_id).collect();
    assert_eq!(ids, vec![4, 5, 6]);
}

// ============================================================================
// 5. CSS `text-wrap: balance` & `text-wrap: pretty` Tests
// ============================================================================

#[test]
fn test_text_wrap_balance_reduces_line_width_variance_vs_greedy() {
    // Classic heading where greedy packs line 1 full and leaves 1 short word on line 2.
    let tokens = WordToken::from_monospace_text(
        "Designing Modern Browser Layout Engines Today",
        10.0,
    );
    let breaker = BalancedLineBreaker::new();

    let greedy = breaker.break_lines(
        &tokens,
        &LineBreakConfig {
            max_width: 320.0,
            mode: LineBreakMode::Wrap,
            ..LineBreakConfig::default()
        },
    );
    let balanced = breaker.break_lines(
        &tokens,
        &LineBreakConfig {
            max_width: 320.0,
            mode: LineBreakMode::Balance,
            ..LineBreakConfig::default()
        },
    );

    assert_eq!(greedy.lines.len(), balanced.lines.len());
    assert!(!balanced.fell_back_to_greedy);
    assert!(
        balanced.width_variance < greedy.width_variance,
        "expected balanced variance ({}) < greedy variance ({})",
        balanced.width_variance,
        greedy.width_variance
    );
}

#[test]
fn test_text_wrap_balance_falls_back_beyond_6_lines() {
    let long_text = (0..40).map(|_| "layout").collect::<Vec<_>>().join(" ");
    let tokens = WordToken::from_monospace_text(&long_text, 10.0);

    let res = BalancedLineBreaker::new().break_lines(
        &tokens,
        &LineBreakConfig {
            max_width: 150.0,
            mode: LineBreakMode::Balance,
            balance_max_lines: 6,
            ..LineBreakConfig::default()
        },
    );
    assert!(res.lines.len() > 6);
    assert!(res.fell_back_to_greedy);
    assert_eq!(res.mode_used, LineBreakMode::Wrap);
}

#[test]
fn test_text_wrap_pretty_avoids_short_last_line_orphan() {
    // Line 1: "alpha bravo charlie delta" (25 chars = 250px)
    // Line 2: "echo foxtrot golf hotel"   (23 chars = 230px)
    // Line 3 (greedy): "end."             (4 chars  = 40px -> single-word orphan!)
    let tokens = WordToken::from_monospace_text(
        "alpha bravo charlie delta echo foxtrot golf hotel end.",
        10.0,
    );
    let breaker = BalancedLineBreaker::new();

    let greedy = breaker.break_lines(
        &tokens,
        &LineBreakConfig {
            max_width: 250.0,
            mode: LineBreakMode::Wrap,
            ..LineBreakConfig::default()
        },
    );
    let pretty = breaker.break_lines(
        &tokens,
        &LineBreakConfig {
            max_width: 250.0,
            mode: LineBreakMode::Pretty,
            ..LineBreakConfig::default()
        },
    );

    let greedy_last_words = {
        let last = greedy.lines.last().unwrap();
        last.token_range.1 - last.token_range.0
    };
    let pretty_last_words = {
        let last = pretty.lines.last().unwrap();
        last.token_range.1 - last.token_range.0
    };
    assert_eq!(greedy_last_words, 1);
    assert!(
        pretty_last_words >= 2,
        "expected pretty mode to pull >= 2 words onto last line, got {}",
        pretty_last_words
    );
    assert!(!pretty.has_short_last_line);
}

// ============================================================================
// 6. CSS `<ruby>` Layout Tests
// ============================================================================

#[test]
fn test_ruby_over_under_and_alignment_modes() {
    let base = RubyTextRun::from_uniform("漢字", 20.0, 20.0); // width 40
    let ann = RubyTextRun::from_uniform("かん", 10.0, 10.0); // width 20 (narrower -> distributes)

    let pair = RubyPair::new(1, base, ann);
    let engine = RubyLayoutEngine::new();

    // `over` + `space-between`
    let over_sb = engine.layout(
        std::slice::from_ref(&pair),
        &RubyContainerConfig {
            position: RubyPosition::Over,
            align: RubyAlign::SpaceBetween,
            annotation_gap: 2.0,
            ..RubyContainerConfig::default()
        },
    );
    let p_over = &over_sb.pairs[0];
    let ann_rect = p_over.annotation_rect.expect("annotation rect");
    assert!(ann_rect.bottom() <= p_over.base_rect.top() + EPS);
    // Cluster 0 at x=0, cluster 1 flush to right edge (40 - 10 = 30).
    assert!(approx_eq(p_over.annotation_clusters[0].x, 0.0));
    assert!(approx_eq(p_over.annotation_clusters[1].x, 30.0));

    // `under` + `center`
    let under_center = engine.layout(
        &[pair],
        &RubyContainerConfig {
            position: RubyPosition::Under,
            align: RubyAlign::Center,
            annotation_gap: 2.0,
            ..RubyContainerConfig::default()
        },
    );
    let p_under = &under_center.pairs[0];
    let u_rect = p_under.annotation_rect.expect("under annotation rect");
    assert!(u_rect.top() >= p_under.base_rect.bottom() - EPS);
    // Centered: (40 - 20) / 2 = 10.0
    assert!(approx_eq(p_under.annotation_clusters[0].x, 10.0));
}

#[test]
fn test_ruby_overhang_clamping_to_half_em_and_neighbor_capacity() {
    // Narrow base (16px) with wide annotation (60px, font_size 12px -> max overhang = 0.5 * 12 = 6px/side).
    let pair = RubyPair::new(
        1,
        RubyTextRun::from_uniform("漢", 16.0, 16.0),
        RubyTextRun::from_uniform("かんじよみ", 12.0, 12.0),
    );
    let engine = RubyLayoutEngine::new();

    let with_overhang = engine.layout(
        std::slice::from_ref(&pair),
        &RubyContainerConfig {
            overhang: RubyOverhangMode::Auto,
            max_overhang_em_ratio: 0.5,
            leading_adjacent_width: 40.0,
            trailing_adjacent_width: 4.0, // tighter than 6px -> clamps right overhang to 4.0!
            ..RubyContainerConfig::default()
        },
    );
    let p = &with_overhang.pairs[0];
    assert!(approx_eq(p.left_overhang, 6.0));
    assert!(approx_eq(p.right_overhang, 4.0));
    assert!(approx_eq(p.pair_advance, 60.0 - 6.0 - 4.0));

    let no_overhang = engine.layout(
        &[pair],
        &RubyContainerConfig {
            overhang: RubyOverhangMode::None,
            leading_adjacent_width: 40.0,
            trailing_adjacent_width: 40.0,
            ..RubyContainerConfig::default()
        },
    );
    assert!(approx_eq(no_overhang.pairs[0].left_overhang, 0.0));
    assert!(approx_eq(no_overhang.pairs[0].right_overhang, 0.0));
    assert!(approx_eq(no_overhang.pairs[0].pair_advance, 60.0));
}

// ============================================================================
// 7. `f64` Overflow-Safe Layout Audit (`LayoutF64Auditor`) Tests
// ============================================================================

#[test]
fn test_layout_f64_auditor_detects_and_sanitizes_nan_inf_f32_overflow_and_negative_dims() {
    let mut tree = AuditableLayoutNode {
        node_id: 1,
        label: "root".into(),
        x: f64::NAN,
        y: f64::INFINITY,
        width: -50.0,
        height: 1.0e50, // exceeds f32::MAX!
        scroll_x: f64::NEG_INFINITY,
        scroll_y: 5.0e8, // exceeds default max_safe_coord (1e7)
        baseline: 1.0e-315, // subnormal
        transform_scale_x: 1.0e9,
        transform_scale_y: 1.0,
        children: vec![AuditableLayoutNode::from_rect(
            2,
            "clean-child",
            LayoutRect::new(10.0, 20.0, 300.0, 200.0),
        )],
    };

    let auditor = LayoutF64Auditor::new();
    let report = auditor.audit_and_sanitize_tree(&mut tree);

    assert_eq!(report.nodes_audited, 2);
    assert!(!report.is_clean);
    assert!(report.is_f32_export_safe);
    assert_eq!(report.nan_count, 1);
    assert_eq!(report.inf_count, 2);
    assert_eq!(report.f32_saturation_count, 1);
    assert_eq!(report.negative_dimension_count, 1);

    // Verify sanitized values are all finite and f32-safe.
    assert!(approx_eq(tree.x, 0.0));
    assert!(approx_eq(tree.y, auditor.thresholds.max_safe_coord));
    assert!(approx_eq(tree.width, 0.0));
    assert!(approx_eq(tree.height, auditor.thresholds.max_safe_size));
    assert!(approx_eq(tree.scroll_x, -auditor.thresholds.max_safe_coord));
    assert!(approx_eq(tree.baseline, 0.0));
    assert!(auditor.to_safe_f32(tree.height).is_finite());
    assert!(report
        .issues
        .iter()
        .any(|iss| iss.kind == AuditIssueKind::F32SaturationOverflow));
}

#[test]
fn test_layout_f64_auditor_safe_arithmetic_and_depth_guard() {
    let auditor = LayoutF64Auditor::with_thresholds(AuditThresholds {
        max_nesting_depth: 3,
        ..AuditThresholds::default()
    });

    assert!(approx_eq(auditor.safe_div(100.0, 0.0, 42.0), 42.0));
    assert!(approx_eq(
        auditor.safe_mul(1.0e200, 1.0e200),
        auditor.thresholds.max_safe_coord
    ));

    // Build depth-5 chain to trigger MaxDepthExceeded.
    let mut node = AuditableLayoutNode::from_rect(5, "leaf", LayoutRect::new(0.0, 0.0, 10.0, 10.0));
    for id in (1..5).rev() {
        let mut parent =
            AuditableLayoutNode::from_rect(id, "box", LayoutRect::new(0.0, 0.0, 100.0, 100.0));
        parent.children.push(node);
        node = parent;
    }
    let report = auditor.audit_tree(&node);
    assert!(report
        .issues
        .iter()
        .any(|i| i.kind == AuditIssueKind::MaxDepthExceeded));
}

#[test]
fn test_unified_modern_css_layout_engine_facade() {
    let engine = ModernCssLayoutEngine::new();

    // 1. Subgrid + audit
    let parent = ParentGridTracks::from_sizes(&[100.0, 150.0], &[60.0], 8.0, 0.0);
    let mut sg = SubgridDefinition::new(1, (0, 2), (0, 1));
    sg.items
        .push(SubgridItem::new(10, LayoutSize::new(40.0, 20.0), LayoutSize::new(80.0, 40.0)));
    let (resolved_sg, sg_audit) = engine.solve_and_audit_subgrid(&parent, &sg).expect("sg");
    assert!(sg_audit.is_clean);
    assert_eq!(resolved_sg.placed_items.len(), 1);

    // 2. Flex + audit
    let flex_container = FlexContainerSpec::default();
    let flex_items = vec![FlexItemSpec::content_sized(1, 50.0, 120.0, 40.0)];
    let (resolved_flex, flex_audit) = engine.solve_and_audit_flex(&flex_container, &flex_items);
    assert!(flex_audit.is_clean);
    assert_eq!(resolved_flex.lines.len(), 1);

    // 3. Ruby + audit
    let ruby_pairs = vec![RubyPair::new(
        1,
        RubyTextRun::from_uniform("東京", 18.0, 18.0),
        RubyTextRun::from_uniform("とうきょう", 9.0, 9.0),
    )];
    let (laid_out_ruby, ruby_audit) =
        engine.layout_and_audit_ruby(&ruby_pairs, &RubyContainerConfig::default());
    assert!(ruby_audit.is_clean);
    assert_eq!(laid_out_ruby.pairs.len(), 1);
}
