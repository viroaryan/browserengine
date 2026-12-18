//! Document-start scripts: an embedder's scripts run in every page before the page's own
//! scripts (as Android WebView's `addDocumentStartJavaScript`), so they can wrap or
//! observe the page's APIs.

use nirvana_engine::engine::NirvanaEngine;

fn js(e: &mut NirvanaEngine, expr: &str) -> String {
    e.evaluate_js(expr).expect("script runs")
}

#[test]
fn runs_before_the_page_s_scripts() {
    let mut e = NirvanaEngine::new(800, 600);
    e.add_document_start_script("window.order = ['start'];");
    e.load_html("<!DOCTYPE html><script>window.order.push('page');</script>", None);
    assert_eq!(js(&mut e, "window.order.join()"), "start,page");
}

#[test]
fn runs_again_in_every_page() {
    let mut e = NirvanaEngine::new(800, 600);
    e.add_document_start_script("window.count = (window.count || 0) + 1;");
    e.load_html("<p>one</p>", None);
    assert_eq!(js(&mut e, "window.count"), "1");
    e.load_html("<p>two</p>", None);
    assert_eq!(js(&mut e, "window.count"), "1");
}

#[test]
fn scripts_run_in_order_and_a_throwing_one_does_not_stop_the_rest() {
    let mut e = NirvanaEngine::new(800, 600);
    e.add_document_start_script("window.seen = 'a';");
    e.add_document_start_script("throw new Error('boom');");
    e.add_document_start_script("window.seen += 'c';");
    e.load_html("<!DOCTYPE html><script>window.seen += '!';</script>", None);
    assert_eq!(js(&mut e, "window.seen"), "ac!");
    assert!(e.js_logs().iter().any(|l| format!("{l:?}").contains("boom")));
}

#[test]
fn can_observe_a_page_global_being_defined() {
    let mut e = NirvanaEngine::new(800, 600);
    e.add_document_start_script(
        "var got = null; Object.defineProperty(window, 'api', { configurable: true, \
         get: function () { return got; }, set: function (v) { got = v; window.observed = typeof v; } });",
    );
    e.load_html("<!DOCTYPE html><script>window.api = function () { return 7; };</script>", None);
    assert_eq!(js(&mut e, "window.observed + ':' + window.api()"), "function:7");
}

#[test]
fn cleared_scripts_no_longer_run() {
    let mut e = NirvanaEngine::new(800, 600);
    e.add_document_start_script("window.injected = true;");
    e.clear_document_start_scripts();
    e.load_html("<p>x</p>", None);
    assert_eq!(js(&mut e, "typeof window.injected"), "undefined");
}
