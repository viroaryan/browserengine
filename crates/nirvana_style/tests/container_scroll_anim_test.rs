//! Integration & stress tests for CSS Container Queries (`@container`),
//! Scroll-Driven Animations (`scroll()` / `view()`), View Transitions API L1/L2,
//! and CSS Nesting & `:has()` Invalidation Graph.

use nirvana_style::container_scroll_anim::{
    parse_container_shorthand, AnimatableValue, AnimationRange, AnimationRangeName,
    AnimationRangeOffset, AnimationTimelineSource, AtRuleCondition, CalcLengthTerm,
    ContainerContext, ContainerElementState, ContainerQueryEvaluator, ContainerQueryParser,
    ContainerQueryRule, ContainerScrollAnimError, ContainerType, ContainerUnitResolver,
    CrossDocumentNavigationMode, CrossDocumentTransitionRule, CssDeclaration, CssLength,
    CssLengthUnit, CssNestingDesugarer, CssSpecificity, EasingFunction, HasDependencyKind,
    HasDomNode, HasDomTree, HasInvalidationGraph, HasMutation, KleeneState, LayoutRect,
    NestedRule, RgbaColor, ScrollAnimDirection, ScrollDrivenAnimation, ScrollDrivenAnimationEngine,
    ScrollFillMode, ScrollKeyframe, ScrollTimeline, ScrollerMetrics, ScrollerRef, SecurityOrigin,
    StepPosition, TimelinePhase, TimelineProgressCalculator, Transform2D, ViewSubjectMetrics,
    ViewTimeline, ViewTimelineInset, ViewTransitionController, ViewTransitionGroupKind,
    ViewTransitionPromiseState, ViewTransitionSkipReason, ViewTransitionSnapshot,
    ViewTransitionState, ViewportMetrics, WritingMode,
};
use nirvana_style::ElementId;

fn approx_eq(a: f64, b: f64, eps: f64) -> bool {
    (a - b).abs() <= eps
}

// ============================================================================
// 1. Container Queries (@container) Tests
// ============================================================================

#[test]
fn test_container_query_range_and_interval_syntax() {
    let parser = ContainerQueryParser::new();
    let eval = ContainerQueryEvaluator::new();

    let mut ctx = ContainerContext::new(ViewportMetrics::new(1440.0, 900.0));
    let mut container = ContainerElementState::new(ElementId::new(1), None);
    container.container_type = ContainerType::Size;
    container.content_box = LayoutRect::from_size(640.0, 360.0);
    ctx.upsert_element(container);

    let child = ContainerElementState::new(ElementId::new(2), Some(ElementId::new(1)));
    ctx.upsert_element(child);

    let q_interval = parser
        .parse("(400px <= inline-size < 900px)")
        .expect("interval range should parse");
    assert!(eval.evaluate(&ctx, ElementId::new(2), &q_interval));

    let q_rev_interval = parser
        .parse("(900px > width >= 640px)")
        .expect("descending interval should parse");
    assert!(eval.evaluate(&ctx, ElementId::new(2), &q_rev_interval));

    let q_strict_fail = parser
        .parse("(640px < width < 900px)")
        .expect("strict lower bound should parse");
    assert!(!eval.evaluate(&ctx, ElementId::new(2), &q_strict_fail));

    let q_ratio = parser
        .parse("(aspect-ratio >= 16/9) and (orientation: landscape)")
        .expect("aspect-ratio + orientation should parse");
    assert!(eval.evaluate(&ctx, ElementId::new(2), &q_ratio));

    let q_min_max = parser
        .parse("(min-width: 40rem) and (max-height: 400px)")
        .expect("min/max with rem should parse");
    // 40rem * 16px = 640px
    assert!(eval.evaluate(&ctx, ElementId::new(2), &q_min_max));

    // Inconsistent interval operators must fail to parse.
    assert!(parser.parse("(400px <= width > 900px)").is_err());
    // Mixing `and` and `or` at the same level must fail to parse.
    assert!(parser
        .parse("(width > 300px) and (height > 200px) or (width < 100px)")
        .is_err());
}

#[test]
fn test_container_query_named_containers_and_axis_containment() {
    let parser = ContainerQueryParser::new();
    let eval = ContainerQueryEvaluator::new();

    let mut ctx = ContainerContext::new(ViewportMetrics::new(1200.0, 800.0));

    // Outer `size` container named `layout` (1000 x 600)
    let mut outer = ContainerElementState::new(ElementId::new(1), None);
    outer.container_type = ContainerType::Size;
    outer.container_names = vec!["layout".to_string()];
    outer.content_box = LayoutRect::from_size(1000.0, 600.0);
    ctx.upsert_element(outer);

    // Inner `inline-size` container named `sidebar` (320 x 500)
    let mut inner = ContainerElementState::new(ElementId::new(2), Some(ElementId::new(1)));
    inner.container_type = ContainerType::InlineSize;
    inner.container_names = vec!["sidebar".to_string()];
    inner.content_box = LayoutRect::from_size(320.0, 500.0);
    ctx.upsert_element(inner);

    // Leaf child inside `sidebar`
    let leaf = ContainerElementState::new(ElementId::new(3), Some(ElementId::new(2)));
    ctx.upsert_element(leaf);

    // Unnamed inline-size query hits `sidebar` (320px).
    let q_inline = parser.parse("(inline-size <= 350px)").unwrap();
    assert!(eval.evaluate(&ctx, ElementId::new(3), &q_inline));

    // Unnamed block-size query skips `sidebar` (inline-size only!) and hits `layout` (600px).
    let q_block = parser.parse("(block-size >= 550px)").unwrap();
    assert!(eval.evaluate(&ctx, ElementId::new(3), &q_block));

    // Named query for `sidebar` asking `block-size` cannot be answered by `sidebar` -> Unknown -> false.
    let q_sidebar_block = parser.parse("sidebar (block-size >= 100px)").unwrap();
    assert_eq!(
        eval.evaluate_kleene(&ctx, ElementId::new(3), &q_sidebar_block),
        KleeneState::Unknown
    );
    assert!(!eval.evaluate(&ctx, ElementId::new(3), &q_sidebar_block));

    // Element 2 (`sidebar`) can NEVER query itself; its unnamed inline-size query hits `layout` (1000px).
    let q_self_check = parser.parse("(inline-size >= 900px)").unwrap();
    assert!(eval.evaluate(&ctx, ElementId::new(2), &q_self_check));
}

#[test]
fn test_container_query_style_and_scroll_state_queries() {
    let parser = ContainerQueryParser::new();
    let eval = ContainerQueryEvaluator::new();

    let mut ctx = ContainerContext::new(ViewportMetrics::default());

    let mut parent = ContainerElementState::new(ElementId::new(10), None);
    parent.container_type = ContainerType::InlineSizeScrollState;
    parent.content_box = LayoutRect::from_size(500.0, 300.0);
    parent
        .custom_properties
        .insert("--theme".to_string(), "dark".to_string());
    parent
        .custom_properties
        .insert("--density".to_string(), "compact".to_string());
    parent.scroll_state.stuck.insert("top".to_string());
    parent.scroll_state.scrollable.insert("y".to_string());
    ctx.upsert_element(parent);

    let child = ContainerElementState::new(ElementId::new(11), Some(ElementId::new(10)));
    ctx.upsert_element(child);

    let q_style = parser
        .parse("style(--theme: dark and --density: compact) and (inline-size >= 400px)")
        .unwrap();
    assert!(eval.evaluate(&ctx, ElementId::new(11), &q_style));

    let q_style_not = parser
        .parse("style((--theme: dark) and (not (--disabled)))")
        .unwrap();
    assert!(eval.evaluate(&ctx, ElementId::new(11), &q_style_not));

    let q_scroll_state = parser
        .parse("scroll-state(stuck: top) and scroll-state(scrollable: y)")
        .unwrap();
    assert!(eval.evaluate(&ctx, ElementId::new(11), &q_scroll_state));

    let q_not_snapped = parser.parse("scroll-state(snapped: none)").unwrap();
    assert!(eval.evaluate(&ctx, ElementId::new(11), &q_not_snapped));
}

