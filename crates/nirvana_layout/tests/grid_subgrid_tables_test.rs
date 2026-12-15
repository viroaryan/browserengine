use std::collections::HashMap;

use nirvana_layout::grid_subgrid_tables::{
    approx_eq, AspectRatio, BaselineBoxNode, BaselineKind, BaselineSource, BaselineSynthesizer,
    BorderCollapseResolver, BorderColor, BorderConflictReason, BorderEdge, BorderModel,
    BorderOrigin, BorderSpacing, BorderStyleRank, BoxFormattingKind, BoxSizingMode, CaptionSide,
    ColumnBreakBehavior, ColumnFillMode, ColumnRuleSpec, ColumnRuleStyle,
    CornerJoinStyle, EdgeInsets, FitContentConstraint, FourSideBorders, GeoPoint, GeoRect,
    GridSubgridTableCoordinator, IntrinsicSizeInput, IntrinsicSizingSolver, LengthPercentage,
    LengthPercentageAuto, LineBoxBaseline, MultiColumnFlowItem, MultiColumnHitTarget,
    MultiColumnSolver, MultiColumnSpec, OccupancyGrid, OverflowMode, RawTableDisplay, RawTableNode,
    SizingKeyword, TableBorderInputs, TableBoxRepairer, TableCaptionSpec, TableCellSpec,
    TableColGroupSpec, TableColumnSpec, TableHitTarget, TableLayoutEngine, TableMode,
    TablePaginationConfig, TablePaginator, TableRowGroupKind, TableRowGroupSpec, TableRowSpec,
    TableSpec, TableVerticalAlign, WritingDirection, DEFAULT_MAX_TABLE_COLS,
    DEFAULT_MAX_TABLE_ROWS,
};

fn simple_table_spec(rows: Vec<Vec<TableCellSpec>>) -> TableSpec {
    let row_specs = rows
        .into_iter()
        .enumerate()
        .map(|(r, cells)| TableRowSpec {
            id: (r + 1) as u64,
            is_anonymous: false,
            height: LengthPercentageAuto::Auto,
            min_height: LengthPercentageAuto::Auto,
            max_height: LengthPercentageAuto::Auto,
            collapsed: false,
            cells,
        })
        .collect();
    TableSpec {
        id: 1,
        row_groups: vec![TableRowGroupSpec {
            id: 100,
            kind: TableRowGroupKind::Body,
            is_anonymous: false,
            collapsed: false,
            rows: row_specs,
        }],
        ..TableSpec::default()
    }
}

#[test]
fn test_anonymous_table_box_repair_bare_cells_and_whitespace() {
    let mut repairer = TableBoxRepairer::new(10_000);

    // Bare table-cell wrapped into anonymous table -> row-group -> row.
    let bare_cell = RawTableNode::new(1, RawTableDisplay::TableCell).with_intrinsic(40.0, 80.0, 20.0);
    let repaired_bare = repairer.repair_root(&bare_cell);
    assert_eq!(repaired_bare.stats.anonymous_tables_created, 1);
    assert_eq!(repaired_bare.stats.anonymous_row_groups_created, 1);
    assert_eq!(repaired_bare.stats.anonymous_rows_created, 1);
    assert_eq!(repaired_bare.spec.row_groups.len(), 1);
    assert_eq!(repaired_bare.spec.row_groups[0].rows[0].cells.len(), 1);

    // Explicit table with: tfoot first, whitespace, two consecutive non-table blocks (merged into
    // one anonymous cell), two theads (second demoted to body), and top/bottom captions.
    let raw_table = RawTableNode::new(2, RawTableDisplay::Table).with_children(vec![
        RawTableNode::new(3, RawTableDisplay::WhitespaceOnly),
        RawTableNode::new(4, RawTableDisplay::TableFooterGroup).with_children(vec![
            RawTableNode::new(5, RawTableDisplay::TableRow).with_children(vec![
                RawTableNode::new(6, RawTableDisplay::TableCell).with_intrinsic(30.0, 50.0, 18.0),
            ]),
        ]),
        RawTableNode::new(7, RawTableDisplay::NonTableBlock).with_intrinsic(20.0, 40.0, 10.0),
        RawTableNode::new(8, RawTableDisplay::NonTableInline).with_intrinsic(35.0, 60.0, 12.0),
        RawTableNode::new(9, RawTableDisplay::TableHeaderGroup).with_children(vec![
            RawTableNode::new(10, RawTableDisplay::TableCell).with_intrinsic(50.0, 90.0, 22.0),
        ]),
        RawTableNode::new(11, RawTableDisplay::TableHeaderGroup).with_children(vec![
            RawTableNode::new(12, RawTableDisplay::TableCell).with_intrinsic(45.0, 75.0, 20.0),
        ]),
    ]);

    let repaired = repairer.repair_root(&raw_table);
    assert_eq!(repaired.stats.discarded_whitespace_nodes, 1);
    assert_eq!(repaired.stats.anonymous_cells_created, 1);
    assert_eq!(repaired.stats.demoted_extra_headers, 1);
    // Visual order: Header (id 9) -> Body (anon from 7+8) -> Body (demoted thead 11) -> Footer (id 4).
    assert_eq!(repaired.spec.row_groups.len(), 4);
    assert_eq!(repaired.spec.row_groups[0].kind, TableRowGroupKind::Header);
    assert_eq!(repaired.spec.row_groups[0].id, 9);
    assert_eq!(repaired.spec.row_groups[1].kind, TableRowGroupKind::Body);
    assert!(repaired.spec.row_groups[1].is_anonymous);
    assert_eq!(repaired.spec.row_groups[2].kind, TableRowGroupKind::Body);
    assert_eq!(repaired.spec.row_groups[2].id, 11);
    assert_eq!(repaired.spec.row_groups[3].kind, TableRowGroupKind::Footer);
    assert_eq!(repaired.spec.row_groups[3].id, 4);
}

