//! Iterator, Iterator.from, the lazy and eager helpers, Iterator.concat / zip / zipKeyed,
//! chunks / windows / includes / join: behaviour, closing order, re-entrancy and GC safety.

use priti12::Vm;

fn val(src: &str) -> String {
    let mut vm = Vm::new();
    match vm.eval(src) {
        Ok(v) => vm.display(&v),
        Err(e) => panic!("script failed: {e}\n--- source ---\n{src}"),
    }
}

/// Runs a deeply nested script on its own thread. Debug builds use several times more
/// Rust stack per level than release builds (which the default budget is tuned for), so
/// there the thread and the VM's native stack budget grow by the same factor.
fn deep_val(src: &'static str) -> String {
    const SCALE: usize = if cfg!(debug_assertions) { 8 } else { 1 };
    std::thread::Builder::new()
        .stack_size(4 * 1024 * 1024 * SCALE)
        .spawn(move || {
            let mut vm = Vm::new();
            if SCALE > 1 {
                vm.set_native_stack_limit(640 * 1024 * SCALE);
            }
            match vm.eval(src) {
                Ok(v) => vm.display(&v),
                Err(e) => panic!("script failed: {e}\n--- source ---\n{src}"),
            }
        })
        .expect("spawn")
        .join()
        .expect("script thread crashed")
}

fn err(src: &str) -> String {
    let mut vm = Vm::new();
    match vm.eval(src) {
        Ok(v) => panic!("expected an error, got {}", vm.display(&v)),
        Err(e) => e,
    }
}

const LOGGING: &str = r#"
var log = [];
function counter(n, name) {
  var i = 0;
  return {
    __proto__: Iterator.prototype,
    next() { log.push(name + '.next'); return i < n ? { value: i++, done: false } : { value: undefined, done: true }; },
    return() { log.push(name + '.return'); return {}; },
  };
}
"#;

#[test]
fn iterator_is_an_abstract_class() {
    assert!(err("new Iterator()").contains("TypeError"));
    assert!(err("Iterator()").contains("TypeError"));
    assert_eq!(val("class C extends Iterator {}; var c = new C(); (c instanceof Iterator) + ',' + (typeof c.map)"), "true,function");
    assert_eq!(val("Object.getPrototypeOf(Iterator.prototype) === Object.prototype"), "true");
    assert_eq!(val("Iterator.prototype === Object.getPrototypeOf(Object.getPrototypeOf([].values()))"), "true");
}

#[test]
fn prototype_accessors_ignore_the_prototype_itself() {
    assert_eq!(val("Iterator.prototype.constructor === Iterator && Iterator.prototype[Symbol.toStringTag] === 'Iterator'"), "true");
    assert!(err("'use strict'; Iterator.prototype.constructor = 1").contains("TypeError"));
    assert_eq!(val("var o = Object.create(Iterator.prototype); o.constructor = 5; Object.getOwnPropertyDescriptor(o, 'constructor').value"), "5");
    assert_eq!(val("var o = Object.create(Iterator.prototype); o[Symbol.toStringTag] = 'X'; String(o)"), "[object X]");
    assert_eq!(val("Object.prototype.toString.call([].values().map(x => x))"), "[object Iterator Helper]");
}

#[test]
fn lazy_helpers_produce_the_right_values() {
    assert_eq!(val("[1,2,3,4].values().map(x => x * 2).toArray().join()"), "2,4,6,8");
    assert_eq!(val("[1,2,3,4].values().filter(x => x % 2).toArray().join()"), "1,3");
    assert_eq!(val("[1,2,3,4].values().take(2).toArray().join()"), "1,2");
    assert_eq!(val("[1,2,3,4].values().drop(2).toArray().join()"), "3,4");
    assert_eq!(val("[1,2].values().flatMap(x => [x, x * 10]).toArray().join()"), "1,10,2,20");
    assert_eq!(val("['a','b'].values().map((x, i) => x + i).toArray().join()"), "a0,b1");
    assert_eq!(val("[1,2,3].values().drop(Infinity).toArray().length"), "0");
    assert_eq!(val("[1,2,3].values().take(Infinity).toArray().length"), "3");
}