#[test]
fn test_container_query_kleene_three_valued_logic() {
    let parser = ContainerQueryParser::new();
    let eval = ContainerQueryEvaluator::new();

    let mut ctx = ContainerContext::new(ViewportMetrics::default());
    let mut c = ContainerElementState::new(ElementId::new(1), None);
    c.container_type = ContainerType::Size;
    c.content_box = LayoutRect::from_size(500.0, 400.0);
    ctx.upsert_element(c);
    ctx.upsert_element(ContainerElementState::new(
        ElementId::new(2),
        Some(ElementId::new(1)),
    ));

    // Unknown feature produces GeneralEnclosed -> Unknown.
    let q_unknown = parser.parse("(future-feature: 42)").unwrap();
    assert_eq!(
        eval.evaluate_kleene(&ctx, ElementId::new(2), &q_unknown),
        KleeneState::Unknown
    );
    // `not Unknown` is still `Unknown` (evaluates to false at top level).
    let q_not_unknown = parser.parse("not (future-feature: 42)").unwrap();
    assert_eq!(
        eval.evaluate_kleene(&ctx, ElementId::new(2), &q_not_unknown),
        KleeneState::Unknown
    );
    assert!(!eval.evaluate(&ctx, ElementId::new(2), &q_not_unknown));

    // `True or Unknown == True`
    let q_true_or_unk = parser
        .parse("(width >= 400px) or (future-feature: 42)")
        .unwrap();
    assert_eq!(
        eval.evaluate_kleene(&ctx, ElementId::new(2), &q_true_or_unk),
        KleeneState::True
    );

    // `False and Unknown == False`
    let q_false_and_unk = parser
        .parse("(width >= 900px) and (future-feature: 42)")
        .unwrap();
    assert_eq!(
        eval.evaluate_kleene(&ctx, ElementId::new(2), &q_false_and_unk),
        KleeneState::False
    );
}

#[test]
fn test_container_units_cqw_cqh_cqi_cqb_cqmin_cqmax_and_fallback() {
    let resolver = ContainerUnitResolver::new();
    let viewport = ViewportMetrics::new(1280.0, 720.0).with_small_viewport(1000.0, 600.0);
    let mut ctx = ContainerContext::new(viewport);

    // Outer `size` container: 800 x 400
    let mut outer = ContainerElementState::new(ElementId::new(1), None);
    outer.container_type = ContainerType::Size;
    outer.content_box = LayoutRect::from_size(800.0, 400.0);
    ctx.upsert_element(outer);

    // Inner `inline-size` container: 500 x 200 (horizontal-tb: inline=500, block NOT contained)
    let mut inner = ContainerElementState::new(ElementId::new(2), Some(ElementId::new(1)));
    inner.container_type = ContainerType::InlineSize;
    inner.content_box = LayoutRect::from_size(500.0, 200.0);
    ctx.upsert_element(inner);

    // Leaf child inside `inner`
    let leaf = ContainerElementState::new(ElementId::new(3), Some(ElementId::new(2)));
    ctx.upsert_element(leaf);

    // `50cqi` resolves against `inner` (500 * 0.5 = 250px)
    assert!(approx_eq(
        resolver.resolve_length(&ctx, ElementId::new(3), CssLength::new(50.0, CssLengthUnit::Cqi), 0.0),
        250.0,
        1e-6
    ));
    // `50cqb` skips `inner` (inline-size only) and resolves against `outer` (400 * 0.5 = 200px)
    assert!(approx_eq(
        resolver.resolve_length(&ctx, ElementId::new(3), CssLength::new(50.0, CssLengthUnit::Cqb), 0.0),
        200.0,
        1e-6
    ));
    // `10cqmin` = 10 * min(5.0, 4.0) = 40px; `10cqmax` = 10 * max(5.0, 4.0) = 50px
    assert!(approx_eq(
        resolver.resolve_length(&ctx, ElementId::new(3), CssLength::new(10.0, CssLengthUnit::Cqmin), 0.0),
        40.0,
        1e-6
    ));
    assert!(approx_eq(
        resolver.resolve_length(&ctx, ElementId::new(3), CssLength::new(10.0, CssLengthUnit::Cqmax), 0.0),
        50.0,
        1e-6
    ));

    // Orphan element with no qualifying container falls back to small viewport (1000 x 600).
    let orphan = ContainerElementState::new(ElementId::new(99), None);
    ctx.upsert_element(orphan);
    assert!(approx_eq(
        resolver.resolve_length(&ctx, ElementId::new(99), CssLength::new(25.0, CssLengthUnit::Cqw), 0.0),
        250.0,
        1e-6
    ));
    assert!(approx_eq(
        resolver.resolve_length(&ctx, ElementId::new(99), CssLength::new(50.0, CssLengthUnit::Cqh), 0.0),
        300.0,
        1e-6
    ));

    // Calc and clamp with container units: `calc(10cqi + 2rem)` = 50 + 32 = 82px
    let calc_px = resolver.resolve_calc_terms(
        &ctx,
        ElementId::new(3),
        &[
            CalcLengthTerm {
                scale: 1.0,
                length: CssLength::new(10.0, CssLengthUnit::Cqi),
            },
            CalcLengthTerm {
                scale: 1.0,
                length: CssLength::new(2.0, CssLengthUnit::Rem),
            },
        ],
        0.0,
    );
    assert!(approx_eq(calc_px, 82.0, 1e-6));

    let clamped = resolver.resolve_clamp(
        &ctx,
        ElementId::new(3),
        CssLength::px(16.0),
        CssLength::new(10.0, CssLengthUnit::Cqi), // 50px
        CssLength::px(32.0),
        0.0,
    );
    assert!(approx_eq(clamped, 32.0, 1e-6));
}

