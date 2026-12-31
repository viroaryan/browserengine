//! Round 38: plain functions are compiled on their first call. Each case runs code whose
//! answer depends on the lazily compiled body seeing its surroundings exactly as an eagerly
//! compiled one would: captured variables, TDZ, strictness inherited or its own, mapped
//! `arguments`, Annex B hoisting, early errors, `toString`, non-ASCII source positions,
//! `with` and direct `eval` scopes, and class heritage. Expected values are what Node
//! prints.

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
fn lazy_closure_captures() {
    assert_eq!(run(r###"function outer(a) { let b = 2; var c = 3; function inner(x) { return a + b + c + x; } return inner; } var f = outer(10); String([f(1), f(2), outer(0)(0)])"###), r###"16,17,5"###);
}

#[test]
fn lazy_captured_let_in_loop() {
    assert_eq!(run(r###"var fs = []; for (let i = 0; i < 3; i++) { fs.push(function () { return i; }); } String(fs.map(function (g) { return g(); }))"###), r###"0,1,2"###);
}

#[test]
fn lazy_tdz_from_inner() {
    assert_eq!(run(r###"function t() { function read() { return x; } let r; try { read(); } catch (e) { r = e.constructor.name; } let x = 5; return [r, read()].join(); } t()"###), r###"ReferenceError,5"###);
}

#[test]
fn lazy_nested_three_levels() {
    assert_eq!(run(r###"function a(p) { return function b(q) { return function c(r) { return p + q + r; }; }; } String(a(1)(2)(3))"###), r###"6"###);
}

#[test]
fn lazy_recursion_and_name() {
    assert_eq!(run(r###"var fact = function f(n) { return n <= 1 ? 1 : n * f(n - 1); }; function fib(n) { return n < 2 ? n : fib(n - 1) + fib(n - 2); } String([fact(6), fib(15), fact.name, fib.name, fact.length, (function (a, b, c = 1, d) {}).length])"###), r###"720,610,f,fib,1,2"###);
}

#[test]
fn lazy_tostring() {
    assert_eq!(run(r###"function foo(a, b) { return a /* hi */ + b; } String(foo)"###), r###"function foo(a, b) { return a /* hi */ + b; }"###);
}

#[test]
fn lazy_strict_inherited() {
    assert_eq!(run(r###"'use strict'; function s() { return typeof this; } function t() { try { undeclaredVar = 1; return 'no'; } catch (e) { return e.constructor.name; } } [s(), t()].join()"###), r###"undefined,ReferenceError"###);
}

#[test]
fn lazy_own_use_strict() {
    assert_eq!(run(r###"function s() { 'use strict'; return this === undefined; } function n() { return this === undefined; } String([s(), n()])"###), r###"true,false"###);
}

#[test]
fn lazy_sloppy_arguments_mapping() {
    assert_eq!(run(r###"function m(a) { arguments[0] = 9; return a; } function u(a) { 'use strict'; arguments[0] = 9; return a; } String([m(1), u(1)])"###), r###"9,1"###);
}

#[test]
fn lazy_constructor_and_prototype() {
    assert_eq!(run(r###"function P(x) { this.x = x; } P.prototype.get = function () { return this.x; }; var p = new P(4); String([p.get(), p instanceof P, typeof P.prototype, P.prototype.constructor === P])"###), r###"4,true,object,true"###);
}

#[test]
fn lazy_hoisting_and_annex_b() {
    assert_eq!(run(r###"function h() { var r = typeof g; { function g() { return 1; } } return r + ',' + typeof g + ',' + g(); } h()"###), r###"undefined,function,1"###);
}

#[test]
fn lazy_syntax_errors_still_early() {
    assert_eq!(run(r###"var r = []; try { eval('function bad() { return 1 +; }'); } catch (e) { r.push(e.constructor.name); } try { eval('function bad2() { let x; let x; }'); } catch (e) { r.push(e.constructor.name); } try { eval('function bad3() { this.#p; }'); } catch (e) { r.push(e.constructor.name); } r.join()"###), r###"SyntaxError,SyntaxError,SyntaxError"###);
}

#[test]
fn lazy_unicode_positions() {
    assert_eq!(run(r###"var s = 'ऋषि'; function len() { return s.length + '|' + 'é'.length; } function after() { return 'é' + len(); } after()"###), r###"é3|1"###);
}

#[test]
fn lazy_functions_in_with_and_eval_scope() {
    assert_eq!(run(r###"var o = { k: 7 }; var r = []; with (o) { r.push((function () { return k; })()); var w = function () { return k; }; } r.push(w()); function e() { var z = 3; eval('var y = 4'); return function () { return z + y; }; } r.push(e()()); r.join()"###), r###"7,7,7"###);
}

#[test]
fn lazy_class_heritage_function() {
    assert_eq!(run(r###"var D = class extends function () { this.v = 1; } {}; var r = []; try { new D().v; r.push(new D().v); } catch (e) { r.push(e.constructor.name); } r.join()"###), r###"1"###);
}

#[test]
fn lazy_closure_over_global_lexical() {
    assert_eq!(run(r###"let gl = 10; const gc = 20; function rd() { return gl + gc; } gl = 11; String(rd())"###), r###"31"###);
}

#[test]
fn lazy_many_siblings() {
    assert_eq!(run(r###"var M = {}; for (var i = 0; i < 3; i++) M[i] = function (n) { return n * 2; }; var N = {}; N.a = function (x) { return x + 1; }; N.b = function (x) { return N.a(x) * 3; }; String([M[2](5), N.b(1)])"###), r###"10,6"###);
}

/// A lazily compiled function reports the same line in `error.stack` as before.
#[test]
fn lazy_error_line_numbers() {
    let src = "function a() {\n  return b();\n}\nfunction b() {\n  throw new Error('x');\n}\nvar s;\ntry { a(); } catch (e) { s = e.stack; }\ns";
    let out = run(src);
    assert!(out.contains(":5:"), "{out}");
    assert!(out.contains(":2:"), "{out}");
}
