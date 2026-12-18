//! `with` bindings are looked up again when read or written (GetBindingValue and
//! SetMutableBinding), and eval returns the spec's completion value for if, loops,
//! switch, try and with. Expected values are what Node prints, except for the two `with`
//! lookups that V8 skips; those follow the spec and test262.

use priti12::{Value, Vm};

fn run(code: &str) -> String {
    let mut vm = Vm::new();
    match vm.eval_script(code) {
        Ok(Value::String(s)) => s.to_string(),
        Ok(other) => format!("{other:?}"),
        Err(e) => format!("threw {}", vm.describe_error(&e)),
    }
}

#[test]
fn strict_code_cannot_write_a_with_binding_deleted_while_reading_it() {
    let r = run("var scope = { get x() { delete this.x; return 2 } }, out;
        with (scope) { (function () { 'use strict';
            try { x |= 4; out = 'no error' } catch (e) { out = e.constructor.name } })() }
        out + ',' + ('x' in scope)");
    assert_eq!(r, "ReferenceError,false");
}

#[test]
fn sloppy_code_writing_a_deleted_with_binding_puts_it_back() {
    let r = run("var scope = { get x() { delete this.x; return 2 } };
        with (scope) { x |= 4 }
        scope.x");
    assert_eq!(r, "Number(6.0)");
}

#[test]
fn a_with_read_asks_the_object_again_after_unscopables() {
    let r = run("var log = [];
        var env = new Proxy({ x: 1 }, {
            has(t, k) { log.push('has:' + String(k)); return k in t },
            get(t, k) { log.push('get:' + String(k)); return t[k] } });
        with (env) { x }
        log.join()");
    assert_eq!(r, "has:x,get:Symbol(Symbol.unscopables),has:x,get:x");
}

#[test]
fn a_with_binding_removed_before_a_strict_read_throws() {
    let r = run("var env = { x: 1 }, out;
        env[Symbol.unscopables] = { get x() { delete env.x; return false } };
        with (env) { (function () { 'use strict';
            try { x; out = 'no error' } catch (e) { out = e.constructor.name } })() }
        out");
    assert_eq!(r, "ReferenceError");
}

#[test]
fn eval_returns_undefined_for_statements_with_no_value() {
    let r = run("JSON.stringify([eval('1; if (true) {}'), eval('1; with ({}) {}'), eval('1; while (false);'),
        eval('2; with ({}) { 3 }'), eval('3; for (var i = 0; i < 1; i++) { var x }'),
        eval('1; switch (1) { case 1: 7 }'), eval('1; switch (1) {}')])");
    assert_eq!(r, "[null,null,null,3,null,7,null]");
}

#[test]
fn eval_completion_values_through_break_continue_and_finally() {
    let r = run("JSON.stringify([
        eval('1; do { 2; with ({}) { 3; break } 4 } while (false)'),
        eval('5; do { 6; with ({}) { break } 7 } while (false)'),
        eval('8; do { 9; with ({}) { 10; continue } 11 } while (false)'),
        eval('1; try { 2 } finally { 3 }'),
        eval('1; try { 2; throw 0 } catch (e) {}'),
        eval('1; do { try { 2 } finally { 3; break } } while (0)'),
        eval('1; l: try { 2; break l } finally { 3 }')])");
    assert_eq!(r, "[3,null,10,2,null,3,2]");
}

#[test]
fn using_blocks_keep_the_value_before_them() {
    let r = run(
        "JSON.stringify([eval('4; { using a = null }'), eval('4; { using a = null; 5 }'), eval('{ using a = null }')])",
    );
    assert_eq!(r, "[4,5,null]");
}