#[test]
fn test_occupancy_grid_complex_rowspan_colspan_and_rowspan_zero() {
    let spec = TableSpec {
        id: 1,
        row_groups: vec![
            TableRowGroupSpec {
                id: 10,
                kind: TableRowGroupKind::Body,
                is_anonymous: false,
                collapsed: false,
                rows: vec![
                    TableRowSpec {
                        id: 101,
                        is_anonymous: false,
                        height: LengthPercentageAuto::Auto,
                        min_height: LengthPercentageAuto::Auto,
                        max_height: LengthPercentageAuto::Auto,
                        collapsed: false,
                        cells: vec![
                            // rowspan=0 -> spans all 3 rows of this row group!
                            TableCellSpec::new(1, 40.0, 40.0, 20.0).with_spans(1, 0),
                            TableCellSpec::new(2, 40.0, 40.0, 20.0).with_spans(2, 2),
                            TableCellSpec::new(3, 40.0, 40.0, 20.0),
                        ],
                    },
                    TableRowSpec {
                        id: 102,
                        is_anonymous: false,
                        height: LengthPercentageAuto::Auto,
                        min_height: LengthPercentageAuto::Auto,
                        max_height: LengthPercentageAuto::Auto,
                        collapsed: false,
                        cells: vec![
                            // Col 0, 1, 2 are occupied -> lands at col 3!
                            TableCellSpec::new(4, 40.0, 40.0, 20.0).with_spans(1, 5), // clamped to 2 remaining rows!
                        ],
                    },
                    TableRowSpec {
                        id: 103,
                        is_anonymous: false,
                        height: LengthPercentageAuto::Auto,
                        min_height: LengthPercentageAuto::Auto,
                        max_height: LengthPercentageAuto::Auto,
                        collapsed: false,
                        cells: vec![
                            // Col 0 occupied by cell 1, col 3 occupied by cell 4 -> lands at col 1..=2!
                            TableCellSpec::new(5, 40.0, 40.0, 20.0).with_spans(2, 1),
                        ],
                    },
                ],
            },
            TableRowGroupSpec {
                id: 20,
                kind: TableRowGroupKind::Footer,
                is_anonymous: false,
                collapsed: false,
                rows: vec![TableRowSpec {
                    id: 201,
                    is_anonymous: false,
                    height: LengthPercentageAuto::Auto,
                    min_height: LengthPercentageAuto::Auto,
                    max_height: LengthPercentageAuto::Auto,
                    collapsed: false,
                    cells: vec![TableCellSpec::new(6, 40.0, 40.0, 20.0).with_spans(4, 1)],
                }],
            },
        ],
        ..TableSpec::default()
    };

    let grid = OccupancyGrid::build(&spec, DEFAULT_MAX_TABLE_ROWS, DEFAULT_MAX_TABLE_COLS).unwrap();
    assert!(grid.verify_no_overlap());
    assert_eq!(grid.row_count, 4);
    assert_eq!(grid.col_count, 4);

    // Cell 1 had rowspan=0 -> clamped strictly to 3 rows of group 0, does NOT bleed into footer row 3.
    let c1 = grid.cell_at(0, 0).unwrap();
    assert_eq!(c1.spec.id, 1);
    assert_eq!(c1.rowspan, 3);
    assert_eq!(grid.cell_at(3, 0).unwrap().spec.id, 6);

    // Cell 4 had rowspan=5 in row 1 of 3-row group -> clamped to 2.
    let c4 = grid.cell_at(1, 3).unwrap();
    assert_eq!(c4.spec.id, 4);
    assert_eq!(c4.rowspan, 2);

    // Cell 5 sits cleanly at (row 2, col 1..3).
    let c5 = grid.cell_at(2, 1).unwrap();
    assert_eq!(c5.spec.id, 5);
    assert_eq!(c5.col, 1);
    assert_eq!(c5.colspan, 2);
}

#[test]
fn test_auto_table_non_spanning_and_spanning_colspan_distribution() {
    let spec = simple_table_spec(vec![
        vec![
            TableCellSpec::new(1, 50.0, 80.0, 20.0),
            TableCellSpec::new(2, 50.0, 120.0, 20.0),
            TableCellSpec::new(3, 60.0, 100.0, 20.0),
        ],
        vec![
            // Spans cols 0..2 with min_content 300 > 50+50=100 -> must distribute excess!
            TableCellSpec::new(4, 300.0, 340.0, 20.0).with_spans(2, 1),
            TableCellSpec::new(5, 60.0, 100.0, 20.0),
        ],
    ]);

    let engine = TableLayoutEngine::new();
    let res = engine.layout(&spec, 600.0, None).unwrap();
    assert!(res.has_no_overlapping_cells());
    assert!(res.columns[0].min_content_width + res.columns[1].min_content_width >= 300.0 - 1e-4);
    assert!(res.columns[0].used_width + res.columns[1].used_width >= 340.0 - 1e-4);
    assert!(approx_eq(res.columns[2].used_width, 100.0));
}

#[test]
fn test_auto_table_percentage_column_cap_and_distribution() {
    let mut spec = simple_table_spec(vec![vec![
        TableCellSpec::new(1, 40.0, 80.0, 20.0).with_width(LengthPercentageAuto::Percent(60.0)),
        TableCellSpec::new(2, 40.0, 80.0, 20.0).with_width(LengthPercentageAuto::Percent(60.0)),
        TableCellSpec::new(3, 40.0, 80.0, 20.0),
    ]]);
    spec.width = LengthPercentageAuto::Px(500.0);

    let engine = TableLayoutEngine::new();
    let res = engine.layout(&spec, 500.0, None).unwrap();

    // Second column percentage should be capped to 40% (60% + 40% = 100%).
    assert!(approx_eq(res.columns[0].percent_width.unwrap(), 60.0));
    assert!(approx_eq(res.columns[1].percent_width.unwrap(), 40.0));
    assert!(res.columns[2].percent_width.is_none());
    // Col 0 should get more width than Col 1, and Col 2 at least its min-content (40px).
    assert!(res.columns[0].used_width > res.columns[1].used_width);
    assert!(res.columns[2].used_width >= 40.0 - 1e-4);
}