#[test]
fn test_container_shorthand_and_batch_rule_evaluation() {
    let (names, ctype) = parse_container_shorthand("sidebar card-shell / inline-size scroll-state")
        .expect("valid shorthand");
    assert_eq!(names, vec!["sidebar", "card-shell"]);
    assert_eq!(ctype, ContainerType::InlineSizeScrollState);

    assert!(parse_container_shorthand("and / size").is_err());
    assert!(parse_container_shorthand("main / size inline-size").is_err());

    let parser = ContainerQueryParser::new();
    let eval = ContainerQueryEvaluator::new();
    let mut ctx = ContainerContext::default();
    let mut c = ContainerElementState::new(ElementId::new(1), None);
    c.container_type = ctype;
    c.container_names = names;
    c.content_box = LayoutRect::from_size(480.0, 300.0);
    ctx.upsert_element(c);
    ctx.upsert_element(ContainerElementState::new(
        ElementId::new(2),
        Some(ElementId::new(1)),
    ));

    let rules = vec![
        ContainerQueryRule {
            rule_id: 101,
            query: parser.parse("sidebar (width >= 400px)").unwrap(),
            selector: ".item".to_string(),
            declarations: vec![("display".to_string(), "grid".to_string())],
        },
        ContainerQueryRule {
            rule_id: 102,
            query: parser.parse("sidebar (width >= 600px)").unwrap(),
            selector: ".item".to_string(),
            declarations: vec![("columns".to_string(), "3".to_string())],
        },
    ];
    let matched = eval.evaluate_rules(&ctx, ElementId::new(2), &rules);
    assert_eq!(matched.matched_rule_ids, vec![101]);
    assert_eq!(matched.consulted_containers, vec![ElementId::new(1)]);
}

// ============================================================================
// 2. Scroll-Driven Animations (`scroll()` & `view()`) Tests
// ============================================================================

#[test]
fn test_scroll_timeline_progress_and_inactive_zero_range() {
    let calc = TimelineProgressCalculator::new();

    let st = ScrollTimeline::parse_function("scroll(root y)").unwrap();
    assert_eq!(st.scroller, ScrollerRef::Root);
    assert_eq!(st.axis, nirvana_style::ScrollAxis::Y);

    let mut sc = ScrollerMetrics::new(ElementId::new(1), 800.0, 2400.0, 800.0, 600.0);
    sc.scroll_top = 900.0; // max_scroll = 1800 => 0.5
    assert!(approx_eq(
        calc.scroll_timeline_progress(&st, &sc).unwrap(),
        0.5,
        1e-9
    ));

    // Zero scroll range -> inactive (`None`, never NaN!)
    let zero_sc = ScrollerMetrics::new(ElementId::new(2), 800.0, 600.0, 800.0, 600.0);
    assert_eq!(calc.scroll_timeline_progress(&st, &zero_sc), None);

    // Non-scroll container -> inactive (`None`)
    let mut non_sc = sc;
    non_sc.is_scroll_container = false;
    assert_eq!(calc.scroll_timeline_progress(&st, &non_sc), None);

    // Vertical writing mode maps `block` axis to physical Horizontal!
    let st_block = ScrollTimeline::anonymous(ScrollerRef::Nearest, nirvana_style::ScrollAxis::Block);
    let mut vsc = ScrollerMetrics::new(ElementId::new(3), 2000.0, 600.0, 1000.0, 600.0);
    vsc.writing_mode = WritingMode::VerticalRl;
    vsc.scroll_left = 250.0; // max_scroll_x = 1000 => 0.25
    assert!(approx_eq(
        calc.scroll_timeline_progress(&st_block, &vsc).unwrap(),
        0.25,
        1e-9
    ));
}

#[test]
fn test_view_timeline_all_six_named_ranges_small_subject() {
    let calc = TimelineProgressCalculator::new();
    let vp = ViewportMetrics::new(1000.0, 600.0);

    // Scrollport height = 600, subject at y=1000..1200 (height=200), inset = (50px, 100px)
    // Effective scrollport: [50, 500], effective height = 450
    let vt = ViewTimeline::parse_function("view(block 50px 100px)").unwrap();
    let sc = ScrollerMetrics::new(ElementId::new(1), 1000.0, 3000.0, 1000.0, 600.0);
    let subj = ViewSubjectMetrics::new(
        ElementId::new(2),
        ElementId::new(1),
        LayoutRect::new(0.0, 1000.0, 300.0, 200.0),
    );

    // Cover: start = 1000 - 500 = 500, end = 1200 - 50 = 1150
    assert_eq!(
        calc.view_named_range_bounds(&vt, &sc, &subj, AnimationRangeName::Cover, vp),
        (500.0, 1150.0)
    );
    // Contain (200 <= 450): start = 1200 - 500 = 700, end = 1000 - 50 = 950
    assert_eq!(
        calc.view_named_range_bounds(&vt, &sc, &subj, AnimationRangeName::Contain, vp),
        (700.0, 950.0)
    );
    // Entry: start = 500, end = 700
    assert_eq!(
        calc.view_named_range_bounds(&vt, &sc, &subj, AnimationRangeName::Entry, vp),
        (500.0, 700.0)
    );
    // Exit: start = 950, end = 1150
    assert_eq!(
        calc.view_named_range_bounds(&vt, &sc, &subj, AnimationRangeName::Exit, vp),
        (950.0, 1150.0)
    );
    // For small subject (200 <= 450), EntryCrossing == Entry and ExitCrossing == Exit
    assert_eq!(
        calc.view_named_range_bounds(&vt, &sc, &subj, AnimationRangeName::EntryCrossing, vp),
        (500.0, 700.0)
    );
    assert_eq!(
        calc.view_named_range_bounds(&vt, &sc, &subj, AnimationRangeName::ExitCrossing, vp),
        (950.0, 1150.0)
    );
}

#[test]
fn test_view_timeline_oversized_subject_contain_and_crossing() {
    let calc = TimelineProgressCalculator::new();
    let vp = ViewportMetrics::new(1000.0, 400.0);

    // Scrollport height = 400, subject at y=1000..2000 (height = 1000 > 400), zero inset
    let vt = ViewTimeline::anonymous(nirvana_style::ScrollAxis::Block, ViewTimelineInset::ZERO);
    let sc = ScrollerMetrics::new(ElementId::new(1), 1000.0, 4000.0, 1000.0, 400.0);
    let subj = ViewSubjectMetrics::new(
        ElementId::new(2),
        ElementId::new(1),
        LayoutRect::new(0.0, 1000.0, 500.0, 1000.0),
    );

    // Contain (oversized): start = 1000, end = 2000 - 400 = 1600
    assert_eq!(
        calc.view_named_range_bounds(&vt, &sc, &subj, AnimationRangeName::Contain, vp),
        (1000.0, 1600.0)
    );
    // EntryCrossing: start = 1000 - 400 = 600, end = 1000 + 400 - 400 = 1000
    assert_eq!(
        calc.view_named_range_bounds(&vt, &sc, &subj, AnimationRangeName::EntryCrossing, vp),
        (600.0, 1000.0)
    );
    // ExitCrossing: start = 1000 + (1000 - 400) = 1600, end = 2000
    assert_eq!(
        calc.view_named_range_bounds(&vt, &sc, &subj, AnimationRangeName::ExitCrossing, vp),
        (1600.0, 2000.0)
    );
}

