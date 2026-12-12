//! Multiple realms (the base for iframes), ShadowRealm, immutable ArrayBuffers and
//! the round-7 semantic fixes, end to end through the public `Vm` API.

use priti12::{Value, Vm};
use std::rc::Rc;

fn run(vm: &mut Vm, src: &str) -> String {
    match vm.eval(src) {
        Ok(v) => vm.display(&v),
        Err(e) => panic!("script failed: {e}\n--- source ---\n{src}"),
    }
}

fn val(src: &str) -> String {
    let mut vm = Vm::new();
    run(&mut vm, src)
}

/// The name of the error `src` throws (or "none").
fn throws(src: &str) -> String {
    val(&format!("try {{ {src}; 'none' }} catch (e) {{ e.name }}"))
}

/// A VM whose main realm sees a second realm's global as `other`.
fn two_realms() -> Vm {
    let mut vm = Vm::new();
    let main = vm.current_realm();
    let id = vm.create_realm().expect("create realm");
    assert_ne!(id, main);
    let other = vm.realm_global(id).expect("other global");
    let g = vm.realm_global(main).expect("main global");
    vm.define(g, Rc::from("other"), Value::Object(other));
    vm
}

// ---------------------------------------------------------------------------
// Realms

#[test]
fn realm_has_its_own_intrinsics() {
    let mut vm = two_realms();
    assert_eq!(run(&mut vm, "other.Array === Array"), "false");
    assert_eq!(run(&mut vm, "other.Object.prototype === Object.prototype"), "false");
    assert_eq!(run(&mut vm, "typeof other.Array.prototype.map"), "function");
    assert_eq!(run(&mut vm, "other.globalThis === other"), "true");
    assert_eq!(vm.realm_count(), 2);
}

#[test]
fn values_made_in_a_realm_use_its_prototypes() {
    let mut vm = two_realms();
    assert_eq!(run(&mut vm, "var a = new other.Array(1, 2); a instanceof Array"), "false");
    assert_eq!(run(&mut vm, "a instanceof other.Array"), "true");
    assert_eq!(run(&mut vm, "Array.isArray(a)"), "true");
    // Code compiled in the other realm creates objects there.
    assert_eq!(run(&mut vm, "Object.getPrototypeOf(other.eval('[]')) === other.Array.prototype"), "true");
    assert_eq!(run(&mut vm, "Object.getPrototypeOf(other.eval('({})')) === Object.prototype"), "false");
}

#[test]
fn errors_come_from_the_callee_realm() {
    let mut vm = two_realms();
    // A class constructor called without `new` throws a TypeError of its own realm.
    assert_eq!(run(&mut vm, "var C = other.eval('(class {})'); try { C() } catch (e) { e instanceof other.TypeError }"), "true");
    assert_eq!(run(&mut vm, "try { other.eval('null.x') } catch (e) { e.constructor === other.TypeError }"), "true");
}

#[test]
fn new_target_from_another_realm_falls_back_to_its_intrinsic() {
    let mut vm = two_realms();
    // GetPrototypeFromConstructor: a newTarget whose `prototype` is not an object uses
    // the intrinsic of newTarget's realm.
    let src = "var F = other.eval('(function () {})'); F.prototype = null; \
               Object.getPrototypeOf(Reflect.construct(Array, [], F)) === other.Array.prototype";
    assert_eq!(run(&mut vm, src), "true");
}

#[test]
fn species_from_another_realm_array_is_ignored() {
    let mut vm = two_realms();
    // ArraySpeciesCreate treats another realm's %Array% as undefined.
    assert_eq!(run(&mut vm, "var a = new other.Array(); Object.getPrototypeOf(Array.prototype.map.call(a, x => x)) === Array.prototype"), "true");
}

#[test]
fn many_realms_and_gc() {
    let mut vm = Vm::new();
    for _ in 0..20 {
        vm.create_realm().expect("create realm");
    }
    assert_eq!(vm.realm_count(), 21);
    // Allocate enough garbage to trigger collections; every realm must survive.
    run(&mut vm, "for (var i = 0; i < 20000; i++) { var o = { i, s: 'x' + i }; }");
    for id in 1..21u16 {
        let s = vm.with_realm(id, |vm| match vm.eval("[1, 2, 3].map(x => x * 2).join()") {
            Ok(v) => vm.display(&v),
            Err(e) => e,
        });
        assert_eq!(s, "2,4,6");
    }
}

// ---------------------------------------------------------------------------
// ShadowRealm

#[test]
fn shadow_realm_evaluate_primitives() {
    assert_eq!(val("new ShadowRealm().evaluate('1 + 2')"), "3");
    assert_eq!(val("new ShadowRealm().evaluate('\"a\" + \"b\"')"), "ab");
    assert_eq!(val("typeof new ShadowRealm().evaluate('Symbol()')"), "symbol");
    assert_eq!(val("var r = new ShadowRealm(); r.evaluate('globalThis.x = 5'); r.evaluate('x')"), "5");
    // Each ShadowRealm has its own global object.
    assert_eq!(val("globalThis.y = 1; new ShadowRealm().evaluate('typeof y')"), "undefined");
}