#[test]
fn test_fixed_table_layout_first_row_and_col_fast_path() {
    let mut spec = simple_table_spec(vec![
        vec![
            TableCellSpec::new(1, 20.0, 20.0, 20.0).with_width(LengthPercentageAuto::Px(150.0)),
            TableCellSpec::new(2, 20.0, 20.0, 20.0),
            TableCellSpec::new(3, 20.0, 20.0, 20.0),
        ],
        vec![
            // Huge content in row 2 MUST be ignored by `table-layout: fixed`!
            TableCellSpec::new(4, 900.0, 900.0, 20.0),
            TableCellSpec::new(5, 900.0, 900.0, 20.0),
            TableCellSpec::new(6, 900.0, 900.0, 20.0),
        ],
    ]);
    spec.mode = TableMode::Fixed;
    spec.width = LengthPercentageAuto::Px(600.0);
    // `<col>` overrides col 0 to 100px!
    spec.col_groups = vec![TableColGroupSpec {
        id: 50,
        span: 1,
        width: LengthPercentageAuto::Auto,
        collapsed: false,
        columns: vec![TableColumnSpec::new(51, LengthPercentageAuto::Px(100.0))],
    }];

    let engine = TableLayoutEngine::new();
    let res = engine.layout(&spec, 800.0, None).unwrap();

    // Col 0 from <col> = 100px; cols 1 & 2 split remaining 500px evenly = 250px each!
    assert!(approx_eq(res.columns[0].used_width, 100.0));
    assert!(approx_eq(res.columns[1].used_width, 250.0));
    assert!(approx_eq(res.columns[2].used_width, 250.0));
    assert!(approx_eq(res.table_border_rect.width, 600.0));
}

#[test]
fn test_fixed_table_layout_proportional_scale_up_when_underfilled() {
    let mut spec = simple_table_spec(vec![vec![
        TableCellSpec::new(1, 10.0, 10.0, 20.0).with_width(LengthPercentageAuto::Px(100.0)),
        TableCellSpec::new(2, 10.0, 10.0, 20.0).with_width(LengthPercentageAuto::Px(200.0)),
    ]]);
    spec.mode = TableMode::Fixed;
    spec.width = LengthPercentageAuto::Px(600.0);

    let engine = TableLayoutEngine::new();
    let res = engine.layout(&spec, 600.0, None).unwrap();
    // 100 + 200 = 300 scaled up 2x to fill 600px -> 200px & 400px.
    assert!(approx_eq(res.columns[0].used_width, 200.0));
    assert!(approx_eq(res.columns[1].used_width, 400.0));
}

#[test]
fn test_row_height_distribution_with_rowspan_and_vertical_align() {
    let spec = simple_table_spec(vec![
        vec![
            // Spans 2 rows with tall height 120px.
            TableCellSpec::new(1, 50.0, 50.0, 120.0)
                .with_spans(1, 2)
                .with_vertical_align(TableVerticalAlign::Top, Some(16.0)),
            TableCellSpec::new(2, 50.0, 50.0, 20.0)
                .with_vertical_align(TableVerticalAlign::Middle, Some(14.0)),
            TableCellSpec::new(3, 50.0, 50.0, 20.0)
                .with_vertical_align(TableVerticalAlign::Bottom, Some(14.0)),
        ],
        vec![
            TableCellSpec::new(4, 50.0, 50.0, 20.0)
                .with_vertical_align(TableVerticalAlign::Baseline, Some(12.0)),
            TableCellSpec::new(5, 50.0, 50.0, 30.0)
                .with_vertical_align(TableVerticalAlign::Baseline, Some(22.0)),
        ],
    ]);

    let engine = TableLayoutEngine::new();
    let res = engine.layout(&spec, 400.0, None).unwrap();
    assert!(res.rows[0].used_height + res.rows[1].used_height >= 120.0 - 1e-4);

    let c2 = res.cell_by_id(2).unwrap();
    let c3 = res.cell_by_id(3).unwrap();
    // Middle offset should be roughly half of Bottom offset.
    assert!(c3.content_y_align_offset > c2.content_y_align_offset);
    assert!(approx_eq(c2.content_y_align_offset * 2.0, c3.content_y_align_offset));

    // Row 1 baseline alignment: cell 4 (base 12) shifts down by 10px to match cell 5 (base 22).
    let c4 = res.cell_by_id(4).unwrap();
    let c5 = res.cell_by_id(5).unwrap();
    assert!(approx_eq(c4.baseline_offset, c5.baseline_offset));
    assert!(approx_eq(c4.content_y_align_offset, 10.0));
}

#[test]
fn test_caption_side_top_and_bottom_plus_min_width_floor() {
    let mut spec = simple_table_spec(vec![vec![
        TableCellSpec::new(1, 50.0, 60.0, 25.0),
        TableCellSpec::new(2, 50.0, 60.0, 25.0),
    ]]);
    spec.captions = vec![
        TableCaptionSpec::new(901, CaptionSide::Top, 260.0, 300.0, 30.0),
        TableCaptionSpec::new(902, CaptionSide::Bottom, 120.0, 150.0, 20.0),
    ];

    let engine = TableLayoutEngine::new();
    let res = engine.layout(&spec, 500.0, None).unwrap();

    // Top caption min_width (260) forces table border width >= 260.
    assert!(res.table_border_rect.width >= 260.0 - 1e-4);
    assert_eq!(res.captions.len(), 2);
    let top_cap = res.captions.iter().find(|c| c.side == CaptionSide::Top).unwrap();
    let bot_cap = res.captions.iter().find(|c| c.side == CaptionSide::Bottom).unwrap();
    assert!(approx_eq(top_cap.border_rect.y, 0.0));
    assert!(approx_eq(res.table_border_rect.y, top_cap.border_rect.bottom()));
    assert!(approx_eq(bot_cap.border_rect.y, res.table_border_rect.bottom()));
    assert!(approx_eq(res.wrapper_rect.height, bot_cap.border_rect.bottom()));
}

#[test]
fn test_visibility_collapse_columns_and_rows_preserve_sibling_widths() {
    let mut spec = simple_table_spec(vec![
        vec![
            TableCellSpec::new(1, 100.0, 100.0, 30.0),
            TableCellSpec::new(2, 150.0, 150.0, 30.0),
            TableCellSpec::new(3, 100.0, 100.0, 30.0),
        ],
        vec![
            TableCellSpec::new(4, 100.0, 100.0, 40.0),
            TableCellSpec::new(5, 150.0, 150.0, 40.0),
            TableCellSpec::new(6, 100.0, 100.0, 40.0),
        ],
    ]);
    spec.col_groups = vec![TableColGroupSpec {
        id: 10,
        span: 3,
        width: LengthPercentageAuto::Auto,
        collapsed: false,
        columns: vec![
            TableColumnSpec::new(11, LengthPercentageAuto::Auto),
            TableColumnSpec {
                collapsed: true,
                ..TableColumnSpec::new(12, LengthPercentageAuto::Auto)
            },
            TableColumnSpec::new(13, LengthPercentageAuto::Auto),
        ],
    }];
    spec.row_groups[0].rows[1].collapsed = true;

    let engine = TableLayoutEngine::new();
    let res = engine.layout(&spec, 500.0, None).unwrap();

    assert!(approx_eq(res.columns[1].pre_collapse_width, 150.0));
    assert!(approx_eq(res.columns[1].used_width, 0.0));
    assert!(approx_eq(res.columns[0].used_width, 100.0));
    assert!(approx_eq(res.columns[2].used_width, 100.0));
    assert!(approx_eq(res.rows[1].pre_collapse_height, 40.0));
    assert!(approx_eq(res.rows[1].used_height, 0.0));
    assert!(res.cell_by_id(2).unwrap().is_collapsed);
    assert!(res.cell_by_id(4).unwrap().is_collapsed);
}