#[test]
fn helpers_are_lazy_and_count_calls() {
    let src = format!(
        "{LOGGING} var h = counter(5, 'u').map(x => {{ log.push('map ' + x); return x; }}); log.push('made');
         h.next(); h.next(); log.join()"
    );
    assert_eq!(val(&src), "made,u.next,map 0,u.next,map 1");
}

#[test]
fn eager_helpers() {
    assert_eq!(val("[1,2,3].values().reduce((a, b) => a + b)"), "6");
    assert_eq!(val("[1,2,3].values().reduce((a, b) => a + b, 10)"), "16");
    assert!(err("[].values().reduce((a, b) => a + b)").contains("TypeError"));
    assert_eq!(val("var s = 0; [1,2,3].values().forEach(x => s += x); s"), "6");
    assert_eq!(val("[1,2,3].values().some(x => x > 2)"), "true");
    assert_eq!(val("[1,2,3].values().every(x => x > 0)"), "true");
    assert_eq!(val("[1,2,3].values().find(x => x > 1)"), "2");
    assert_eq!(val("[1,NaN,3].values().includes(NaN)"), "true");
    assert_eq!(val("[1,2,3].values().includes(1, 1)"), "false");
    assert_eq!(val("['a', null, 'b', undefined].values().join('-')"), "a--b-");
}

#[test]
fn short_circuiting_closes_the_iterator() {
    let src = format!("{LOGGING} counter(5, 'u').some(x => x === 1); log.join()");
    assert_eq!(val(&src), "u.next,u.next,u.return");
    let src = format!("{LOGGING} counter(5, 'u').find(x => x === 0); log.join()");
    assert_eq!(val(&src), "u.next,u.return");
    let src = format!("{LOGGING} counter(2, 'u').every(x => true); log.join()");
    assert_eq!(val(&src), "u.next,u.next,u.next");
}

#[test]
fn a_throwing_callback_closes_the_underlying_iterator() {
    let src = format!(
        "{LOGGING} var h = counter(5, 'u').map(x => {{ throw new RangeError('boom'); }});
         try {{ h.next(); }} catch (e) {{ log.push(e.name); }}
         var after = h.next(); log.push(String(after.done)); log.join()"
    );
    assert_eq!(val(&src), "u.next,u.return,RangeError,true");
}

#[test]
fn bad_arguments_close_the_receiver_before_reading_next() {
    let src = format!("{LOGGING} try {{ counter(1, 'u').map(1); }} catch (e) {{ log.push(e.name); }} log.join()");
    assert_eq!(val(&src), "u.return,TypeError");
    let src = format!("{LOGGING} try {{ counter(1, 'u').take(-1); }} catch (e) {{ log.push(e.name); }} log.join()");
    assert_eq!(val(&src), "u.return,RangeError");
    let src = format!("{LOGGING} try {{ counter(1, 'u').chunks(1.5); }} catch (e) {{ log.push(e.name); }} log.join()");
    assert_eq!(val(&src), "u.return,TypeError");
    let src = format!("{LOGGING} try {{ counter(1, 'u').windows(2, 'nope'); }} catch (e) {{ log.push(e.name); }} log.join()");
    assert_eq!(val(&src), "u.return,TypeError");
}

#[test]
fn return_before_start_closes_and_completes() {
    let src = format!(
        "{LOGGING} var h = counter(3, 'u').filter(x => true); var r = h.return();
         log.push(r.done); log.push(h.next().done); log.join()"
    );
    assert_eq!(val(&src), "u.return,true,true");
}

#[test]
fn flat_map_closes_inner_then_outer() {
    let src = format!(
        "{LOGGING} var h = counter(3, 'outer').flatMap(x => counter(2, 'inner'));
         h.next(); h.return(); log.join()"
    );
    assert_eq!(val(&src), "outer.next,inner.next,inner.return,outer.return");
}

#[test]
fn reentering_a_running_helper_throws() {
    let src = r#"
      var h;
      var it = { __proto__: Iterator.prototype, next() { return h.next(); } };
      h = it.map(x => x);
      try { h.next(); 'no' } catch (e) { e instanceof TypeError ? 'TypeError' : String(e) }
    "#;
    assert_eq!(val(src), "TypeError");
}

