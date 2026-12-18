//! The script side of scroll-driven animations: CSS Typed OM numeric values,
//! `ScrollTimeline` / `ViewTimeline`, and `element.animate()` on those timelines, all
//! run through the engine so a scroll restyles what the script attached.

use nirvana_engine::engine::NirvanaEngine;

fn load(body: &str, css: &str, w: u32, h: u32) -> NirvanaEngine {
    let html = format!(r#"<html><head><style>html, body {{ margin: 0; }} {css}</style></head><body>{body}</body></html>"#);
    let mut engine = NirvanaEngine::new(w, h);
    engine.load_html(&html, None);
    engine.render();
    engine
}

fn js(engine: &mut NirvanaEngine, expr: &str) -> String {
    match engine.evaluate_js(expr) {
        Ok(v) => v,
        Err(e) => panic!("script `{expr}` failed: {e}"),
    }
}

fn num(engine: &mut NirvanaEngine, expr: &str) -> f64 {
    let v = js(engine, expr);
    v.parse().unwrap_or_else(|_| panic!("`{expr}` gave {v:?}, not a number"))
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 0.6
}

/// A page 2600px tall in a 400px viewport: 2200px of scroll range.
const TALL: &str = r#"<div id="t" style="height:100px"></div><div style="height:2500px"></div>"#;

// ---- CSS Typed OM ---------------------------------------------------------------------

#[test]
fn unit_values_add_convert_and_serialize() {
    let mut e = load("", "", 200, 200);
    assert_eq!(js(&mut e, "CSS.px(10).add(CSS.px(5)).toString()"), "15px");
    assert_eq!(js(&mut e, "CSS.percent(50).toString()"), "50%");
    assert_eq!(js(&mut e, "CSS.percent(50).unit"), "percent");
    assert_eq!(js(&mut e, "CSS.number(3).toString()"), "3");
    assert!(close(num(&mut e, "CSS.in(1).to('px').value"), 96.0));
    assert!(close(num(&mut e, "CSS.s(2).to('ms').value"), 2000.0));
    assert_eq!(js(&mut e, "String(CSS.px(1).equals(CSS.px(1), CSS.px(1)))"), "true");
    assert_eq!(js(&mut e, "String(CSS.px(1).equals(CSS.px(2)))"), "false");
}

#[test]
fn mixed_units_make_calc_sums() {
    let mut e = load("", "", 200, 200);
    assert_eq!(js(&mut e, "CSS.px(10).add(CSS.percent(5)).toString()"), "calc(10px + 5%)");
    // Subtraction adds the negated value, as the spec's sub() does.
    assert_eq!(js(&mut e, "CSS.px(10).sub(CSS.em(2)).toString()"), "calc(10px + -2em)");
    assert_eq!(js(&mut e, "CSS.px(10).sub(CSS.px(4)).toString()"), "6px");
    assert_eq!(js(&mut e, "CSS.px(10).add(CSS.percent(5)).constructor.name"), "CSSMathSum");
    assert_eq!(js(&mut e, "CSS.px(10).mul(2).toString()"), "20px");
    assert_eq!(js(&mut e, "String(CSS.px(10).add(CSS.percent(5)).values.length)"), "2");
}

#[test]
fn incompatible_types_throw() {
    let mut e = load("", "", 200, 200);
    assert_eq!(
        js(&mut e, "(function(){ try { CSS.px(1).add(CSS.s(1)); return 'no'; } catch (x) { return x.name; } })()"),
        "TypeError"
    );
    assert_eq!(
        js(&mut e, "(function(){ try { CSS.px(1).to('s'); return 'no'; } catch (x) { return x.name; } })()"),
        "TypeError"
    );
}

#[test]
fn numeric_values_parse_from_text() {
    let mut e = load("", "", 200, 200);
    assert_eq!(js(&mut e, "CSSNumericValue.parse('42px').toString()"), "42px");
    assert_eq!(js(&mut e, "CSSNumericValue.parse('calc(10px + 5%)').toString()"), "calc(10px + 5%)");
    assert_eq!(js(&mut e, "CSSNumericValue.parse('12.5%').unit"), "percent");
    assert_eq!(
        js(&mut e, "(function(){ try { CSSNumericValue.parse('bogus'); return 'no'; } catch (x) { return x.name; } })()"),
        "SyntaxError"
    );
}

// ---- ScrollTimeline / ViewTimeline -----------------------------------------------------

#[test]
fn a_scroll_timeline_reads_the_page_scroll_as_a_percentage() {
    let mut e = load(TALL, "", 400, 400);
    js(&mut e, "window.__tl = new ScrollTimeline({ source: document.documentElement })");
    assert!(close(num(&mut e, "__tl.currentTime.value"), 0.0));
    e.scroll_to(0.0, 1100.0);
    assert!(close(num(&mut e, "__tl.currentTime.value"), 50.0), "{}", js(&mut e, "String(__tl.currentTime)"));
    assert_eq!(js(&mut e, "__tl.currentTime.unit"), "percent");
    assert_eq!(js(&mut e, "__tl.duration.toString()"), "100%");
    assert_eq!(js(&mut e, "__tl.axis"), "block");
    assert_eq!(js(&mut e, "String(__tl instanceof AnimationTimeline)"), "true");
}

#[test]
fn scroll_timeline_options_are_validated() {
    let mut e = load(TALL, "", 400, 400);
    assert_eq!(
        js(&mut e, "(function(){ try { new ScrollTimeline({ axis: 'diagonal' }); return 'no'; } catch (x) { return x.name; } })()"),
        "TypeError"
    );
    assert_eq!(js(&mut e, "String(new ScrollTimeline({ source: null }).currentTime)"), "null");
    assert_eq!(js(&mut e, "new ScrollTimeline({ axis: 'x' }).axis"), "x");
}

#[test]
fn a_box_without_overflow_is_an_inactive_source() {
    let mut e = load(r#"<div id="plain" style="height:50px"></div>"#, "", 400, 400);
    assert_eq!(js(&mut e, "String(new ScrollTimeline({ source: document.getElementById('plain') }).currentTime)"), "null");
}

#[test]
fn element_animate_follows_the_page_scroll() {
    let mut e = load(TALL, "", 400, 400);
    js(
        &mut e,
        "window.__a = document.getElementById('t').animate({ opacity: [0, 1] }, { timeline: new ScrollTimeline({ source: document.documentElement }) })",
    );
    e.render();
    assert!(close(num(&mut e, "Number(getComputedStyle(document.getElementById('t')).opacity) * 100"), 0.0));
    e.scroll_to(0.0, 1100.0);
    let o = num(&mut e, "Number(getComputedStyle(document.getElementById('t')).opacity) * 100");
    assert!(close(o, 50.0), "halfway: {o}");
    e.scroll_to(0.0, 2200.0);
    let o = num(&mut e, "Number(getComputedStyle(document.getElementById('t')).opacity) * 100");
    assert!(close(o, 100.0), "at the end: {o}");
}

#[test]
fn a_scroll_driven_animation_reports_percent_times() {
    let mut e = load(TALL, "", 400, 400);
    js(
        &mut e,
        "window.__a = document.getElementById('t').animate({ opacity: [0, 1] }, { timeline: new ScrollTimeline({ source: document.documentElement }) })",
    );
    e.scroll_to(0.0, 550.0);
    assert_eq!(js(&mut e, "__a.currentTime.unit"), "percent");
    assert!(close(num(&mut e, "__a.currentTime.value"), 25.0), "{}", js(&mut e, "String(__a.currentTime)"));
    assert!(close(num(&mut e, "__a.startTime.value"), 0.0));
    assert!(close(num(&mut e, "__a.effect.getComputedTiming().progress * 100"), 25.0));
    assert_eq!(js(&mut e, "__a.effect.getComputedTiming().duration.toString()"), "100%");
    assert_eq!(js(&mut e, "__a.effect.getTiming().duration"), "auto");
}

#[test]
fn ranges_narrow_the_attachment() {
    let mut e = load(TALL, "", 400, 400);
    js(
        &mut e,
        "window.__a = document.getElementById('t').animate({ opacity: [0, 1] }, { timeline: new ScrollTimeline({ source: document.documentElement }), rangeStart: '0%', rangeEnd: '50%', fill: 'both' })",
    );
    e.scroll_to(0.0, 550.0);
    let o = num(&mut e, "Number(getComputedStyle(document.getElementById('t')).opacity) * 100");
    assert!(close(o, 50.0), "a quarter down is half the range: {o}");
    assert_eq!(js(&mut e, "__a.rangeEnd"), "50%");
    assert_eq!(
        js(&mut e, "(function(){ try { __a.rangeStart = 'sideways 10%'; return 'no'; } catch (x) { return x.name; } })()"),
        "TypeError"
    );
    // The view-timeline names are accepted (they are inert on a scroll timeline).
    js(&mut e, "__a.rangeStart = { rangeName: 'entry', offset: CSS.percent(10) }");
    assert_eq!(js(&mut e, "String(__a.rangeStart.rangeName)"), "entry");
}

#[test]
fn moving_an_animation_onto_a_scroll_timeline() {
    let mut e = load(TALL, "", 400, 400);
    js(&mut e, "window.__a = document.getElementById('t').animate({ opacity: [0, 1] }, { duration: 100000 }); __a.pause(); __a.currentTime = 0");
    e.render();
    e.scroll_to(0.0, 1100.0);
    let before = num(&mut e, "Number(getComputedStyle(document.getElementById('t')).opacity) * 100");
    assert!(close(before, 0.0), "time-based and paused at 0: {before}");
    js(&mut e, "__a.timeline = new ScrollTimeline({ source: document.documentElement }); __a.play()");
    e.render();
    let after = num(&mut e, "Number(getComputedStyle(document.getElementById('t')).opacity) * 100");
    assert!(close(after, 50.0), "now follows the scroll: {after}");
}

#[test]
fn a_scroll_box_source_drives_its_content() {
    let body = r#"<div id="box" style="height:200px; overflow:auto"><div id="c" style="height:1200px"></div></div>"#;
    let mut e = load(body, "", 400, 400);
    js(
        &mut e,
        "window.__tl = new ScrollTimeline({ source: document.getElementById('box') }); document.getElementById('c').animate({ opacity: [0, 1] }, { timeline: __tl })",
    );
    e.render();
    let id = {
        let dom = e.dom().expect("dom");
        dom.nodes().into_iter().find(|&n| dom.get_attribute(n, "id") == Some("box")).expect("box")
    };
    assert!(e.scroll_element_to(id, 0.0, 500.0));
    e.render();
    assert!(close(num(&mut e, "__tl.currentTime.value"), 50.0), "{}", js(&mut e, "String(__tl.currentTime)"));
    let o = num(&mut e, "Number(getComputedStyle(document.getElementById('c')).opacity) * 100");
    assert!(close(o, 50.0), "{o}");
}

#[test]
fn a_view_timeline_tracks_its_subject_crossing_the_viewport() {
    // The subject's top is at 1000px; cover runs from scroll 600 (its top enters the
    // 400px viewport) to 1100 (its bottom leaves): 500px.
    let body = r#"<div style="height:1000px"></div><div id="s" style="height:100px"></div><div style="height:1500px"></div>"#;
    let mut e = load(body, "", 400, 400);
    js(
        &mut e,
        "window.__vt = new ViewTimeline({ subject: document.getElementById('s') }); window.__a = document.getElementById('s').animate({ opacity: [0, 1] }, { timeline: __vt })",
    );
    e.scroll_to(0.0, 850.0);
    assert!(close(num(&mut e, "__vt.currentTime.value"), 50.0), "{}", js(&mut e, "String(__vt.currentTime)"));
    assert!(close(num(&mut e, "__vt.startOffset.value"), 600.0), "{}", js(&mut e, "String(__vt.startOffset)"));
    assert!(close(num(&mut e, "__vt.endOffset.value"), 1100.0));
    let o = num(&mut e, "Number(getComputedStyle(document.getElementById('s')).opacity) * 100");
    assert!(close(o, 50.0), "{o}");
    assert_eq!(js(&mut e, "String(__vt.subject.id)"), "s");
    assert_eq!(js(&mut e, "String(__vt.source === document.documentElement)"), "true");
}

#[test]
fn view_timeline_insets_are_validated() {
    let mut e = load(r#"<div id="s"></div>"#, "", 400, 400);
    assert_eq!(
        js(&mut e, "(function(){ try { new ViewTimeline({ subject: document.getElementById('s'), inset: 'bogus' }); return 'no'; } catch (x) { return x.name; } })()"),
        "TypeError"
    );
    assert_eq!(
        js(&mut e, "(function(){ try { new ViewTimeline({ subject: document.body.firstChild.nodeType === 1 ? 5 : 5 }); return 'no'; } catch (x) { return x.name; } })()"),
        "TypeError"
    );
}
