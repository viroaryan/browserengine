#![forbid(unsafe_code)]

use nirvana_layout::box_type::{BoxType, LayoutBox};
use nirvana_layout::dimensions::EdgeSizes;
use nirvana_layout::incremental_layout::{
    BoundaryConfig, BoundaryEligibility, BoundaryMap, BoundaryReason, BoundaryRejectReason,
    CachedLayoutResult, ComputedBoxGeometry, ConstraintSpace, ContainmentFlags, FlexAxis,
    FloatExclusionSignature, FragmentCacheHitKind, IncrementalLayoutEngine, IncrementalLayoutTree,
    IncrementalNodeStyle, IntrinsicConstraintKey,
    IntrinsicSizeCache, LayoutDirtyFlags, LayoutDirtyTree, LayoutFragmentCache, LayoutGeneration,
    LayoutNodeId, LayoutPassKind, MinMaxSizes, MutationKind, PositionedOffsets, QuantizedPx,
    RelayoutBoundaryDetector, SizeSpec, WritingModeKey,
};
use nirvana_style::values::{Display, Overflow, Position};
use std::time::Instant;

fn make_text_node(
    tree: &mut IncrementalLayoutTree,
    parent: LayoutNodeId,
    text: &str,
    font_size: f32,
) -> LayoutNodeId {
    tree.append_child(
        parent,
        IncrementalNodeStyle::text(font_size),
        Some(text.to_string()),
    )
}

#[test]
fn test_containment_flags_parsing_and_bitwise_ops() {
    assert_eq!(ContainmentFlags::parse_css("none"), ContainmentFlags::NONE);
    assert_eq!(
        ContainmentFlags::parse_css("strict"),
        ContainmentFlags::STRICT
    );
    assert_eq!(
        ContainmentFlags::parse_css("content"),
        ContainmentFlags::CONTENT
    );

    let custom = ContainmentFlags::parse_css("layout size");
    assert!(custom.has_layout());
    assert!(custom.has_size());
    assert!(custom.has_inline_size());
    assert!(!custom.has_paint());
    assert_eq!(custom, ContainmentFlags::LAYOUT | ContainmentFlags::SIZE);

    let inline_only = ContainmentFlags::parse_css("inline-size paint");
    assert!(inline_only.has_inline_size());
    assert!(!inline_only.has_size());
    assert!(inline_only.has_paint());
    assert_eq!(format!("{}", ContainmentFlags::STRICT), "strict");
    assert_eq!(format!("{}", ContainmentFlags::CONTENT), "content");
    assert_eq!(format!("{}", ContainmentFlags::NONE), "none");
}

#[test]
fn test_relayout_boundary_detector_containment_modes() {
    let detector = RelayoutBoundaryDetector::new();

    // 1. contain: strict (even with auto width/height) is always a boundary.
    let strict_auto = IncrementalNodeStyle {
        containment: ContainmentFlags::STRICT,
        ..IncrementalNodeStyle::block()
    };
    assert_eq!(
        detector.evaluate_style(&strict_auto, false),
        BoundaryEligibility::Eligible(BoundaryReason::StrictContainment)
    );

    // 2. contain: layout size is always a boundary.
    let layout_size = IncrementalNodeStyle {
        containment: ContainmentFlags::LAYOUT | ContainmentFlags::SIZE,
        ..IncrementalNodeStyle::block()
    };
    assert_eq!(
        detector.evaluate_style(&layout_size, false),
        BoundaryEligibility::Eligible(BoundaryReason::LayoutAndSizeContainment)
    );

    // 3. contain: content with definite fixed dimensions is a boundary.
    let content_fixed = IncrementalNodeStyle::content_container(Some(320.0), Some(200.0));
    assert_eq!(
        detector.evaluate_style(&content_fixed, false),
        BoundaryEligibility::Eligible(BoundaryReason::ContentContainmentWithDefiniteSize)
    );

    // 4. contain: content with auto height is NOT a boundary (descendants can resize it).
    let content_auto_h = IncrementalNodeStyle::content_container(Some(320.0), None);
    assert_eq!(
        detector.evaluate_style(&content_auto_h, false),
        BoundaryEligibility::Ineligible(BoundaryRejectReason::AutoSizeWithoutSizeContainment)
    );

    // 5. contain: layout with definite fixed dimensions is a boundary.
    let layout_fixed = IncrementalNodeStyle {
        containment: ContainmentFlags::LAYOUT,
        ..IncrementalNodeStyle::fixed_block(250.0, 150.0)
    };
    assert_eq!(
        detector.evaluate_style(&layout_fixed, false),
        BoundaryEligibility::Eligible(BoundaryReason::LayoutContainmentWithDefiniteSize)
    );
}

