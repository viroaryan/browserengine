//! Round 51: page scripts of 128 KB and more are parsed lazily, the way browsers parse
//! them: the bodies of functions that are not called at once are parsed when first called.
//! A big script must then run exactly as it does when parsed in full, and the one visible
//! difference is that a syntax error inside a body that never runs is not reported.

use priti12::{Value, Vm};

/// `body` padded with a comment to well over the lazy-parse size.
fn big(body: &str) -> String {
    format!("{body}\n/*{}*/\n", "x".repeat(200 * 1024))
}

fn eval(src: &str) -> String {
    let mut vm = Vm::new();
    match vm.eval(src) {
        Ok(Value::String(s)) => s.to_string(),
        Ok(v) => vm.display(&v),
        Err(e) => format!("error: {e}"),
    }
}

const PROGRAM: &str = r#"
var out = [];
function re(s) { if (s) /[{]/.test(s) && out.push('brace'); while (false) /}/.exec(s); return s.replace(/['"`]/g, '_'); }
function tpl(a) { return `a${a}{${ { k: `}${a}` }.k }`; }
function outer() {
  var count = 0;
  function inc() { count++; return function () { return count; }; }
  inc(); inc();
  return inc()();
}
var obj = { m: function () { return function (x) { return x / 2 / 1; }; } };
var iife = (function () { return function named() { return typeof named; }; })();
function strict() { 'use strict'; return typeof this; }
function withArgs() { return arguments.length; }
out.push(re('{x"y'), tpl(3), outer(), obj.m()(8), iife(), strict(), withArgs(1, 2), String(tpl).slice(0, 14));
out.join('|')
"#;

#[test]
fn big_script_runs_like_a_small_one() {
    // What Node prints for the same program.
    let expect = "brace|{x_y|a3{}3|3|4|function|undefined|2|function tpl(a";
    assert_eq!(eval(PROGRAM), expect);
    assert_eq!(eval(&big(PROGRAM)), expect);
}

#[test]
fn syntax_error_in_a_body_that_runs_later() {
    let src = "function later() { return 1 +; }\nvar ran = 'ran';\nvar r; try { later(); r = 'no error'; } catch (e) { r = e.name; }\nran + ':' + r";
    // A small script is rejected up front, as always.
    assert!(eval(src).starts_with("error: SyntaxError"), "{}", eval(src));
    // A big one runs, and the error is thrown where the function is first called.
    assert_eq!(eval(&big(src)), "ran:SyntaxError");
}

#[test]
fn syntax_error_outside_function_bodies_is_still_reported() {
    let src = big("function fine() { return 1; }\nvar x = ;");
    assert!(eval(&src).starts_with("error: SyntaxError"), "{}", eval(&src));
}
