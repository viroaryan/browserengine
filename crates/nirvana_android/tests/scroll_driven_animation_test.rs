//! Scroll-driven animations end to end: an animation attached to a scroll or view
//! timeline is styled from the page's (or a box's) scroll position, measured after
//! layout, and restyled whenever the page or the box scrolls.

use nirvana_engine::engine::NirvanaEngine;

const KEYFRAMES: &str = "@keyframes fade { from { opacity: 0 } to { opacity: 1 } }
    @keyframes slide { from { transform: translateX(0px) } to { transform: translateX(100px) } }";

fn load(body: &str, css: &str, w: u32, h: u32) -> NirvanaEngine {
    let html = format!(
        r#"<html><head><style>html, body {{ margin: 0; }} {KEYFRAMES} {css}</style></head><body>{body}</body></html>"#
    );
    let mut engine = NirvanaEngine::new(w, h);
    engine.load_html(&html, None);
    engine.render();
    engine
}

fn node(engine: &NirvanaEngine, id: &str) -> nirvana_dom::NodeId {
    let dom = engine.dom().expect("dom");
    dom.nodes().into_iter().find(|&n| dom.get_attribute(n, "id") == Some(id)).expect("element")
}

fn js(engine: &mut NirvanaEngine, expr: &str) -> String {
    engine.evaluate_js(expr).expect("script runs")
}

fn opacity(engine: &mut NirvanaEngine, id: &str) -> f32 {
    js(engine, &format!("getComputedStyle(document.getElementById('{id}')).opacity")).parse().expect("number")
}

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.02
}

/// A page 2600px tall in a 400px viewport: 2200px of scroll range.
const TALL: &str = r#"<div id="t" style="height:100px"></div><div style="height:2500px"></div>"#;

#[test]
fn the_page_scroll_drives_a_root_scroll_timeline() {
    let mut e = load(TALL, "#t { animation: fade linear; animation-timeline: scroll(root); }", 400, 400);
    assert!(close(opacity(&mut e, "t"), 0.0), "at the top: {}", opacity(&mut e, "t"));
    e.scroll_to(0.0, 1100.0);
    assert!(close(opacity(&mut e, "t"), 0.5), "halfway: {}", opacity(&mut e, "t"));
    e.scroll_to(0.0, 2200.0);
    assert!(close(opacity(&mut e, "t"), 1.0), "at the bottom: {}", opacity(&mut e, "t"));
    e.scroll_to(0.0, 550.0);
    assert!(close(opacity(&mut e, "t"), 0.25), "back up: {}", opacity(&mut e, "t"));
}

#[test]
fn nearest_falls_back_to_the_page_without_a_scroll_box() {
    let mut e = load(TALL, "#t { animation: fade linear; animation-timeline: scroll(); }", 400, 400);
    e.scroll_to(0.0, 1100.0);
    assert!(close(opacity(&mut e, "t"), 0.5), "{}", opacity(&mut e, "t"));
}

#[test]
fn a_scroll_box_drives_the_animations_inside_it() {
    let mut e = load(
        r#"<div id="box" style="height:200px; overflow-y:scroll"><div id="t" style="height:50px"></div><div style="height:1150px"></div></div>"#,
        "#t { animation: fade linear; animation-timeline: scroll(); }",
        400,
        400,
    );
    let b = node(&e, "box");
    assert!(close(opacity(&mut e, "t"), 0.0));
    assert!(e.scroll_element_to(b, 0.0, 500.0));
    assert!(close(opacity(&mut e, "t"), 0.5), "box at 500 of 1000: {}", opacity(&mut e, "t"));
    e.scroll_to(0.0, 100.0);
    assert!(close(opacity(&mut e, "t"), 0.5), "the page scroll does not move it");
}

#[test]
fn a_named_scroll_timeline_reaches_elements_outside_the_box_through_timeline_scope() {
    let mut e = load(
        r#"<div id="wrap"><div id="box" style="height:200px; overflow:auto"><div style="height:1200px"></div></div><div id="t"></div></div>"#,
        "#wrap { timeline-scope: --list } #box { scroll-timeline: --list block }
         #t { height: 10px; animation: fade linear; animation-timeline: --list; }",
        400,
        400,
    );
    let b = node(&e, "box");
    assert!(close(opacity(&mut e, "t"), 0.0));
    e.scroll_element_to(b, 0.0, 750.0);
    assert!(close(opacity(&mut e, "t"), 0.75), "{}", opacity(&mut e, "t"));
}

#[test]
fn a_name_without_scope_is_not_visible_to_a_sibling() {
    let mut e = load(
        r#"<div id="box" style="height:200px; overflow:auto"><div style="height:1200px"></div></div><div id="t"></div>"#,
        "#box { scroll-timeline: --list } #t { height: 10px; animation: fade linear; animation-timeline: --list; }",
        400,
        400,
    );
    e.scroll_element_to(node(&e, "box"), 0.0, 500.0);
    assert!(close(opacity(&mut e, "t"), 1.0), "an inactive timeline has no effect: {}", opacity(&mut e, "t"));
}

