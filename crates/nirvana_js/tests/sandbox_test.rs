//! L1 script-isolation tests: realm partitioning, storage quotas, and budget aborts.

use nirvana_dom::DomTree;
use nirvana_html::parse_html;
use nirvana_js::budget::{BudgetAbort, ScriptBudget};
use nirvana_js::storage::{QuotaError, StorageBackend};
use nirvana_js::JsRuntime;
use nirvana_net::cookie::CookieJar;
use nirvana_net::sandbox::SandboxCounters;
use std::cell::RefCell;
use std::rc::Rc;

fn runtime_with(backend: Rc<RefCell<StorageBackend>>, origin: &str) -> JsRuntime {
    JsRuntime::with_storage_and_cookies(
        backend,
        origin,
        Rc::new(RefCell::new(CookieJar::new())),
        "about:blank",
    )
}

fn shared_dom(html: &str) -> Rc<RefCell<DomTree>> {
    Rc::new(RefCell::new(parse_html(html)))
}

#[test]
fn origin_partition_keeps_local_and_session_storage_separate() {
    let backend = Rc::new(RefCell::new(StorageBackend::new()));
    let mut runtime = runtime_with(backend.clone(), "https://bank.example");

    runtime
        .eval("localStorage.setItem('token', 'bank_secret'); sessionStorage.setItem('tab', 'bank_tab');")
        .expect("write bank storage");

    // Another origin in the same tab sees nothing.
    runtime.set_origin("https://attacker.example");
    assert_eq!(runtime.eval("localStorage.getItem('token')").unwrap(), "null");
    assert_eq!(runtime.eval("sessionStorage.getItem('tab')").unwrap(), "null");
    assert_eq!(runtime.eval("localStorage.length").unwrap(), "0");

    runtime
        .eval("localStorage.setItem('token', 'stolen');")
        .expect("write attacker storage");

    // Going back restores the bank partition untouched.
    runtime.set_origin("https://bank.example");
    assert_eq!(runtime.eval("localStorage.getItem('token')").unwrap(), "bank_secret");
    assert_eq!(runtime.eval("sessionStorage.getItem('tab')").unwrap(), "bank_tab");

    let backend = backend.borrow();
    assert_eq!(backend.origin_usage("https://bank.example", false), 5 + 11);
    assert_eq!(backend.origin_usage("https://attacker.example", false), 5 + 6);
}

#[test]
fn opaque_documents_get_a_stable_storage_key() {
    let mut runtime = JsRuntime::new();
    runtime.set_url("data:text/html,<p>one</p>");
    let key = runtime.origin();
    runtime
        .eval("localStorage.setItem('k', 'v');")
        .expect("write under opaque origin");

    // A second data: document resolves to the same "null" partition.
    runtime.set_url("data:text/html,<p>two</p>");
    assert_eq!(runtime.origin(), key);
    assert_eq!(runtime.eval("localStorage.getItem('k')").unwrap(), "v");

    // A tuple origin is still distinct from the opaque key.
    runtime.set_url("https://example.com/");
    assert_eq!(runtime.eval("localStorage.getItem('k')").unwrap(), "null");
}

#[test]
fn oversized_value_is_rejected_without_touching_existing_data() {
    let backend = Rc::new(RefCell::new(StorageBackend::with_quota(1024, 16)));
    let counters = SandboxCounters::default();
    backend.borrow_mut().set_counters(counters.clone());
    let mut runtime = runtime_with(backend, "https://quota.example");

    runtime.eval("localStorage.setItem('small', 'ok');").expect("small write");

    let big = "x".repeat(32);
    let err = runtime
        .eval(&format!("localStorage.setItem('big', '{big}');"))
        .expect_err("oversized value must throw");
    assert!(err.contains("QuotaExceededError"), "unexpected error: {err}");
    assert_eq!(runtime.eval("localStorage.getItem('small')").unwrap(), "ok");
    assert_eq!(runtime.eval("localStorage.getItem('big')").unwrap(), "null");
    assert_eq!(counters.quota_rejections(), 1);

    // Direct backend API reports the same reason.
    let err = runtime
        .storage_backend()
        .borrow_mut()
        .set_entry("https://quota.example", false, "big2", &big);
    assert_eq!(err, Err(QuotaError::ValueTooLarge));
}

