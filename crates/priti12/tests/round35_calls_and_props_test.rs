//! Round 35: faster calls and property reads. Each case checks that a fast path gives the
//! same answer as the slow one, including after the program changes what the fast path
//! cached: methods on big (dictionary-mode) prototypes, `String.prototype` methods,
//! arguments kept on the operand stack, `this` setup skipped for functions that never read
//! it, bound functions, and case-insensitive RegExp compilation. Expected values are what
//! Node prints.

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
fn big_proto_methods() {
    assert_eq!(
        run(r###"class P { } for (let i = 0; i < 300; i++) P.prototype['m' + i] = function () { return i; }; const p = new P(); let s = 0; for (let k = 0; k < 50; k++) s += p.m7() + p.m299(); P.prototype.m7 = function () { return 1000; }; let t = 0; for (let k = 0; k < 3; k++) t += p.m7(); delete P.prototype.m299; let gone = typeof p.m299; p.m7 = () => -1; String([s, t, gone, p.m7()])"###),
        r###"15300,3000,undefined,-1"###
    );
}

#[test]
fn big_proto_many_receivers() {
    assert_eq!(
        run(r###"const proto = {}; for (let i = 0; i < 270; i++) proto['k' + i] = i; function read(o) { return o.k5 + o.k269; } const a = Object.create(proto), b = Object.create(proto); b.extra = 1; let s = 0; for (let i = 0; i < 20; i++) s += read(a) + read(b); Object.defineProperty(proto, 'k5', { get() { return 100; } }); s += read(a); String(s)"###),
        r###"11329"###
    );
}

#[test]
fn big_proto_accessor() {
    assert_eq!(
        run(r###"const proto = {}; for (let i = 0; i < 300; i++) proto['k' + i] = i; let n = 0; Object.defineProperty(proto, 'g', { get() { return ++n; }, configurable: true }); const o = Object.create(proto); let s = 0; for (let i = 0; i < 5; i++) s += o.g; String([s, n])"###),
        r###"15,5"###
    );
}

#[test]
fn string_methods_cached() {
    assert_eq!(
        run(r###"let out = []; for (let i = 0; i < 4; i++) out.push('abc'.toUpperCase()); String.prototype.toUpperCase = function () { return 'patched:' + this; }; for (let i = 0; i < 2; i++) out.push('xy'.toUpperCase()); delete String.prototype.toUpperCase; out.push(typeof 'q'.toUpperCase); String.prototype.zz = 5; out.push(('a' + 'b').zz, 'a'.length, 'abc'[1], 'abc'.nope); out.join(',')"###),
        r###"ABC,ABC,ABC,ABC,patched:xy,patched:xy,undefined,5,1,b,"###
    );
}

#[test]
fn string_proto_chain_change() {
    assert_eq!(
        run(r###"let r = []; for (let i = 0; i < 3; i++) r.push(typeof 'a'.hello); Object.prototype.hello = 'obj'; for (let i = 0; i < 2; i++) r.push('a'.hello); String.prototype.hello = 'str'; r.push('a'.hello); r.join(',')"###),
        r###"undefined,undefined,undefined,obj,obj,str"###
    );
}

#[test]
fn sloppy_this_unread() {
    assert_eq!(
        run(r###"function noThis(a) { return a + 1; } function seesThis() { return typeof this; } function strictThis() { 'use strict'; return typeof this; } String([noThis.call(5, 1), seesThis.call(5), seesThis.call(undefined) === 'object', strictThis.call(5), (function () { return this === globalThis; })()])"###),
        r###"2,object,true,number,true"###
    );
}

#[test]
fn arrow_inside_reads_this() {
    assert_eq!(
        run(r###"function outer() { return (() => typeof this)(); } String([outer.call(7), outer.call('s')])"###),
        r###"object,object"###
    );
}

#[test]
fn arguments_object_on_call() {
    assert_eq!(
        run(r###"function f(a, b) { arguments[0] = 9; return [a, b, arguments.length, arguments[2]].join('|'); } function g(a, ...rest) { return a + ':' + rest.join('+'); } String([f(1, 2, 3), f(), g(1, 2, 3, 4), g()])"###),
        r###"9|2|3|3,||0|,1:2+3+4,undefined:"###
    );
}

#[test]
fn apply_with_arguments() {
    assert_eq!(
        run(r###"function sum() { let s = 0; for (let i = 0; i < arguments.length; i++) s += arguments[i]; return s; } function fwd() { return sum.apply(null, arguments); } String([fwd(1, 2, 3), fwd(), fwd(5)])"###),
        r###"6,0,5"###
    );
}

#[test]
fn throw_through_calls() {
    assert_eq!(
        run(r###"function thrower(x) { if (x > 2) throw new Error('e' + x); return x; } function mid(x) { return thrower(x) * 10; } let out = []; for (let i = 0; i < 5; i++) { try { out.push(mid(i)); } catch (e) { out.push(e.message); } } out.join(',')"###),
        r###"0,10,20,e3,e4"###
    );
}

#[test]
fn deep_recursion_rangeerror() {
    assert_eq!(
        run(r###"function r(n) { return n === 0 ? 0 : 1 + r(n - 1); } let ok = r(2000); let err; try { (function inf(a, b) { return inf(a + 1, b) + 1; })(0, 1); } catch (e) { err = e instanceof RangeError; } String([ok, err, r(10)])"###),
        r###"2000,true,10"###
    );
}

#[test]
fn bound_chains() {
    assert_eq!(
        run(r###"function f(a, b, c, d, e, g, h) { return [this && this.n, a, b, c, d, e, g, h].join(''); } const o = { n: 'o' }; const b1 = f.bind(o); const b2 = f.bind(o, 1, 2); let b6 = f.bind(o, 1); for (let i = 2; i <= 6; i++) b6 = b6.bind(null, i); String([b1(7, 8), b2(3), b6(7), new ((function C(x, y) { this.v = x + y; }).bind(null, 'a'))('b').v])"###),
        r###"o78,o123,o1234567,ab"###
    );
}

#[test]
fn deep_bound_chain() {
    assert_eq!(
        run(r###"let g = function () { return arguments.length; }; for (let i = 0; i < 2000; i++) g = g.bind(null, i); String(g(1, 2))"###),
        r###"2002"###
    );
}

#[test]
fn case_insensitive_regex() {
    assert_eq!(
        run(r###"String([/k/i.test('K'), /\u212A/i.test('k'), /\u212A/iu.test('k'), /\u017F/i.test('s'), /\u017F/iu.test('S'), /[a-c]/i.test('B'), /\u00df/i.test('\u1E9E'), /\u03a3/i.test('\u03c2'), /\u01c5/i.test('\u01c4'), /\u01c5/i.test('\u01c6')])"###),
        r###"true,false,true,false,true,true,false,true,true,true"###
    );
}

#[test]
fn method_calls_locals() {
    assert_eq!(
        run(r###"function Counter() { this.n = 0; } Counter.prototype.add = function (k) { this.n += k; return this; }; const c = new Counter(); for (let i = 0; i < 100; i++) c.add(i).add(1); function opt(a, b = a * 2, c) { return [a, b, c].join('/'); } String([c.n, opt(1), opt(1, 5, 6)])"###),
        r###"5050,1/2/,1/5/6"###
    );
}
