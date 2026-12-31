//! Round 41: built-ins and property reads that allocated on every use. Iterator
//! `next()` and `bind()` build their results on shared shapes, `typeof` reuses its eight
//! strings, `str[i]` and small number keys need no key string, `for-in` steps no longer
//! copy the key list, and literal `{ value, done }` iterator results are read from their
//! slots. These cases pin down what each fast path must still do exactly like the slow one,
//! plus a fixed bug: an index past a string's end is looked up on `String.prototype`.
//! Expected values are what Node prints.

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
fn builtin_iterator_results() {
    assert_eq!(run(r###"var it = [1, 2][Symbol.iterator](); var a = it.next(), b = it.next(), c = it.next(); var d = Object.getOwnPropertyDescriptor(a, 'done'); a.done = 'changed'; var m = new Map([['k', 'v']]).entries().next(); var s = new Set([9]).values().next(); var st = 'hé'[Symbol.iterator](); String([Object.keys(b).join('|'), b.value, b.done, c.value, c.done, d.writable, d.enumerable, d.configurable, a.done, Object.getPrototypeOf(a) === Object.prototype, m.value.join(':'), s.value, st.next().value, st.next().value, st.next().done, a !== b])"###), r###"value|done,2,false,,true,true,true,true,changed,true,k:v,9,h,é,true,true"###);
}

#[test]
fn bind_name_and_length() {
    assert_eq!(run(r###"function f(a, b, c) {} var g = f.bind(null, 1); var h = g.bind(null, 2, 3, 4); var k = (() => 0).bind(); class C { constructor(x) { this.x = x; } } var BC = C.bind(null, 7); function q() {} Object.defineProperty(q, 'length', { value: 7 }); function r() {} delete r.length; function s() {} Object.defineProperty(s, 'length', { get() { return 3.9; } }); function t() {} Object.defineProperty(t, 'name', { value: 42 }); String([g.name, g.length, h.name, h.length, k.name, new BC().x, BC.name, q.bind().length, r.bind().length, s.bind().length, t.bind().name, Object.getOwnPropertyNames(g).join('|'), JSON.stringify(Object.getOwnPropertyDescriptor(g, 'name')), 'prototype' in g])"###), r###"bound f,2,bound bound f,0,bound ,7,bound C,7,0,3,bound ,length|name,{"value":"bound f","writable":false,"enumerable":false,"configurable":true},false"###);
}

#[test]
fn bind_this_and_args() {
    assert_eq!(run(r###"function f() { return [this && this.v, ...arguments].join(','); } var o = { v: 'o' }; var g = f.bind(o, 'a'); var h = g.bind({ v: 'ignored' }, 'b'); String([g('x'), h('y'), f.bind(o)(), f.bind(o, 1, 2, 3)(4)])"###), r###"o,a,x,o,a,b,y,o,o,1,2,3,4"###);
}

#[test]
fn typeof_results() {
    assert_eq!(run(r###"var r = [typeof undefined, typeof null, typeof true, typeof 1, typeof 'x', typeof function () {}, typeof Symbol(), typeof 1n, typeof {}, typeof [], typeof class {}, typeof notDefinedAnywhere, typeof 1 === typeof 2, typeof typeof 1]; String(r)"###), r###"undefined,object,boolean,number,string,function,symbol,bigint,object,object,function,undefined,true,string"###);
}

#[test]
fn string_index_reads() {
    assert_eq!(run(r###"String.prototype[5] = 'proto'; var s = 'abc', u = 'héllo'; var big = 'x'.repeat(300) + 'y'; var r = [s[0], s[2], s[3], s[5], s[-1], s[1.5], s['1'], u[1], u[4], u[5], big[300], big[301], ('ab' + 'cd')[3]]; delete String.prototype[5]; r.push(s[5]); String(r)"###), r###"a,c,,proto,,,b,é,o,proto,y,,d,"###);
}

#[test]
fn number_keys_on_objects() {
    assert_eq!(run(r###"var o = {}; o[3] = 'a'; o[0] = 'z'; o[1023] = 'b'; o[1024] = 'c'; o[123456789] = 'd'; o[2 ** 53] = 'e'; o[1.5] = 'f'; o[-0] = 'g'; var r = [Object.keys(o).join('|'), o['3'], o[1023], o['1024'], o[123456789], o['9007199254740992'], o['1.5'], o[0], 3 in o, '1023' in o, o.hasOwnProperty(1024)]; String(r)"###), r###"0|3|1023|1024|123456789|9007199254740992|1.5,a,b,c,d,e,f,g,true,true,true"###);
}

#[test]
fn for_in_with_changes() {
    assert_eq!(run(r###"var o = { a: 1, b: 2, c: 3, d: 4 }; var seen = []; for (var k in o) { seen.push(k); if (k === 'a') { delete o.c; o.e = 5; } } var arr = ['x', 'y']; arr.extra = 1; for (var i in arr) seen.push(i); for (var j in 'hi') seen.push(j); var nested = []; var p = { x: 1, y: 2 }; for (var m in p) for (var n in p) nested.push(m + n); function Base() { this.own = 1; } Base.prototype.inherited = 2; for (var z in new Base()) seen.push(z); String([seen.join(''), nested.join(' ')])"###), r###"abd01extra01owninherited,xx xy yx yy"###);
}

#[test]
fn script_iterator_results() {
    assert_eq!(run(r###"function make(results) { var i = 0; return { [Symbol.iterator]() { return this; }, next() { return results[i++]; } }; } var out = []; for (var v of make([{ value: 1, done: false }, { value: 2, done: 0 }, { value: 3, done: 'yes' }])) out.push(v); for (var w of make([{ done: false, value: 'rev' }, { done: true, value: 'end' }])) out.push(w); var getterDone = { value: 'g', get done() { out.push('get'); return true; } }; for (var x of make([getterDone])) out.push(x); try { for (var y of make([5])) ; } catch (e) { out.push(e.constructor.name); } var proto = Object.create({ done: true }); proto.value = 'p'; for (var z of make([proto])) out.push(z); String(out)"###), r###"1,2,rev,get,TypeError"###);
}

#[test]
fn spread_and_destructure_iterators() {
    assert_eq!(run(r###"function* g() { yield 1; yield 2; return 3; } var [a, b, c = 'def'] = g(); var m = new Map([[1, 'one']]); var s = new Set('aab'); String([a, b, c, [...m.keys()], [...m.values()], [...s].join(''), Array.from('xyz').join('-'), Math.max(...[3, 9, 4])])"###), r###"1,2,def,1,one,ab,x-y-z,9"###);
}