#[test]
fn test_rtl_table_column_mirroring_and_hit_testing() {
    let mut spec = simple_table_spec(vec![vec![
        TableCellSpec::new(10, 80.0, 80.0, 30.0),
        TableCellSpec::new(20, 120.0, 120.0, 30.0),
    ]]);
    spec.writing_direction = WritingDirection::Rtl;
    spec.border_spacing = BorderSpacing::new(10.0, 5.0);

    let engine = TableLayoutEngine::new();
    let res = engine.layout(&spec, 400.0, None).unwrap();
    // In RTL, column 0 is on the RIGHT and column 1 is on the LEFT!
    assert!(res.columns[0].x_offset > res.columns[1].x_offset);

    let c0 = res.cell_by_id(10).unwrap();
    let hit0 = res.hit_test(GeoPoint::new(
        c0.border_rect.x + 10.0,
        c0.border_rect.y + 10.0,
    ));
    assert_eq!(
        hit0,
        Some(TableHitTarget::Cell {
            cell_id: 10,
            row: 0,
            col: 0
        })
    );
}

#[test]
fn test_border_collapse_rule1_hidden_suppresses_all() {
    let resolver = BorderCollapseResolver::new();
    let huge_double = BorderEdge::new(
        20.0,
        BorderStyleRank::Double,
        BorderColor::rgb(255, 0, 0),
        BorderOrigin::Cell,
    );
    let hidden_table = BorderEdge::new(
        0.0,
        BorderStyleRank::Hidden,
        BorderColor::TRANSPARENT,
        BorderOrigin::Table,
    );
    let (winner, reason) = resolver.resolve_pair(huge_double, hidden_table, WritingDirection::Ltr);
    assert_eq!(winner.style, BorderStyleRank::Hidden);
    assert!(approx_eq(winner.effective_width(), 0.0));
    assert_eq!(reason, BorderConflictReason::HiddenSuppressesAll);
}

#[test]
fn test_border_collapse_rule2_widest_border_wins() {
    let resolver = BorderCollapseResolver::new();
    let wide_inset = BorderEdge::new(
        6.0,
        BorderStyleRank::Inset,
        BorderColor::rgb(0, 0, 255),
        BorderOrigin::Table,
    );
    let narrow_double = BorderEdge::new(
        4.0,
        BorderStyleRank::Double,
        BorderColor::rgb(255, 0, 0),
        BorderOrigin::Cell,
    );
    let (winner, reason) = resolver.resolve_pair(narrow_double, wide_inset, WritingDirection::Ltr);
    assert_eq!(winner.style, BorderStyleRank::Inset);
    assert!(approx_eq(winner.width, 6.0));
    assert_eq!(reason, BorderConflictReason::WiderWins);
}

#[test]
fn test_border_collapse_rule3_all_nine_style_ranks() {
    let resolver = BorderCollapseResolver::new();
    let ordered = [
        BorderStyleRank::Double,
        BorderStyleRank::Solid,
        BorderStyleRank::Dashed,
        BorderStyleRank::Dotted,
        BorderStyleRank::Ridge,
        BorderStyleRank::Outset,
        BorderStyleRank::Groove,
        BorderStyleRank::Inset,
        BorderStyleRank::None,
    ];
    for i in 0..(ordered.len() - 1) {
        let stronger = BorderEdge::new(3.0, ordered[i], BorderColor::BLACK, BorderOrigin::Table);
        let weaker = BorderEdge::new(3.0, ordered[i + 1], BorderColor::BLACK, BorderOrigin::Cell);
        let (winner, _) = resolver.resolve_pair(weaker, stronger, WritingDirection::Ltr);
        assert_eq!(
            winner.style, ordered[i],
            "{:?} must beat {:?}",
            ordered[i], ordered[i + 1]
        );
    }
}

#[test]
fn test_border_collapse_rule4_all_six_origin_ranks() {
    let resolver = BorderCollapseResolver::new();
    let origins = [
        BorderOrigin::Cell,
        BorderOrigin::Row,
        BorderOrigin::RowGroup,
        BorderOrigin::Column,
        BorderOrigin::ColumnGroup,
        BorderOrigin::Table,
    ];
    for i in 0..(origins.len() - 1) {
        let stronger = BorderEdge::new(2.0, BorderStyleRank::Solid, BorderColor::rgb(1, 2, 3), origins[i]);
        let weaker = BorderEdge::new(2.0, BorderStyleRank::Solid, BorderColor::rgb(9, 8, 7), origins[i + 1]);
        let (winner, reason) = resolver.resolve_pair(weaker, stronger, WritingDirection::Ltr);
        assert_eq!(winner.origin, origins[i]);
        assert_eq!(reason, BorderConflictReason::OriginRankWins);
    }
}

#[test]
fn test_border_collapse_rule5_top_left_ltr_vs_top_right_rtl_tiebreak() {
    let resolver = BorderCollapseResolver::new();
    let left_cell = BorderEdge::new(
        2.0,
        BorderStyleRank::Solid,
        BorderColor::rgb(10, 0, 0),
        BorderOrigin::Cell,
    )
    .with_source(0, 0, 1);
    let right_cell = BorderEdge::new(
        2.0,
        BorderStyleRank::Solid,
        BorderColor::rgb(0, 10, 0),
        BorderOrigin::Cell,
    )
    .with_source(0, 1, 2);

    let (w_ltr, r_ltr) = resolver.resolve_pair(left_cell, right_cell, WritingDirection::Ltr);
    assert_eq!(w_ltr.color, left_cell.color);
    assert_eq!(r_ltr, BorderConflictReason::TopLeftSourceOrderWins);

    let (w_rtl, r_rtl) = resolver.resolve_pair(left_cell, right_cell, WritingDirection::Rtl);
    assert_eq!(w_rtl.color, right_cell.color);
    assert_eq!(r_rtl, BorderConflictReason::TopLeftSourceOrderWins);
}

