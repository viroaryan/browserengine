//! The module system loads, links and evaluates a whole import graph as ECMA-262
//! §16.2.1.5 describes: imports are checked before any module body runs, cycles see
//! hoisted functions, `export *` conflicts are ambiguous, and top-level `await` makes a
//! module (and only the modules waiting on it) asynchronous.
//!
//! Every expected value is what Node 22 prints for the same files (as `.mjs`), except
//! where a test says otherwise.

use priti12::{Value, Vm};

/// Registers `files` under `/t/`, evaluates `/t/main.js` and returns `OK <log>` or
/// `ERR <error name>`, where `<log>` is `globalThis.log` joined with `|`.
fn run(files: &[(&str, &str)]) -> String {
    let mut vm = Vm::new();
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
            let v = vm.eval("(globalThis.log || []).join('|')").unwrap();
            format!("OK {}", vm.display(&v))
        }
        Err(e) => {
            let name = e.split(':').next().unwrap_or("").trim().to_string();
            format!("ERR {name}")
        }
    }
}

fn global(vm: &mut Vm, expr: &str) -> String {
    let v = vm.eval(expr).unwrap();
    vm.display(&v)
}

#[test]
fn a_cycle_sees_hoisted_functions_and_runs_dependencies_first() {
    let r = run(&[
        ("main.js", "import './a.js'; globalThis.log.push('main');"),
        (
            "a.js",
            "globalThis.log = globalThis.log || []; import { b } from './b.js';
             export function fa() { return 'fa'; } globalThis.log.push('a:' + b);",
        ),
        (
            "b.js",
            "import { fa } from './a.js'; export let b = 'b';
             globalThis.log = globalThis.log || []; globalThis.log.push('b:' + fa());",
        ),
    ]);
    assert_eq!(r, "OK b:fa|a:b|main");
}

#[test]
fn a_missing_import_is_a_syntax_error_before_any_module_runs() {
    let mut vm = Vm::new();
    vm.register_module("/t/lib.js", "globalThis.libRan = true; export const yes = 1;");
    let e = vm.eval_module("/t/main.js", "globalThis.mainRan = true; import { nope } from './lib.js';").unwrap_err();
    assert!(e.starts_with("SyntaxError"), "{e}");
    assert!(e.contains("does not provide an export named 'nope'"), "{e}");
    assert_eq!(global(&mut vm, "[typeof mainRan, typeof libRan].join()"), "undefined,undefined");
}

#[test]
fn conflicting_star_exports_are_left_out_of_the_namespace() {
    let r = run(&[
        ("main.js", "import * as ns from './both.js'; globalThis.log = [Object.keys(ns).join(','), 'x' in ns];"),
        ("both.js", "export * from './l1.js'; export * from './l2.js';"),
        ("l1.js", "export const x = 1, y = 1;"),
        ("l2.js", "export const x = 2, z = 2;"),
    ]);
    assert_eq!(r, "OK y,z|false");
}

#[test]
fn importing_an_ambiguous_name_is_a_syntax_error() {
    let mut vm = Vm::new();
    vm.register_module("/t/both.js", "export * from './l1.js'; export * from './l2.js';");
    vm.register_module("/t/l1.js", "export const x = 1;");
    vm.register_module("/t/l2.js", "export const x = 2;");
    let e = vm.eval_module("/t/main.js", "import { x } from './both.js';").unwrap_err();
    assert!(e.starts_with("SyntaxError") && e.contains("conflicting star exports for name 'x'"), "{e}");
}

#[test]
fn an_export_that_only_resolves_through_a_cycle_is_a_syntax_error() {
    let r = run(&[
        ("main.js", "import { x } from './c1.js'; globalThis.log = [x];"),
        ("c1.js", "export { x } from './c2.js';"),
        ("c2.js", "export { x } from './c1.js';"),
    ]);
    assert_eq!(r, "ERR SyntaxError");
}

#[test]
fn top_level_await_lets_sibling_modules_run_while_it_waits() {
    let r = run(&[
        ("main.js", "import './slow.js'; import './fast.js'; globalThis.log.push('main');"),
        (
            "slow.js",
            "globalThis.log = globalThis.log || []; globalThis.log.push('slow start');
             await null; await null; globalThis.log.push('slow end');",
        ),
        ("fast.js", "globalThis.log = globalThis.log || []; globalThis.log.push('fast');"),
    ]);
    assert_eq!(r, "OK slow start|fast|slow end|main");
}

#[test]
fn an_importer_sees_the_value_a_top_level_await_computed() {
    let r = run(&[
        ("main.js", "import { v } from './dep.js'; globalThis.log = ['v=' + v];"),
        ("dep.js", "export const v = await Promise.resolve(41).then(x => x + 1);"),
    ]);
    assert_eq!(r, "OK v=42");
}

#[test]
fn a_rejected_top_level_await_fails_the_importer_without_running_it() {
    let mut vm = Vm::new();
    vm.register_module("/t/dep.js", "await Promise.reject(new RangeError('boom'));");
    let e = vm.eval_module("/t/main.js", "import './dep.js'; globalThis.mainRan = true;").unwrap_err();
    assert!(e.starts_with("RangeError") && e.contains("boom"), "{e}");
    assert_eq!(global(&mut vm, "typeof mainRan"), "undefined");
}