#[test]
fn test_scroll_animation_range_fill_direction_and_iterations() {
    let calc = TimelineProgressCalculator::new();
    let vp = ViewportMetrics::new(1000.0, 500.0);
    let st = ScrollTimeline::anonymous(ScrollerRef::Root, nirvana_style::ScrollAxis::Y);
    let range = AnimationRange::parse("20% 80%").unwrap();

    let mut sc = ScrollerMetrics::new(ElementId::new(1), 1000.0, 1500.0, 1000.0, 500.0);
    // max_scroll = 1000 -> active range is [200px, 800px]

    // Before range (scroll_top = 100): None fill -> effect_progress is None
    sc.scroll_top = 100.0;
    let r_before_none = calc.evaluate_scroll_range(
        &st,
        &sc,
        range,
        ScrollFillMode::None,
        ScrollAnimDirection::Normal,
        1.0,
        vp,
    );
    assert_eq!(r_before_none.phase, TimelinePhase::Before);
    assert_eq!(r_before_none.effect_progress, None);

    // Before range with Backwards fill -> 0.0 (or 1.0 when reversed)
    let r_before_rev = calc.evaluate_scroll_range(
        &st,
        &sc,
        range,
        ScrollFillMode::Backwards,
        ScrollAnimDirection::Reverse,
        1.0,
        vp,
    );
    assert_eq!(r_before_rev.effect_progress, Some(1.0));

    // Midpoint (scroll_top = 500 -> raw range progress = 0.5) with 2 alternating iterations:
    // scaled = 1.0 -> start of iteration 1 (odd -> reversed) => 1.0 - 0.0 = 1.0
    sc.scroll_top = 500.0;
    let r_alt = calc.evaluate_scroll_range(
        &st,
        &sc,
        range,
        ScrollFillMode::Both,
        ScrollAnimDirection::Alternate,
        2.0,
        vp,
    );
    assert_eq!(r_alt.phase, TimelinePhase::Active);
    assert!(approx_eq(r_alt.effect_progress.unwrap(), 1.0, 1e-6));

    // After range (scroll_top = 950) with Forwards fill -> 1.0
    sc.scroll_top = 950.0;
    let r_after = calc.evaluate_scroll_range(
        &st,
        &sc,
        range,
        ScrollFillMode::Forwards,
        ScrollAnimDirection::Normal,
        1.0,
        vp,
    );
    assert_eq!(r_after.phase, TimelinePhase::After);
    assert_eq!(r_after.effect_progress, Some(1.0));
}

#[test]
fn test_scroll_driven_animation_engine_keyframes_and_timeline_scope() {
    let mut engine = ScrollDrivenAnimationEngine::new(ViewportMetrics::new(1000.0, 500.0));
    let root = ElementId::new(1);
    let scope = ElementId::new(2);
    let subject = ElementId::new(3);
    let indicator = ElementId::new(4);

    engine.set_root_scroller(root);
    engine.set_parent(scope, root);
    engine.set_parent(subject, scope);
    engine.set_parent(indicator, scope);

    // Scroller has max_scroll = 2000, scrollport = 500
    engine.upsert_scroller(ScrollerMetrics::new(root, 1000.0, 2500.0, 1000.0, 500.0));
    // Subject at y=1000..1200 -> Cover is [500, 1200], Entry is [500, 700]
    engine.upsert_subject(ViewSubjectMetrics::new(
        subject,
        root,
        LayoutRect::new(0.0, 1000.0, 400.0, 200.0),
    ));

    // Subject declares named view-timeline `--card-reveal`, hoisted via `timeline-scope` on `scope`
    engine.register_named_view_timeline(ViewTimeline::named(
        "--card-reveal",
        subject,
        nirvana_style::ScrollAxis::Block,
        ViewTimelineInset::ZERO,
    ));
    engine.declare_timeline_scope(scope, "--card-reveal");

    // Sibling `indicator` animates using hoisted `--card-reveal` over `entry 0% entry 100%`
    engine.add_animation(ScrollDrivenAnimation {
        id: 1,
        target_element: indicator,
        timeline: AnimationTimelineSource::Named("--card-reveal".to_string()),
        range: AnimationRange::parse("entry 0% entry 100%").unwrap(),
        fill_mode: ScrollFillMode::Both,
        direction: ScrollAnimDirection::Normal,
        iterations: 1.0,
        keyframes: vec![
            ScrollKeyframe::new(0.0)
                .with_property("opacity", AnimatableValue::Opacity(0.0))
                .with_property("transform", AnimatableValue::Transform(Transform2D::translate(0.0, 40.0)))
                .with_property("color", AnimatableValue::Color(RgbaColor::BLACK))
                .with_easing(EasingFunction::Linear),
            ScrollKeyframe::new(1.0)
                .with_property("opacity", AnimatableValue::Opacity(1.0))
                .with_property("transform", AnimatableValue::Transform(Transform2D::IDENTITY))
                .with_property("color", AnimatableValue::Color(RgbaColor::WHITE)),
        ],
    });

    // At scroll_top = 600 (halfway through entry [500, 700]): effect_progress = 0.5
    assert!(engine.set_scroll_offset(root, 0.0, 600.0));
    let evaluated = engine.evaluate_for_scroller(root);
    assert_eq!(evaluated.len(), 1);
    let ev = &evaluated[0];
    assert_eq!(ev.progress.phase, TimelinePhase::Active);
    assert!(approx_eq(ev.progress.effect_progress.unwrap(), 0.5, 1e-6));
    assert_eq!(
        ev.computed_values.get("opacity"),
        Some(&AnimatableValue::Opacity(0.5))
    );
    match ev.computed_values.get("transform") {
        Some(AnimatableValue::Transform(tf)) => {
            assert!(approx_eq(tf.translate_y, 20.0, 1e-6));
        }
        other => panic!("expected Transform, got {other:?}"),
    }

    // Verify steps() easing parsing and sampling
    let steps = EasingFunction::parse("steps(4, jump-end)").unwrap();
    assert_eq!(steps, EasingFunction::Steps(4, StepPosition::JumpEnd));
    assert!(approx_eq(steps.sample(0.6), 0.5, 1e-6));
}

// ============================================================================
// 3. View Transitions API Level 1 & Level 2 Tests
// ============================================================================

#[test]
fn test_view_transition_full_spa_lifecycle_and_promises() {
    let mut ctrl = ViewTransitionController::new();
    ctrl.default_duration_ms = 200.0;
    ctrl.default_easing = EasingFunction::Linear;

    assert_eq!(*ctrl.state(), ViewTransitionState::Idle);
    assert!(!ctrl.matches_active_view_transition());

    let tid = ctrl.start_view_transition(["slide-left", "navigation"]);
    assert_eq!(tid, 1);
    assert_eq!(*ctrl.state(), ViewTransitionState::CapturingOld);
    assert!(ctrl.matches_active_view_transition());
    assert!(ctrl.matches_active_view_transition_type(&["slide-left"]));
    assert!(!ctrl.matches_active_view_transition_type(&["fade-only"]));

    ctrl.capture_old_snapshots(vec![ViewTransitionSnapshot::new(
        ElementId::new(10),
        "hero",
        LayoutRect::new(0.0, 0.0, 100.0, 100.0),
    )])
    .unwrap();
    assert_eq!(*ctrl.state(), ViewTransitionState::UpdatingDom);

    ctrl.finish_dom_update(Ok(())).unwrap();
    assert_eq!(ctrl.update_callback_done, ViewTransitionPromiseState::Resolved);
    assert_eq!(*ctrl.state(), ViewTransitionState::CapturingNew);

    ctrl.capture_new_snapshots(vec![ViewTransitionSnapshot::new(
        ElementId::new(10),
        "hero",
        LayoutRect::new(200.0, 100.0, 300.0, 200.0),
    )])
    .unwrap();
    assert_eq!(ctrl.ready_promise, ViewTransitionPromiseState::Resolved);
    assert_eq!(*ctrl.state(), ViewTransitionState::Animating);

    // Tick halfway (100ms / 200ms)
    let mid = ctrl.tick(100.0);
    assert_eq!(mid.state, ViewTransitionState::Animating);
    assert_eq!(mid.groups.len(), 1);
    let g = &mid.groups[0];
    assert!(approx_eq(g.group_rect.x, 100.0, 1e-6));
    assert!(approx_eq(g.group_rect.width, 200.0, 1e-6));
    assert!(approx_eq(g.old_opacity, 0.5, 1e-6));
    assert!(approx_eq(g.new_opacity, 0.5, 1e-6));
    assert!(g.use_plus_lighter_blend);

    // Tick to completion (another 100ms)
    let done = ctrl.tick(100.0);
    assert_eq!(done.state, ViewTransitionState::Finished);
    assert_eq!(ctrl.finished_promise, ViewTransitionPromiseState::Resolved);
    assert!(!ctrl.matches_active_view_transition());
    assert!(ctrl.types().is_empty());
}

