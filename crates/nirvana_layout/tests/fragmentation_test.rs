//! Integration tests for W3C CSS Fragmentation Level 3:
//! - `break-before`, `break-after`, `break-inside` (`auto`, `avoid`, `page`, `column`, `avoid-page`, `avoid-column`, `left`, `right`, `recto`, `verso`)
//! - `orphans` & `widows` line-level pagination across pages and columns
//! - `box-decoration-break: slice | clone` border/padding/radius/background slicing
//! - Repeated `<thead>` and `<tfoot>` table header/footer placement across fragmented pages.
#![forbid(unsafe_code)]

use nirvana_layout::dimensions::EdgeSizes;
use nirvana_layout::fragmentation::{
    fragment_into_columns, fragment_into_pages, solve_orphan_widow_split, BlockFlowInput,
    BorderRadii, BoxDecorationBreak, BreakBeforeAfter, BreakInside, CaptionSide, FlowItem,
    FragmentKind, FragmentainerConfig, FragmentationEngine, FragmentationStyle, LineBoxInput,
    LineSplitDecision, MonolithicFlowInput, PageSide, TableCaptionInput, TableFlowInput,
    TableRowInput, TableSectionInput,
};

#[test]
fn break_before_after_inside_and_parity_blank_pages() {
    // Page height = 200px.
    // Item 1: 60px box on page 0 (Right)
    // Item 2: `break-before: right` -> page 1 is Left (marked blank!), item 2 lands on page 2 (Right)!
    // Item 3: `break-before: page` -> lands on page 3 (Left).
    // Item 4: `break-before: column` -> ignored in Page context! Stays on page 3!
    let mut b1 = MonolithicFlowInput::new(1, 60.0);
    b1.style.break_after = BreakBeforeAfter::Auto;

    let mut b2 = MonolithicFlowInput::new(2, 60.0);
    b2.style.break_before = BreakBeforeAfter::Right;

    let mut b3 = MonolithicFlowInput::new(3, 40.0);
    b3.style.break_before = BreakBeforeAfter::Page;

    let mut b4 = MonolithicFlowInput::new(4, 40.0);
    b4.style.break_before = BreakBeforeAfter::Column;

    let items = vec![
        FlowItem::Monolithic(b1),
        FlowItem::Monolithic(b2),
        FlowItem::Monolithic(b3),
        FlowItem::Monolithic(b4),
    ];

    let res = fragment_into_pages(&items, 400.0, 200.0);
    assert_eq!(res.fragmentainers.len(), 4);
    assert_eq!(res.metrics.blank_pages, 1);
    assert!(res.fragmentainers[1].is_blank);
    assert_eq!(res.fragmentainers[0].side, PageSide::Right);
    assert_eq!(res.fragmentainers[1].side, PageSide::Left);
    assert_eq!(res.fragmentainers[2].side, PageSide::Right);
    assert_eq!(res.fragments_for_node(2)[0].0, 2);
    // Item 3 and Item 4 both on page 3 because `break-before: column` does not force a page break
    assert_eq!(res.fragments_for_node(3)[0].0, 3);
    assert_eq!(res.fragments_for_node(4)[0].0, 3);

    // Now test `break-before: column` in Column context -> DOES force a column break!
    let col_res = fragment_into_columns(&items, 200.0, 200.0);
    let col_3 = col_res.fragments_for_node(3)[0].0;
    let col_4 = col_res.fragments_for_node(4)[0].0;
    assert_eq!(col_4, col_3 + 1);
}

#[test]
fn break_after_avoid_keeps_heading_with_following_paragraph() {
    // Page height = 100px.
    // Item 1: 70px block
    // Item 2: 20px heading with `break-after: avoid` (fits on page 0 alone: 70+20=90 <= 100)
    // Item 3: 4-line paragraph (20px/line, orphans=2 -> minimum leading fragment = 40px).
    // 70 + 20 + 40 = 130 > 100 -> heading MUST be pushed to page 1 together with the paragraph!
    let b1 = MonolithicFlowInput::new(1, 70.0);
    let mut heading = MonolithicFlowInput::new(2, 20.0);
    heading.style.break_after = BreakBeforeAfter::Avoid;

    let para = BlockFlowInput::paragraph(3, 4, 20.0);

    let res = fragment_into_pages(
        &[
            FlowItem::Monolithic(b1),
            FlowItem::Monolithic(heading),
            FlowItem::Block(para),
        ],
        400.0,
        100.0,
    );

    assert_eq!(res.fragmentainers.len(), 2);
    assert_eq!(res.fragments_for_node(1)[0].0, 0);
    assert_eq!(res.fragments_for_node(2)[0].0, 1);
    assert_eq!(res.fragments_for_node(3)[0].0, 1);
}

