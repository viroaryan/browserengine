//! Scroll-driven animations (Scroll-driven Animations 1, CSS Animations 2) through the
//! style pass: `animation-timeline`, `animation-range`, `animation-duration: auto`, the
//! timeline declarations and the snapshot a pass reads and fills with requests.

use nirvana_css::parse_css;
use nirvana_dom::DomTree;
use nirvana_dom::node::NodeId;
use nirvana_style::animation::Timeline;
use nirvana_style::compute::compute_styles_scrolled;
use nirvana_style::container_scroll_anim::{LayoutRect, ScrollAxis, ScrollerRef, ViewTimelineInset};
use nirvana_style::scroll_timeline::{
    computed_css, element_scroller, view_subject, RangeEdge, TimelineRef, TimelineSnapshot, TimelineSource,
};
use nirvana_style::values::ComputedValues;
use std::sync::Arc;

const KEYFRAMES: &str = "@keyframes fade { from { opacity: 0 } to { opacity: 1 } }";

fn page() -> (DomTree, NodeId, NodeId) {
    let mut dom = DomTree::new();
    let root = dom.root_id();
    let html = dom.create_element("html");
    dom.append_child(root, html).unwrap();
    let body = dom.create_element("body");
    dom.append_child(html, body).unwrap();
    let scroller = dom.create_element("div");
    dom.set_attribute(scroller, "id", "s").unwrap();
    dom.append_child(body, scroller).unwrap();
    let target = dom.create_element("div");
    dom.set_attribute(target, "id", "t").unwrap();
    dom.append_child(scroller, target).unwrap();
    (dom, scroller, target)
}

fn style(dom: &DomTree, css: &str, snapshot: Option<Arc<TimelineSnapshot>>, node: NodeId) -> ComputedValues {
    let sheet = parse_css(&format!("{KEYFRAMES}\n{css}"));
    let timeline = Timeline::new();
    let tree = compute_styles_scrolled(dom, &[&sheet], 800.0, 600.0, Some(&timeline), 0.0, None, snapshot);
    tree.get_style(node).expect("styled").clone()
}

fn nearest() -> TimelineRef {
    TimelineRef::Scroll { scroller: ScrollerRef::Nearest, axis: ScrollAxis::Block }
}

/// A scroller 200px tall over 1200px of content (1000px of scroll range) at `top`.
fn scroll_source(top: f64) -> TimelineSource {
    TimelineSource::Scroll { scroller: element_scroller(1, (0.0, top), (800.0, 1200.0), (800.0, 200.0)), axis: ScrollAxis::Block }
}

fn snapshot_with(target: NodeId, timeline: &TimelineRef, source: TimelineSource) -> Arc<TimelineSnapshot> {
    let mut snap = TimelineSnapshot::new(800.0, 600.0, 16.0);
    snap.insert((target.raw(), 0), timeline, source);
    Arc::new(snap)
}

const SCROLL_CSS: &str = "#t { animation: fade linear; animation-timeline: scroll(); }";

#[test]
fn scroll_position_drives_the_animation() {
    let (dom, _, t) = page();
    for (top, want) in [(0.0, 0.0), (250.0, 0.25), (500.0, 0.5), (1000.0, 1.0)] {
        let cv = style(&dom, SCROLL_CSS, Some(snapshot_with(t, &nearest(), scroll_source(top))), t);
        assert!((cv.opacity - want).abs() < 1e-3, "scrollTop {top}: opacity {}", cv.opacity);
    }
}

#[test]
fn an_unmeasured_timeline_is_inactive_and_asks_to_be_measured() {
    let (dom, _, t) = page();
    let snap = Arc::new(TimelineSnapshot::new(800.0, 600.0, 16.0));
    let cv = style(&dom, SCROLL_CSS, Some(snap.clone()), t);
    assert_eq!(cv.opacity, 1.0, "no effect while the timeline is not measured");
    let requests = snap.take_requests();
    assert_eq!(requests, vec![((t.raw(), 0), nearest())]);
    // Without any snapshot the animation is inactive too.
    let cv = style(&dom, SCROLL_CSS, None, t);
    assert_eq!(cv.opacity, 1.0);
}

#[test]
fn an_inactive_source_has_no_effect() {
    let (dom, _, t) = page();
    let cv = style(&dom, SCROLL_CSS, Some(snapshot_with(t, &nearest(), TimelineSource::Inactive)), t);
    assert_eq!(cv.opacity, 1.0);
}

