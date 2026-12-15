//! Binary data: `ArrayBuffer`, `SharedArrayBuffer`, `Atomics`, the `%TypedArray%`
//! methods and the typed-array exotic object, checked against the spec's observable
//! step order (conversions that detach or shrink the buffer, `@@species`, numeric keys).

use priti12::Vm;

fn val(src: &str) -> String {
    let mut vm = Vm::new();
    match vm.eval(src) {
        Ok(v) => vm.display(&v),
        Err(e) => panic!("script failed: {e}\n--- source ---\n{src}"),
    }
}

/// The name of the error `src` throws (or "none").
fn throws(src: &str) -> String {
    let wrapped = format!("try {{ {src}; 'none' }} catch (e) {{ e.name }}");
    val(&wrapped)
}

#[test]
fn shared_array_buffer_basics() {
    assert_eq!(val("var s = new SharedArrayBuffer(8); s.byteLength"), "8");
    assert_eq!(val("Object.prototype.toString.call(new SharedArrayBuffer(1))"), "[object SharedArrayBuffer]");
    assert_eq!(val("var g = new SharedArrayBuffer(2, { maxByteLength: 8 }); g.grow(6); g.byteLength + ',' + g.growable"), "6,true");
    assert_eq!(throws("new SharedArrayBuffer(2, { maxByteLength: 4 }).grow(1)"), "RangeError");
    assert_eq!(val("new SharedArrayBuffer(8).slice(2, 6).byteLength"), "4");
    // Copying out of a shared buffer locks its block once at a time (these used to deadlock).
    assert_eq!(val("var s = new Int8Array(new SharedArrayBuffer(4)); s[2] = 7; var t = new Int8Array(4); t.set(s.subarray(1, 3)); t.join()"), "0,7,0,0");
    // A shared buffer is not an ArrayBuffer.
    assert_eq!(throws("ArrayBuffer.prototype.slice.call(new SharedArrayBuffer(4))"), "TypeError");
}

#[test]
fn atomics_read_modify_write() {
    let src = "var ta = new Int32Array(new SharedArrayBuffer(16));
        var r = [Atomics.add(ta, 0, 5), Atomics.sub(ta, 0, 2), Atomics.load(ta, 0),
                 Atomics.or(ta, 1, 6), Atomics.and(ta, 1, 3), Atomics.xor(ta, 1, 1), Atomics.load(ta, 1),
                 Atomics.exchange(ta, 2, 9), Atomics.compareExchange(ta, 2, 9, 4), Atomics.load(ta, 2),
                 Atomics.store(ta, 3, -0), Object.is(Atomics.store(ta, 3, -0), 0)];
        r.join()";
    assert_eq!(val(src), "0,5,3,0,6,2,3,0,9,4,0,true");
    assert_eq!(val("var b = new BigInt64Array(4); Atomics.add(b, 0, 7n); Atomics.load(b, 0)"), "7n");
    assert_eq!(throws("Atomics.add(new Float64Array(2), 0, 1)"), "TypeError");
    assert_eq!(throws("Atomics.load(new Int32Array(2), 2)"), "RangeError");
    assert_eq!(val("Atomics.isLockFree(4)"), "true");
}

#[test]
fn atomics_wait_and_notify() {
    let src = "var ta = new Int32Array(new SharedArrayBuffer(8));
        [Atomics.wait(ta, 0, 1), Atomics.wait(ta, 0, 0, 0), Atomics.notify(ta, 0, 1)].join()";
    // An agent that may block (a worker) can wait...
    let mut vm = Vm::new();
    vm.set_can_block(true);
    let v = vm.eval(src).expect("wait in a blocking agent");
    assert_eq!(vm.display(&v), "not-equal,timed-out,0");
    // ...the main thread of a page cannot.
    assert_eq!(throws("Atomics.wait(new Int32Array(new SharedArrayBuffer(8)), 0, 0, 0)"), "TypeError");
    // Waiting needs a shared Int32Array or BigInt64Array.
    assert_eq!(throws("Atomics.wait(new Int32Array(4), 0, 0, 0)"), "TypeError");
    assert_eq!(val("var r = Atomics.waitAsync(new Int32Array(new SharedArrayBuffer(4)), 0, 1); r.async + ':' + r.value"), "false:not-equal");
}

#[test]
fn array_buffer_allocation_and_species() {
    assert_eq!(throws("new ArrayBuffer(-1)"), "RangeError");
    assert_eq!(val("new ArrayBuffer(-0.9).byteLength"), "0");
    let src = "class Big extends ArrayBuffer { static get [Symbol.species]() { return function () { return new ArrayBuffer(1); }; } }
        try { new Big(8).slice(0, 4); 'none' } catch (e) { e.name }";
    assert_eq!(val(src), "TypeError");
    assert_eq!(val("var a = new ArrayBuffer(4, { maxByteLength: 8 }); a.transfer(); a.resizable + ',' + a.detached"), "true,true");
}

#[test]
fn typed_array_methods_read_live_elements() {
    // A callback that detaches the buffer makes later reads undefined.
    let src = "var ta = new Uint8Array([1, 2, 3]), seen = [];
        ta.forEach(function (v, i) { seen.push(v); if (i === 0) ta.buffer.transfer(); });
        seen.join('|')";
    assert_eq!(val(src), "1||");
    assert_eq!(throws("var t = new Uint8Array(2); t.buffer.transfer(); t.map(x => x)"), "TypeError");
    assert_eq!(throws("new Uint8Array(2).forEach(1)"), "TypeError");
}

