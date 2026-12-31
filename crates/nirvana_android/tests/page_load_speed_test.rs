//! Page-load speed plumbing: the start-up warm-up and the deferred teardown of a replaced
//! page's script realm.

use nirvana_engine::engine::NirvanaEngine;

/// All text in the engine's current document.
fn page_text(engine: &NirvanaEngine) -> String {
    let dom = engine.dom().expect("dom");
    dom.nodes()
        .filter_map(|n| match dom.get_node(n).map(|node| &node.data) {
            Some(nirvana_dom::node::NodeData::Text(t)) => Some(t.as_str()),
            _ => None,
        })
        .collect()
}

#[test]
fn replaced_page_realm_waits_for_an_idle_tick() {
    let mut engine = NirvanaEngine::new(360, 640);
    engine.load_html("<p id=a>first</p><script>var kept = 1;</script>", None);
    engine.render();
    assert_eq!(engine.retired_js_runtime_count(), 0);

    engine.load_html(
        "<p id=b></p><script>document.getElementById('b').textContent = 'second ' + typeof kept;</script>",
        None,
    );
    // The old realm is kept, not freed during the new page's load, and the new page's
    // scripts run in a fresh realm that cannot see the old page's globals.
    assert_eq!(engine.retired_js_runtime_count(), 1);
    engine.render();
    assert!(page_text(&engine).contains("second undefined"), "{}", page_text(&engine));

    // An idle timer tick frees it.
    engine.step_timers(16);
    assert_eq!(engine.retired_js_runtime_count(), 0);
}

#[test]
fn rapid_navigation_keeps_at_most_two_realms_waiting() {
    let mut engine = NirvanaEngine::new(360, 640);
    for i in 0..6 {
        engine.load_html(&format!("<p>page {i}</p><script>var n = {i};</script>"), None);
    }
    assert!(engine.retired_js_runtime_count() <= 2);
    engine.drop_retired_js_runtimes();
    assert_eq!(engine.retired_js_runtime_count(), 0);
}

#[test]
fn warm_up_leaves_pages_working() {
    NirvanaEngine::warm_up_script_environment();
    let mut engine = NirvanaEngine::new(360, 640);
    engine.load_html(
        "<div id=x></div><script>document.getElementById('x').textContent = 'from script';</script>",
        None,
    );
    engine.render();
    assert!(page_text(&engine).contains("from script"), "{}", page_text(&engine));
}