#[test]
fn a_document_timeline_animation_is_unaffected() {
    let (dom, _, t) = page();
    let cv = style(&dom, "#t { animation: fade 1s linear; }", Some(snapshot_with(t, &nearest(), scroll_source(500.0))), t);
    assert!(cv.opacity.abs() < 1e-3, "time-based animation samples at its start: {}", cv.opacity);
}

#[test]
fn animation_range_narrows_the_attachment() {
    let (dom, _, t) = page();
    let css = "#t { animation: fade linear both; animation-timeline: scroll(); animation-range: 20% 60%; }";
    for (top, want) in [(0.0, 0.0), (200.0, 0.0), (400.0, 0.5), (600.0, 1.0), (900.0, 1.0)] {
        let cv = style(&dom, css, Some(snapshot_with(t, &nearest(), scroll_source(top))), t);
        assert!((cv.opacity - want).abs() < 1e-3, "scrollTop {top}: opacity {}", cv.opacity);
    }
    // Without fill, outside the range there is no effect.
    let css = "#t { animation: fade linear; animation-timeline: scroll(); animation-range: 20% 60%; }";
    let cv = style(&dom, css, Some(snapshot_with(t, &nearest(), scroll_source(100.0))), t);
    assert_eq!(cv.opacity, 1.0);
}

#[test]
fn time_based_duration_and_delay_become_proportions() {
    let (dom, _, t) = page();
    // 1s delay + 3s duration: the first quarter of the range is the delay.
    let css = "#t { animation: fade 3s linear 1s both; animation-timeline: scroll(); }";
    for (top, want) in [(0.0, 0.0), (250.0, 0.0), (625.0, 0.5), (1000.0, 1.0)] {
        let cv = style(&dom, css, Some(snapshot_with(t, &nearest(), scroll_source(top))), t);
        assert!((cv.opacity - want).abs() < 1e-3, "scrollTop {top}: opacity {}", cv.opacity);
    }
}

#[test]
fn the_end_of_the_scroll_range_shows_the_last_keyframe_without_fill() {
    let (dom, _, t) = page();
    let cv = style(&dom, SCROLL_CSS, Some(snapshot_with(t, &nearest(), scroll_source(1000.0))), t);
    assert!((cv.opacity - 1.0).abs() < 1e-6);
}

#[test]
fn iterations_and_direction_apply_within_the_range() {
    let (dom, _, t) = page();
    let css = "#t { animation: fade linear 2 alternate; animation-timeline: scroll(); }";
    for (top, want) in [(250.0, 0.5), (500.0, 1.0), (750.0, 0.5)] {
        let cv = style(&dom, css, Some(snapshot_with(t, &nearest(), scroll_source(top))), t);
        assert!((cv.opacity - want).abs() < 1e-3, "scrollTop {top}: opacity {}", cv.opacity);
    }
}

#[test]
fn view_timeline_follows_the_subject_through_the_scrollport() {
    let (dom, _, t) = page();
    let tl = TimelineRef::View { axis: ScrollAxis::Block, inset: ViewTimelineInset::default() };
    let css = "#t { animation: fade linear; animation-timeline: view(); }";
    // Subject 100px tall at y=500 in a 200px scrollport: cover runs from scrollTop 300
    // (subject entering at the bottom) to 600 (leaving at the top).
    let source = |top: f64| TimelineSource::View {
        scroller: element_scroller(1, (0.0, top), (800.0, 1200.0), (800.0, 200.0)),
        subject: view_subject(2, 1, LayoutRect { x: 0.0, y: 500.0, width: 800.0, height: 100.0 }),
        axis: ScrollAxis::Block,
        inset: ViewTimelineInset::default(),
    };
    for (top, want) in [(300.0, 0.0), (450.0, 0.5), (600.0, 1.0)] {
        let cv = style(&dom, css, Some(snapshot_with(t, &tl, source(top))), t);
        assert!((cv.opacity - want).abs() < 1e-3, "scrollTop {top}: opacity {}", cv.opacity);
    }
    // `entry` covers only the subject coming in: 300 → 400.
    let css = "#t { animation: fade linear both; animation-timeline: view(); animation-range: entry; }";
    for (top, want) in [(300.0, 0.0), (350.0, 0.5), (400.0, 1.0), (500.0, 1.0)] {
        let cv = style(&dom, css, Some(snapshot_with(t, &tl, source(top))), t);
        assert!((cv.opacity - want).abs() < 1e-3, "entry, scrollTop {top}: opacity {}", cv.opacity);
    }
}

