//! A script that is slow but finite runs to its end. Stopping one half way leaves a
//! page's framework stuck for good (github.com stayed blank on a phone: React's commit
//! was cut off by a wall-clock limit and never ran again).

use nirvana_js::JsRuntime;

/// Defines `burn(ms)`: busy work with few calls or loop turns (each turn is a native sort),
/// so only the wall clock, not the tick allowance, can stop it.
fn with_burn() -> JsRuntime {
    let mut rt = JsRuntime::new();
    rt.eval(
        r#"
        var pool = [];
        for (var i = 0; i < 3000; i++) pool.push(String((i * 7919) % 3001));
        function burn(ms) {
            var end = Date.now() + ms;
            while (Date.now() < end) pool.slice().sort();
        }
        var log = [];
        "#,
    )
    .expect("setup");
    rt
}

#[test]
fn a_slow_timer_callback_finishes() {
    let mut rt = with_burn();
    rt.eval("setTimeout(function () { burn(1600); log.push('timer done'); }, 0);").unwrap();
    rt.step_timers(16);
    assert_eq!(rt.eval("log.join()").unwrap(), "timer done");
}

#[test]
fn a_slow_promise_job_finishes() {
    let mut rt = with_burn();
    rt.eval("Promise.resolve().then(function () { burn(1600); log.push('job done'); });").unwrap();
    rt.flush_microtasks();
    assert_eq!(rt.eval("log.join()").unwrap(), "job done");
}

/// Longer than one microtask drain's slice (5 s): the slice ends a drain between jobs.
#[test]
fn a_slow_job_after_a_timer_finishes() {
    let mut rt = with_burn();
    rt.eval("setTimeout(function () { queueMicrotask(function () { burn(5600); log.push('after timer'); }); }, 0);")
        .unwrap();
    rt.step_timers(16);
    assert_eq!(rt.eval("log.join()").unwrap(), "after timer");
}