#[test]
fn shadow_realm_wraps_functions_and_blocks_objects() {
    assert_eq!(val("var f = new ShadowRealm().evaluate('(a, b) => a * b'); f(6, 7)"), "42");
    assert_eq!(val("var f = new ShadowRealm().evaluate('(function add(a, b) { return a + b })'); [f.name, f.length].join()"), "add,2");
    assert_eq!(throws("new ShadowRealm().evaluate('({})')"), "TypeError");
    assert_eq!(throws("new ShadowRealm().evaluate('[]')"), "TypeError");
    // Passing an object into a wrapped function is refused too.
    assert_eq!(throws("new ShadowRealm().evaluate('x => 1')({})"), "TypeError");
    // Functions passed in are wrapped and still callable.
    assert_eq!(val("var r = new ShadowRealm(); var call = r.evaluate('f => f(20)'); call(x => x + 1)"), "21");
}

#[test]
fn shadow_realm_errors() {
    assert_eq!(throws("new ShadowRealm().evaluate('let x = ;')"), "SyntaxError");
    // A function declaration completes with no value.
    assert_eq!(val("typeof new ShadowRealm().evaluate('function f() {}')"), "undefined");
    assert_eq!(throws("new ShadowRealm().evaluate('throw new Error(\"boom\")')"), "TypeError");
    assert_eq!(throws("new ShadowRealm().evaluate(1)"), "TypeError");
    assert_eq!(throws("ShadowRealm()"), "TypeError");
    assert_eq!(val("Object.prototype.toString.call(new ShadowRealm())"), "[object ShadowRealm]");
    assert_eq!(val("try { new ShadowRealm().evaluate('throw new Error(\"boom\")') } catch (e) { e instanceof TypeError }"), "true");
}

// ---------------------------------------------------------------------------
// Semantic fixes that came with realms

#[test]
fn sloppy_this_is_boxed() {
    assert_eq!(val("(function () { return typeof this }).call(5)"), "object");
    assert_eq!(val("(function () { 'use strict'; return typeof this }).call(5)"), "number");
    assert_eq!(val("(function () { return this === globalThis }).call(undefined)"), "true");
    assert_eq!(val("(function () { return this instanceof String }).call('s')"), "true");
}

#[test]
fn assignment_to_a_primitive_runs_setters_and_throws_in_strict_mode() {
    assert_eq!(
        val("var seen; Object.defineProperty(Number.prototype, 'p', { set(v) { 'use strict'; seen = typeof this + ':' + v }, configurable: true }); (5).p = 7; seen"),
        "number:7"
    );
    assert_eq!(throws("(function () { 'use strict'; var s = 'abc'; s.x = 1 })()"), "TypeError");
    // A sloppy setter sees the primitive boxed.
    assert_eq!(
        val("var seen; Object.defineProperty(Number.prototype, 'q', { set(v) { seen = typeof this }, configurable: true }); (5).q = 7; seen"),
        "object"
    );
    assert_eq!(val("var s = 'abc'; s.x = 1; typeof s.x"), "undefined");
}

#[test]
fn proxy_without_set_trap_defines_through_receiver_traps() {
    let src = "var log = []; var p = new Proxy({}, { defineProperty(t, k, d) { log.push(k); return Reflect.defineProperty(t, k, d) } }); \
               p.a = 1; log.join() + '|' + p.a";
    assert_eq!(val(src), "a|1");
}

#[test]
fn replaced_iterator_next_is_used() {
    let src = "var AIP = Object.getPrototypeOf([].values()); var vals = [1, 2, 3]; \
               AIP.next = function () { return { done: vals.length === 0, value: vals.pop() } }; \
               var ta = new Float64Array([0]); [ta.length, ta[0]].join()";
    assert_eq!(val(src), "3,3");
    assert_eq!(val("var AIP = Object.getPrototypeOf([].values()); AIP.next = () => ({ done: true }); [...[1, 2, 3]].length"), "0");
    assert_eq!(val("var AIP = Object.getPrototypeOf([].values()); AIP.next = () => ({ done: true }); Array.from([1, 2]).length"), "0");
}

// ---------------------------------------------------------------------------
// Immutable ArrayBuffer

