#![forbid(unsafe_code)]

pub mod animation;
pub mod web_animations;
pub mod background;
pub mod compute;
pub mod container_scroll_anim;
pub mod counter_style;
pub mod effects;
pub mod font_units;
pub mod hover_dependence;
pub mod incremental;
pub mod lists;
pub mod matcher;
pub mod properties;
pub mod scroll_timeline;
pub mod top_layer_ui;
pub mod user_agent;
pub mod values;

pub use compute::{compute_styles, compute_styles_animated, StyleTree};
pub use container_scroll_anim::{
    AnimatableValue, AnimationRange, AnimationRangeName, AnimationRangeOffset,
    AnimationTimelineSource, AspectRatioValue, AtRuleCondition, CalcLengthTerm, ComparisonOp,
    ContainerCondition, ContainerContext, ContainerElementState, ContainerQueryEvaluator,
    ContainerQueryExpr, ContainerQueryParser, ContainerQueryRule, ContainerScrollAnimError,
    ContainerType, ContainerUnitResolver, CrossDocumentNavigationMode,
    CrossDocumentTransitionRule, CssDeclaration, CssLength, CssLengthUnit, CssNestingDesugarer,
    CssSpecificity, DesugaredRule, EasingFunction, EvaluatedScrollAnimation, HasDependencyKind,
    HasDomNode, HasDomTree, HasFeatureKey, HasInvalidationGraph, HasInvalidationResult,
    HasInvalidationStats, HasMutation, HasNodeHints, HasRuleEntry, KleeneState, LayoutRect,
    MatchedContainerRules, NestedRule, OrientationValue, PhysicalAxis, RgbaColor,
    ScrollAnimDirection, ScrollAxis, ScrollDrivenAnimation, ScrollDrivenAnimationEngine,
    ScrollFillMode,
    ScrollKeyframe, ScrollStateFeature, ScrollStateSnapshot, ScrollTimeline, ScrollerMetrics,
    ScrollerRef, SecurityOrigin, SimpleCompoundMatcher, SizeFeatureName, SizeFeatureQuery,
    SizeFeatureValue, StepPosition, StyleQueryCondition, TimelinePhase,
    TimelineProgressCalculator, TimelineProgressResult, Transform2D, ViewInsetValue,
    ViewSubjectMetrics, ViewTimeline, ViewTimelineInset, ViewTransitionController,
    ViewTransitionFrameResult, ViewTransitionGroupAnim, ViewTransitionGroupFrame,
    ViewTransitionGroupKind, ViewTransitionPromiseState, ViewTransitionSkipReason,
    ViewTransitionSnapshot, ViewTransitionState, ViewTransitionTypeSet, ViewportMetrics,
    WritingMode,
};
pub use top_layer_ui::{
    AnchorElementSpec, AnchorFunction, AnchorName, AnchorPositionSolver, AnchorRegistry,
    AnchorSide, AnchorSizeDimension, AnchorSizeFunction, AnchoredRect, BackdropStyle,
    CssScopeResolver, DetailsAccordionManager, DetailsContentPhase, DetailsContentStyle,
    DetailsState, DetailsToggleEvent, DialogClosedBy, DialogController, DialogEvent,
    DialogOpenState, DiscreteFlipTiming, DiscreteTransitionPlanner, ElementHierarchy, ElementId,
    FocusManager, InertSubtreeTracker, InsetValue, OverlayMode, PopoverController,
    PopoverEventKind, PopoverMode, PopoverState, PopoverToggleEvent, PopoverTriggerAction,
    PositionArea, PositionTryFallback, PositionTryOption, PositionTryOrder, PositionVisibility,
    PseudoClassState, Rect, ScheduledTransition, ScopeRule, ScopedCascadeWinner,
    SimpleElementTree, SizeValue, StartingStyleResolver, StartingStyleRule, StyleChangeContext,
    StylePropertyMap, TopLayerEntry, TopLayerHitResult, TopLayerKind, TopLayerPaintItem,
    TopLayerStack, TopLayerUiEngine, TopLayerUiError, TransitionBehavior, TransitionPropertySpec,
};
pub use incremental::{
    compute_style_diff, compute_style_diff_detailed, inherited_properties_changed,
    AncestorBloomFilter, AncestorBloomStack, BloomFilter64, DomMutation, IncrementalStyleStats,
    InvalidationCollectorStats, InvalidationFeatureKey, InvalidationMapSummary,
    InvalidationRuleCollector, InvalidationScope, InvalidationSet, InvalidationSetMap,
    InvalidationSetPair, NodeDirtyState, PseudoStateFlags, RestyleDirtyBits, RestylePassResult,
    RestylePlan, RuleSharingSafety, SelectorBloomKey, StyleDiff, StyleDiffFlags, StyleDiffReport,
    StyleInvalidationEngine, StyleSharingCache, StyleSharingCacheStats, StyleSharingCandidate,
    StyleSharingEligibility, StyleSharingKey,
};
pub use matcher::matches_selector;
pub use user_agent::user_agent_stylesheet;
pub use values::{
    ClearMode, ComputedValues, Direction, Display, FloatMode, Length, MixBlendMode, ObjectFit,
    OverflowWrap, Position, TextAlign, TextOverflow, TextTransform, VerticalAlign, WhiteSpace,
    WordBreak,
};