#[test]
fn test_border_collapse_grid_span_suppression_miter_and_edge_bleed() {
    let mut spec = simple_table_spec(vec![
        vec![
            TableCellSpec::new(1, 80.0, 80.0, 30.0).with_spans(2, 1),
        ],
        vec![
            TableCellSpec::new(2, 40.0, 40.0, 30.0),
            TableCellSpec::new(3, 40.0, 40.0, 30.0),
        ],
    ]);
    spec.border_model = BorderModel::Collapse;

    let mut inputs = TableBorderInputs {
        table_borders: FourSideBorders::uniform(BorderEdge::new(
            8.0,
            BorderStyleRank::Solid,
            BorderColor::rgb(0, 0, 0),
            BorderOrigin::Table,
        )),
        ..TableBorderInputs::default()
    };
    inputs.cell_borders.insert(
        0,
        FourSideBorders::uniform(BorderEdge::new(
            2.0,
            BorderStyleRank::Solid,
            BorderColor::rgb(50, 50, 50),
            BorderOrigin::Cell,
        )),
    );
    inputs.cell_borders.insert(
        1,
        FourSideBorders::uniform(BorderEdge::new(
            2.0,
            BorderStyleRank::Solid,
            BorderColor::rgb(50, 50, 50),
            BorderOrigin::Cell,
        )),
    );
    inputs.cell_borders.insert(
        2,
        FourSideBorders::uniform(BorderEdge::new(
            2.0,
            BorderStyleRank::Solid,
            BorderColor::rgb(50, 50, 50),
            BorderOrigin::Cell,
        )),
    );

    let coord = GridSubgridTableCoordinator::new();
    let bundle = coord
        .layout_table_bundle(&spec, 400.0, None, Some(&inputs))
        .unwrap();
    assert!(bundle.integrity.is_valid);

    let cb = bundle.collapsed_borders.as_ref().unwrap();
    // Vertical edge (row 0, col 1) is strictly inside the colspan=2 cell -> suppressed!
    let internal = cb.vertical_edge(0, 1).unwrap();
    assert!(internal.suppressed_by_span);
    assert!(approx_eq(internal.painted_width(), 0.0));

    // Outer table border is 8px -> exact half-border bleed is 4px on all 4 sides.
    assert!(approx_eq(cb.edge_bleed.top, 4.0));
    assert!(approx_eq(cb.edge_bleed.right, 4.0));
    assert!(approx_eq(cb.edge_bleed.bottom, 4.0));
    assert!(approx_eq(cb.edge_bleed.left, 4.0));

    // Top-left corner (0, 0) has 8px east & 8px south -> symmetric miter!
    let tl = cb.corner(0, 0).unwrap();
    assert_eq!(tl.join_style, CornerJoinStyle::Miter);
    assert!(approx_eq(tl.extent_left, 4.0));
    assert!(approx_eq(tl.extent_up, 4.0));

    // Cell 0 insets should report 4px on top/left/right (8px outer table border) and 1px bottom (2px cell border).
    let insets = cb.cell_insets(0, 0, 1, 2);
    assert!(approx_eq(insets.top, 4.0));
    assert!(approx_eq(insets.left, 4.0));
    assert!(approx_eq(insets.right, 4.0));
    assert!(approx_eq(insets.bottom, 1.0));
    assert!(!bundle.paint_segments.is_empty());
}

#[test]
fn test_multicol_pseudo_algorithm_all_four_cases() {
    let solver = MultiColumnSolver::new();

    // Case 1: auto / auto -> (1, 600)
    assert_eq!(solver.resolve_column_count_and_width(600.0, None, None, 20.0), (1, 600.0));

    // Case 2: count=3, width=auto, gap=20 -> (3, (600 - 40)/3 = 186.666...)
    let (n2, w2) = solver.resolve_column_count_and_width(600.0, Some(3), None, 20.0);
    assert_eq!(n2, 3);
    assert!((w2 - 186.666_666_7).abs() < 1e-4);

    // Case 3: count=auto, width=180, gap=20 -> floor((600+20)/(180+20)) = 3 cols
    let (n3, w3) = solver.resolve_column_count_and_width(600.0, None, Some(180.0), 20.0);
    assert_eq!(n3, 3);
    assert!((w3 - 186.666_666_7).abs() < 1e-4);

    // Case 4: count=5, width=180, gap=20 -> min(5, 3) = 3 cols
    let (n4, _) = solver.resolve_column_count_and_width(600.0, Some(5), Some(180.0), 20.0);
    assert_eq!(n4, 3);
}

#[test]
fn test_multicol_binary_search_balance_and_orphans_widows() {
    let solver = MultiColumnSolver::new();
    let spec = MultiColumnSpec {
        available_width: 620.0,
        column_count: Some(3),
        column_gap: 20.0,
        column_fill: ColumnFillMode::Balance,
        orphans: 2,
        widows: 2,
        ..MultiColumnSpec::default()
    };
    // 9 uniform 20px lines = 180px total -> balanced across 3 columns = 60px (3 lines per column)!
    let items = vec![MultiColumnFlowItem::paragraph(1, 9, 20.0)];
    let res = solver.layout(&spec, &items).unwrap();

    assert_eq!(res.used_column_count, 3);
    assert_eq!(res.rows.len(), 1);
    assert_eq!(res.rows[0].columns.len(), 3);
    assert!(approx_eq(res.rows[0].height, 60.0));
    for col in &res.rows[0].columns {
        assert_eq!(col.items.len(), 1);
        assert_eq!(col.items[0].end_line - col.items[0].start_line, 3);
    }

    // Now test orphans=3, widows=3 on a 5-line paragraph: 5 < 3+3 -> cannot split at all!
    let spec_strict = MultiColumnSpec {
        orphans: 3,
        widows: 3,
        ..spec
    };
    let res_strict = solver
        .layout(&spec_strict, &[MultiColumnFlowItem::paragraph(2, 5, 20.0)])
        .unwrap();
    assert_eq!(res_strict.rows[0].columns.len(), 1);
    assert!(approx_eq(res_strict.rows[0].height, 100.0));
}