#[test]
fn test_relayout_boundary_detector_overflow_heuristics_and_rejections() {
    let detector = RelayoutBoundaryDetector::new();

    // Fixed width & height with overflow: hidden / scroll / auto / clip -> boundary.
    for ov in [
        Overflow::Hidden,
        Overflow::Scroll,
        Overflow::Auto,
        Overflow::Clip,
    ] {
        let style = IncrementalNodeStyle {
            overflow_x: ov,
            overflow_y: ov,
            ..IncrementalNodeStyle::fixed_block(300.0, 200.0)
        };
        assert_eq!(
            detector.evaluate_style(&style, false),
            BoundaryEligibility::Eligible(BoundaryReason::FixedSizeClippedContainer)
        );
    }

    // Fixed width & height with overflow: visible -> rejected.
    let visible = IncrementalNodeStyle::fixed_block(300.0, 200.0);
    assert_eq!(
        detector.evaluate_style(&visible, false),
        BoundaryEligibility::Ineligible(BoundaryRejectReason::OverflowVisible)
    );

    // Percentage width -> rejected even with overflow: hidden.
    let pct_w = IncrementalNodeStyle {
        width: SizeSpec::Percent(50.0),
        height: SizeSpec::Px(200.0),
        overflow_x: Overflow::Hidden,
        overflow_y: Overflow::Hidden,
        ..IncrementalNodeStyle::block()
    };
    assert_eq!(
        detector.evaluate_style(&pct_w, false),
        BoundaryEligibility::Ineligible(BoundaryRejectReason::PercentageDependsOnParent)
    );

    // Inline box -> rejected.
    let inline_box = IncrementalNodeStyle {
        display: Display::Inline,
        overflow_x: Overflow::Hidden,
        overflow_y: Overflow::Hidden,
        ..IncrementalNodeStyle::fixed_block(100.0, 40.0)
    };
    assert_eq!(
        detector.evaluate_style(&inline_box, false),
        BoundaryEligibility::Ineligible(BoundaryRejectReason::IsInlineBox)
    );

    // Table cell -> rejected.
    let cell = IncrementalNodeStyle {
        display: Display::TableCell,
        containment: ContainmentFlags::STRICT,
        ..IncrementalNodeStyle::fixed_block(100.0, 40.0)
    };
    assert_eq!(
        detector.evaluate_style(&cell, false),
        BoundaryEligibility::Ineligible(BoundaryRejectReason::IsTablePart)
    );

    // Document root -> rejected as inner boundary.
    assert_eq!(
        detector.evaluate_style(&IncrementalNodeStyle::strict_container(800.0, 600.0), true),
        BoundaryEligibility::Ineligible(BoundaryRejectReason::IsDocumentRoot)
    );

    // Heuristics disabled -> overflow: hidden rejected, contain: strict still eligible.
    let strict_only = RelayoutBoundaryDetector::with_config(BoundaryConfig {
        enable_overflow_heuristics: false,
        ..BoundaryConfig::default()
    });
    assert_eq!(
        strict_only.evaluate_style(&IncrementalNodeStyle::fixed_overflow_hidden(200.0, 100.0), false),
        BoundaryEligibility::Ineligible(BoundaryRejectReason::HeuristicsDisabled)
    );
    assert_eq!(
        strict_only.evaluate_style(&IncrementalNodeStyle::strict_container(200.0, 100.0), false),
        BoundaryEligibility::Eligible(BoundaryReason::StrictContainment)
    );
}

#[test]
fn test_dirty_flag_propagation_stops_at_strict_and_overflow_boundaries() {
    let (mut tree, root) = IncrementalLayoutTree::with_root(IncrementalNodeStyle::block());
    let wrapper = tree.append_child(root, IncrementalNodeStyle::block(), None);
    let strict_box = tree.append_child(
        wrapper,
        IncrementalNodeStyle::strict_container(300.0, 200.0),
        None,
    );
    let strict_inner = tree.append_child(strict_box, IncrementalNodeStyle::block(), None);
    let strict_text = make_text_node(&mut tree, strict_inner, "hello world", 16.0);

    let overflow_box = tree.append_child(
        wrapper,
        IncrementalNodeStyle::fixed_overflow_hidden(300.0, 200.0),
        None,
    );
    let overflow_text = make_text_node(&mut tree, overflow_box, "clipped text", 16.0);

    let uncontained = tree.append_child(wrapper, IncrementalNodeStyle::block(), None);
    let uncontained_text = make_text_node(&mut tree, uncontained, "normal flow", 16.0);

    let mut bmap = BoundaryMap::new(RelayoutBoundaryDetector::new());
    bmap.recompute_all(&tree);
    assert!(bmap.is_boundary(strict_box));
    assert!(bmap.is_boundary(overflow_box));
    assert!(!bmap.is_boundary(wrapper));
    assert_eq!(bmap.nearest_boundary_ancestor(strict_text), Some(strict_box));
    assert_eq!(
        bmap.nearest_boundary_ancestor(overflow_text),
        Some(overflow_box)
    );
    assert_eq!(bmap.nearest_boundary_ancestor(uncontained_text), None);

    // 1. Mutation inside contain: strict stops at strict_box.
    let mut dirty = LayoutDirtyTree::with_capacity(tree.slot_count());
    let res1 = dirty.mark_mutation(&tree, &bmap, strict_text, MutationKind::TextChanged);
    assert_eq!(res1.stopped_at_boundary, Some(strict_box));
    assert!(!res1.reached_root);
    assert_eq!(res1.scheduled_root, strict_box);
    assert!(dirty.flags(root).is_clean());
    assert!(dirty.flags(wrapper).is_clean());
    assert!(dirty
        .flags(strict_box)
        .contains(LayoutDirtyFlags::NEEDS_CHILD_LAYOUT));

    // 2. Mutation inside fixed overflow: hidden stops at overflow_box.
    dirty.clear_all();
    let res2 = dirty.mark_mutation(&tree, &bmap, overflow_text, MutationKind::TextChanged);
    assert_eq!(res2.stopped_at_boundary, Some(overflow_box));
    assert!(!res2.reached_root);
    assert!(dirty.flags(root).is_clean());

    // 3. Mutation outside any boundary reaches root.
    dirty.clear_all();
    let res3 = dirty.mark_mutation(&tree, &bmap, uncontained_text, MutationKind::TextChanged);
    assert_eq!(res3.stopped_at_boundary, None);
    assert!(res3.reached_root);
    assert_eq!(res3.scheduled_root, root);
    assert!(dirty
        .flags(root)
        .contains(LayoutDirtyFlags::NEEDS_CHILD_LAYOUT));
}

