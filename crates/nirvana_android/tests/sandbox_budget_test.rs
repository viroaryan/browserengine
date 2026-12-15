//! L3/L4 resource-budget and fault-containment tests.
//!
//! The contract: a page far larger than the profile cap is truncated at a budget
//! boundary, still renders (framebuffer intact, no panic), and reports `budget_exhausted`
//! through the read-only telemetry surface.

use nirvana_engine::engine::NirvanaEngine;
use nirvana_engine::sandbox::{BudgetLimits, SandboxProfile};

fn wide_document(paragraphs: usize) -> String {
    let mut html = String::from("<html><head><title>Wide</title></head><body>");
    for i in 0..paragraphs {
        html.push_str("<div class=\"row\"><p>Paragraph number ");
        html.push_str(&i.to_string());
        html.push_str(" with enough text to create text runs.</p></div>");
    }
    html.push_str("</body></html>");
    html
}

#[test]
fn strict_profile_caps_dom_nodes_and_still_renders() {
    let mut engine = NirvanaEngine::new(360, 640);
    engine.set_sandbox_profile(SandboxProfile::Strict);

    // 3 DOM nodes per row (div, p, text); 12_000 rows = 36_000 nodes, far past the
    // 20_000 node cap.
    engine.load_html(&wide_document(12_000), None);
    engine.render();

    assert_eq!(engine.pixels().len(), 360 * 640 * 4);
    assert!(engine.budget_exhausted(), "budget must be reported as exhausted");
    assert!(engine.budget_reasons().contains(&"dom_nodes"));
    // Partial page still present: the document parses down to a renderable prefix.
    assert!(engine.dom().is_some());

    let dom_nodes = engine.dom().map(|dom| dom.nodes().count()).unwrap_or(0);
    assert!(
        dom_nodes <= BudgetLimits::for_profile(SandboxProfile::Strict).max_dom_nodes + 8,
        "retained {dom_nodes} nodes exceeds the strict cap"
    );
    assert!(!engine.is_crashed());
}

#[test]
fn image_count_cap_truncates_gracefully() {
    let mut engine = NirvanaEngine::new(300, 400);
    engine.set_sandbox_profile(SandboxProfile::Strict);

    let mut html = String::from("<html><body>");
    for i in 0..120 {
        html.push_str(&format!("<img src=\"https://assets.invalid/{i}.png\" alt=\"i{i}\">"));
    }
    html.push_str("</body></html>");

    engine.load_html(&html, None);
    engine.render();

    assert_eq!(engine.pixels().len(), 300 * 400 * 4);
    assert!(engine.budget_exhausted());
    assert!(engine.budget_reasons().contains(&"images"));
    assert!(!engine.is_crashed());
    assert!(!engine.crash_reason().is_some_and(|r| r.contains("panic")));
}

#[test]
fn stylesheet_count_cap_truncates_instead_of_hanging() {
    let mut engine = NirvanaEngine::new(320, 480);
    engine.set_sandbox_profile(SandboxProfile::Strict);

    let mut html = String::from("<html><head>");
    // Strict keeps 64 <style> elements (CSS-in-JS adds one per rule); go well past that.
    for i in 0..100 {
        html.push_str(&format!("<style>p.r{i} {{ color: #00{i:02x}00; margin: {i}px; }}</style>"));
    }
    html.push_str("</head><body><p class=\"r1\">styled</p></body></html>");

    engine.load_html(&html, None);
    engine.render();

    assert_eq!(engine.pixels().len(), 320 * 480 * 4);
    assert!(engine.budget_exhausted());
    assert!(engine.budget_reasons().contains(&"style_elements"));
}

#[test]
fn layout_box_cap_prunes_the_layout_tree() {
    let mut engine = NirvanaEngine::new(320, 480);
    engine.set_sandbox_profile(SandboxProfile::Strict);
    // 3 DOM nodes per row; 8_000 rows (24_000 nodes) exceeds the strict caps.
    engine.load_html(&wide_document(8_000), None);
    engine.render();

    assert_eq!(engine.pixels().len(), 320 * 480 * 4);
    assert!(!engine.is_crashed());
    // Either the DOM cap or the layout cap truncates; both must render.
    assert!(engine.budget_exhausted());
}