#[test]
fn test_multicol_break_inside_avoid_and_forced_breaks() {
    let solver = MultiColumnSolver::new();
    let spec = MultiColumnSpec {
        available_width: 420.0,
        column_count: Some(2),
        column_gap: 20.0,
        column_fill: ColumnFillMode::Balance,
        ..MultiColumnSpec::default()
    };

    let mut b1 = MultiColumnFlowItem::atomic_block(1, 50.0);
    b1.break_after = ColumnBreakBehavior::ForceColumn;
    let b2 = MultiColumnFlowItem::atomic_block(2, 80.0);

    let res = solver.layout(&spec, &[b1, b2]).unwrap();
    assert_eq!(res.rows[0].columns.len(), 2);
    assert_eq!(res.rows[0].columns[0].items[0].item_id, 1);
    assert_eq!(res.rows[0].columns[1].items[0].item_id, 2);
    assert!(approx_eq(res.rows[0].height, 80.0));
}

#[test]
fn test_multicol_column_span_all_row_splitting_and_rules() {
    let solver = MultiColumnSolver::new();
    let spec = MultiColumnSpec {
        available_width: 640.0,
        column_count: Some(3),
        column_gap: 20.0,
        column_fill: ColumnFillMode::Balance,
        column_rule: ColumnRuleSpec::new(2.0, ColumnRuleStyle::Solid, BorderColor::rgb(100, 100, 100)),
        ..MultiColumnSpec::default()
    };

    let items = vec![
        MultiColumnFlowItem::paragraph(1, 6, 20.0), // Row 0: 3 cols x 2 lines = 40px
        MultiColumnFlowItem::spanner(99, 50.0, 10.0, 10.0), // Full-width spanner!
        MultiColumnFlowItem::paragraph(2, 4, 20.0), // Row 1: 2 cols x 2 lines = 40px (only 2 cols populated!)
    ];

    let res = solver.layout(&spec, &items).unwrap();
    assert_eq!(res.spanners.len(), 1);
    assert_eq!(res.rows.len(), 2);

    // Row 0 has 3 populated columns -> 2 column rules.
    assert_eq!(res.rows[0].columns.len(), 3);
    assert_eq!(res.rows[0].rules.len(), 2);
    assert!(approx_eq(res.rows[0].height, 40.0));

    // Spanner spans full content width (640px) starting at y = 40 + 10 = 50.
    let sp = res.spanners[0];
    assert!(approx_eq(sp.rect.width, 640.0));
    assert!(approx_eq(sp.rect.y, 50.0));
    assert!(approx_eq(sp.rect.height, 50.0));

    // Row 1 starts after spanner + bottom margin = 110, has 2 populated cols -> 1 column rule!
    assert!(approx_eq(res.rows[1].y_offset, 110.0));
    assert_eq!(res.rows[1].columns.len(), 2);
    assert_eq!(res.rows[1].rules.len(), 1);
}

#[test]
fn test_multicol_fill_auto_constrained_height_overflow_columns() {
    let solver = MultiColumnSolver::new();
    let spec = MultiColumnSpec {
        available_width: 420.0,
        available_height: Some(60.0),
        column_count: Some(2),
        column_gap: 20.0,
        column_fill: ColumnFillMode::Auto,
        orphans: 1,
        widows: 1,
        ..MultiColumnSpec::default()
    };
    // 10 lines * 20px = 200px total in 60px-tall columns (3 lines/col) -> needs 4 columns (2 overflow)!
    let items = vec![MultiColumnFlowItem::paragraph(7, 10, 20.0)];
    let res = solver.layout(&spec, &items).unwrap();

    assert!(res.has_overflow_columns);
    assert_eq!(res.rows[0].columns.len(), 4);
    assert_eq!(res.rows[0].overflow_column_count, 2);
    assert!(!res.rows[0].columns[1].is_overflow_column);
    assert!(res.rows[0].columns[2].is_overflow_column);

    let hit = res.hit_test(GeoPoint::new(10.0, 10.0));
    assert!(matches!(
        hit,
        Some(MultiColumnHitTarget::FragmentItem { item_id: 7, column_index: 0, .. })
    ));
}

#[test]
fn test_baseline_synthesis_block_inline_block_and_overflow_non_visible() {
    let synth = BaselineSynthesizer::new();

    let mut block = BaselineBoxNode::new(1, BoxFormattingKind::Block, GeoRect::new(0.0, 0.0, 200.0, 80.0));
    block.padding = EdgeInsets::uniform(10.0);
    block.line_boxes = vec![
        LineBoxBaseline::new(0.0, 14.0, 4.0),
        LineBoxBaseline::new(20.0, 14.0, 4.0),
        LineBoxBaseline::new(40.0, 14.0, 4.0),
    ];
    let first = synth.synthesize(&block, BaselineKind::First);
    let last = synth.synthesize(&block, BaselineKind::Last);
    assert!(approx_eq(first.offset_from_border_box_top, 24.0)); // 10 padding + 14
    assert!(approx_eq(last.offset_from_border_box_top, 64.0)); // 10 padding + 40 + 14
    assert_eq!(first.source, BaselineSource::InFlowLineBox);

    // Inline-block with `overflow: hidden` MUST synthesize from bottom margin edge!
    let mut ib_hidden =
        BaselineBoxNode::new(2, BoxFormattingKind::InlineBlock, GeoRect::new(0.0, 0.0, 100.0, 50.0));
    ib_hidden.margin = EdgeInsets::new(5.0, 0.0, 12.0, 0.0);
    ib_hidden.overflow_y = OverflowMode::Hidden;
    ib_hidden.line_boxes = vec![LineBoxBaseline::new(0.0, 12.0, 4.0)];

    let ib_base = synth.synthesize(&ib_hidden, BaselineKind::First);
    assert_eq!(ib_base.source, BaselineSource::SynthesizedMarginEdge);
    assert!(approx_eq(ib_base.offset_from_border_box_top, 62.0)); // 50 height + 12 margin-bottom
    assert!(approx_eq(ib_base.offset_from_margin_box_top, 67.0)); // + 5 margin-top
}