#[test]
fn test_dirty_flag_propagation_crosses_boundary_on_own_size_mutation() {
    let (mut tree, root) = IncrementalLayoutTree::with_root(IncrementalNodeStyle::block());
    let parent = tree.append_child(root, IncrementalNodeStyle::block(), None);
    let boundary = tree.append_child(
        parent,
        IncrementalNodeStyle::strict_container(200.0, 100.0),
        None,
    );

    let mut bmap = BoundaryMap::new(RelayoutBoundaryDetector::new());
    bmap.recompute_all(&tree);
    assert!(bmap.is_boundary(boundary));

    // Mutating the boundary's *own* outer size must cross the boundary to reach root.
    let mut dirty = LayoutDirtyTree::with_capacity(tree.slot_count());
    let res = dirty.mark_mutation(&tree, &bmap, boundary, MutationKind::SizeChanged);
    assert!(res.reached_root);
    assert_eq!(res.scheduled_root, root);
    assert!(dirty
        .flags(parent)
        .contains(LayoutDirtyFlags::NEEDS_CHILD_LAYOUT));
    assert!(dirty
        .flags(root)
        .contains(LayoutDirtyFlags::NEEDS_CHILD_LAYOUT));
}

#[test]
fn test_dirty_flag_propagation_stack_safe_deep_tree() {
    // 15,000-node deep linear chain — would overflow a standard OS stack if recursive.
    const DEPTH: usize = 15_000;
    let (mut tree, root) = IncrementalLayoutTree::with_root(IncrementalNodeStyle::block());
    let mut curr = root;
    for _ in 1..DEPTH {
        curr = tree.append_child(curr, IncrementalNodeStyle::block(), None);
    }
    let leaf = curr;

    let mut bmap = BoundaryMap::new(RelayoutBoundaryDetector::new());
    bmap.recompute_all(&tree);
    assert_eq!(bmap.stats().total_evaluated as usize, DEPTH);

    let mut dirty = LayoutDirtyTree::with_capacity(tree.slot_count());
    let res = dirty.mark_mutation(&tree, &bmap, leaf, MutationKind::TextChanged);
    assert!(res.reached_root);
    assert_eq!(res.ancestors_traversed as usize, DEPTH - 1);
    assert_eq!(dirty.dirty_node_count(), DEPTH);

    // Run full iterative engine layout on the 15,000-deep chain without stack overflow.
    let mut engine = IncrementalLayoutEngine::with_defaults(tree, 1280.0, 720.0);
    let report = engine.layout_full();
    assert_eq!(report.nodes_laid_out as usize, DEPTH);
    assert!(engine.verify_invariants().is_ok());
}

