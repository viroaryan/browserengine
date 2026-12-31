//! Round 37: calls into JIT-compiled functions read their arguments where the caller
//! pushed them, and the parser moves token text into the syntax tree instead of copying
//! it. Each case checks a path those changes touch: hot JIT calls with odd argument
//! types and counts, recursion, a redefined callee, arrows with a lexical `this`, throws
//! and `arguments` with stack-held arguments, deep recursion, and keyword and string
//! property names. Expected values are what Node prints.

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
fn jit_call_hot_loop() {
    assert_eq!(run(r###"function add(a, b) { return a + b; } function sq(x) { return x * x; } let s = 0; for (let i = 0; i < 20000; i++) s = add(s, sq(i % 7)); String(s)"###), r###"259987"###);
}

#[test]
fn jit_call_wrong_arg_types() {
    assert_eq!(run(r###"function inc(x) { return x + 1; } let out = []; for (let i = 0; i < 3000; i++) inc(i); out.push(inc(1), inc('a'), inc(1.5), inc(undefined), inc(null), inc(true), inc({ valueOf() { return 41; } })); out.join(',')"###), r###"2,a1,2.5,NaN,1,2,42"###);
}

#[test]
fn jit_call_missing_and_extra_args() {
    assert_eq!(run(r###"function two(a, b) { return (a | 0) + (b | 0); } let s = 0; for (let i = 0; i < 5000; i++) s += two(i, 1); String([s, two(), two(5), two(1, 2, 3, 4)])"###), r###"12502500,0,5,3"###);
}

#[test]
fn jit_recursion() {
    assert_eq!(run(r###"function fib(n) { return n < 2 ? n : fib(n - 1) + fib(n - 2); } String(fib(22))"###), r###"17711"###);
}

#[test]
fn jit_callee_redefined() {
    assert_eq!(run(r###"function f(x) { return x * 2; } let s = 0; for (let i = 0; i < 4000; i++) s += f(i); f = function (x) { return -x; }; for (let i = 0; i < 3; i++) s += f(i); String(s)"###), r###"15995997"###);
}

#[test]
fn arrow_lexical_this_in_loop() {
    assert_eq!(run(r###"const o = { k: 3, run() { const g = (x) => x * this.k; let s = 0; for (let i = 0; i < 2000; i++) s += g(i); return s; } }; String(o.run())"###), r###"5997000"###);
}

#[test]
fn stack_args_with_try_catch() {
    assert_eq!(run(r###"function risky(a, b) { if (a === 77) throw new Error('bad ' + b); return a - b; } let s = 0, caught = []; for (let i = 0; i < 100; i++) { try { s += risky(i, 1); } catch (e) { caught.push(e.message); } } String([s, caught.join('/')])"###), r###"4774,bad 1"###);
}

#[test]
fn stack_args_arguments_mapping() {
    assert_eq!(run(r###"function m(a, b) { arguments[1] = 'B'; a = 'A'; return [a, b, arguments[0], arguments.length].join(''); } let r = []; for (let i = 0; i < 300; i++) r[0] = m(1, 2, 3); String(r)"###), r###"ABA3"###);
}

#[test]
fn stack_args_closure_capture() {
    assert_eq!(run(r###"function mk(a, b) { return () => a + b; } const fs = []; for (let i = 0; i < 1000; i++) fs.push(mk(i, 1)); String([fs[0](), fs[999](), fs.length])"###), r###"1,1000,1000"###);
}

#[test]
fn stack_args_deep_stack() {
    assert_eq!(run(r###"function d(n, acc) { return n === 0 ? acc : d(n - 1, acc + 1); } let r; try { d(1e6, 0); } catch (e) { r = e.constructor.name; } String([d(3000, 0), r])"###), r###"3000,RangeError"###);
}

#[test]
fn parser_keywords_and_strings() {
    assert_eq!(run(r###"var o = { 'if': 1, class: 2, 'a b': 3, 0x10: 4 }; var t = this, n = null, tt = true; String([o['if'], o.class, o['a b'], o[16], o['class'], typeof t, n, tt, (function () { 'use strict'; return typeof this; })()])"###), r###"1,2,3,4,2,object,,true,undefined"###);
}

#[test]
fn parser_member_string_keys() {
    assert_eq!(run(r###"const o = { '1': 'one', '01': 'zero-one', name: 'n' }; String([o['1'], o['01'], o['name'], o[1], [10, 20]['1']])"###), r###"one,zero-one,n,one,20"###);
}
