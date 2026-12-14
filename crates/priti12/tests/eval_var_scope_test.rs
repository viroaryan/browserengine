//! Variables that a sloppy direct eval declares in a function shadow outer bindings.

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
fn eval_var_does_not_write_the_outer_binding() {
    let code = "function t() { var x = 1; var r = (function () { eval('var x = 2'); return x; })(); \
                return r + ',' + x; } t()";
    assert_eq!(run(code), "2,1");
}

#[test]
fn outer_binding_is_read_until_the_eval_runs() {
    let code = "function t() { var x = 1; return (function () { var a = x; eval('var x = 5'); \
                return a + ',' + x; })(); } t()";
    assert_eq!(run(code), "1,5");
}

#[test]
fn compound_assignment_keeps_the_reference_taken_before_eval() {
    let code = "function t() { var x = 1; var inner = (function () { x ^= (eval('var x = 2;'), 4); \
                return x; })(); return inner + ',' + x; } t()";
    assert_eq!(run(code), "2,5");
}

#[test]
fn assignment_after_eval_targets_the_eval_variable() {
    let code = "function t() { var x = 'outer'; (function () { eval('var x'); x = 'inner'; })(); return x; } t()";
    assert_eq!(run(code), "outer");
}

#[test]
fn nested_closures_see_the_eval_variable() {
    let code = "function t() { var x = 1; return (function () { eval('var x = 3'); \
                return (function () { return x; })(); })() + ',' + x; } t()";
    assert_eq!(run(code), "3,1");
}

#[test]
fn eval_declared_function_shadows_and_is_called_without_a_this() {
    let code = "function f() { return 'outer'; } function t() { eval('function f() { return this === globalThis }'); \
                return String(f()); } t()";
    assert_eq!(run(code), "true");
}

#[test]
fn strict_eval_keeps_its_variables_to_itself() {
    let code = "function t() { 'use strict'; var x = 1; eval('var x = 2'); return String(x); } t()";
    assert_eq!(run(code), "1");
}