#[test]
fn typed_array_species() {
    let src = "class My extends Uint8Array {}
        var m = new My([1, 2, 3, 4]);
        [m.map(x => x * 2) instanceof My, m.filter(x => x > 2) instanceof My, m.slice(1) instanceof My,
         m.subarray(1) instanceof My, m.toReversed() instanceof My].join()";
    assert_eq!(val(src), "true,true,true,true,false");
    let mixed = "class Odd extends Uint8Array { static get [Symbol.species]() { return BigInt64Array; } }
        try { new Odd(2).slice(); 'none' } catch (e) { e.name }";
    assert_eq!(val(mixed), "TypeError");
}

#[test]
fn typed_array_copy_and_change_by_copy() {
    assert_eq!(val("new Int8Array([1,2,3,4,5]).copyWithin(0, 3).join()"), "4,5,3,4,5");
    assert_eq!(val("new Int8Array([1,2,3,4,5]).copyWithin(1, 0, 3).join()"), "1,1,2,3,5");
    assert_eq!(val("new Float64Array([3, NaN, -0, 0, -1]).toSorted().join()"), "-1,0,0,3,NaN");
    assert_eq!(val("Object.is(new Float64Array([0, -0]).sort()[0], -0)"), "true");
    assert_eq!(val("new Uint8Array([1,2,3]).with(-1, 9).join()"), "1,2,9");
    assert_eq!(throws("new Uint8Array(2).with(2, 0)"), "RangeError");
    assert_eq!(val("new BigInt64Array([3n, -1n, 2n]).toSorted().join()"), "-1,2,3");
    assert_eq!(val("var t = new Uint8Array([1,2,3,4]); t.set([9, 8], 2); t.join()"), "1,2,9,8");
    assert_eq!(val("var t = new Uint8Array([1,2,3,4]); t.set(t.subarray(0, 2), 1); t.join()"), "1,1,2,4");
    assert_eq!(throws("new Uint8Array(2).set([1, 2, 3])"), "RangeError");
    assert_eq!(val("new Uint16Array([1, 2]).toLocaleString()"), "1,2");
}

#[test]
fn typed_array_search() {
    assert_eq!(val("new Float32Array([NaN]).includes(NaN) + ',' + new Float32Array([NaN]).indexOf(NaN)"), "true,-1");
    assert_eq!(val("new Uint8Array([1, 2, 1]).lastIndexOf(1, -2)"), "0");
    assert_eq!(val("new Uint8Array([1, 2, 1]).lastIndexOf(1, undefined)"), "0");
    assert_eq!(val("new Uint8Array([5, 6]).at(-1)"), "6");
    assert_eq!(val("new Uint8Array([1, 2, 3]).findLastIndex(x => x < 3)"), "1");
}

#[test]
fn typed_array_iterators() {
    assert_eq!(val("[...new Uint8Array([7, 8]).entries()].join('|')"), "0,7|1,8");
    assert_eq!(val("Object.prototype.toString.call(new Uint8Array(1).keys())"), "[object Array Iterator]");
    assert_eq!(val("Uint8Array.prototype[Symbol.iterator] === Uint8Array.prototype.values"), "true");
    // An exhausted iterator stays done even if the array grows.
    let src = "var a = [1], it = a.values(); it.next(); it.next(); a.push(2); it.next().done";
    assert_eq!(val(src), "true");
    assert_eq!(throws("var t = new Uint8Array(2), it = t.values(); t.buffer.transfer(); it.next()"), "TypeError");
}

#[test]
fn typed_array_numeric_keys() {
    // Canonical numeric strings never reach the prototype chain.
    let src = "Object.prototype['1.5'] = 'proto'; Object.prototype['-0'] = 'proto';
        var t = new Uint8Array(2); [t['1.5'], t['-0'], '1.5' in t, '-0' in t, 'x1' in t].join()";
    assert_eq!(val(src), ",,false,false,false");
    assert_eq!(val("var t = new Uint8Array(1); t['-0'] = 5; t[0]"), "0");
    assert_eq!(val("var t = new Uint8Array(1); t[1.5] = 5; Object.keys(t).join()"), "0");
    // The value is converted even when the index is invalid.
    assert_eq!(throws("new Uint8Array(1)[5] = { valueOf() { throw new TypeError(); } }"), "TypeError");
    assert_eq!(val("var d = Object.getOwnPropertyDescriptor(new Uint8Array([4]), 0); [d.value, d.writable, d.enumerable, d.configurable].join()"), "4,true,true,true");
    assert_eq!(val("Reflect.defineProperty(new Uint8Array(1), 0, { value: 1, configurable: false })"), "false");
    assert_eq!(val("Reflect.defineProperty(new Uint8Array(1), 3, { value: 1 })"), "false");
    assert_eq!(val("var t = new Uint8Array(1); [delete t[0], delete t[3], delete t['1.5']].join()"), "false,true,true");
    // A typed array on the prototype chain ignores writes to invalid indices.
    let chain = "var o = Object.create(new Uint8Array(1)); o[5] = 1; o[0] = 2; [o.hasOwnProperty(5), o.hasOwnProperty(0)].join()";
    assert_eq!(val(chain), "false,true");
    assert_eq!(val("Reflect.set(new Uint8Array(1), 9, 1)"), "true");
}

#[test]
fn to_locale_string_invokes_to_string() {
    assert_eq!(val("'abc'.toLocaleString()"), "abc");
    assert_eq!(val("true.toLocaleString()"), "true");
    assert_eq!(val("[1, 'a', null, undefined, [2, 3]].toLocaleString()"), "1,a,,,2,3");
    assert_eq!(val("Array.prototype.toString.call({ join: () => 'J' })"), "J");
    assert_eq!(val("Array.prototype.toString.call({ join: 1 })"), "[object Object]");
}