#[test]
fn a_view_timeline_tracks_the_element_crossing_the_viewport() {
    // Subject at y=1000, 100px tall, in a 400px viewport: it enters at scrollY 600 and
    // has left at scrollY 1100 (cover).
    let mut e = load(
        r#"<div style="height:1000px"></div><div id="t" style="height:100px"></div><div style="height:2000px"></div>"#,
        "#t { animation: fade linear both; animation-timeline: view(); }",
        400,
        400,
    );
    assert!(close(opacity(&mut e, "t"), 0.0), "before it enters: {}", opacity(&mut e, "t"));
    e.scroll_to(0.0, 850.0);
    assert!(close(opacity(&mut e, "t"), 0.5), "halfway through: {}", opacity(&mut e, "t"));
    e.scroll_to(0.0, 1100.0);
    assert!(close(opacity(&mut e, "t"), 1.0), "leaving: {}", opacity(&mut e, "t"));
}

#[test]
fn animation_range_entry_runs_while_the_element_comes_in() {
    let mut e = load(
        r#"<div style="height:1000px"></div><div id="t" style="height:100px"></div><div style="height:2000px"></div>"#,
        "#t { animation: fade linear both; animation-timeline: view(); animation-range: entry; }",
        400,
        400,
    );
    e.scroll_to(0.0, 650.0);
    assert!(close(opacity(&mut e, "t"), 0.5), "half in: {}", opacity(&mut e, "t"));
    e.scroll_to(0.0, 800.0);
    assert!(close(opacity(&mut e, "t"), 1.0), "fully in: {}", opacity(&mut e, "t"));
}

#[test]
fn a_named_view_timeline_drives_a_descendant() {
    let mut e = load(
        r#"<div style="height:1000px"></div><section id="card" style="height:100px"><p id="t" style="margin:0">x</p></section><div style="height:2000px"></div>"#,
        "#card { view-timeline: --card } #t { animation: fade linear both; animation-timeline: --card; }",
        400,
        400,
    );
    e.scroll_to(0.0, 850.0);
    assert!(close(opacity(&mut e, "t"), 0.5), "{}", opacity(&mut e, "t"));
}

#[test]
fn transforms_follow_the_scroll() {
    let mut e = load(TALL, "#t { width: 50px; animation: slide linear; animation-timeline: scroll(root); }", 400, 400);
    e.scroll_to(0.0, 1100.0);
    let tf = js(&mut e, "getComputedStyle(document.getElementById('t')).transform");
    assert_eq!(tf, "matrix(1, 0, 0, 1, 50, 0)", "translateX(50px) halfway");
    e.scroll_to(0.0, 2200.0);
    let tf = js(&mut e, "getComputedStyle(document.getElementById('t')).transform");
    assert_eq!(tf, "matrix(1, 0, 0, 1, 100, 0)");
}

#[test]
fn a_time_based_animation_still_runs_on_the_document_timeline() {
    let mut e = load(TALL, "#t { animation: fade 1s linear paused; }", 400, 400);
    e.scroll_to(0.0, 1100.0);
    assert!(close(opacity(&mut e, "t"), 0.0), "{}", opacity(&mut e, "t"));
}

#[test]
fn computed_style_serializes_the_new_properties() {
    let mut e = load(
        r#"<div id="t"></div>"#,
        "#t { animation: fade linear; animation-timeline: view(x 10px 20%); animation-range: entry 10% exit; scroll-timeline: --a inline; timeline-scope: all; }",
        400,
        400,
    );
    let get = |e: &mut NirvanaEngine, p: &str| js(e, &format!("getComputedStyle(document.getElementById('t')).getPropertyValue('{p}')"));
    assert_eq!(get(&mut e, "animation-timeline"), "view(x 10px 20%)");
    assert_eq!(get(&mut e, "animation-range-start"), "entry 10%");
    assert_eq!(get(&mut e, "animation-range-end"), "exit");
    assert_eq!(get(&mut e, "scroll-timeline-name"), "--a");
    assert_eq!(get(&mut e, "scroll-timeline-axis"), "inline");
    assert_eq!(get(&mut e, "timeline-scope"), "all");
    assert_eq!(get(&mut e, "view-timeline-name"), "none");
}

#[test]
fn removing_the_timeline_returns_to_the_static_style() {
    let mut e = load(TALL, "#t { animation: fade linear; animation-timeline: scroll(root); } #t.off { animation: none }", 400, 400);
    e.scroll_to(0.0, 550.0);
    assert!(close(opacity(&mut e, "t"), 0.25));
    js(&mut e, "document.getElementById('t').className = 'off'; ''");
    e.render();
    assert!(close(opacity(&mut e, "t"), 1.0), "{}", opacity(&mut e, "t"));
    assert!(!e.has_scroll_timelines(), "nothing follows the scroll any more");
}
