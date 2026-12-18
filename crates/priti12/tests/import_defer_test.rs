//! `import defer` (the TC39 deferred import evaluation proposal, stage 3): a deferred
//! namespace loads and links its module at once but evaluates it only on the first
//! property access that needs an export, unless the module (or a dependency) uses
//! top-level `await`, which is then evaluated ahead of time.
//!
//! Node 22 has no `import defer`, so the expected values follow the proposal's spec text
//! (the same behaviour the test262 `import-defer` tests check, which all pass).

use priti12::Vm;

/// Registers `files` under `/t/`, evaluates `/t/main.js` and returns `OK <log>` or
/// `ERR <error name>`, where `<log>` is `globalThis.log` joined with `|`.
fn run(files: &[(&str, &str)]) -> String {
    let mut vm = Vm::new();
    let _ = vm.eval("globalThis.log = [];");
    let mut main = "";
    for (name, src) in files {
        if *name == "main.js" {
            main = src;
        } else {
            vm.register_module(&format!("/t/{name}"), src);
        }
    }
    match vm.eval_module("/t/main.js", main) {
        Ok(_) => {
            let _ = vm.run_jobs_toplevel();
            let v = vm.eval("globalThis.log.join('|')").unwrap();
            format!("OK {}", vm.display(&v))
        }
        Err(e) => {
            let name = e.split(':').next().unwrap_or("").trim().to_string();
            format!("ERR {name}")
        }
    }
}

#[test]
fn a_deferred_module_runs_on_first_export_access() {
    let r = run(&[
        (
            "main.js",
            "import defer * as ns from './dep.js';
             log.push('main');
             log.push('x=' + ns.x);
             log.push('again=' + ns.x);",
        ),
        ("dep.js", "log.push('dep'); export let x = 1;"),
    ]);
    assert_eq!(r, "OK main|dep|x=1|again=1");
}

#[test]
fn reading_then_or_symbols_does_not_evaluate() {
    let r = run(&[
        (
            "main.js",
            "import defer * as ns from './dep.js';
             log.push(String(ns.then));
             log.push(String(ns[Symbol.toStringTag]));
             log.push(String(Object.isExtensible(ns)));
             log.push(String(Object.getPrototypeOf(ns)));
             log.push('before');
             log.push(Object.keys(ns).join(','));",
        ),
        ("dep.js", "log.push('dep'); export let a = 1, b = 2;"),
    ]);
    assert_eq!(r, "OK undefined|Deferred Module|false|null|before|dep|a,b");
}

#[test]
fn in_operator_and_own_property_lookups_trigger_evaluation() {
    let r = run(&[
        (
            "main.js",
            "import defer * as a from './a.js';
             import defer * as b from './b.js';
             log.push('start');
             log.push(String('x' in a));
             log.push(String(Object.getOwnPropertyDescriptor(b, 'y').value));",
        ),
        ("a.js", "log.push('a'); export const x = 1;"),
        ("b.js", "log.push('b'); export const y = 2;"),
    ]);
    assert_eq!(r, "OK start|a|true|b|2");
}

#[test]
fn an_eager_import_of_the_same_module_evaluates_it_normally() {
    let r = run(&[
        (
            "main.js",
            "import defer * as d from './dep.js';
             import { x } from './dep.js';
             log.push('main ' + x + ' ' + d.x);",
        ),
        ("dep.js", "log.push('dep'); export let x = 7;"),
    ]);
    assert_eq!(r, "OK dep|main 7 7");
}

#[test]
fn a_top_level_await_dependency_is_evaluated_ahead_of_time() {
    let r = run(&[
        (
            "main.js",
            "import defer * as ns from './sync.js';
             log.push('main');
             log.push('v=' + ns.v);",
        ),
        (
            "sync.js",
            "import './tla.js'; log.push('sync'); export const v = 3;",
        ),
        (
            "tla.js",
            "log.push('tla start'); await 0; log.push('tla end');",
        ),
    ]);
    // The async dependency runs before main; the deferred module itself waits.
    assert_eq!(r, "OK tla start|tla end|main|sync|v=3");
}

#[test]
fn an_error_thrown_by_the_deferred_module_is_rethrown_on_each_access() {
    let r = run(&[
        (
            "main.js",
            "import defer * as ns from './bad.js';
             for (let i = 0; i < 2; i++) {
               try { ns.x; } catch (e) { log.push(e.message); }
             }",
        ),
        (
            "bad.js",
            "log.push('bad'); throw new Error('boom'); export let x;",
        ),
    ]);
    assert_eq!(r, "OK bad|boom|boom");
}

#[test]
fn dynamic_import_defer_resolves_to_a_deferred_namespace() {
    let r = run(&[
        (
            "main.js",
            "import.defer('./dep.js').then(ns => {
               log.push('loaded');
               log.push(ns[Symbol.toStringTag]);
               log.push('x=' + ns.x);
             });",
        ),
        ("dep.js", "log.push('dep'); export let x = 5;"),
    ]);
    assert_eq!(r, "OK loaded|Deferred Module|dep|x=5");
}

#[test]
fn import_defer_needs_a_namespace_binding() {
    let r = run(&[
        ("main.js", "import defer { x } from './dep.js';"),
        ("dep.js", "export let x = 1;"),
    ]);
    assert_eq!(r, "ERR SyntaxError");
}