#[test]
fn orphans_and_widows_line_level_pagination() {
    // Unit check on solver: 5 lines x 20px, avail = 80px (4 lines fit), orphans=2, widows=2.
    // Leaving 4 lines on page 0 would leave only 1 widow -> must pull back to 3 lines!
    let lines: Vec<LineBoxInput> = (0..5).map(|i| LineBoxInput::new(i, 20.0)).collect();
    let dec = solve_orphan_widow_split(&lines, 80.0, 2, 2, false);
    assert_eq!(
        dec,
        LineSplitDecision::SplitAfter {
            count: 3,
            adjusted_for_widows: true
        }
    );

    // Full pagination test:
    // Page height = 100px.
    // Block 1: 20px spacer -> 80px remaining on page 0.
    // Block 2: 5-line paragraph (20px/line), orphans=2, widows=3.
    // 4 lines fit (80px), leaving 1 < widows(3) -> pull back to 5-3 = 2 lines (>= orphans(2))!
    // Result: Page 0 gets lines 0..2, Page 1 gets lines 2..5!
    let spacer = MonolithicFlowInput::new(10, 20.0);
    let mut para = BlockFlowInput::paragraph(11, 5, 20.0);
    para.style.orphans = 2;
    para.style.widows = 3;

    let res = fragment_into_pages(
        &[FlowItem::Monolithic(spacer), FlowItem::Block(para)],
        400.0,
        100.0,
    );

    let frags = res.fragments_for_node(11);
    assert_eq!(frags.len(), 2);
    assert_eq!(frags[0].0, 0);
    assert_eq!(frags[0].1.line_range, Some((0, 2)));
    assert_eq!(frags[0].1.total_fragments, 2);
    assert_eq!(frags[1].0, 1);
    assert_eq!(frags[1].1.line_range, Some((2, 5)));
    assert_eq!(res.metrics.orphan_widow_adjustments, 1);

    // Deferral test when `fit_count < orphans`:
    // Spacer = 60px -> 40px remaining (2 lines fit), but `orphans = 3` -> whole paragraph moves to page 1!
    let spacer2 = MonolithicFlowInput::new(20, 60.0);
    let mut para2 = BlockFlowInput::paragraph(21, 5, 20.0);
    para2.style.orphans = 3;
    para2.style.widows = 2;

    let res2 = fragment_into_pages(
        &[FlowItem::Monolithic(spacer2), FlowItem::Block(para2)],
        400.0,
        100.0,
    );
    let frags2 = res2.fragments_for_node(21);
    assert_eq!(frags2.len(), 1);
    assert_eq!(frags2[0].0, 1);
    assert_eq!(frags2[0].1.line_range, Some((0, 5)));
}

