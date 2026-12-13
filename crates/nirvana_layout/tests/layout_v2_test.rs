//! Integration tests for Phase 8 Layout v2: Multi-Column Layout, CSS Grid Level 2 Subgrid,
//! CSS Writing Modes Level 4 logical geometry, and CSS Anchor Positioning with fallbacks.

use nirvana_layout::anchor::{
    AnchorDimension, AnchorPlacementSpec, AnchorRegistry, AnchorSide, PositionAreaAxis, TryTactic,
    resolve_anchor_box,
};
use nirvana_layout::multicol::{
    ColumnFill, MultiColItem, MultiColStyle, layout_multicol, resolve_column_geometry,
};
use nirvana_layout::subgrid::{
    GridLineSpec, ParentTrackSlice, ResolvedTrack, SubgridAxis, SubgridItemContribution,
    propagate_subgrid_contributions,
};
use nirvana_layout::writing_mode::{
    InlineDirection, LogicalEdges, LogicalRect, PhysicalRect, WritingMode,
    logical_to_physical_edges, logical_to_physical_rect,
};

#[test]
fn multicol_balancing_spanners_and_rules() {
    let style = MultiColStyle {
        column_count: Some(3),
        column_width: None,
        column_gap: 20.0,
        explicit_height: None,
        column_fill: ColumnFill::Balance,
        column_rule_width: 2.0,
    };
    let (n, w) = resolve_column_geometry(640.0, &style);
    assert_eq!(n, 3);
    assert!((w - 200.0).abs() < 1e-3);

    // 6 equal-height blocks + 1 column-span:all heading + 3 more blocks
    let mut items = Vec::new();
    for id in 0..6 {
        items.push(MultiColItem {
            id,
            height: 50.0,
            margin_top: 0.0,
            margin_bottom: 0.0,
            span_all: false,
            break_inside_avoid: true,
        });
    }
    items.push(MultiColItem {
        id: 100,
        height: 40.0,
        margin_top: 10.0,
        margin_bottom: 10.0,
        span_all: true,
        break_inside_avoid: true,
    });
    for id in 6..9 {
        items.push(MultiColItem {
            id,
            height: 30.0,
            margin_top: 0.0,
            margin_bottom: 0.0,
            span_all: false,
            break_inside_avoid: true,
        });
    }

    let res = layout_multicol(640.0, &style, &items);
    assert_eq!(res.used_column_count, 3);
    // First 6 items (50px each) balance across 3 columns -> height 100px (2 per column)!
    assert_eq!(res.placements[0].column, Some(0));
    assert_eq!(res.placements[2].column, Some(1));
    assert_eq!(res.placements[4].column, Some(2));
    // Spanner sits at y = 100 + 10 = 110, full width 640!
    let span = &res.placements[6];
    assert_eq!(span.column, None);
    assert!((span.y - 110.0).abs() < 1e-2);
    assert!((span.width - 640.0).abs() < 1e-2);
    // 2 rules in first segment + 2 rules in second segment = 4 column rules!
    assert_eq!(res.rules.len(), 4);
}

