//! Round 45: sparse arrays (lengths and indices up to 2^32 - 1 without dense storage),
//! key order for frozen arrays and String objects, for-in on defined elements,
//! toExponential/toPrecision rounding of exact halves, Reflect.set with another
//! receiver, ToPropertyKey before the descriptor in defineProperty, the immutable
//! prototype of Object.prototype, unmapped arguments for non-simple parameters, and
//! construct through a proxy without a construct trap. Expected values are what Node prints.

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
fn sparse_length_and_push_limit() {
    assert_eq!(run(r###"var r = []; var x = []; x.length = 4294967295; r.push(x.length, x.push()); try { x.push('x'); } catch (e) { r.push(e.constructor.name); } r.push(x[4294967295], x.length); try { [].length = 4294967296; } catch (e) { r.push(e.constructor.name); } String(r)"###), r###"4294967295,4294967295,RangeError,x,4294967295,RangeError"###);
}

#[test]
fn sparse_index_search_near_end() {
    assert_eq!(run(r###"var a = new Array(0, 1); a[4294967294] = 2; a[4294967295] = 3; a[4294967296] = 4; String([a.length, a.indexOf(2, 4294967290), a.indexOf(3, 4294967290), a[1], Object.keys(a).join('/'), Array.isArray(a), Object.prototype.toString.call(a)])"###), r###"4294967295,4294967294,-1,1,0/1/4294967294/4294967295/4294967296,true,[object Array]"###);
}

#[test]
fn sparse_truncate_and_keys() {
    assert_eq!(run(r###"var d = [1, 2, 3]; d[20000000] = 4; var r = [d.length, d[2], d[20000000], JSON.stringify(Object.keys(d))]; d.length = 2; r.push(d.length, d.join('-'), JSON.stringify(d)); var ks = []; for (var k in d) ks.push(k); r.push(ks.join('/')); String(r)"###), r###"20000001,3,4,["0","1","2","20000000"],2,1-2,[1,2],0/1"###);
}

#[test]
fn sparse_define_length_and_frozen() {
    assert_eq!(run(r###"var r = []; var e = []; Object.defineProperties(e, { length: { value: 4294967294 } }); r.push(e.length); var f = []; Object.defineProperty(f, 'length', { value: 4294967295, writable: false }); r.push(f.length); f[5] = 1; r.push(5 in f); try { (function () { 'use strict'; f[4294967294] = 1; })(); } catch (x) { r.push(x.constructor.name); } String(r)"###), r###"4294967294,4294967295,true"###);
}

#[test]
fn sparse_nonconfigurable_blocks_truncation() {
    assert_eq!(run(r###"var g = [0, 1]; Object.defineProperty(g, 3000000000, { value: 'v', configurable: false }); var r = [g.length]; g.length = 5; r.push(g.length, g[3000000000]); String(r)"###), r###"3000000001,3000000001,v"###);
}

#[test]
fn large_id_as_index_stays_cheap() {
    assert_eq!(run(r###"var ids = []; ids[123456789] = 'u'; var fz = []; fz[4000000000] = 9; Object.freeze(fz); fz[4000000001] = 1; String([ids.length, ids[123456789], Object.isFrozen(fz), fz.length, new Array(4294967295).length, 0 in new Array(4294967295)])"###), r###"123456790,u,true,4000000001,4294967295,false"###);
}

#[test]
fn frozen_array_and_string_key_order() {
    assert_eq!(run(r###"var s = new String('abc'); s[5] = 'de'; s.x = 1; String([Object.getOwnPropertyNames(Object.freeze([1])).join('/'), Object.getOwnPropertyNames(s).join('/')])"###), r###"0/length,0/1/2/5/length/x"###);
}

#[test]
fn for_in_skips_non_enumerable_element() {
    assert_eq!(run(r###"var arr = []; Object.defineProperties(arr, { '0': { value: 1001, writable: true, configurable: true } }); var seen = []; for (var i in arr) seen.push(i); String([arr.hasOwnProperty('0'), seen.length, arr[0]])"###), r###"true,0,1001"###);
}

#[test]
fn to_exponential_rounds_halves_up() {
    assert_eq!(run(r###"String([(25).toExponential(0), (12.5).toExponential(1), (1.25).toExponential(1), (-25).toExponential(0), (9.5).toExponential(0), (99.5).toExponential(1), (0.125).toExponential(1), (1.45).toExponential(1), (123.456).toExponential(20)])"###), r###"3e+1,1.3e+1,1.3e+0,-3e+1,1e+1,1.0e+2,1.3e-1,1.4e+0,1.23456000000000003070e+2"###);
}

#[test]
fn to_precision_rounds_halves_up() {
    assert_eq!(run(r###"String([(25).toPrecision(1), (1.25).toPrecision(2), (-1.25).toPrecision(2), (0.000125).toPrecision(2), (9.5).toPrecision(1), (123.456).toPrecision(4), (2.5).toPrecision(1), (1.005).toPrecision(3), (123456).toPrecision(2)])"###), r###"3e+1,1.3,-1.3,0.00013,1e+1,123.5,3,1.00,1.2e+5"###);
}

#[test]
fn reflect_set_with_other_receiver() {
    assert_eq!(run(r###"var receiver = {}; var fn = function () {}; Object.defineProperty(receiver, 'p', { set: fn }); var o1 = {}; var r = [Reflect.set(o1, 'p', 42, receiver), Object.getOwnPropertyDescriptor(receiver, 'p').set === fn, o1.hasOwnProperty('p')]; var ro = {}; Object.defineProperty(ro, 'q', { value: 1, writable: false, configurable: true }); r.push(Reflect.set({}, 'q', 2, ro), ro.q); var fine = {}; r.push(Reflect.set({}, 'z', 3, fine), fine.z); String(r)"###), r###"false,true,false,false,1,true,3"###);
}

#[test]
fn define_property_key_first() {
    assert_eq!(run(r###"var log = []; var key = { toString: function () { log.push('key'); return 'k'; } }; var desc = { get value() { log.push('value'); return 1; } }; var o = {}; Object.defineProperty(o, key, desc); Reflect.defineProperty(o, { toString: function () { log.push('key2'); return 'k2'; } }, { get enumerable() { log.push('enum'); return true; } }); try { Reflect.defineProperty({}, { toString: function () { throw new RangeError('x'); } }); } catch (e) { log.push(e.constructor.name); } String(log)"###), r###"key,value,key2,enum,RangeError"###);
}

#[test]
fn object_prototype_proto_is_immutable() {
    assert_eq!(run(r###"var r = []; try { Object.setPrototypeOf(Object.prototype, Object.create(null)); r.push('no'); } catch (e) { r.push(e.constructor.name); } r.push(Reflect.setPrototypeOf(Object.prototype, {}), Reflect.setPrototypeOf(Object.prototype, null)); String(r)"###), r###"TypeError,false,true"###);
}

#[test]
fn unmapped_arguments_for_non_simple_params() {
    assert_eq!(run(r###"function strictArgs() { 'use strict'; return arguments; } var t = Object.getOwnPropertyDescriptor(strictArgs(), 'callee').get; function dflt(a = 0) { return arguments; } function rest(...a) { return arguments; } function destr({ a }) { return arguments; } function plain(a) { return arguments; } var ds = [dflt(), rest(), destr({})].map(function (x) { var d = Object.getOwnPropertyDescriptor(x, 'callee'); return d.get === t && d.set === t; }); String(ds.concat([typeof Object.getOwnPropertyDescriptor(plain(), 'callee').value]))"###), r###"true,true,true,function"###);
}

#[test]
fn construct_revoked_proxy_in_prototype_get() {
    assert_eq!(run(r###"var handle = Proxy.revocable(function () {}, { get: function (t, k) { handle.revoke(); } }); var r; try { new handle.proxy(); r = 'no'; } catch (e) { r = e.constructor.name; } r"###), r###"TypeError"###);
}
