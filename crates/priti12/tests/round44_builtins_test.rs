//! Round 44: built-in conformance fixes found by test262: Symbol.prototype[@@toPrimitive],
//! Math.hypot (no arguments is +0, no overflow), BigInt as a constructor that throws and
//! ToIndex for asIntN, Number.parseFloat/parseInt shared with the globals, argument checks
//! of Object.setPrototypeOf and groupBy, Object.values/entries re-reading each key's
//! descriptor, %StringIteratorPrototype%, and async generator methods that reject (never
//! throw) on a bad `this`. Expected values are what Node prints.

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
fn symbol_to_primitive_method() {
    assert_eq!(run(r###"var d = Object.getOwnPropertyDescriptor(Symbol.prototype, Symbol.toPrimitive); var s = Symbol('k'); var r = [typeof d.value, d.value.name, d.value.length, d.writable, d.enumerable, d.configurable, d.value.call(s) === s, d.value.call(Object(s), 'number') === s]; try { d.value.call({}); } catch (e) { r.push(e.constructor.name); } String(r)"###), r###"function,[Symbol.toPrimitive],1,false,false,true,true,true,TypeError"###);
}

#[test]
fn math_hypot_edges() {
    assert_eq!(run(r###"String([Object.is(Math.hypot(), 0), Math.hypot(3, 4), Math.hypot(1e200, 1e200) > 1e200, Math.hypot(1e-200, 1e-200) > 0, Math.hypot(NaN, Infinity), Math.hypot(NaN, 1), Object.is(Math.hypot(-0), 0), Math.hypot(-3)])"###), r###"true,5,true,true,Infinity,NaN,true,3"###);
}

#[test]
fn bigint_edges() {
    assert_eq!(run(r###"var r = [typeof BigInt, BigInt.asIntN(0.9, 1n), BigInt.asIntN(-0.9, 1n), BigInt.asIntN(true, 1n), BigInt.asUintN('2', 5n), Reflect.construct.length]; try { new BigInt(1); } catch (e) { r.push(e.constructor.name); } try { BigInt.prototype.toString(1); } catch (e) { r.push(e.constructor.name); } try { BigInt.asIntN(-1, 1n); } catch (e) { r.push(e.constructor.name); } String(r)"###), r###"function,0,0,-1,1,2,TypeError,TypeError,RangeError"###);
}

#[test]
fn number_parse_functions_are_shared() {
    assert_eq!(run(r###"String([Number.parseFloat === parseFloat, Number.parseInt === parseInt, Number.parseInt('12px'), Number.parseFloat('1.5e3x')])"###), r###"true,true,12,1500"###);
}

#[test]
fn set_prototype_of_and_group_by_checks() {
    assert_eq!(run(r###"var r = []; for (var f of [() => Object.setPrototypeOf(null, {}), () => Object.setPrototypeOf(undefined, null), () => Object.setPrototypeOf(1, 2), () => Object.groupBy([], null), () => Map.groupBy(null, x => x), () => Object.groupBy(null, x => x)]) { try { f(); r.push('ok'); } catch (e) { r.push(e.constructor.name); } } r.push(Object.setPrototypeOf(1, null), Object.keys(Object.groupBy([1, 2, 3], x => x % 2 ? 'odd' : 'even')).join()); String(r)"###), r###"TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,1,odd,even"###);
}

#[test]
fn object_values_rechecks_each_key() {
    assert_eq!(run(r###"var log = []; var o = { get a() { log.push('a'); delete this.c; Object.defineProperty(this, 'b', { enumerable: false }); return 1; }, b: 2, c: 3, d: 4 }; var v = Object.values(o); var o2 = { get a() { delete this.b; return 1; }, b: 2 }; var e = Object.entries(o2); String([v.join(), log.join(), e.length, e[0].join(':')])"###), r###"1,4,a,1,a:1"###);
}

#[test]
fn string_iterator_prototype() {
    assert_eq!(run(r###"var it = 'ab'[Symbol.iterator](); var proto = Object.getPrototypeOf(it); var r = [Object.prototype.toString.call(it), proto[Symbol.toStringTag], Object.getPrototypeOf(proto) === Object.getPrototypeOf(Object.getPrototypeOf([][Symbol.iterator]())), it.next().value, [...'hé'].length]; try { proto.next.call([].values()); } catch (e) { r.push(e.constructor.name); } String(r)"###), r###"[object String Iterator],String Iterator,true,a,2,TypeError"###);
}

#[test]
fn async_generator_bad_this_returns_promises() {
    assert_eq!(run(r###"var proto = Object.getPrototypeOf(async function* () {}.prototype); var r = []; for (var m of ['next', 'return', 'throw']) { for (var bad of [{}, 1, function* () {}()]) { try { var p = proto[m].call(bad); r.push(p instanceof Promise); p.catch(function () {}); } catch (e) { r.push('threw ' + e.constructor.name); } } } String(r)"###), r###"true,true,true,true,true,true,true,true,true"###);
}