#[test]
fn test_view_transition_duplicate_name_skip_guard() {
    let mut ctrl = ViewTransitionController::new();
    ctrl.start_view_transition(["card-morph"]);

    let err = ctrl
        .capture_old_snapshots(vec![
            ViewTransitionSnapshot::new(ElementId::new(1), "card", LayoutRect::from_size(100.0, 100.0)),
            ViewTransitionSnapshot::new(ElementId::new(2), "card", LayoutRect::from_size(120.0, 100.0)),
        ])
        .unwrap_err();
    assert_eq!(
        err,
        ContainerScrollAnimError::DuplicateTransitionName {
            name: "card".to_string(),
            first: ElementId::new(1),
            second: ElementId::new(2),
        }
    );
    assert_eq!(
        *ctrl.state(),
        ViewTransitionState::Skipped(ViewTransitionSkipReason::DuplicateTransitionName {
            name: "card".to_string(),
            first: ElementId::new(1),
            second: ElementId::new(2),
        })
    );
    assert!(matches!(
        ctrl.ready_promise,
        ViewTransitionPromiseState::Rejected(_)
    ));
    assert_eq!(ctrl.finished_promise, ViewTransitionPromiseState::Resolved);

    // Also verify duplicate detection in `capture_new_snapshots`!
    ctrl.start_view_transition(["retry"]);
    ctrl.capture_old_snapshots(vec![]).unwrap();
    ctrl.finish_dom_update(Ok(())).unwrap();
    let err2 = ctrl
        .capture_new_snapshots(vec![
            ViewTransitionSnapshot::new(ElementId::new(3), "dup", LayoutRect::from_size(50.0, 50.0)),
            ViewTransitionSnapshot::new(ElementId::new(4), "dup", LayoutRect::from_size(60.0, 50.0)),
        ])
        .unwrap_err();
    assert!(matches!(
        err2,
        ContainerScrollAnimError::DuplicateTransitionName { .. }
    ));
    assert!(matches!(ctrl.state(), ViewTransitionState::Skipped(_)));
}

#[test]
fn test_view_transition_group_morph_entry_exit_and_crossfade() {
    let mut ctrl = ViewTransitionController::new();
    ctrl.default_duration_ms = 200.0;
    ctrl.default_easing = EasingFunction::Linear;
    ctrl.start_view_transition(Vec::<String>::new());

    ctrl.capture_old_snapshots(vec![
        ViewTransitionSnapshot::new(ElementId::new(1), "paired", LayoutRect::new(0.0, 0.0, 100.0, 50.0))
            .with_transform(Transform2D::rotate(0.0))
            .with_z_index(10),
        ViewTransitionSnapshot::new(ElementId::new(2), "leaving", LayoutRect::new(10.0, 10.0, 40.0, 40.0))
            .with_z_index(1),
    ])
    .unwrap();
    ctrl.finish_dom_update(Ok(())).unwrap();
    ctrl.capture_new_snapshots(vec![
        ViewTransitionSnapshot::new(ElementId::new(1), "paired", LayoutRect::new(100.0, 50.0, 200.0, 100.0))
            .with_transform(Transform2D::rotate(90.0))
            .with_classes(vec!["card-group".to_string()])
            .with_z_index(10),
        ViewTransitionSnapshot::new(ElementId::new(3), "entering", LayoutRect::new(20.0, 20.0, 80.0, 80.0))
            .with_z_index(5),
    ])
    .unwrap();

    // Give `entering` a 50ms delay and 200ms duration (finishes at 250ms).
    assert!(ctrl.configure_group_animation("entering", 200.0, 50.0, EasingFunction::Linear));

    let f1 = ctrl.tick(100.0);
    // Groups sorted by z_index: leaving (1), entering (5), paired (10)
    assert_eq!(f1.groups[0].name, "leaving");
    assert_eq!(f1.groups[0].kind, ViewTransitionGroupKind::ExitOnly);
    assert!(approx_eq(f1.groups[0].old_opacity, 0.5, 1e-6));
    assert!(approx_eq(f1.groups[0].new_opacity, 0.0, 1e-6));

    assert_eq!(f1.groups[1].name, "entering");
    assert_eq!(f1.groups[1].kind, ViewTransitionGroupKind::EntryOnly);
    // 100ms elapsed - 50ms delay = 50ms / 200ms = 0.25
    assert!(approx_eq(f1.groups[1].new_opacity, 0.25, 1e-6));

    assert_eq!(f1.groups[2].name, "paired");
    assert_eq!(f1.groups[2].classes, vec!["card-group"]);
    assert!(approx_eq(f1.groups[2].group_transform.rotate_deg, 45.0, 1e-6));

    // At 200ms total, `entering` is still running (finishes at 250ms).
    let f2 = ctrl.tick(100.0);
    assert_eq!(f2.state, ViewTransitionState::Animating);

    // At 250ms total, all groups finish.
    let f3 = ctrl.tick(50.0);
    assert_eq!(f3.state, ViewTransitionState::Finished);
}

#[test]
fn test_view_transition_l2_cross_document_mpa_same_origin_gate() {
    let old_rule = CrossDocumentTransitionRule::parse(
        "@view-transition { navigation: auto; types: slide-left; }",
    )
    .unwrap();
    let new_rule = CrossDocumentTransitionRule::parse(
        "@view-transition { navigation: auto; types: forward slide-left; }",
    )
    .unwrap();
    assert_eq!(old_rule.navigation, CrossDocumentNavigationMode::Auto);

    let mut ctrl = ViewTransitionController::new();
    // Same origin with implicit vs explicit default port `443`
    let tid = ctrl
        .start_cross_document_transition(
            "https://example.com/page-a",
            "https://example.com:443/page-b",
            &old_rule,
            &new_rule,
        )
        .expect("same-origin auto navigation should start transition");
    assert_eq!(tid, 1);
    assert!(ctrl.matches_active_view_transition_type(&["forward"]));
    assert!(ctrl.matches_active_view_transition_type(&["slide-left"]));

    // Cross-origin (different subdomain) must be rejected
    let err_cross = ctrl
        .start_cross_document_transition(
            "https://app.example.com/a",
            "https://docs.example.com/b",
            &old_rule,
            &new_rule,
        )
        .unwrap_err();
    assert_eq!(err_cross, ViewTransitionSkipReason::CrossOriginNavigation);

    // Opaque origin (`file://`) is never same-origin
    assert!(!SecurityOrigin::parse("file:///a.html")
        .is_same_origin(&SecurityOrigin::parse("file:///a.html")));

    // Opt-out document (`navigation: none`) must be rejected
    let opt_out = CrossDocumentTransitionRule::none();
    let err_opt = ctrl
        .start_cross_document_transition(
            "https://example.com/a",
            "https://example.com/b",
            &old_rule,
            &opt_out,
        )
        .unwrap_err();
    assert_eq!(err_opt, ViewTransitionSkipReason::NavigationOptOut);
}