#[test]
fn test_intrinsic_size_cache_hits_misses_and_targeted_invalidation() {
    let (mut tree, root) = IncrementalLayoutTree::with_root(IncrementalNodeStyle::block());
    let left_panel = tree.append_child(root, IncrementalNodeStyle::block(), None);
    let left_text = make_text_node(&mut tree, left_panel, "supercalifragilistic words", 16.0);

    let right_strict = tree.append_child(
        root,
        IncrementalNodeStyle::strict_container(240.0, 120.0),
        None,
    );
    let right_text = make_text_node(&mut tree, right_strict, "isolated content", 16.0);

    let mut bmap = BoundaryMap::new(RelayoutBoundaryDetector::new());
    bmap.recompute_all(&tree);

    let mut cache = IntrinsicSizeCache::default();
    let gen1 = LayoutGeneration(1);

    // Cold computation populates root, left_panel, left_text, right_strict.
    let root_mm = cache.compute_or_get_iterative(&tree, root, None, gen1);
    assert!(root_mm.max_content_inline > root_mm.min_content_inline);
    assert!(root_mm.min_content_inline >= 240.0); // right_strict is 240px wide

    let misses_after_cold = cache.stats().misses;
    let hits_before_warm = cache.stats().hits;

    // Warm repeat query -> pure cache hit, zero misses.
    let root_mm_warm = cache.compute_or_get_iterative(&tree, root, None, gen1);
    assert_eq!(root_mm_warm, root_mm);
    assert_eq!(cache.stats().misses, misses_after_cold);
    assert_eq!(cache.stats().hits, hits_before_warm + 1);

    // Querying with a definite available block size still hits via relaxed block-independent fallback.
    let root_mm_def_block = cache.compute_or_get_iterative(&tree, root, Some(600.0), gen1);
    assert_eq!(root_mm_def_block, root_mm);
    assert_eq!(cache.stats().hits, hits_before_warm + 2);

    // Mutate right_text inside right_strict -> invalidates right_text ONLY, NOT root or left_panel!
    cache.compute_or_get_iterative(&tree, right_text, None, gen1);
    let removed = cache.invalidate_node_and_ancestors(&tree, &bmap, right_text, false);
    assert_eq!(removed, 1);

    // Root and left_panel are still cached!
    let hits_before_check = cache.stats().hits;
    let _ = cache.compute_or_get_iterative(&tree, root, None, gen1);
    let _ = cache.compute_or_get_iterative(&tree, left_panel, None, gen1);
    assert_eq!(cache.stats().hits, hits_before_check + 2);

    // Mutate left_text -> invalidates left_text, left_panel, and root (3 nodes),
    // while right_strict stays cached.
    if let Some(n) = tree.get_mut(left_text) {
        n.text_content = Some("hi".to_string());
    }
    let removed_left = cache.invalidate_node_and_ancestors(&tree, &bmap, left_text, false);
    assert_eq!(removed_left, 3);
    let updated_left = cache.compute_or_get_iterative(&tree, left_text, None, LayoutGeneration(2));
    assert!(updated_left.max_content_inline < 40.0);
}

#[test]
fn test_intrinsic_size_cache_font_epoch_invalidation_and_eviction() {
    let mut cache = IntrinsicSizeCache::new(64);
    let initial_epoch = cache.font_epoch();

    for i in 0..80u32 {
        let key = IntrinsicConstraintKey::indefinite_block(
            LayoutNodeId::new(i),
            WritingModeKey::HORIZONTAL_LTR,
            initial_epoch,
        );
        cache.insert(key, MinMaxSizes::fixed(100.0 + i as f32, 20.0), LayoutGeneration(1));
    }
    // Capacity cap (64) triggered LRU evictions.
    assert!(cache.len() <= 64);
    assert!(cache.stats().evictions > 0);

    // Bumping font epoch prunes all old-epoch entries.
    let next_epoch = cache.bump_font_epoch();
    assert_ne!(next_epoch, initial_epoch);
    assert!(cache.is_empty());
    assert_eq!(cache.stats().font_epoch_bumps, 1);
}

#[test]
fn test_fragment_cache_exact_and_relaxed_constraint_matching() {
    let mut cache = LayoutFragmentCache::default();
    let node_id = LayoutNodeId::new(7);

    let space_a = ConstraintSpace::definite(400.0, 300.0);
    let res_a = CachedLayoutResult {
        constraint_space: space_a,
        geometry: ComputedBoxGeometry {
            content_x: 10.0,
            content_y: 20.0,
            content_width: 400.0,
            content_height: 120.0,
            padding: EdgeSizes::default(),
            border: EdgeSizes::default(),
            margin: EdgeSizes::default(),
            overflow_width: 400.0,
            overflow_height: 120.0,
            baseline: 120.0,
        },
        intrinsic_block_size: 120.0,
        child_offsets: Vec::new(),
        depends_on_block_axis: false,
        has_positioned_descendants: false,
        subtree_node_count: 25,
        generation: LayoutGeneration(1),
    };
    cache.store(node_id, res_a);

    // 1. Exact hit on identical ConstraintSpace.
    let (hit_exact, kind_exact) = cache.lookup(node_id, space_a).expect("exact hit");
    assert_eq!(kind_exact, FragmentCacheHitKind::Exact);
    assert_eq!(hit_exact.subtree_node_count, 25);

    // 2. Relaxed hit when block height changes but depends_on_block_axis == false.
    let space_diff_block = ConstraintSpace::definite(400.0, 900.0);
    let (_, kind_relaxed) = cache
        .lookup(node_id, space_diff_block)
        .expect("relaxed hit");
    assert_eq!(kind_relaxed, FragmentCacheHitKind::RelaxedBlockIndependent);

    // 3. Miss when inline width changes.
    let space_diff_inline = ConstraintSpace::definite(420.0, 300.0);
    assert!(cache.lookup(node_id, space_diff_inline).is_none());

    // 4. Miss when FloatExclusionSignature changes.
    let float_sig = FloatExclusionSignature::from_active_floats(&[(true, 80.0, 100.0)]);
    let space_with_floats = space_a.with_floats(float_sig);
    assert!(cache.lookup(node_id, space_with_floats).is_none());
    assert_eq!(cache.stats().nodes_skipped_via_cache, 50);
}