#[test]
fn test_baseline_synthesis_flex_grid_table_multicol_and_sibling_alignment() {
    let synth = BaselineSynthesizer::new();

    // Flex container with baseline-aligned second item.
    let mut c0 = BaselineBoxNode::new(10, BoxFormattingKind::Block, GeoRect::new(0.0, 0.0, 50.0, 40.0));
    c0.line_boxes.push(LineBoxBaseline::new(0.0, 10.0, 4.0));
    let mut c1 = BaselineBoxNode::new(11, BoxFormattingKind::Block, GeoRect::new(60.0, 8.0, 50.0, 40.0));
    c1.line_boxes.push(LineBoxBaseline::new(0.0, 16.0, 4.0));

    let mut flex = BaselineBoxNode::new(1, BoxFormattingKind::FlexRow, GeoRect::new(0.0, 0.0, 200.0, 60.0));
    flex.children = vec![c0.clone(), c1.clone()];
    flex.baseline_aligned_child_indices = vec![1];
    let flex_b = synth.synthesize(&flex, BaselineKind::First);
    assert_eq!(flex_b.source, BaselineSource::FlexBaselineAlignedItem);
    assert!(approx_eq(flex_b.offset_from_border_box_top, 24.0)); // child.y(8) + 16

    // Grid container with items in row 0 and row 1.
    let mut grid_node = BaselineBoxNode::new(2, BoxFormattingKind::Grid, GeoRect::new(0.0, 0.0, 200.0, 100.0));
    let mut g_r0 = BaselineBoxNode::new(20, BoxFormattingKind::Block, GeoRect::new(0.0, 0.0, 80.0, 30.0));
    g_r0.line_boxes.push(LineBoxBaseline::new(0.0, 12.0, 4.0));
    let mut g_r1 = BaselineBoxNode::new(21, BoxFormattingKind::Block, GeoRect::new(0.0, 50.0, 80.0, 30.0));
    g_r1.line_boxes.push(LineBoxBaseline::new(0.0, 15.0, 5.0));
    grid_node.children = vec![g_r0, g_r1];
    grid_node.grid_child_rows = vec![0, 1];
    assert!(approx_eq(
        synth.synthesize(&grid_node, BaselineKind::First).offset_from_border_box_top,
        12.0
    ));
    assert!(approx_eq(
        synth.synthesize(&grid_node, BaselineKind::Last).offset_from_border_box_top,
        65.0
    ));

    // Table bridge + sibling alignment.
    let tbl_spec = simple_table_spec(vec![
        vec![TableCellSpec::new(1, 50.0, 50.0, 30.0).with_vertical_align(TableVerticalAlign::Baseline, Some(18.0))],
        vec![TableCellSpec::new(2, 50.0, 50.0, 30.0).with_vertical_align(TableVerticalAlign::Baseline, Some(20.0))],
    ]);
    let resolved_tbl = TableLayoutEngine::new().layout(&tbl_spec, 200.0, None).unwrap();
    let tbl_node = BaselineBoxNode::from_resolved_table(&resolved_tbl);
    assert!(approx_eq(
        synth.synthesize(&tbl_node, BaselineKind::First).offset_from_border_box_top,
        18.0
    ));
    assert!(approx_eq(
        synth.synthesize(&tbl_node, BaselineKind::Last).offset_from_border_box_top,
        50.0
    ));

    // MultiColumn bridge.
    let mc_res = MultiColumnSolver::new()
        .layout(
            &MultiColumnSpec {
                available_width: 300.0,
                column_count: Some(2),
                ..MultiColumnSpec::default()
            },
            &[MultiColumnFlowItem::paragraph(1, 4, 20.0)],
        )
        .unwrap();
    let mc_node = BaselineBoxNode::from_balanced_columns(50, &mc_res);
    assert_eq!(
        synth.synthesize(&mc_node, BaselineKind::First).source,
        BaselineSource::MultiColumnEdge
    );

    let aligned = synth.align_siblings(&[c0, flex], BaselineKind::First);
    assert!(approx_eq(aligned.shared_ascent, 24.0));
    assert!(approx_eq(aligned.items[0].y_shift, 14.0));
    assert!(approx_eq(aligned.items[1].y_shift, 0.0));
}

#[test]
fn test_intrinsic_sizing_fit_content_len_pct_and_unbounded() {
    let solver = IntrinsicSizingSolver::new();

    // fit-content(200px) with min=100, max=400 -> 200 (clamped)
    let (v1, c1) = solver.evaluate_fit_content(100.0, 400.0, FitContentConstraint::Length(200.0), Some(600.0));
    assert!(approx_eq(v1, 200.0));
    assert!(c1);

    // fit-content(50px) below min=100 -> clamped up to min=100
    let (v2, _) = solver.evaluate_fit_content(100.0, 400.0, FitContentConstraint::Length(50.0), Some(600.0));
    assert!(approx_eq(v2, 100.0));

    // fit-content(50%) of 600px = 300px -> 300
    let (v3, c3) = solver.evaluate_fit_content(100.0, 400.0, FitContentConstraint::Percent(50.0), Some(600.0));
    assert!(approx_eq(v3, 300.0));
    assert!(c3);

    // fit-content(90%) of 600px = 540px > max=400 -> 400 (not clamped)
    let (v4, c4) = solver.evaluate_fit_content(100.0, 400.0, FitContentConstraint::Percent(90.0), Some(600.0));
    assert!(approx_eq(v4, 400.0));
    assert!(!c4);
}

#[test]
fn test_intrinsic_sizing_aspect_ratio_transfer_and_border_box() {
    let solver = IntrinsicSizingSolver::new();

    // 16:9 content-box with definite width 320px -> height 180px.
    let res1 = solver
        .solve(&IntrinsicSizeInput {
            width: SizingKeyword::Definite(LengthPercentage::Px(320.0)),
            height: SizingKeyword::Auto,
            aspect_ratio: Some(AspectRatio::new(16.0, 9.0).unwrap()),
            ..IntrinsicSizeInput::default()
        })
        .unwrap();
    assert!(res1.aspect_ratio_applied);
    assert!(approx_eq(res1.content_width, 320.0));
    assert!(approx_eq(res1.content_height, 180.0));

    // 2:1 border-box with padding=10px all sides, definite border-box width 200px ->
    // border-box height = 100px -> content_width = 180, content_height = 80!
    let res2 = solver
        .solve(&IntrinsicSizeInput {
            width: SizingKeyword::Definite(LengthPercentage::Px(200.0)),
            height: SizingKeyword::Auto,
            aspect_ratio: Some(AspectRatio::new(2.0, 1.0).unwrap()),
            box_sizing: BoxSizingMode::BorderBox,
            padding: EdgeInsets::uniform(10.0),
            ..IntrinsicSizeInput::default()
        })
        .unwrap();
    assert!(approx_eq(res2.border_box_width, 200.0));
    assert!(approx_eq(res2.border_box_height, 100.0));
    assert!(approx_eq(res2.content_width, 180.0));
    assert!(approx_eq(res2.content_height, 80.0));

    // Block-to-inline transfer with transferred max-width from max-height.
    let res3 = solver
        .solve(&IntrinsicSizeInput {
            width: SizingKeyword::Auto,
            height: SizingKeyword::Definite(LengthPercentage::Px(150.0)),
            max_height: Some(SizingKeyword::Definite(LengthPercentage::Px(100.0))),
            aspect_ratio: Some(AspectRatio::new(4.0, 3.0).unwrap()),
            ..IntrinsicSizeInput::default()
        })
        .unwrap();
    assert!(approx_eq(res3.content_height, 100.0));
    assert!((res3.content_width - 133.333_333_3).abs() < 1e-4);
    assert!((res3.transferred_max_width.unwrap() - 133.333_333_3).abs() < 1e-4);
}