#[test]
fn test_view_transition_skip_supersede_resize_and_hidden() {
    let mut ctrl = ViewTransitionController::new();
    ctrl.start_view_transition(["t1"]);
    ctrl.on_viewport_resize();
    assert_eq!(
        *ctrl.state(),
        ViewTransitionState::Skipped(ViewTransitionSkipReason::ViewportResized)
    );

    ctrl.start_view_transition(["t2"]);
    ctrl.on_document_hidden();
    assert_eq!(
        *ctrl.state(),
        ViewTransitionState::Skipped(ViewTransitionSkipReason::DocumentHidden)
    );

    ctrl.start_view_transition(["t3"]);
    ctrl.capture_old_snapshots(vec![]).unwrap();
    ctrl.finish_dom_update(Err("DOM error".to_string())).unwrap();
    assert_eq!(
        *ctrl.state(),
        ViewTransitionState::Skipped(ViewTransitionSkipReason::UpdateCallbackRejected(
            "DOM error".to_string()
        ))
    );

    // Superseding an active transition increments `superseded_count`.
    ctrl.start_view_transition(["t4"]);
    ctrl.start_view_transition(["t5"]);
    assert_eq!(ctrl.superseded_count(), 1);
    ctrl.skip_transition();
    assert_eq!(
        *ctrl.state(),
        ViewTransitionState::Skipped(ViewTransitionSkipReason::ExplicitSkip)
    );
}

// ============================================================================
// 4. CSS Nesting Level 1 & `:has()` Invalidation Graph Tests
// ============================================================================

#[test]
fn test_css_nesting_ampersand_implicit_descendant_and_combinators() {
    let desugarer = CssNestingDesugarer::new();
    let css = r#"
        .card {
            padding: 16px;
            &:hover { color: blue; }
            .dark & { background: black; }
            .title { font-weight: bold; }
            > .footer { border-top: 1px solid gray; }
            + .card { margin-top: 8px; }
            [data-sep="&"] { display: block; }
        }
    "#;
    let out = desugarer.parse_and_desugar(css).unwrap();
    let selectors: Vec<&str> = out.iter().map(|r| r.selector.as_str()).collect();
    assert_eq!(
        selectors,
        vec![
            ".card",
            ".card:hover",
            ".dark .card",
            ".card .title",
            ".card > .footer",
            ".card + .card",
            ".card [data-sep=\"&\"]",
        ]
    );
}

#[test]
fn test_css_nesting_is_specificity_wrapping_and_calculator() {
    let desugarer = CssNestingDesugarer::new();
    let rules = vec![NestedRule::style(
        "#hero, .card",
        vec![CssDeclaration::new("display", "block")],
        vec![NestedRule::style(
            "&:hover > .cta",
            vec![CssDeclaration::new("color", "white")],
            vec![],
        )],
    )];
    let out = desugarer.desugar_rules(&rules).unwrap();
    assert_eq!(out.len(), 2);
    assert_eq!(out[1].selector, ":is(#hero, .card):hover > .cta");
    // `:is(#hero, .card)` takes max specificity `(1, 0, 0)`, plus `:hover` `(0, 1, 0)` + `.cta` `(0, 1, 0)` => (1, 2, 0)
    assert_eq!(out[1].specificity, CssSpecificity::new(1, 2, 0));

    // `:where(...)` contributes 0, `::before` contributes 1 type
    assert_eq!(
        CssSpecificity::compute_selector_list(":where(#a, .b) div::before"),
        CssSpecificity::new(0, 0, 2)
    );
    // `:has(#x, .y)` takes max `(1, 0, 0)`
    assert_eq!(
        CssSpecificity::compute_selector_list("article:has(#x, .y)"),
        CssSpecificity::new(1, 0, 1)
    );
}

#[test]
fn test_css_nesting_at_rule_bubbling_media_supports_container() {
    let desugarer = CssNestingDesugarer::new();
    let css = r#"
        /* Outer component */
        .panel {
            display: block;
            @supports (container-type: inline-size) {
                @container sidebar (inline-size >= 400px) {
                    gap: 12px !important;
                    @media (prefers-color-scheme: dark) {
                        &.elevated {
                            background: #111;
                        }
                    }
                }
            }
        }
    "#;
    let out = desugarer.parse_and_desugar(css).unwrap();
    assert_eq!(out.len(), 3);

    // Rule 0: `.panel`
    assert_eq!(out[0].selector, ".panel");
    assert!(out[0].conditions.is_empty());

    // Rule 1: declarations directly inside `@container` inherit `.panel`
    assert_eq!(out[1].selector, ".panel");
    assert_eq!(out[1].declarations[0].property, "gap");
    assert!(out[1].declarations[0].important);
    assert_eq!(
        out[1].conditions,
        vec![
            AtRuleCondition::Supports("(container-type: inline-size)".to_string()),
            AtRuleCondition::Container("sidebar (inline-size >= 400px)".to_string()),
        ]
    );

    // Rule 2: `&.elevated` inside `@media` inside `@container` inside `@supports`
    assert_eq!(out[2].selector, ".panel.elevated");
    assert_eq!(out[2].conditions.len(), 3);
    assert_eq!(
        out[2].conditions[2],
        AtRuleCondition::Media("(prefers-color-scheme: dark)".to_string())
    );
}

#[test]
fn test_css_nesting_deep_32_levels_and_depth_limit() {
    let mut deepest = NestedRule::style(
        ".leaf",
        vec![CssDeclaration::new("opacity", "1")],
        vec![],
    );
    for lvl in (0..31).rev() {
        deepest = NestedRule::style(format!(".lvl-{lvl}"), vec![], vec![deepest]);
    }
    let desugarer = CssNestingDesugarer::with_max_depth(64);
    let out = desugarer.desugar_rules(&[deepest.clone()]).unwrap();
    assert_eq!(out.len(), 1);
    assert!(out[0].selector.ends_with(".leaf"));
    assert!(out[0].selector.contains(".lvl-0"));

    // Tight depth limit triggers `NestingDepthExceeded`.
    let tight = CssNestingDesugarer::with_max_depth(16);
    assert_eq!(
        tight.desugar_rules(&[deepest]).unwrap_err(),
        ContainerScrollAnimError::NestingDepthExceeded { limit: 16 }
    );
}