#[test]
fn dynamic_import_runs_the_module_after_the_calling_code() {
    let r = run(&[
        (
            "main.js",
            "globalThis.log = []; import('./d.js').then(ns => globalThis.log.push('then ' + ns.d));
             globalThis.log.push('after call');",
        ),
        ("d.js", "globalThis.log.push('d ran'); export const d = 'D';"),
    ]);
    assert_eq!(r, "OK after call|d ran|then D");
}

#[test]
fn an_anonymous_default_function_is_hoisted_for_a_cycle() {
    let r = run(&[
        ("main.js", "import './a.js';"),
        ("a.js", "import { callIt } from './b.js'; export default function () { return 'def'; }"),
        ("b.js", "import def from './a.js'; export function callIt() {} globalThis.log = [typeof def, def()];"),
    ]);
    assert_eq!(r, "OK function|def");
}

#[test]
fn an_evaluation_error_is_remembered_and_the_module_never_runs_twice() {
    let r = run(&[
        (
            "main.js",
            "globalThis.log = []; const a = await import('./bad.js').catch(e => e);
             const b = await import('./bad.js').catch(e => e);
             globalThis.log.push(a === b, a.message, globalThis.count);",
        ),
        ("bad.js", "globalThis.count = (globalThis.count || 0) + 1; throw new TypeError('bad');"),
    ]);
    assert_eq!(r, "OK true|bad|1");
}

#[test]
fn a_parent_waits_for_its_async_child_but_a_sync_sibling_does_not() {
    let r = run(&[
        ("main.js", "import './p.js'; globalThis.log.push('main');"),
        ("p.js", "import './a.js'; import './b.js'; globalThis.log.push('p');"),
        ("a.js", "globalThis.log = globalThis.log || []; await 0; globalThis.log.push('a');"),
        ("b.js", "globalThis.log = globalThis.log || []; globalThis.log.push('b');"),
    ]);
    assert_eq!(r, "OK b|a|p|main");
}

#[test]
fn bindings_stay_live_through_star_reexports() {
    let r = run(&[
        (
            "main.js",
            "import { n, inc } from './re.js'; import * as ns from './re.js'; inc(); inc();
             globalThis.log = [n, ns.n, Object.keys(ns).join()];",
        ),
        ("re.js", "export * from './counter.js';"),
        ("counter.js", "export let n = 0; export function inc() { n++; }"),
    ]);
    assert_eq!(r, "OK 2|2|inc,n");
}

/// Two `export *` paths to the same module's namespace are one export, not a conflict.
/// Node 22 still reports a SyntaxError here; the expected value follows the current
/// specification and test262 (namespace-unambiguous-if-import-star-as-and-export).
#[test]
fn two_paths_to_the_same_namespace_are_not_ambiguous() {
    let r = run(&[
        ("main.js", "import { ns } from './both.js'; globalThis.log = [ns.v];"),
        ("both.js", "export * from './x1.js'; export * from './x2.js';"),
        ("x1.js", "export * as ns from './v.js';"),
        ("x2.js", "import * as ns from './v.js'; export { ns };"),
        ("v.js", "export const v = 'same';"),
    ]);
    assert_eq!(r, "OK same");
}

#[test]
fn an_uninitialized_export_throws_through_every_namespace_operation() {
    let r = run(&[(
        "main.js",
        "import * as self from './main.js';
         var t = [];
         for (const f of [() => self.x, () => Object.keys(self), () => Object.prototype.hasOwnProperty.call(self, 'x'),
                          () => { for (var k in self) {} }, () => Object.isFrozen(self)]) {
           try { f(); t.push('none'); } catch (e) { t.push(e.name); }
         }
         globalThis.log = t;
         export let x = 1;",
    )]);
    assert_eq!(r, "OK ReferenceError|ReferenceError|ReferenceError|ReferenceError|ReferenceError");
}

#[test]
fn a_namespace_with_exports_cannot_be_frozen() {
    let r = run(&[(
        "main.js",
        "import * as self from './main.js';
         export var a = 1;
         var t = [];
         try { Object.freeze(self); } catch (e) { t.push(e.name); }
         t.push(Object.isFrozen(self), Object.isSealed(self), Object.getOwnPropertyDescriptor(self, 'a').writable);
         globalThis.log = t;",
    )]);
    assert_eq!(r, "OK TypeError|false|true|true");
}

#[test]
fn a_module_graph_is_evaluated_once_across_imports() {
    let mut vm = Vm::new();
    vm.register_module("/t/shared.js", "globalThis.n = (globalThis.n || 0) + 1; export const id = globalThis.n;");
    vm.eval_module("/t/one.js", "import { id } from './shared.js'; globalThis.first = id;").unwrap();
    vm.eval_module("/t/two.js", "import { id } from './shared.js'; globalThis.second = id;").unwrap();
    assert_eq!(global(&mut vm, "[n, first, second].join()"), "1,1,1");
}

#[test]
fn a_syntax_error_in_a_dependency_reports_it_and_a_later_fix_loads() {
    let mut vm = Vm::new();
    vm.register_module("/t/broken.js", "export const = 1;");
    let e = vm.eval_module("/t/main.js", "import './broken.js';").unwrap_err();
    assert!(e.starts_with("SyntaxError"), "{e}");
    vm.register_module("/t/fixed.js", "export const ok = 'yes';");
    let ns = vm.eval_module("/t/main2.js", "import { ok } from './fixed.js'; export const out = ok;").unwrap();
    let v = vm.get(&Value::Object(ns), "out").unwrap();
    assert_eq!(vm.display(&v), "yes");
}