#[test]
fn test_fragment_cache_multi_slot_two_pass_flex_measure_and_layout() {
    let mut cache = LayoutFragmentCache::default();
    let item = LayoutNodeId::new(42);

    // Pass 1: measure with indefinite block size.
    let measure_space = ConstraintSpace::indefinite_block(300.0);
    // Pass 2: final layout with definite stretched block size.
    let final_space = ConstraintSpace::definite(300.0, 180.0).with_fixed_axes(true, true);

    let make_res = |space: ConstraintSpace, h: f32| CachedLayoutResult {
        constraint_space: space,
        geometry: ComputedBoxGeometry {
            content_width: 300.0,
            content_height: h,
            ..ComputedBoxGeometry::default()
        },
        intrinsic_block_size: h,
        child_offsets: Vec::new(),
        depends_on_block_axis: true,
        has_positioned_descendants: false,
        subtree_node_count: 10,
        generation: LayoutGeneration(1),
    };

    cache.store(item, make_res(measure_space, 60.0));
    cache.store(item, make_res(final_space, 180.0));

    // Both slots stay resident and hit independently without thrashing!
    let (m_hit, m_kind) = cache.lookup(item, measure_space).expect("measure hit");
    assert_eq!(m_kind, FragmentCacheHitKind::Exact);
    assert!((m_hit.geometry.content_height - 60.0).abs() < 1.0e-3);

    let (f_hit, f_kind) = cache.lookup(item, final_space).expect("final hit");
    assert_eq!(f_kind, FragmentCacheHitKind::Exact);
    assert!((f_hit.geometry.content_height - 180.0).abs() < 1.0e-3);
}

#[test]
fn test_incremental_engine_strict_boundary_avoids_root_relayout() {
    let (mut tree, root) = IncrementalLayoutTree::with_root(IncrementalNodeStyle::block());

    let header = tree.append_child(root, IncrementalNodeStyle::fixed_block(1200.0, 80.0), None);
    let _header_text = make_text_node(&mut tree, header, "Navigation Header", 20.0);

    let widget_a = tree.append_child(
        root,
        IncrementalNodeStyle::strict_container(400.0, 200.0),
        None,
    );
    let widget_a_inner = tree.append_child(widget_a, IncrementalNodeStyle::block(), None);
    let widget_a_text = make_text_node(&mut tree, widget_a_inner, "Initial status", 16.0);

    let widget_b = tree.append_child(
        root,
        IncrementalNodeStyle::strict_container(400.0, 200.0),
        None,
    );
    let _widget_b_text = make_text_node(&mut tree, widget_b, "Untouched widget B", 16.0);

    let mut engine = IncrementalLayoutEngine::with_defaults(tree, 1280.0, 720.0);
    let full = engine.layout_full();
    assert_eq!(full.pass_kind, LayoutPassKind::FullInitial);
    assert_eq!(full.nodes_laid_out, 8);
    assert!(engine.verify_invariants().is_ok());

    let root_gen_before = engine.tree().get(root).unwrap().last_layout_generation;
    let widget_b_gen_before = engine.tree().get(widget_b).unwrap().last_layout_generation;

    // Mutate text deep inside widget_a (contain: strict).
    let prop = engine.mutate_text(widget_a_text, "Updated status with much longer text!");
    assert_eq!(prop.stopped_at_boundary, Some(widget_a));
    assert!(!prop.reached_root);

    let inc = engine.layout_incremental();
    assert_eq!(inc.pass_kind, LayoutPassKind::BoundarySubtree);
    assert!(inc.root_relayout_avoided);
    assert_eq!(inc.nodes_laid_out, 3); // widget_a + widget_a_inner + widget_a_text
    assert_eq!(inc.nodes_skipped, 5); // root + header + header_text + widget_b + widget_b_text (8 - 3 = 5)
    assert_eq!(
        engine.tree().get(root).unwrap().last_layout_generation,
        root_gen_before
    );
    assert_eq!(
        engine.tree().get(widget_b).unwrap().last_layout_generation,
        widget_b_gen_before
    );
    assert!(engine.verify_invariants().is_ok());
}