#[test]
fn exhausted_quota_evicts_old_entries_and_keeps_accepting_writes() {
    let backend = Rc::new(RefCell::new(StorageBackend::with_quota(200, 64)));
    let mut runtime = runtime_with(backend.clone(), "https://evict.example");

    // 10-byte keys + 50-byte values = 60 bytes each; only three fit in 200 bytes.
    for i in 0..5u32 {
        let script = format!("localStorage.setItem('key{i}', '{}');", "v".repeat(50));
        runtime.eval(&script).expect("write should eventually succeed");
    }

    let usage = backend.borrow().usage_bytes();
    assert!(usage <= 200, "usage {usage} exceeded quota");
    // The newest key survived the FIFO eviction of the oldest ones.
    assert_eq!(
        runtime.eval("localStorage.getItem('key4')").unwrap(),
        "v".repeat(50)
    );
    assert_eq!(runtime.eval("localStorage.getItem('key0')").unwrap(), "null");
    assert!(runtime.eval("localStorage.length").unwrap().parse::<usize>().unwrap() <= 3);

    // Rejections only happen when eviction cannot free enough space.
    backend.borrow_mut().set_counters(SandboxCounters::default());
    let mut tiny = StorageBackend::with_quota(10, 64);
    assert_eq!(
        tiny.set_entry("https://a.example", false, "k", &"v".repeat(50)),
        Err(QuotaError::TotalQuotaExceeded)
    );
    assert_eq!(tiny.usage_bytes(), 0);
}

#[test]
fn quota_is_accounted_per_storage_type_and_origin() {
    let mut backend = StorageBackend::with_quota(1024, 64);
    let _ = backend.set_entry("https://a.example", false, "k", "value");
    let _ = backend.set_entry("https://a.example", true, "k", "value");
    let _ = backend.set_entry("https://b.example", false, "k", "value");

    assert_eq!(backend.origin_usage("https://a.example", false), 1 + 5);
    assert_eq!(backend.origin_usage("https://a.example", true), 1 + 5);
    assert_eq!(backend.usage_bytes(), 18);

    backend.remove_entry("https://a.example", true, "k");
    assert_eq!(backend.origin_usage("https://a.example", true), 0);
}

#[test]
fn realm_per_document_has_no_shared_globals() {
    let mut first = JsRuntime::new();
    let mut second = JsRuntime::new();

    assert_ne!(first.realm_id(), second.realm_id());
    first.eval("var leaky = 41; globalThis.implicit = 1;").expect("write globals");

    assert_eq!(first.eval("leaky + implicit").unwrap(), "42");
    assert_eq!(second.eval("typeof leaky").unwrap(), "undefined");
    assert_eq!(second.eval("typeof implicit").unwrap(), "undefined");

    // Timers and console are realm-local too.
    first.eval("console.log('only-first')").expect("log");
    assert_eq!(first.logs().len(), 1);
    assert_eq!(second.logs().len(), 0);
}

