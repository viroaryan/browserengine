//! Round 40: smaller syntax tree nodes and tokens (try handlers, for-loop heads, templates
//! and regex literals are boxed), plain integers read without a temporary string, and
//! reserved words checked with one compare. These cases pin down the parts that moved:
//! number literals on both paths, template and tagged template pieces, regex literals and
//! their early errors, every try/catch/finally shape, for-loop heads and their early
//! errors, directives and labels. Expected values are what Node prints.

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
fn integer_literals_fast_and_slow() {
    assert_eq!(run(r###"String([0, 7, 42, 1000, 999999999999999, 9007199254740993, 12345678901234567890, 1_000, 0.5, 5e3, 1E2, 08, 09.5, 017, 0x1F, 0o17, 0b101, 1e-2, 2.])"###), r###"0,7,42,1000,999999999999999,9007199254740992,12345678901234567000,1000,0.5,5000,100,8,9.5,15,31,15,5,0.01,2"###);
}

#[test]
fn bigint_and_number_edges() {
    assert_eq!(run(r###"var r = [typeof 123n, String(123n * 2n), String(0n), String(00 + 1)]; for (var src of ['3in []', '1_', '1__0', '0_1', '5.toString()', '1n.5', '0x', '08n']) { try { eval(src); r.push('ok'); } catch (e) { r.push(e.constructor.name); } } r.push(5..toString(), 5 .toString(), (5).toFixed(1)); String(r)"###), r###"bigint,246,0,1,SyntaxError,SyntaxError,SyntaxError,SyntaxError,SyntaxError,SyntaxError,SyntaxError,SyntaxError,5,5,5.0"###);
}

#[test]
fn template_literals() {
    assert_eq!(run(r###"var a = 2, b = 'x'; var t = `sum ${a + 1} and ${b}${b}` + `` + `plain` + `\u0041${'' }end`; String([t, `${a}`.length, `a\`b`, `line1\nline2`.split('\n').length])"###), r###"sum 3 and xxplainAend,1,a`b,2"###);
}

#[test]
fn tagged_templates() {
    assert_eq!(run(r###"function tag(s, ...v) { return s.length + '|' + s.raw.join('/') + '|' + s.join('/') + '|' + v.join(','); } function bad(s) { return String(s[0]) + ':' + s.raw[0]; } var o = { m(s, x) { return this === o && s[0] === 'q' && x === 3; } }; String([tag`a${1}b${2}c`, tag``, bad`\unicode`, o.m`q${3}`, tag`x`.length])"###), r###"3|a/b/c|a/b/c|1,2,1|||,undefined:\unicode,true,6"###);
}

#[test]
fn regexp_literals() {
    assert_eq!(run(r###"var r = /a(b+)c/gi; var m = 'xABBCx'.match(/a(b+)c/i); var re2 = /[/\]]+/; String([r.source, r.flags, m[1], re2.test('/]'), /x/y.sticky, /./s.dotAll, typeof /q/, /\d{2,}/.exec('a123')[0]])"###), r###"a(b+)c,gi,BB,true,true,true,object,123"###);
}

#[test]
fn regexp_early_errors() {
    assert_eq!(run(r###"var r = []; for (var src of ['/a/gg', '/(/', '/[b-a]/', '/a/u.test(1)', '/\\p{L}/u.test("x")', '/x/z']) { try { r.push(String(eval(src))); } catch (e) { r.push(e.constructor.name); } } String(r)"###), r###"SyntaxError,SyntaxError,SyntaxError,false,true,SyntaxError"###);
}

#[test]
fn try_catch_finally_shapes() {
    assert_eq!(run(r###"var log = []; try { throw 1; } catch (e) { log.push('c' + e); } finally { log.push('f'); } try { log.push('t'); } finally { log.push('f2'); } try { throw {a: 5, b: [6]}; } catch ({ a, b: [x] }) { log.push(a + x); } try { throw 0; } catch { log.push('nobind'); } function g() { try { return 'try'; } finally { log.push('fin'); } } log.push(g()); String(log)"###), r###"c1,f,t,f2,11,nobind,fin,try"###);
}

#[test]
fn for_heads_and_bodies() {
    assert_eq!(run(r###"var r = []; for (var i = 0, j = 10; i < 3; i++, j--) r.push(i + j); for (let k in { p: 1, q: 2 }) r.push(k); for (const [a, b] of [[1, 2], [3, 4]]) r.push(a * b); for (var { x, y = 9 } of [{ x: 1 }, { x: 2, y: 3 }]) r.push(x + y); var obj = {}; for (obj.prop of [7, 8]); r.push(obj.prop); var arr = []; for (arr[arr.length] in { u: 1, v: 2 }); r.push(arr.join('')); for (;;) { break; } let n = 0; for (let m = 0; m < 3; m++) { n += m; } r.push(n); String(r)"###), r###"10,10,10,p,q,2,12,10,5,8,uv,3"###);
}

#[test]
fn for_head_errors() {
    assert_eq!(run(r###"var r = []; for (var src of ['for (let x of [], []) ;', 'for (let [a, a] of []) ;', 'for (let let of []) ;', 'for (var i, j of []) ;', 'for (const x in {}) { var x; }', 'for (async of []) ;', 'for (let x = 1 of []) ;']) { try { eval(src); r.push('ok'); } catch (e) { r.push(e.constructor.name); } } String(r)"###), r###"SyntaxError,SyntaxError,SyntaxError,SyntaxError,SyntaxError,SyntaxError,SyntaxError"###);
}

#[test]
fn directives_and_labels() {
    assert_eq!(run(r###"function s() { 'use strict'; return this; } function l() { 'use\x20strict'; return this === undefined; } var r = [s(), l()]; outer: while (true) { inner: do { break outer; } while (false); } r.push(eval('"dir"; 1; "x"')); String(r)"###), r###",false,x"###);
}