#[test]
fn test_incremental_engine_fixed_overflow_hidden_boundary_isolation() {
    let (mut tree, root) = IncrementalLayoutTree::with_root(IncrementalNodeStyle::block());
    let card = tree.append_child(
        root,
        IncrementalNodeStyle::fixed_overflow_hidden(320.0, 180.0),
        None,
    );
    let _item1 = make_text_node(&mut tree, card, "Line 1", 16.0);
    let sibling = tree.append_child(root, IncrementalNodeStyle::fixed_block(320.0, 180.0), None);
    let _sib_text = make_text_node(&mut tree, sibling, "Sibling content", 16.0);

    let mut engine = IncrementalLayoutEngine::with_defaults(tree, 1024.0, 768.0);
    engine.layout_full();

    // Insert a brand-new child inside the fixed overflow: hidden card.
    let (_new_child, prop) = engine.insert_child(
        card,
        IncrementalNodeStyle::text(16.0),
        Some("Dynamically appended line".to_string()),
    );
    assert_eq!(prop.stopped_at_boundary, Some(card));
    assert!(!prop.reached_root);

    let inc = engine.layout_incremental();
    assert_eq!(inc.pass_kind, LayoutPassKind::BoundarySubtree);
    assert!(inc.root_relayout_avoided);
    assert_eq!(inc.boundary_escalations, 0);
    assert!(engine.verify_invariants().is_ok());
}

#[test]
fn test_incremental_engine_positioned_only_fast_path() {
    let (mut tree, root) = IncrementalLayoutTree::with_root(IncrementalNodeStyle {
        position: Position::Relative,
        ..IncrementalNodeStyle::fixed_block(1000.0, 800.0)
    });

    // Add 20 static flow siblings that must NEVER be touched when the tooltip moves.
    let mut flow_siblings = Vec::new();
    for _ in 0..20 {
        let s = tree.append_child(root, IncrementalNodeStyle::fixed_block(1000.0, 30.0), None);
        flow_siblings.push(s);
    }

    // Absolutely positioned tooltip with a child label.
    let tooltip = tree.append_child(
        root,
        IncrementalNodeStyle::absolute_box(50.0, 100.0, 200.0, 40.0),
        None,
    );
    let tooltip_label = make_text_node(&mut tree, tooltip, "Tooltip", 14.0);

    let mut engine = IncrementalLayoutEngine::with_defaults(tree, 1000.0, 800.0);
    engine.layout_full();

    let old_tooltip_geom = engine.geometry(tooltip).unwrap();
    let old_label_geom = engine.geometry(tooltip_label).unwrap();
    assert!((old_tooltip_geom.content_x - 100.0).abs() < 1.0e-3);
    assert!((old_tooltip_geom.content_y - 50.0).abs() < 1.0e-3);

    let flow_gen_before = engine
        .tree()
        .get(flow_siblings[0])
        .unwrap()
        .last_layout_generation;

    // Move tooltip via mutate_positioned_offsets (e.g., mouse-follow animation).
    let prop = engine.mutate_positioned_offsets(tooltip, PositionedOffsets::top_left(220.0, 450.0));
    assert!(engine
        .dirty_tree()
        .flags(tooltip)
        .is_positioned_only());
    assert!(prop.nodes_marked >= 1);

    let inc = engine.layout_incremental();
    assert_eq!(inc.pass_kind, LayoutPassKind::PositionedOnlyFastPath);
    assert_eq!(inc.nodes_laid_out, 0);
    assert_eq!(inc.positioned_fast_path_nodes, 1);
    assert!(inc.root_relayout_avoided);

    let new_tooltip_geom = engine.geometry(tooltip).unwrap();
    let new_label_geom = engine.geometry(tooltip_label).unwrap();
    assert!((new_tooltip_geom.content_x - 450.0).abs() < 1.0e-3);
    assert!((new_tooltip_geom.content_y - 220.0).abs() < 1.0e-3);
    // Child label translated by exact (dx = +350, dy = +170).
    assert!((new_label_geom.content_x - (old_label_geom.content_x + 350.0)).abs() < 1.0e-3);
    assert!((new_label_geom.content_y - (old_label_geom.content_y + 170.0)).abs() < 1.0e-3);

    // Flow siblings were completely untouched!
    assert_eq!(
        engine
            .tree()
            .get(flow_siblings[0])
            .unwrap()
            .last_layout_generation,
        flow_gen_before
    );
    assert!(engine.verify_invariants().is_ok());
}

#[test]
fn test_incremental_engine_simplified_overflow_only_path() {
    let (mut tree, root) = IncrementalLayoutTree::with_root(IncrementalNodeStyle::block());
    let scroll_box = tree.append_child(
        root,
        IncrementalNodeStyle::fixed_overflow_hidden(300.0, 100.0),
        None,
    );
    let _tall_child =
        tree.append_child(scroll_box, IncrementalNodeStyle::fixed_block(300.0, 500.0), None);

    let mut engine = IncrementalLayoutEngine::with_defaults(tree, 800.0, 600.0);
    engine.layout_full();

    engine.mark_overflow_only_dirty(scroll_box);
    let inc = engine.layout_incremental();
    assert_eq!(inc.pass_kind, LayoutPassKind::SimplifiedLayout);
    assert_eq!(inc.nodes_laid_out, 0);
    assert_eq!(inc.simplified_layout_nodes, 1);
    assert!(inc.root_relayout_avoided);
    assert!(engine.geometry(scroll_box).unwrap().overflow_height >= 500.0);
    assert!(engine.verify_invariants().is_ok());
}