#[test]
fn box_decoration_break_slice_vs_clone() {
    // 6 lines x 20px = 120px content.
    // border = 5px all around, padding = 10px all around, border-radius = 8px.
    // Page height = 80px.
    let make_para = |mode: BoxDecorationBreak| {
        let mut p = BlockFlowInput::paragraph(100, 6, 20.0);
        p.border = EdgeSizes::new(5.0, 5.0, 5.0, 5.0);
        p.padding = EdgeSizes::new(10.0, 10.0, 10.0, 10.0);
        p.radii = BorderRadii::uniform(8.0);
        p.style = FragmentationStyle {
            orphans: 1,
            widows: 1,
            box_decoration_break: mode,
            ..Default::default()
        };
        p
    };

    // 1. `slice` mode:
    // Page 0: top chrome = 15px, bottom chrome = 0px -> 65px for lines -> 3 lines (60px) -> frag height = 75px.
    // Page 1: top chrome = 0px, bottom chrome = 15px -> 3 remaining lines (60px) + 15px = 75px <= 80px!
    // Total = 2 fragments!
    let res_slice = fragment_into_pages(&[FlowItem::Block(make_para(BoxDecorationBreak::Slice))], 300.0, 80.0);
    let s_frags = res_slice.fragments_for_node(100);
    assert_eq!(s_frags.len(), 2);

    // Fragment 0 (first, not last): top border/padding/radii present, bottom zeroed!
    let d0 = s_frags[0].1.decoration;
    assert_eq!(d0.border.top, 5.0);
    assert_eq!(d0.border.bottom, 0.0);
    assert_eq!(d0.padding.top, 10.0);
    assert_eq!(d0.padding.bottom, 0.0);
    assert_eq!(d0.radii.top_left, 8.0);
    assert_eq!(d0.radii.bottom_left, 0.0);
    assert_eq!(d0.background_slice_offset_y, 0.0);

    // Fragment 1 (last, not first): bottom border/padding/radii present, top zeroed!
    let d1 = s_frags[1].1.decoration;
    assert_eq!(d1.border.top, 0.0);
    assert_eq!(d1.border.bottom, 5.0);
    assert_eq!(d1.padding.top, 0.0);
    assert_eq!(d1.padding.bottom, 10.0);
    assert_eq!(d1.radii.top_left, 0.0);
    assert_eq!(d1.radii.bottom_right, 8.0);
    assert!((d1.background_slice_offset_y - 75.0).abs() < 0.01);

    // 2. `clone` mode:
    // EVERY fragment pays top (15px) + bottom (15px) = 30px chrome -> only 50px for lines -> 2 lines/page!
    // 6 lines -> 3 fragments, EVERY fragment has full borders, padding, and all 4 corner radii!
    let res_clone = fragment_into_pages(&[FlowItem::Block(make_para(BoxDecorationBreak::Clone))], 300.0, 80.0);
    let c_frags = res_clone.fragments_for_node(100);
    assert_eq!(c_frags.len(), 3);
    for (_, frag) in &c_frags {
        let d = frag.decoration;
        assert_eq!(d.border, EdgeSizes::new(5.0, 5.0, 5.0, 5.0));
        assert_eq!(d.padding, EdgeSizes::new(10.0, 10.0, 10.0, 10.0));
        assert_eq!(d.radii, BorderRadii::uniform(8.0));
        assert_eq!(d.background_slice_offset_y, 0.0);
    }
}