#[test]
fn test_has_invalidation_descendant_and_child_axes() {
    let mut graph = HasInvalidationGraph::new();
    assert_eq!(graph.register_selector(1, ".card:has(.badge)"), 1);
    assert_eq!(graph.register_selector(2, ".card:has(> .direct-badge)"), 1);
    assert_eq!(graph.entries()[0].dependency_kind, HasDependencyKind::Descendant);
    assert_eq!(graph.entries()[1].dependency_kind, HasDependencyKind::Child);

    let mut tree = HasDomTree::new();
    let mut outer_card = HasDomNode::new(ElementId::new(1), "div");
    outer_card.classes.insert("card".to_string());
    tree.set_root(outer_card);

    let mut inner_card = HasDomNode::new(ElementId::new(2), "div");
    inner_card.classes.insert("card".to_string());
    tree.append_child(ElementId::new(1), inner_card);

    let leaf = HasDomNode::new(ElementId::new(3), "span");
    tree.append_child(ElementId::new(2), leaf);

    graph.index_tree_hints(&mut tree);

    // Before mutation, neither card matches `:has(.badge)`.
    assert!(!graph.evaluate_has(&tree, ElementId::new(1), ".badge"));
    assert!(!graph.evaluate_has(&tree, ElementId::new(2), ".badge"));

    // Adding `.badge` to leaf (3) invalidates BOTH inner_card (2) and outer_card (1).
    tree.get_mut(ElementId::new(3))
        .unwrap()
        .classes
        .insert("badge".to_string());
    let res_desc = graph.compute_invalidation(
        &tree,
        &HasMutation::ClassAdded(ElementId::new(3), "badge".to_string()),
    );
    assert_eq!(
        res_desc.invalidated_anchors,
        vec![ElementId::new(2), ElementId::new(1)]
    );
    assert!(graph.evaluate_has(&tree, ElementId::new(1), ".badge"));
    assert!(graph.evaluate_has(&tree, ElementId::new(2), ".badge"));

    // Adding `.direct-badge` to leaf (3) invalidates ONLY its direct parent `inner_card` (2)!
    let res_child = graph.compute_invalidation(
        &tree,
        &HasMutation::ClassAdded(ElementId::new(3), "direct-badge".to_string()),
    );
    assert_eq!(res_child.invalidated_anchors, vec![ElementId::new(2)]);
}

#[test]
fn test_has_invalidation_sibling_and_sibling_descendant_axes() {
    let mut graph = HasInvalidationGraph::new();
    graph.register_selector(10, "h2:has(+ p.lead)");
    graph.register_selector(11, "h2:has(~ .note)");
    graph.register_selector(12, "h2:has(+ .wrap .icon)");

    assert_eq!(graph.entries()[0].dependency_kind, HasDependencyKind::NextSibling);
    assert_eq!(
        graph.entries()[1].dependency_kind,
        HasDependencyKind::SubsequentSibling
    );
    assert_eq!(
        graph.entries()[2].dependency_kind,
        HasDependencyKind::NextSiblingDescendant
    );

    let mut tree = HasDomTree::new();
    tree.set_root(HasDomNode::new(ElementId::new(1), "main"));
    tree.append_child(ElementId::new(1), HasDomNode::new(ElementId::new(2), "h2"));
    tree.append_child(ElementId::new(1), HasDomNode::new(ElementId::new(3), "h2"));
    let mut wrap = HasDomNode::new(ElementId::new(4), "div");
    wrap.classes.insert("wrap".to_string());
    tree.append_child(ElementId::new(1), wrap);
    tree.append_child(ElementId::new(4), HasDomNode::new(ElementId::new(5), "svg"));
    tree.append_child(ElementId::new(1), HasDomNode::new(ElementId::new(6), "p"));

    graph.index_tree_hints(&mut tree);

    // Adding `.icon` to node 5 (inside `.wrap`, which immediately follows h2 #3) invalidates h2 #3 only!
    tree.get_mut(ElementId::new(5))
        .unwrap()
        .classes
        .insert("icon".to_string());
    let r_next_desc = graph.compute_invalidation(
        &tree,
        &HasMutation::ClassAdded(ElementId::new(5), "icon".to_string()),
    );
    assert_eq!(r_next_desc.invalidated_anchors, vec![ElementId::new(3)]);
    assert!(graph.evaluate_has(&tree, ElementId::new(3), "+ .wrap .icon"));
    assert!(!graph.evaluate_has(&tree, ElementId::new(2), "+ .wrap .icon"));

    // Adding `.note` to node 6 (following both h2 #2 and h2 #3) invalidates BOTH h2 #3 and h2 #2.
    tree.get_mut(ElementId::new(6))
        .unwrap()
        .classes
        .insert("note".to_string());
    let r_sub = graph.compute_invalidation(
        &tree,
        &HasMutation::ClassAdded(ElementId::new(6), "note".to_string()),
    );
    assert_eq!(
        r_sub.invalidated_anchors,
        vec![ElementId::new(3), ElementId::new(2)]
    );
    assert!(graph.evaluate_has(&tree, ElementId::new(2), "~ .note"));
}

#[test]
fn test_has_invalidation_pseudo_class_attribute_id_and_subtree_restyle() {
    let mut graph = HasInvalidationGraph::new();
    graph.register_selector(20, ".form:has(input[required]:invalid) .submit-btn");
    assert!(graph.entries()[0].requires_subtree_restyle);

    let mut tree = HasDomTree::new();
    let mut form = HasDomNode::new(ElementId::new(1), "form");
    form.classes.insert("form".to_string());
    tree.set_root(form);

    let mut input = HasDomNode::new(ElementId::new(2), "input");
    input.attributes.insert("required".to_string(), String::new());
    tree.append_child(ElementId::new(1), input);
    graph.index_tree_hints(&mut tree);

    tree.get_mut(ElementId::new(2))
        .unwrap()
        .pseudo_classes
        .insert("invalid".to_string());
    let res = graph.compute_invalidation(
        &tree,
        &HasMutation::PseudoClassToggled(ElementId::new(2), "invalid".to_string()),
    );
    assert_eq!(res.invalidated_anchors, vec![ElementId::new(1)]);
    assert_eq!(res.subtree_restyle_roots, vec![ElementId::new(1)]);
    assert!(graph.evaluate_has(&tree, ElementId::new(1), "input[required]:invalid"));

    // Removing node 2 also triggers invalidation on former parent (form #1).
    let (former_parent, former_prev) = tree.remove_node(ElementId::new(2)).unwrap();
    let res_rem = graph.compute_invalidation(
        &tree,
        &HasMutation::NodeRemoved {
            node: ElementId::new(2),
            former_parent,
            former_prev_sibling: former_prev,
        },
    );
    assert_eq!(res_rem.invalidated_anchors, vec![ElementId::new(1)]);
    assert!(!graph.evaluate_has(&tree, ElementId::new(1), "input[required]:invalid"));
}

// ============================================================================
// 5. Brutal 5,000-Node Stress Tests
// ============================================================================