#[test]
fn test_incremental_engine_boundary_escalation_on_outer_size_change() {
    let (mut tree, root) = IncrementalLayoutTree::with_root(IncrementalNodeStyle::block());
    let box_a = tree.append_child(
        root,
        IncrementalNodeStyle::strict_container(200.0, 100.0),
        None,
    );
    let box_b = tree.append_child(
        root,
        IncrementalNodeStyle::strict_container(200.0, 100.0),
        None,
    );

    let mut engine = IncrementalLayoutEngine::with_defaults(tree, 800.0, 600.0);
    engine.layout_full();
    assert!((engine.geometry(box_b).unwrap().content_y - 100.0).abs() < 1.0e-3);

    // Change box_a's own height from 100px to 250px -> must propagate past box_a to root,
    // shifting box_b down to y = 250px while hitting fragment cache for box_b!
    engine.mutate_style(box_a, IncrementalNodeStyle::strict_container(200.0, 250.0));
    let inc = engine.layout_incremental();
    assert!(!inc.root_relayout_avoided);
    assert!(inc.fragment_cache_hits >= 1); // box_b hit fragment cache and was simply translated!
    assert!((engine.geometry(box_b).unwrap().content_y - 250.0).abs() < 1.0e-3);
    assert!(engine.verify_invariants().is_ok());
}

#[test]
fn test_incremental_engine_flex_grid_and_layout_box_sync() {
    // 1. Test Flex row distribution and Grid columns.
    let (mut tree, root) = IncrementalLayoutTree::with_root(IncrementalNodeStyle::block());
    let flex_row = tree.append_child(
        root,
        IncrementalNodeStyle {
            display: Display::Flex,
            flex_axis: FlexAxis::Row,
            gap_inline: 20.0,
            ..IncrementalNodeStyle::fixed_block(620.0, 100.0)
        },
        None,
    );
    let flex_a = tree.append_child(
        flex_row,
        IncrementalNodeStyle {
            flex_grow: 1.0,
            ..IncrementalNodeStyle::fixed_block(100.0, 50.0)
        },
        None,
    );
    let flex_b = tree.append_child(
        flex_row,
        IncrementalNodeStyle {
            flex_grow: 2.0,
            ..IncrementalNodeStyle::fixed_block(100.0, 50.0)
        },
        None,
    );

    let grid = tree.append_child(
        root,
        IncrementalNodeStyle {
            display: Display::Grid,
            grid_columns: 3,
            gap_inline: 10.0,
            gap_block: 10.0,
            ..IncrementalNodeStyle::fixed_block(320.0, 200.0)
        },
        None,
    );
    let mut cells = Vec::new();
    for _ in 0..6 {
        cells.push(tree.append_child(grid, IncrementalNodeStyle::fixed_block(50.0, 40.0), None));
    }

    let mut engine = IncrementalLayoutEngine::with_defaults(tree, 800.0, 600.0);
    engine.layout_full();

    // Free space = 620 - 100 - 100 - 20 = 400 -> flex_a gets +133.33, flex_b gets +266.67.
    let wa = engine.geometry(flex_a).unwrap().content_width;
    let wb = engine.geometry(flex_b).unwrap().content_width;
    assert!((wa - 233.333).abs() < 0.5, "flex_a width was {wa}");
    assert!((wb - 366.666).abs() < 0.5, "flex_b width was {wb}");

    // Grid columns: (320 - 20) / 3 = 100px per column.
    assert!((engine.geometry(cells[0]).unwrap().content_width - 100.0).abs() < 0.5);
    assert!(engine.geometry(cells[3]).unwrap().content_y > engine.geometry(cells[0]).unwrap().content_y);

    // 2. Test LayoutBox -> IncrementalLayoutTree -> sync_to_layout_box round-trip.
    let mut root_box = LayoutBox::new(BoxType::AnonymousBlock);
    let mut child_box = LayoutBox::new(BoxType::AnonymousBlock);
    child_box.forced_width = Some(200.0);
    child_box.forced_height = Some(75.0);
    root_box.children.push(child_box);

    let (mirror, _) = IncrementalLayoutTree::from_layout_box(&root_box);
    let mut sync_engine = IncrementalLayoutEngine::with_defaults(mirror, 640.0, 480.0);
    sync_engine.layout_full();
    let synced = sync_engine.sync_to_layout_box(&mut root_box);
    assert_eq!(synced, 2);
    assert!((root_box.children[0].dimensions.content.width() - 200.0).abs() < 1.0e-3);
    assert!((root_box.children[0].dimensions.content.height() - 75.0).abs() < 1.0e-3);
}