#[test]
fn test_table_pagination_repeating_thead_tfoot_and_giant_500x20_stress() {
    // Part A: Pagination with repeating thead & tfoot.
    let pag_spec = TableSpec {
        id: 77,
        row_groups: vec![
            TableRowGroupSpec {
                id: 1,
                kind: TableRowGroupKind::Header,
                is_anonymous: false,
                collapsed: false,
                rows: vec![TableRowSpec {
                    id: 10,
                    is_anonymous: false,
                    height: LengthPercentageAuto::Px(20.0),
                    min_height: LengthPercentageAuto::Auto,
                    max_height: LengthPercentageAuto::Auto,
                    collapsed: false,
                    cells: vec![TableCellSpec::new(100, 80.0, 80.0, 20.0)],
                }],
            },
            TableRowGroupSpec {
                id: 2,
                kind: TableRowGroupKind::Body,
                is_anonymous: false,
                collapsed: false,
                rows: (0..6)
                    .map(|i| TableRowSpec {
                        id: 20 + i,
                        is_anonymous: false,
                        height: LengthPercentageAuto::Px(30.0),
                        min_height: LengthPercentageAuto::Auto,
                        max_height: LengthPercentageAuto::Auto,
                        collapsed: false,
                        cells: vec![TableCellSpec::new(200 + i, 80.0, 80.0, 30.0)],
                    })
                    .collect(),
            },
            TableRowGroupSpec {
                id: 3,
                kind: TableRowGroupKind::Footer,
                is_anonymous: false,
                collapsed: false,
                rows: vec![TableRowSpec {
                    id: 30,
                    is_anonymous: false,
                    height: LengthPercentageAuto::Px(20.0),
                    min_height: LengthPercentageAuto::Auto,
                    max_height: LengthPercentageAuto::Auto,
                    collapsed: false,
                    cells: vec![TableCellSpec::new(300, 80.0, 80.0, 20.0)],
                }],
            },
        ],
        ..TableSpec::default()
    };
    let resolved_pag = TableLayoutEngine::new().layout(&pag_spec, 300.0, None).unwrap();
    // Page height 100 = 20 header + 20 footer + 60 body budget (= 2 body rows per page) -> 3 pages!
    let paginated = TablePaginator::new()
        .paginate(&resolved_pag, TablePaginationConfig::new(100.0))
        .unwrap();
    assert_eq!(paginated.pages.len(), 3);
    assert!(paginated.header_repeated);
    assert!(paginated.footer_repeated);
    for page in &paginated.pages {
        assert_eq!(page.repeated_header_rows.len(), 1);
        assert_eq!(page.body_rows.len(), 2);
        assert_eq!(page.repeated_footer_rows.len(), 1);
        assert!(approx_eq(page.used_height, 100.0));
    }

    // Part B: 500x20 (10,000 cells) Giant Table Stress Test (Auto + Fixed + Collapsed Borders).
    let num_rows = 500usize;
    let num_cols = 20usize;
    let mut rows = Vec::with_capacity(num_rows);
    let mut cell_id = 1u64;
    for r in 0..num_rows {
        let mut cells = Vec::with_capacity(num_cols);
        let mut c = 0usize;
        while c < num_cols {
            let colspan = if r.is_multiple_of(25) && c + 2 <= num_cols && c.is_multiple_of(4) {
                2
            } else {
                1
            };
            let min_w = 24.0 + ((r + c) % 15) as f64 * 2.0;
            let max_w = min_w + 30.0;
            cells.push(TableCellSpec::new(cell_id, min_w, max_w, 22.0).with_spans(colspan, 1));
            cell_id += 1;
            c += colspan;
        }
        rows.push(TableRowSpec {
            id: (r + 1) as u64,
            is_anonymous: false,
            height: LengthPercentageAuto::Auto,
            min_height: LengthPercentageAuto::Auto,
            max_height: LengthPercentageAuto::Auto,
            collapsed: false,
            cells,
        });
    }

    let mut giant_spec = TableSpec {
        id: 9999,
        mode: TableMode::Auto,
        border_model: BorderModel::Collapse,
        row_groups: vec![TableRowGroupSpec {
            id: 1,
            kind: TableRowGroupKind::Body,
            is_anonymous: false,
            collapsed: false,
            rows,
        }],
        ..TableSpec::default()
    };

    let border_inputs = TableBorderInputs {
        table_borders: FourSideBorders::uniform(BorderEdge::new(
            2.0,
            BorderStyleRank::Solid,
            BorderColor::BLACK,
            BorderOrigin::Table,
        )),
        cell_borders: HashMap::new(),
        ..TableBorderInputs::default()
    };

    let coord = GridSubgridTableCoordinator::new();
    let auto_bundle = coord
        .layout_table_bundle(&giant_spec, 1920.0, None, Some(&border_inputs))
        .unwrap();
    assert!(auto_bundle.integrity.is_valid);
    assert_eq!(auto_bundle.resolved_grid.row_count, 500);
    assert_eq!(auto_bundle.resolved_grid.col_count, 20);
    assert!(auto_bundle.collapsed_borders.is_some());

    // Also run Fixed mode on the same 500x20 giant table.
    giant_spec.mode = TableMode::Fixed;
    giant_spec.width = LengthPercentageAuto::Px(1600.0);
    let fixed_res = coord
        .table_engine
        .layout(&giant_spec, 1600.0, None)
        .unwrap();
    assert_eq!(fixed_res.row_count, 500);
    assert_eq!(fixed_res.col_count, 20);
    assert!(approx_eq(fixed_res.table_border_rect.width, 1600.0));
}