#[test]
fn repeated_thead_and_tfoot_across_fragmented_pages() {
    // Page height = 140px.
    // `thead` = 30px, `tfoot` = 20px (combined 50px <= 75% of 140px = 105px -> repeats!).
    // Remaining budget per page for `tbody` rows = 140 - 30 - 20 = 90px -> 3 rows of 30px per page!
    // With 7 body rows (30px each):
    // - Page 0: caption(0) + thead(original) + rows 1..=3 + tfoot(repeated)
    // - Page 1: thead(repeated) + rows 4..=6 + tfoot(repeated)
    // - Page 2: thead(repeated) + row 7 + tfoot(original/final)
    let rows: Vec<TableRowInput> = (1..=7).map(|id| TableRowInput::new(1000 + id, 30.0)).collect();
    let table = TableFlowInput {
        node_id: 500,
        caption: Some(TableCaptionInput {
            node_id: 501,
            height: 0.0,
            side: CaptionSide::Top,
        }),
        thead: Some(TableSectionInput::new(510, vec![TableRowInput::new(511, 30.0)])),
        tfoot: Some(TableSectionInput::new(520, vec![TableRowInput::new(521, 20.0)])),
        tbody_groups: vec![TableSectionInput::new(530, rows)],
        border_spacing: 0.0,
        border_collapse: true,
        margin: EdgeSizes::default(),
        padding: EdgeSizes::default(),
        border: EdgeSizes::default(),
        radii: BorderRadii::ZERO,
        style: FragmentationStyle::default(),
    };

    let res = fragment_into_pages(&[FlowItem::Table(table)], 500.0, 140.0);
    assert_eq!(res.fragmentainers.len(), 3);
    assert_eq!(res.metrics.repeated_table_headers, 2); // repeated on pages 1 and 2
    assert_eq!(res.metrics.repeated_table_footers, 2); // repeated on pages 0 and 1

    let t_frags = res.fragments_for_node(500);
    assert_eq!(t_frags.len(), 3);

    // Check page 0: thead(not repeated), 3 body rows, tfoot(repeated)
    let p0_children = &t_frags[0].1.children;
    let p0_head = p0_children.iter().find(|c| c.kind == FragmentKind::TableHeader).unwrap();
    let p0_foot = p0_children.iter().find(|c| c.kind == FragmentKind::TableFooter).unwrap();
    let p0_rows = p0_children.iter().filter(|c| c.kind == FragmentKind::TableBodyRow).count();
    assert!(!p0_head.is_repeated);
    assert!(p0_foot.is_repeated);
    assert_eq!(p0_rows, 3);

    // Check page 1: thead(repeated), 3 body rows, tfoot(repeated)
    let p1_children = &t_frags[1].1.children;
    let p1_head = p1_children.iter().find(|c| c.kind == FragmentKind::TableHeader).unwrap();
    let p1_foot = p1_children.iter().find(|c| c.kind == FragmentKind::TableFooter).unwrap();
    let p1_rows = p1_children.iter().filter(|c| c.kind == FragmentKind::TableBodyRow).count();
    assert!(p1_head.is_repeated);
    assert!(p1_foot.is_repeated);
    assert_eq!(p1_rows, 3);

    // Check page 2: thead(repeated), 1 body row, tfoot(not repeated)
    let p2_children = &t_frags[2].1.children;
    let p2_head = p2_children.iter().find(|c| c.kind == FragmentKind::TableHeader).unwrap();
    let p2_foot = p2_children.iter().find(|c| c.kind == FragmentKind::TableFooter).unwrap();
    let p2_rows = p2_children.iter().filter(|c| c.kind == FragmentKind::TableBodyRow).count();
    assert!(p2_head.is_repeated);
    assert!(!p2_foot.is_repeated);
    assert_eq!(p2_rows, 1);

    // Safety check: if thead + tfoot exceeds 75% of page height, repetition is suppressed!
    let huge_table = TableFlowInput {
        node_id: 600,
        caption: None,
        thead: Some(TableSectionInput::new(610, vec![TableRowInput::new(611, 70.0)])),
        tfoot: Some(TableSectionInput::new(620, vec![TableRowInput::new(621, 50.0)])),
        tbody_groups: vec![TableSectionInput::new(
            630,
            vec![TableRowInput::new(631, 40.0), TableRowInput::new(632, 40.0)],
        )],
        border_spacing: 0.0,
        border_collapse: true,
        margin: EdgeSizes::default(),
        padding: EdgeSizes::default(),
        border: EdgeSizes::default(),
        radii: BorderRadii::ZERO,
        style: FragmentationStyle::default(),
    };
    let res_suppressed = FragmentationEngine::new(FragmentainerConfig::paged(500.0, 120.0))
        .fragment_flow(&[FlowItem::Table(huge_table)]);
    assert_eq!(res_suppressed.metrics.suppressed_table_repetitions, 1);
    assert_eq!(res_suppressed.metrics.repeated_table_headers, 0);
    assert_eq!(res_suppressed.metrics.repeated_table_footers, 0);
}

#[test]
fn break_inside_avoid_and_unforced_margin_truncation() {
    // Page height = 100px.
    // Item 1: 60px box
    // Item 2: 60px paragraph with `break-inside: avoid-page` and `margin-top: 20px`.
    // Doesn't fit on page 0 -> pushed to page 1 via UNFORCED break -> `margin-top` truncates to 0!
    let b1 = MonolithicFlowInput::new(1, 60.0);
    let mut b2 = BlockFlowInput::paragraph(2, 3, 20.0);
    b2.margin = EdgeSizes::new(20.0, 0.0, 0.0, 0.0);
    b2.style.break_inside = BreakInside::AvoidPage;

    let res = fragment_into_pages(
        &[FlowItem::Monolithic(b1), FlowItem::Block(b2)],
        400.0,
        100.0,
    );
    let f2 = res.fragments_for_node(2);
    assert_eq!(f2.len(), 1);
    assert_eq!(f2[0].0, 1);
    // Top margin truncated to 0.0 at unforced page break per CSS Fragmentation §3.3!
    assert_eq!(f2[0].1.rect.y(), 0.0);
}