#[test]
fn test_incremental_engine_viewport_resize_and_noop_clean_pass() {
    let (mut tree, root) = IncrementalLayoutTree::with_root(IncrementalNodeStyle::block());
    let fixed_child = tree.append_child(
        root,
        IncrementalNodeStyle::fixed_overflow_hidden(300.0, 150.0),
        None,
    );
    let _inner = make_text_node(&mut tree, fixed_child, "Fixed widget", 16.0);

    let mut engine = IncrementalLayoutEngine::with_defaults(tree, 1280.0, 720.0);
    engine.layout_full();

    // Clean pass is a zero-work NoOpClean.
    let noop = engine.layout_incremental();
    assert_eq!(noop.pass_kind, LayoutPassKind::NoOpClean);
    assert_eq!(noop.nodes_laid_out, 0);
    assert_eq!(noop.nodes_skipped, 3);
    assert!(noop.root_relayout_avoided);

    // Resize viewport: root updates to 1440px, and clean fixed_child stays valid.
    assert!(engine.resize_viewport(1440.0, 900.0));
    let after_resize = engine.layout_incremental();
    assert!(!after_resize.root_relayout_avoided);
    assert!((engine.geometry(root).unwrap().content_width - 1440.0).abs() < 1.0e-3);
    assert!(engine.verify_invariants().is_ok());
}

#[test]
fn test_ten_thousand_node_incremental_speedup_and_hit_rate() {
    // Build a realistic 10,101-node dashboard:
    // 1 root + 100 isolated widget cards (alternating `contain: strict` and fixed
    // `overflow: hidden`), each containing 100 nodes (10 rows × 9 inner cells + 1 row header).
    let (mut tree, root) = IncrementalLayoutTree::with_root(IncrementalNodeStyle::block());
    let mut target_leaf = LayoutNodeId::INVALID;
    let mut target_card = LayoutNodeId::INVALID;

    for card_idx in 0..100usize {
        let card_style = if card_idx % 2 == 0 {
            IncrementalNodeStyle::strict_container(360.0, 240.0)
        } else {
            IncrementalNodeStyle::fixed_overflow_hidden(360.0, 240.0)
        };
        let card = tree.append_child(root, card_style, None);
        if card_idx == 50 {
            target_card = card;
        }
        for row_idx in 0..10usize {
            let row = tree.append_child(card, IncrementalNodeStyle::block(), None);
            for col_idx in 0..9usize {
                let leaf = make_text_node(
                    &mut tree,
                    row,
                    &format!("Card {card_idx} Row {row_idx} Col {col_idx}"),
                    14.0,
                );
                if card_idx == 50 && row_idx == 5 && col_idx == 4 {
                    target_leaf = leaf;
                }
            }
        }
    }

    assert_eq!(tree.len(), 10_101);
    let mut engine = IncrementalLayoutEngine::with_defaults(tree, 1920.0, 1080.0);
    assert_eq!(engine.boundary_map().stats().total_boundaries, 100);

    // 1. Full initial layout across all 10,101 nodes.
    let t_full_start = Instant::now();
    let full_report = engine.layout_full();
    let full_elapsed = t_full_start.elapsed();
    assert_eq!(full_report.nodes_laid_out, 10_101);
    assert!(engine.verify_invariants().is_ok());

    // 2. Single leaf text mutation inside card 50 -> isolated incremental relayout!
    let prop = engine.mutate_text(target_leaf, "Updated live metric: 99.94%");
    assert_eq!(prop.stopped_at_boundary, Some(target_card));
    assert!(!prop.reached_root);

    let t_inc_start = Instant::now();
    let inc_report = engine.layout_incremental();
    let inc_elapsed = t_inc_start.elapsed();

    assert_eq!(inc_report.pass_kind, LayoutPassKind::BoundarySubtree);
    assert!(inc_report.root_relayout_avoided);
    // Only the mutated path inside card 50 (card + row 5 + target_leaf = 3 nodes) is laid out;
    // the other 9 rows inside card 50 hit the fragment cache and the other 99 cards are never visited!
    assert!(
        inc_report.nodes_laid_out <= 15,
        "expected <= 15 laid out nodes, got {}",
        inc_report.nodes_laid_out
    );
    assert!(
        inc_report.skip_ratio() > 0.995,
        "expected >99.5% nodes skipped, got {:.4}",
        inc_report.skip_ratio()
    );
    assert!(
        inc_report.fragment_cache_hits >= 17,
        "expected >= 17 sibling fragment cache hits inside target card, got {}",
        inc_report.fragment_cache_hits
    );
    assert!(
        inc_elapsed < full_elapsed,
        "expected incremental ({:?}) to be faster than full ({:?})",
        inc_elapsed,
        full_elapsed
    );
    assert!(engine.verify_invariants().is_ok());

    // 3. Also verify QuantizedPx arithmetic & sanitization edge cases.
    assert!(QuantizedPx::from_f32(f32::NAN).is_indefinite());
    assert!(QuantizedPx::from_f32(f32::INFINITY).is_indefinite());
    let q1 = QuantizedPx::from_f32(10.25);
    let q2 = QuantizedPx::from_f32(5.5);
    assert!((q1.saturating_add(q2).to_f32_or_zero() - 15.75).abs() < 1.0e-4);
    assert!((q1.saturating_sub(q2).to_f32_or_zero() - 4.75).abs() < 1.0e-4);
}