#[test]
fn subgrid_inherits_parent_tracks_line_names_and_propagates_mbe() {
    let slice = ParentTrackSlice {
        tracks: vec![
            ResolvedTrack {
                position: 100.0,
                size: 120.0,
                start_line_names: vec!["sidebar-start".into()],
                end_line_names: vec!["content-start".into()],
            },
            ResolvedTrack {
                position: 230.0,
                size: 260.0,
                start_line_names: vec![],
                end_line_names: vec!["content-end".into()],
            },
        ],
        gap: 10.0,
        subgrid_gap_override: None,
        start_edge_inset: 12.0,
        end_edge_inset: 8.0,
        extra_line_names: vec![vec!["card-left".into()], vec!["card-mid".into()], vec!["card-right".into()]],
    };

    let axis = SubgridAxis::from_parent_slice(&slice);
    assert_eq!(axis.tracks.len(), 2);
    // Track 0 offset starts at start_edge_inset (12), size shrunk by 12 -> 108.
    assert!((axis.tracks[0].0 - 12.0).abs() < 1e-3);
    assert!((axis.tracks[0].1 - 108.0).abs() < 1e-3);
    // Track 1 shrunk by end_edge_inset (8) -> 252.
    assert!((axis.tracks[1].1 - 252.0).abs() < 1e-3);

    // Named line resolution merges both parent & subgrid line names!
    assert_eq!(axis.resolve_line(GridLineSpec::Named("sidebar-start".into(), 1)), 0);
    assert_eq!(axis.resolve_line(GridLineSpec::Named("card-mid".into(), 1)), 1);
    assert_eq!(axis.resolve_line(GridLineSpec::Named("content-end".into(), 1)), 2);

    let (x, w) = axis.span_rect(0, 2);
    assert!((x - 12.0).abs() < 1e-3);
    assert!((w - (108.0 + 10.0 + 252.0)).abs() < 1e-2);

    // Intrinsic size propagation back up to parent grid tracks!
    let mut parent_cols = vec![50.0, 80.0, 80.0];
    let mut parent_rows = vec![20.0, 20.0];
    propagate_subgrid_contributions(
        &mut parent_cols,
        &mut parent_rows,
        1,
        0,
        (10.0, 10.0),
        (4.0, 4.0),
        2,
        1,
        &[SubgridItemContribution {
            col_start: 0,
            col_end: 1,
            row_start: 0,
            row_end: 1,
            min_width: 110.0, // + 10 start MBE = 120 > 80!
            min_height: 40.0, // + 4 + 4 MBE = 48 > 20!
        }],
    );
    assert!((parent_cols[1] - 120.0).abs() < 1e-3);
    assert!((parent_rows[0] - 48.0).abs() < 1e-3);
}

#[test]
fn writing_modes_and_anchor_positioning_with_flip_fallback() {
    // vertical-rl: block-start is physical RIGHT, inline-start is physical TOP.
    let phys_edges = logical_to_physical_edges(
        WritingMode::VerticalRl,
        InlineDirection::Ltr,
        LogicalEdges { block_start: 10.0, block_end: 20.0, inline_start: 5.0, inline_end: 15.0 },
    );
    assert_eq!(phys_edges.right, 10.0);
    assert_eq!(phys_edges.left, 20.0);
    assert_eq!(phys_edges.top, 5.0);
    assert_eq!(phys_edges.bottom, 15.0);

    let r = logical_to_physical_rect(
        WritingMode::VerticalRl,
        InlineDirection::Ltr,
        LogicalRect { inline_start: 20.0, block_start: 30.0, inline_size: 100.0, block_size: 40.0 },
        300.0,
        200.0,
    );
    assert_eq!(r, PhysicalRect { x: 230.0, y: 20.0, width: 40.0, height: 100.0 });

    // Anchor Positioning: button near bottom of 400x300 viewport -> tooltip placed below overflows -> flips ABOVE!
    let mut reg = AnchorRegistry::new();
    reg.register("--menu-btn", PhysicalRect { x: 150.0, y: 260.0, width: 100.0, height: 30.0 });
    assert_eq!(reg.eval_anchor("--menu-btn", AnchorSide::Bottom, false), Some(290.0));
    assert_eq!(reg.eval_anchor_size("--menu-btn", AnchorDimension::Width), Some(100.0));

    let vp = PhysicalRect { x: 0.0, y: 0.0, width: 400.0, height: 300.0 };
    let placed = resolve_anchor_box(
        &reg,
        &AnchorPlacementSpec {
            anchor_name: "--menu-btn".into(),
            area_block: PositionAreaAxis::End, // below button -> y = 294..354 (overflows 300!)
            area_inline: PositionAreaAxis::Center,
            box_width: 120.0,
            box_height: 60.0,
            gap: 4.0,
            fallbacks: vec![TryTactic::FlipBlock],
        },
        vp,
    )
    .expect("resolved anchor box");
    // Flipped above button: y = 260 - 60 - 4 = 196!
    assert!((placed.y - 196.0).abs() < 1e-3, "placed={placed:?}");
    assert!((placed.x - 140.0).abs() < 1e-3);
}