#[test]
fn transfer_to_immutable() {
    assert_eq!(val("var a = new ArrayBuffer(4); var b = a.transferToImmutable(); [a.detached, b.immutable, b.byteLength, a.immutable].join()"), "true,true,4,false");
    assert_eq!(val("new ArrayBuffer(8).transferToImmutable(2).byteLength"), "2");
    assert_eq!(val("var u = new Uint8Array([1, 2, 3]); var b = u.buffer.transferToImmutable(); Array.from(new Uint8Array(b)).join()"), "1,2,3");
    assert_eq!(throws("var b = new ArrayBuffer(4).transferToImmutable(); b.transfer()"), "TypeError");
    assert_eq!(throws("var b = new ArrayBuffer(4).transferToImmutable(); b.transferToImmutable()"), "TypeError");
    assert_eq!(throws("var b = new ArrayBuffer(4, { maxByteLength: 8 }).transferToImmutable(); b.resize(2)"), "TypeError");
    assert_eq!(val("new ArrayBuffer(4, { maxByteLength: 8 }).transferToImmutable().resizable"), "false");
}

#[test]
fn slice_to_immutable() {
    assert_eq!(val("var u = new Uint8Array([1, 2, 3, 4, 5]); var b = u.buffer.sliceToImmutable(1, -1); [b.immutable, Array.from(new Uint8Array(b)).join(), u.buffer.detached].join('|')"), "true|2,3,4|false");
    assert_eq!(
        val("var s = new ArrayBuffer(10, { maxByteLength: 10 }); s.resize(5); var e = { valueOf() { return 4 } }; s.sliceToImmutable(0, e).byteLength"),
        "4"
    );
    assert_eq!(throws("var s = new ArrayBuffer(10, { maxByteLength: 10 }); s.sliceToImmutable(0, { valueOf() { s.resize(2); return 6 } })"), "RangeError");
}

#[test]
fn immutable_views_refuse_writes() {
    let setup = "var ta = new Uint8Array(new Uint8Array([1, 2, 3]).buffer.transferToImmutable());";
    assert_eq!(val(&format!("{setup} ta[0] = 9; ta[0]")), "1");
    assert_eq!(throws(&format!("{setup} (function () {{ 'use strict'; ta[0] = 9 }})()")), "TypeError");
    assert_eq!(val(&format!("{setup} Reflect.set(ta, 0, 9)")), "false");
    assert_eq!(val(&format!("{setup} Reflect.set(ta, 10, 9)")), "false");
    assert_eq!(val(&format!("{setup} var d = Object.getOwnPropertyDescriptor(ta, 0); [d.writable, d.configurable, d.enumerable].join()")), "false,false,true");
    assert_eq!(val(&format!("{setup} [Object.isFrozen(ta), Object.isFrozen(Object.preventExtensions(ta))].join()")), "false,true");
    for m in ["ta.fill(0)", "ta.set([5])", "ta.copyWithin(0, 1)", "ta.sort()", "ta.reverse()", "ta.setFromHex('ff')"] {
        assert_eq!(throws(&format!("{setup} {m}")), "TypeError", "{m}");
    }
    // Reading methods still work.
    assert_eq!(val(&format!("{setup} ta.map(x => x * 2).join()")), "2,4,6");
    assert_eq!(val(&format!("{setup} ta.toReversed().join()")), "3,2,1");
    assert_eq!(val(&format!("{setup} ta.subarray(1).join()")), "2,3");
    assert_eq!(throws("var dv = new DataView(new ArrayBuffer(4).transferToImmutable()); dv.setInt8(0, 1)"), "TypeError");
    assert_eq!(val("var dv = new DataView(new ArrayBuffer(4).transferToImmutable()); dv.getInt8(0)"), "0");
    assert_eq!(throws("Atomics.store(new Int32Array(new ArrayBuffer(8).transferToImmutable()), 0, 1)"), "TypeError");
}

#[test]
fn define_property_on_immutable_element() {
    let setup = "var ta = new Uint8Array(new Uint8Array([7]).buffer.transferToImmutable());";
    assert_eq!(val(&format!("{setup} Reflect.defineProperty(ta, '0', {{ value: 7 }})")), "true");
    assert_eq!(val(&format!("{setup} Reflect.defineProperty(ta, '0', {{ value: 8 }})")), "false");
    assert_eq!(val(&format!("{setup} Reflect.defineProperty(ta, '0', {{ writable: true }})")), "false");
    assert_eq!(val(&format!("{setup} Reflect.defineProperty(ta, '0', {{ configurable: false, writable: false, enumerable: true }})")), "true");
}

#[test]
fn typed_array_ctor_reads_arguments_before_checking_detach() {
    assert_eq!(throws("var b = new ArrayBuffer(8); new Uint8Array(b, { valueOf() { b.transfer(); return 0 } })"), "TypeError");
    assert_eq!(throws("var b = new ArrayBuffer(8); new Uint8Array(b, 0, { valueOf() { b.transfer(); return 1 } })"), "TypeError");
    assert_eq!(val("new Uint8Array(new ArrayBuffer(8), 2, 3).length"), "3");
}