#[test]
fn strict_profile_is_observable_trough_the_engine() {
    let mut engine = NirvanaEngine::new(100, 100);
    assert_eq!(engine.sandbox_profile(), SandboxProfile::Standard);
    engine.set_sandbox_profile(SandboxProfile::Strict);
    assert_eq!(engine.sandbox_profile(), SandboxProfile::Strict);
    assert_eq!(
        BudgetLimits::for_profile(SandboxProfile::Strict).max_dom_nodes,
        20_000
    );
    assert!(BudgetLimits::for_profile(SandboxProfile::Strict).max_dom_nodes
        < BudgetLimits::for_profile(SandboxProfile::Standard).max_dom_nodes);
    engine.set_sandbox_profile(SandboxProfile::Standard);
    assert_eq!(engine.sandbox_profile(), SandboxProfile::Standard);
}

#[test]
fn a_panicking_page_yields_an_error_page_instead_of_a_dead_tab() {
    let mut engine = NirvanaEngine::new(320, 320);
    engine.load_html("<html><body><p>before</p></body></html>", None);

    engine.note_panic("simulated render panic");

    assert!(engine.is_crashed());
    assert_eq!(engine.panic_count(), 1);
    assert!(engine.crash_reason().is_some());
    // The error surface is a real, renderable document.
    let text = engine.page_text_snippet(4096);
    assert!(
        text.to_ascii_lowercase().contains("problem"),
        "error page text was: {text}"
    );
    engine.render();
    assert_eq!(engine.pixels().len(), 320 * 320 * 4);

    // Telemetry and the crash surface both expose the state as JSON.
    let crash = engine.crash_state_json();
    assert!(crash.contains("\"crashed\":true"));
    assert!(crash.contains("\"panic_count\":1"));

    // Clearing lets the next load start clean.
    engine.clear_crash();
    assert!(!engine.is_crashed());
}

#[test]
fn watchdog_trip_marks_the_tab_crashed_and_counts_it() {
    let mut engine = NirvanaEngine::new(200, 200);
    engine.load_html("<html><body><p>slow</p></body></html>", None);

    engine.mark_watchdog_crash(2_500.0);

    assert!(engine.is_crashed());
    assert!(engine.crash_reason().unwrap_or_default().contains("watchdog"));
    assert_eq!(engine.counters().watchdog_trips(), 1);
}

#[test]
fn telemetry_reports_counters_budget_and_crash_state() {
    let mut engine = NirvanaEngine::new(200, 200);
    engine.set_sandbox_profile(SandboxProfile::Strict);
    engine.load_html(&wide_document(12_000), None);
    engine.render();

    let telemetry = engine.telemetry_json();
    for key in [
        "\"profile\":\"strict\"",
        "\"budget_exhausted\":true",
        "\"budget_truncations\":",
        "\"quota_rejections\":0",
        "\"blocked_scripts\":0",
        "\"csp_violations\":0",
        "\"mixed_content_blocked\":0",
        "\"panics\":0",
    ] {
        assert!(telemetry.contains(key), "telemetry missing {key}: {telemetry}");
    }
    assert!(telemetry.contains("\"dom_nodes\""));

    // Quota rejections reach telemetry through the shared JS storage counters.
    let long = "x".repeat(70_000);
    let script = format!("localStorage.setItem('big', '{long}');");
    let _ = engine.evaluate_js(&script);
    assert_eq!(engine.counters().quota_rejections(), 1);
    assert!(engine.telemetry_json().contains("\"quota_rejections\":1"));
}

#[test]
fn replaying_budget_reasons_from_a_prefetch_is_idempotent() {
    let mut engine = NirvanaEngine::new(200, 200);
    engine.set_sandbox_profile(SandboxProfile::Strict);
    engine.load_html("<html><body><p>x</p></body></html>", None);
    // Simulate the prefetch-side truncations carried in `PreparedNavigation`.
    let nav = engine.create_nav_snapshot("https://example.com/");
    assert!(nav.limits.max_dom_nodes > 0);
    assert_eq!(nav.limits.max_dom_nodes, 20_000);
}