#[test]
fn test_stress_5000_node_has_invalidation_with_hints_pruning() {
    let mut graph = HasInvalidationGraph::new();
    for i in 0..20 {
        graph.register_selector(i, &format!(".section-hot:has(.flag-{i})"));
    }

    let mut tree = HasDomTree::new();
    tree.set_root(HasDomNode::new(ElementId::new(0), "body"));

    // Build 100 sections x 50 children = 5,000+ nodes.
    // Only section 0 has `.section-hot`; sections 1..100 are cold `.section-cold`.
    let mut next_id = 1u64;
    let mut hot_leaf = ElementId::new(0);
    let mut cold_leaf = ElementId::new(0);

    for sec in 0..100u64 {
        let sec_id = ElementId::new(next_id);
        next_id += 1;
        let mut sec_node = HasDomNode::new(sec_id, "section");
        if sec == 0 {
            sec_node.classes.insert("section-hot".to_string());
        } else {
            sec_node.classes.insert("section-cold".to_string());
        }
        tree.append_child(ElementId::new(0), sec_node);

        for k in 0..49u64 {
            let child_id = ElementId::new(next_id);
            next_id += 1;
            tree.append_child(sec_id, HasDomNode::new(child_id, "div"));
            if sec == 0 && k == 48 {
                hot_leaf = child_id;
            }
            if sec == 99 && k == 48 {
                cold_leaf = child_id;
            }
        }
    }
    assert!(tree.len() >= 5_000);

    graph.index_tree_hints(&mut tree);

    // Mutate hot leaf -> invalidates ONLY section 0 (ElementId(1)), visits just 2 ancestors.
    tree.get_mut(hot_leaf)
        .unwrap()
        .classes
        .insert("flag-7".to_string());
    let hot_res = graph.compute_invalidation(
        &tree,
        &HasMutation::ClassAdded(hot_leaf, "flag-7".to_string()),
    );
    assert_eq!(hot_res.invalidated_anchors, vec![ElementId::new(1)]);
    assert!(hot_res.stats.nodes_visited <= 4);

    // Mutate cold leaf -> O(1) pruned via `HasNodeHints` (0 nodes visited, 0 anchors invalidated)!
    let cold_res = graph.compute_invalidation(
        &tree,
        &HasMutation::ClassAdded(cold_leaf, "flag-7".to_string()),
    );
    assert!(cold_res.invalidated_anchors.is_empty());
    assert_eq!(cold_res.stats.nodes_visited, 0);
    assert_eq!(cold_res.stats.hints_pruned, 1);
}

#[test]
fn test_stress_5000_node_container_query_invalidation_and_unit_resolution() {
    let parser = ContainerQueryParser::new();
    let eval = ContainerQueryEvaluator::new();
    let resolver = ContainerUnitResolver::new();

    let mut ctx = ContainerContext::new(ViewportMetrics::new(1920.0, 1080.0));
    let mut root = ContainerElementState::new(ElementId::new(0), None);
    root.container_type = ContainerType::Size;
    root.container_names = vec!["page".to_string()];
    root.content_box = LayoutRect::from_size(1600.0, 900.0);
    ctx.upsert_element(root);

    // 50 container panels x 100 children = 5,051 nodes
    let mut next_id = 1u64;
    let mut panel_ids = Vec::with_capacity(50);
    let mut panel0_leaves = Vec::with_capacity(100);

    for p in 0..50usize {
        let pid = ElementId::new(next_id);
        next_id += 1;
        panel_ids.push(pid);
        let mut panel = ContainerElementState::new(pid, Some(ElementId::new(0)));
        panel.container_type = ContainerType::InlineSize;
        panel.container_names = vec!["panel".to_string()];
        panel.content_box = LayoutRect::from_size(320.0, 200.0);
        panel
            .custom_properties
            .insert("--mode".to_string(), "compact".to_string());
        ctx.upsert_element(panel);

        for _ in 0..100 {
            let cid = ElementId::new(next_id);
            next_id += 1;
            ctx.upsert_element(ContainerElementState::new(cid, Some(pid)));
            if p == 0 {
                panel0_leaves.push(cid);
            }
        }
    }
    assert!(ctx.len() >= 5_000);

    // Resize panel 0 from 320px to 720px -> invalidates exactly its 100 children!
    let invalidated = ctx.update_container_size(panel_ids[0], LayoutRect::from_size(720.0, 200.0));
    assert_eq!(invalidated.len(), 100);

    let q = parser
        .parse("panel (500px <= inline-size < 900px) and style(--mode: compact)")
        .unwrap();
    for &leaf in &panel0_leaves {
        assert!(eval.evaluate(&ctx, leaf, &q));
        // `10cqi` resolves from panel 0 (720 -> 72px); `10cqb` resolves from page (900 -> 90px)
        assert!(approx_eq(
            resolver.resolve_length(&ctx, leaf, CssLength::new(10.0, CssLengthUnit::Cqi), 0.0),
            72.0,
            1e-6
        ));
        assert!(approx_eq(
            resolver.resolve_length(&ctx, leaf, CssLength::new(10.0, CssLengthUnit::Cqb), 0.0),
            90.0,
            1e-6
        ));
    }
}

#[test]
fn test_stress_500_scroll_driven_animations_incremental_scroll() {
    let mut engine = ScrollDrivenAnimationEngine::new(ViewportMetrics::new(1200.0, 600.0));
    let mut scroller_ids = Vec::new();
    let mut anim_id = 1u64;

    // 5 independent scrollers, 100 animations each = 500 animations
    for s in 0..5u64 {
        let sc_id = ElementId::new(100 + s);
        scroller_ids.push(sc_id);
        engine.upsert_scroller(ScrollerMetrics::new(sc_id, 1200.0, 6000.0, 1200.0, 600.0));

        for i in 0..100u64 {
            let elem_id = ElementId::new(10_000 + s * 1_000 + i);
            engine.set_parent(elem_id, sc_id);
            engine.upsert_subject(ViewSubjectMetrics::new(
                elem_id,
                sc_id,
                LayoutRect::new(0.0, 600.0 + (i as f64) * 50.0, 300.0, 120.0),
            ));
            let source = if i % 2 == 0 {
                AnimationTimelineSource::View(ViewTimeline::anonymous(
                    nirvana_style::ScrollAxis::Block,
                    ViewTimelineInset::ZERO,
                ))
            } else {
                AnimationTimelineSource::Scroll(ScrollTimeline::anonymous(
                    ScrollerRef::Nearest,
                    nirvana_style::ScrollAxis::Y,
                ))
            };
            engine.add_animation(ScrollDrivenAnimation {
                id: anim_id,
                target_element: elem_id,
                timeline: source,
                range: AnimationRange::new(
                    AnimationRangeOffset::percent(0.0),
                    AnimationRangeOffset::percent(100.0),
                ),
                fill_mode: ScrollFillMode::Both,
                direction: ScrollAnimDirection::Normal,
                iterations: 1.0,
                keyframes: vec![
                    ScrollKeyframe::new(0.0).with_property("opacity", AnimatableValue::Opacity(0.0)),
                    ScrollKeyframe::new(1.0).with_property("opacity", AnimatableValue::Opacity(1.0)),
                ],
            });
            anim_id += 1;
        }
    }

    // Scroll only scroller 2 through 20 steps; verify incremental evaluation touches only its 100 animations.
    let target_sc = scroller_ids[2];
    let mut prev_scroll_prog = -1.0f64;
    for step in 0..=20 {
        let offset = (step as f64) * 250.0;
        engine.set_scroll_offset(target_sc, 0.0, offset);
        let batch = engine.evaluate_for_scroller(target_sc);
        assert_eq!(batch.len(), 100);
        for item in &batch {
            let ep = item.progress.effect_progress.expect("Both fill always yields progress");
            assert!(ep.is_finite() && (0.0..=1.0).contains(&ep));
        }
        // Check monotonicity of a scroll() animation in this batch
        let scroll_item = &batch[1];
        let p = scroll_item.progress.effect_progress.unwrap();
        assert!(p >= prev_scroll_prog - 1e-9);
        prev_scroll_prog = p;
    }
}