#[test]
fn budget_aborts_runaway_loop_and_keeps_the_dom() {
    let dom = shared_dom("<html><body><p id='keep'>still here</p></body></html>");
    let mut runtime = JsRuntime::with_dom(dom.clone());
    let counters = SandboxCounters::default();
    runtime.set_counters(counters.clone());

    // A cheap script runs and mutates the DOM first (generous deadline so parallel CPU load hits Iterations).
    let mut budget = ScriptBudget::new(5_000, 400_000, 8);
    runtime
        .eval_budgeted("document.getElementById('keep').setAttribute('data-seen', 'yes');", &mut budget)
        .expect("first script");

    // The second script never terminates on its own.
    let err = runtime
        .eval_budgeted("while (true) { }", &mut budget)
        .expect_err("runaway loop must abort");
    assert!(
        err.contains("script aborted by frame budget"),
        "unexpected error: {err}"
    );
    assert!(budget.is_exhausted());
    assert_eq!(budget.abort_reason(), Some(BudgetAbort::Iterations));
    assert!(counters.script_budget_aborts() >= 1);

    // The realm is still usable and the DOM mutation from before the abort survives.
    assert_eq!(
        runtime
            .eval("document.getElementById('keep').getAttribute('data-seen')")
            .unwrap(),
        "yes"
    );
    assert_eq!(
        runtime.eval("document.getElementById('keep').textContent").unwrap(),
        "still here"
    );
    assert!(dom.borrow().nodes().count() > 0);
}

#[test]
fn exhausted_budget_skips_later_scripts_and_counts_them() {
    let mut runtime = JsRuntime::new();
    let counters = SandboxCounters::default();
    runtime.set_counters(counters.clone());

    let mut budget = ScriptBudget::new(60, 200_000, 2);
    runtime.eval_budgeted("globalThis.a = 1;", &mut budget).expect("first");
    runtime.eval_budgeted("globalThis.b = 2;", &mut budget).expect("second");

    // The script allowance is spent; further scripts are refused, not run.
    let err = runtime
        .eval_budgeted("globalThis.c = 3;", &mut budget)
        .expect_err("third script refused");
    assert!(err.contains("scripts"), "unexpected error: {err}");
    assert_eq!(runtime.eval("typeof globalThis.c").unwrap(), "undefined");
    assert!(counters.blocked_scripts() >= 1);
    assert_eq!(budget.abort_reason(), Some(BudgetAbort::Scripts));
}

#[test]
fn runaway_timer_callback_is_aborted_by_the_timer_budget() {
    let mut runtime = JsRuntime::new();
    let counters = SandboxCounters::default();
    runtime.set_counters(counters.clone());

    runtime
        .eval("setInterval(function () { while (true) { } }, 10);")
        .expect("interval registered");

    let mut budget = ScriptBudget::new(40, 200_000, 8);
    let fired = runtime.step_timers_with_budget(20, &mut budget);
    assert_eq!(fired, 1);
    assert!(budget.is_exhausted());
    assert!(counters.script_budget_aborts() >= 1);

    // The runaway interval is dropped, so a second tick has nothing left to run.
    let fired_again = runtime.step_timers_with_budget(20, &mut budget);
    assert_eq!(fired_again, 0);
}

#[test]
fn plain_eval_still_has_the_hard_loop_guard() {
    let dom = shared_dom("<html><body><p id='keep'>text</p></body></html>");
    let mut runtime = JsRuntime::with_dom(dom);

    let err = runtime.eval("while (true) { }").expect_err("hard limit must abort");
    assert!(
        err.contains("script terminated"),
        "unexpected error: {err}"
    );
    assert_eq!(
        runtime.eval("document.getElementById('keep').textContent").unwrap(),
        "text"
    );
}

#[test]
fn mutation_observer_callback_cannot_swallow_budget_termination() {
    let dom = shared_dom("<html><body><div id='box'></div></body></html>");
    let mut runtime = JsRuntime::with_dom(dom);
    let mut budget = ScriptBudget::new(25, 40_000, 4);
    let err = runtime
        .eval_budgeted(
            r#"
            var box = document.getElementById('box');
            var calls = 0;
            new MutationObserver(function () {}).observe(box, { childList: true });
            while (true) {
                var span = document.createElement('span');
                box.appendChild(span);
                calls++;
            }
            "#,
            &mut budget,
        )
        .expect_err("loop invoking host DOM appendChild must terminate");
    assert!(err.contains("script terminated") || err.contains("budget"), "unexpected error: {err}");
}