#[test]
fn iterator_from_wraps_plain_iterators_only() {
    assert_eq!(val("var a = [1].values(); Iterator.from(a) === a"), "true");
    assert_eq!(val("Iterator.from('ab').toArray().join()"), "a,b");
    assert_eq!(
        val("var plain = { i: 0, next() { return this.i < 2 ? { value: this.i++, done: false } : { done: true }; } };
             var w = Iterator.from(plain); (w !== plain) + ':' + w.map(x => x + 1).toArray().join()"),
        "true:1,2"
    );
    assert_eq!(val("var w = Iterator.from({ next() { return { done: true }; } }); var r = w.return(); r.done"), "true");
    assert!(err("Iterator.from(5)").contains("TypeError"));
}

#[test]
fn concat_runs_each_iterable_in_turn() {
    assert_eq!(val("Iterator.concat([1, 2], new Set([3]), new Map([[4, 5]]).keys()).toArray().join()"), "1,2,3,4");
    assert_eq!(val("Iterator.concat().next().done"), "true");
    assert!(err("Iterator.concat(1)").contains("TypeError"));
    assert!(err("Iterator.concat({})").contains("TypeError"));
}

#[test]
fn zip_modes() {
    assert_eq!(val("JSON.stringify(Iterator.zip([[1, 2, 3], ['a', 'b']]).toArray())"), r#"[[1,"a"],[2,"b"]]"#);
    assert_eq!(
        val("JSON.stringify(Iterator.zip([[1, 2, 3], ['a']], { mode: 'longest', padding: [0, 'z'] }).toArray())"),
        r#"[[1,"a"],[2,"z"],[3,"z"]]"#
    );
    assert!(err("Iterator.zip([[1, 2], [1]], { mode: 'strict' }).toArray()").contains("TypeError"));
    assert_eq!(val("Iterator.zip([[1, 2], [3, 4]], { mode: 'strict' }).toArray().length"), "2");
    assert!(err("Iterator.zip([['a']], { mode: 'bogus' })").contains("TypeError"));
    assert!(err("Iterator.zip(['ab'])").contains("TypeError"));
}

#[test]
fn zip_keyed_builds_null_prototype_records() {
    assert_eq!(
        val("var r = Iterator.zipKeyed({ a: [1, 2], b: ['x', 'y'] }).toArray(); JSON.stringify(r) + ':' + Object.getPrototypeOf(r[0])"),
        r#"[{"a":1,"b":"x"},{"a":2,"b":"y"}]:null"#
    );
    assert_eq!(
        val("JSON.stringify(Iterator.zipKeyed({ a: [1], b: [1, 2] }, { mode: 'longest', padding: { a: 9 } }).toArray())"),
        r#"[{"a":1,"b":1},{"a":9,"b":2}]"#
    );
}

#[test]
fn zip_closes_the_others_when_one_finishes_first() {
    let src = format!("{LOGGING} Iterator.zip([counter(1, 'a'), counter(5, 'b')]).toArray(); log.join()");
    assert_eq!(val(&src), "a.next,b.next,a.next,b.return");
}

#[test]
fn chunks_and_windows() {
    assert_eq!(val("JSON.stringify([1,2,3,4,5].values().chunks(2).toArray())"), "[[1,2],[3,4],[5]]");
    assert_eq!(val("JSON.stringify([1,2,3,4].values().windows(2).toArray())"), "[[1,2],[2,3],[3,4]]");
    assert_eq!(val("JSON.stringify([1].values().windows(3).toArray())"), "[]");
    assert_eq!(val("JSON.stringify([1].values().windows(3, 'allow-partial').toArray())"), "[[1]]");
    assert!(err("[].values().chunks(0)").contains("RangeError"));
    assert!(err("[].values().chunks('2')").contains("TypeError"));
}

#[test]
fn dispose_calls_return() {
    let src = format!("{LOGGING} counter(1, 'u')[Symbol.dispose](); log.join()");
    assert_eq!(val(&src), "u.return");
}

#[test]
fn generators_feed_helpers() {
    assert_eq!(val("function* g() { let i = 0; while (true) yield i++; } g().filter(x => x % 3 === 0).map(x => x * x).take(4).toArray().join()"), "0,9,36,81");
}

#[test]
fn helpers_survive_garbage_collection() {
    let mut vm = Vm::new();
    vm.eval(
        "var h = Iterator.zip([[1, 2, 3].values().map(x => ({ v: x })), Iterator.concat([10, 20, 30])]);
         var w = [1, 2, 3, 4].values().windows(2);
         var first = h.next().value; w.next();",
    )
    .unwrap();
    vm.collect_garbage();
    vm.eval("var junk = []; for (var i = 0; i < 20000; i++) junk.push({ i: i }); junk = null;").unwrap();
    vm.collect_garbage();
    let v = vm.eval("JSON.stringify([first, h.next().value, h.next().value, h.next().done, w.next().value])").unwrap();
    assert_eq!(vm.display(&v), r#"[[{"v":1},10],[{"v":2},20],[{"v":3},30],true,[2,3]]"#);
}

#[test]
fn long_chains_and_large_inputs_stay_fast() {
    let start = std::time::Instant::now();
    let src = "var a = []; for (var i = 0; i < 200000; i++) a.push(i);
               a.values().map(x => x + 1).filter(x => x % 2 === 0).drop(10).take(50000).reduce((s, x) => s + x, 0)";
    assert_eq!(val(src), "2501050000");
    let src2 = "var it = [1].values(); for (var i = 0; i < 150; i++) it = it.map(x => x + 1); it.toArray()[0]";
    assert_eq!(deep_val(src2), "151");
    // Absurdly deep chains must fail with a catchable RangeError, never overflow the Rust stack.
    let src3 = "var it = [1].values(); for (var i = 0; i < 5000; i++) it = it.map(x => x + 1);
                try { it.toArray(); 'no error' } catch (e) { e instanceof RangeError ? 'range' : String(e) }";
    assert_eq!(deep_val(src3), "range");
    assert!(start.elapsed().as_secs() < 20, "iterator helpers took {:?}", start.elapsed());
}

#[test]
fn hostile_inputs_do_not_crash() {
    for src in [
        "Iterator.prototype.map.call(null, x => x)",
        "Iterator.prototype.next",
        "[].values().map(x => x).next.call({})",
        "[].values().map(x => x).return.call(5)",
        "Iterator.zip(null)",
        "Iterator.zipKeyed(1)",
        "Iterator.zip([], 5)",
        "Iterator.from(null)",
        "({ __proto__: Iterator.prototype, next: 1 }).map(x => x).next()",
        "({ __proto__: Iterator.prototype, next() { return 1; } }).toArray()",
        "new Proxy({}, { get() { throw 1; } }).toString()",
        "Iterator.prototype.toArray.call(new Proxy({}, { get() { throw new Error('trap'); } }))",
    ] {
        let mut vm = Vm::new();
        let _ = vm.eval(src);
    }
}

#[test]
fn call_apply_and_reflect_apply_recurse_deeply() {
    let src = "function f(n) { return n === 0 ? 0 : 1 + f.call(null, n - 1); } f(5000)";
    assert_eq!(val(src), "5000");
    let src = "function g(n) { return n === 0 ? 0 : 1 + g.apply(null, [n - 1]); } g(5000)";
    assert_eq!(val(src), "5000");
    let src = "function h(n) { return n === 0 ? 0 : 1 + Reflect.apply(h, null, [n - 1]); } h(5000)";
    assert_eq!(val(src), "5000");
    let src = "function r(n) { return r.call(null, n + 1); } try { r(0) } catch (e) { e instanceof RangeError }";
    assert_eq!(val(src), "true");
}

#[test]
fn call_apply_error_messages() {
    let src = "try { Function.prototype.call.call(1) } catch (e) { e instanceof TypeError }";
    assert_eq!(val(src), "true");
    let src = "try { Function.prototype.apply.call({}, null, []) } catch (e) { e instanceof TypeError }";
    assert_eq!(val(src), "true");
    let src = "try { Reflect.apply(5, null, []) } catch (e) { e instanceof TypeError }";
    assert_eq!(val(src), "true");
    let src = "try { (function(){}).apply(null, 5) } catch (e) { e instanceof TypeError }";
    assert_eq!(val(src), "true");
    let src = "function t() { return this.x + arguments.length; } t.call({x: 3}, 1, 2)";
    assert_eq!(val(src), "5");
    let src = "Math.max.apply(null, [1, 9, 4])";
    assert_eq!(val(src), "9");
}
