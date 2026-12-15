#![forbid(unsafe_code)]

pub mod anchor;
pub mod block;
mod block_flow_text;
mod float_ctx;
pub mod box_type;
pub mod dimensions;
pub mod flex;
pub mod fragmentation;
pub mod grid;
pub mod grid_subgrid_tables;
pub mod hit_test;
pub mod incremental_layout;
pub mod inline;
pub mod layout;
pub mod length;
mod line_clamp;
pub mod modern_css_layout;
pub mod multicol;
pub mod position;
pub mod scroll;
pub mod spatial_hit;
pub mod subgrid;
pub mod table;
pub mod tree_builder;
pub mod writing_mode;

pub use box_type::{BoxType, LayoutBox};
pub use dimensions::{Dimensions, EdgeSizes};
pub use grid_subgrid_tables::{
    AlignedBaselineItem, AspectRatio, BalancedColumnsResult, BaselineAlignmentResult,
    BaselineBoxNode, BaselineKind, BaselineSource, BaselineSynthesizer, BorderCollapseResolver,
    BorderColor, BorderConflictReason, BorderEdge, BorderModel, BorderOrigin, BorderPaintSegment,
    BorderSpacing, BorderStyleRank, BoxFormattingKind, BoxSizingMode as TableBoxSizingMode,
    CaptionSide, CollapsedBorderGrid, ColumnBreakBehavior, ColumnFillMode, ColumnFragment,
    ColumnFragmentItem, ColumnRuleGeometry, ColumnRuleSpec, ColumnRuleStyle, ColumnSpanMode,
    ColumnSpanner, CornerJoinStyle, CornerMiterGeometry, EdgeInsets, EmptyCellsMode,
    FitContentConstraint, FlattenedColInfo, FlattenedRowInfo, FourSideBorders,
    FullTableLayoutBundle, GeoPoint, GeoRect, GeoSize, GridSubgridTableCoordinator,
    IntrinsicSizeInput, IntrinsicSizingSolver, LayoutIntegrityViolation, LengthPercentage,
    LengthPercentageAuto, LineBoxBaseline, MultiColumnFlowItem, MultiColumnHitTarget,
    MultiColumnRow, MultiColumnSolver, MultiColumnSpec, OccupancyGrid, OccupancySlot,
    OverflowMode, PaginatedTableResult, PlacedTableCell, RawTableDisplay, RawTableNode,
    RepairedTableResult, ResolvedBorderSegment, ResolvedCaption, ResolvedIntrinsicSize,
    ResolvedTableCell, ResolvedTableGrid, SizingKeyword, SynthesizedBaseline, TableBorderInputs,
    TableBoxRepairer, TableCaptionSpec, TableCellSpec, TableColGroupSpec, TableColumnSpec,
    TableColumnTrack, TableEdgeBleed, TableHitTarget, TableIntegrityReport, TableLayoutConfig,
    TableLayoutEngine, TableLayoutError, TableMode, TablePageSlice, TablePaginationConfig,
    TablePaginator, TableRepairStats, TableRowGroupKind, TableRowGroupSpec, TableRowSpec,
    TableRowTrack, TableSpec, TableVerticalAlign, WritingDirection,
};
pub use incremental_layout::{
    BoundaryConfig, BoundaryEligibility, BoundaryMap, BoundaryReason, BoundaryRejectReason,
    BoxSizingMode, CachedLayoutResult, ChildFragmentOffset, ComputedBoxGeometry, ConstraintSpace,
    ContainmentFlags, CumulativeEngineStats, DirtyPropagationResult, FlexAxis,
    FloatExclusionSignature, FontEpoch, FragmentCacheHitKind, FragmentCacheKey,
    FragmentCacheStats, IncrementalLayoutConfig, IncrementalLayoutEngine, IncrementalLayoutNode,
    IncrementalLayoutReport, IncrementalLayoutTree, IncrementalNodeStyle, IntrinsicCacheStats,
    IntrinsicConstraintKey, IntrinsicSizeCache, LayoutDirtyFlags, LayoutDirtyTree,
    LayoutFragmentCache, LayoutGeneration, LayoutNodeId, LayoutPassKind, MinMaxSizes,
    MutationKind, PositionedOffsets, QuantizedPx, RelayoutBoundaryDetector,
    RelayoutBoundaryStats, RelayoutRootReport, ScheduledRelayoutRoot, SizeSpec, WritingModeKey,
};
pub use layout::{layout_document, layout_document_with_context};
pub use modern_css_layout::{
    AspectRatioSpec, AuditIssue, AuditIssueKind, AuditSeverity, AuditThresholds,
    AuditableLayoutNode, BalancedLineBreaker, BalancedLines, BoxEdges, CounterDirective,
    DisplayContentsSplicer, DisplayMode, FlexAlignContent, FlexBasisContentSolver, FlexBasisSpec,
    FlexContainerSpec, FlexDirection, FlexItemSpec, FlexJustifyContent, FlexWrap,
    FormattingContextKind, GridAxisPlacement, GridLineSpec, InheritedStyleSnapshot, ItemAlignment,
    LaidOutLine, LaidOutRuby, LaidOutRubyPair, LayoutAuditReport, LayoutF64Auditor, LayoutPoint,
    LayoutRect, LayoutSize, LineBreakConfig, LineBreakMode, LogicalBoxNode, MergedLineNameMap,
    ModernCssLayoutEngine, ModernLayoutError, MultiAxisStickyResolver, ParentGridTracks,
    ParentTrack, ParentTrackIntrinsicContribution, PlacedSubgridItem, PositionedRubyCluster,
    ResolvedFlexItem, ResolvedFlexLayout, ResolvedFlexLine, ResolvedStickyBox, ResolvedSubgrid,
    ResolvedSubgridTrack, RubyAlign, RubyContainerConfig, RubyLayoutEngine, RubyOverhangMode,
    RubyPair, RubyPosition, RubyTextRun, ScrollContainerClip, SpliceReport, SplicedChild,
    StickyAxisDetail, StickyBoxRole, StickyBoxSpec, StickyInsets, SubgridAxisMode,
    SubgridDefinition, SubgridItem, SubgridSolver, WordToken,
};
pub use spatial_hit::{
    ClipChainStore, ClipNode, ClipNodeId, CoordAuditReport, CoordGuardStats,
    DefaultStyleProvider, FixedAnchor, HitBoxDescriptor, HitBoxEntry, HitBoxId, HitBoxKind,
    HitBoxStyle, HitBoxStyleProvider, HitIndexBuildContext, HitIndexConfig, HitTestResult,
    HitTestSkipReason, HitTestTraceEntry, HitTransform2D, PositionResolution, SafeCoord,
    SafeEdgeInsets, SafePoint, SafeQuad, SafeRect, SafeSize, SanitizeOutcome, ScrollExtent,
    SpatialHashGrid, SpatialHitIndex, SpatialHitIndexBuilder, SpatialIndexStats,
    StackingContextId, StackingOrderResolver, StackingReason, StickyConstraint,
};
pub use tree_builder::{build_layout_tree, build_layout_tree_with_context, LayoutContext};