#[test]
fn named_timeline_references_are_requested_by_name() {
    let (dom, s, t) = page();
    let css = "#s { scroll-timeline: --list y; } #t { animation: fade linear; animation-timeline: --list; }";
    let snap = Arc::new(TimelineSnapshot::new(800.0, 600.0, 16.0));
    let _ = style(&dom, css, Some(snap.clone()), t);
    assert_eq!(snap.take_requests(), vec![((t.raw(), 0), TimelineRef::Named("--list".into()))]);
    // The declaring element carries its declaration.
    let cv = style(&dom, css, None, s);
    assert_eq!(computed_css(&cv, "scroll-timeline-name").as_deref(), Some("--list"));
    assert_eq!(computed_css(&cv, "scroll-timeline-axis").as_deref(), Some("y"));
    let named = TimelineRef::Named("--list".into());
    let cv = style(&dom, css, Some(snapshot_with(t, &named, scroll_source(500.0))), t);
    assert!((cv.opacity - 0.5).abs() < 1e-3);
}

#[test]
fn computed_values_serialize() {
    let (dom, _, t) = page();
    // Computed lists have as many entries as `animation-name`.
    let css = "#t { animation: fade linear, fade linear; animation-timeline: scroll(root x), view(inline 10px); \
               animation-range: entry 10% exit 90%, contain; view-timeline: --card block; timeline-scope: --card; }";
    let cv = style(&dom, css, None, t);
    assert_eq!(computed_css(&cv, "animation-timeline").as_deref(), Some("scroll(root x), view(inline 10px)"));
    assert_eq!(computed_css(&cv, "animation-range-start").as_deref(), Some("entry 10%, contain"));
    assert_eq!(computed_css(&cv, "animation-range-end").as_deref(), Some("exit 90%, contain"));
    assert_eq!(computed_css(&cv, "view-timeline-name").as_deref(), Some("--card"));
    assert_eq!(computed_css(&cv, "timeline-scope").as_deref(), Some("--card"));
    // The shorthand after the longhand resets it.
    let css = "#t { animation-timeline: scroll(); animation: fade 1s; }";
    let cv = style(&dom, css, None, t);
    assert_eq!(computed_css(&cv, "animation-timeline").as_deref(), Some("auto"));
    // An invalid value is ignored.
    let css = "#t { animation: fade; animation-timeline: scroll(); animation-timeline: bogus(); }";
    let cv = style(&dom, css, None, t);
    assert_eq!(computed_css(&cv, "animation-timeline").as_deref(), Some("scroll()"));
    // `animation-duration: auto` serializes.
    let css = "#t { animation: fade auto linear; }";
    let cv = style(&dom, css, None, t);
    let spec = &cv.animation.as_ref().unwrap().specs()[0];
    assert!(spec.duration_auto);
}

#[test]
fn range_edges_parse_in_the_cascade() {
    let (dom, _, t) = page();
    let css = "#t { animation: fade; animation-timeline: view(); animation-range-start: cover 25%; animation-range-end: 300px; }";
    let cv = style(&dom, css, None, t);
    let spec = &cv.animation.as_ref().unwrap().specs()[0];
    assert_eq!(spec.range_start, RangeEdge::parse("cover 25%", false).unwrap());
    assert_eq!(spec.range_end, RangeEdge::parse("300px", true).unwrap());
    assert!(spec.timeline.is_progress_based());
}

#[test]
fn paused_animations_hold_their_position() {
    let (dom, _, t) = page();
    let sheet = parse_css(&format!("{KEYFRAMES}\n#t {{ animation: fade linear; animation-timeline: scroll(); }} .p #t {{ animation-play-state: paused; }}"));
    let timeline = Timeline::new();
    let run = |dom: &DomTree, top: f64| {
        let tree = compute_styles_scrolled(dom, &[&sheet], 800.0, 600.0, Some(&timeline), 0.0, None, Some(snapshot_with(t, &nearest(), scroll_source(top))));
        tree.get_style(t).unwrap().opacity
    };
    assert!((run(&dom, 300.0) - 0.3).abs() < 1e-3);
    let mut paused = dom.clone();
    let body = paused.parent(t).and_then(|s| paused.parent(s)).unwrap();
    paused.set_attribute(body, "class", "p").unwrap();
    assert!((run(&paused, 800.0) - 0.3).abs() < 1e-3, "paused keeps the last position");
    assert!((run(&dom, 800.0) - 0.8).abs() < 1e-3, "playing again follows the scroll");
}
