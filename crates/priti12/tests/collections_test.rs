//! Keyed collections and weak references: live `Map` / `Set` iteration, the ES2025 Set
//! methods' observable call order, the upsert methods, symbols as weak keys, and
//! `WeakRef` / `FinalizationRegistry` against the real collector.

use priti12::Vm;

fn eval(vm: &mut Vm, src: &str) -> String {
    match vm.eval(src) {
        Ok(v) => vm.display(&v),
        Err(e) => panic!("script failed: {e}\n--- source ---\n{src}"),
    }
}

fn val(src: &str) -> String {
    eval(&mut Vm::new(), src)
}

fn throws(src: &str) -> String {
    val(&format!("try {{ {src}; 'none' }} catch (e) {{ e.name }}"))
}

#[test]
fn map_iteration_is_live() {
    // Entries added during iteration are visited; deleted ones are skipped.
    let src = "var m = new Map([[1, 'a'], [2, 'b'], [3, 'c']]); var seen = [];
        for (var [k] of m) { seen.push(k); if (k === 1) { m.delete(2); m.set(4, 'd'); } }
        seen.join()";
    assert_eq!(val(src), "1,3,4");
    // forEach is live too, and a re-added key goes to the end.
    let src = "var m = new Map([[1, 0], [2, 0]]); var seen = [];
        m.forEach(function (v, k) { seen.push(k); if (k === 1 && seen.length === 1) { m.delete(1); m.set(1, 0); } });
        seen.join()";
    assert_eq!(val(src), "1,2,1");
    // clear() during iteration ends it, and an exhausted iterator stays done.
    let src = "var m = new Map([[1, 1], [2, 2]]); var it = m.keys(); it.next(); m.clear();
        var a = it.next().done; m.set(3, 3); a + ',' + it.next().done";
    assert_eq!(val(src), "true,true");
}

#[test]
fn set_iteration_is_live() {
    let src = "var s = new Set([1, 2]); var seen = [];
        for (var v of s) { seen.push(v); if (v < 5) s.add(v + 2); }
        seen.join()";
    assert_eq!(val(src), "1,2,3,4,5,6");
    let src = "var s = new Set(['a', 'b', 'c']); var e = s.entries(); s.delete('a');
        JSON.stringify([e.next().value, e.next().value, e.next().done])";
    assert_eq!(val(src), r#"[["b","b"],["c","c"],true]"#);
}

#[test]
fn iterator_prototypes() {
    assert_eq!(val("Object.prototype.toString.call(new Map().entries())"), "[object Map Iterator]");
    assert_eq!(val("Object.prototype.toString.call(new Set().values())"), "[object Set Iterator]");
    assert_eq!(val("Object.getPrototypeOf(new Map().keys()) === Object.getPrototypeOf(new Map().values())"), "true");
    assert_eq!(val("Object.getPrototypeOf(new Map().keys()) !== Object.getPrototypeOf(new Set().keys())"), "true");
    assert_eq!(val("Set.prototype.keys === Set.prototype.values && Set.prototype[Symbol.iterator] === Set.prototype.values"), "true");
    // next() checks its receiver's kind.
    assert_eq!(throws("Object.getPrototypeOf(new Map().keys()).next.call(new Set().values())"), "TypeError");
    assert_eq!(throws("Object.getPrototypeOf(new Set().keys()).next.call([].values())"), "TypeError");
}

#[test]
fn constructors_use_adder_and_close_iterators() {
    // The constructors call the (possibly overridden) set / add.
    let src = "var calls = 0; var orig = Map.prototype.set;
        Map.prototype.set = function (k, v) { calls++; return orig.call(this, k, v); };
        var m = new Map([[1, 2], [3, 4]]); Map.prototype.set = orig; calls + ',' + m.size";
    assert_eq!(val(src), "2,2");
    let src = "var orig = Set.prototype.add; Set.prototype.add = function (v) { return orig.call(this, v * 10); };
        var s = new Set([1, 2]); Set.prototype.add = orig; [...s].join()";
    assert_eq!(val(src), "10,20");
    // A non-object entry throws and closes the iterator.
    let src = "var closed = false; var it = { [Symbol.iterator]() { return { next() { return { value: 1, done: false }; }, return() { closed = true; return {}; } }; } };
        try { new Map(it); } catch (e) { var name = e.name; } name + ',' + closed";
    assert_eq!(val(src), "TypeError,true");
    assert_eq!(throws("var o = Map.prototype.set; Map.prototype.set = 1; try { new Map([]) } finally { Map.prototype.set = o }"), "TypeError");
    assert_eq!(val("Map[Symbol.species] === Map && Set[Symbol.species] === Set"), "true");
}

#[test]
fn set_methods() {
    let src = "var a = new Set([1, 2, 3]), b = new Set([2, 3, 4]);
        [[...a.union(b)], [...a.intersection(b)], [...a.difference(b)], [...a.symmetricDifference(b)],
         a.isSubsetOf(b), new Set([2]).isSubsetOf(a), a.isSupersetOf(new Set([1, 3])), a.isDisjointFrom(new Set([9]))]
        .map(String).join(' | ')";
    assert_eq!(val(src), "1,2,3,4 | 2,3 | 1 | 1,4 | false | true | true | true");
    // Set-like arguments: size, has and keys are read in that order, once.
    let src = "var log = []; var other = {
          get size() { log.push('size'); return 2; },
          get has() { log.push('has'); return function (v) { return v === 1; }; },
          get keys() { log.push('keys'); return function () { var i = 0; return { next() { return i < 2 ? { value: [1, 7][i++], done: false } : { done: true }; } }; }; } };
        var r = new Set([1, 2]).union(other); log.join() + ' -> ' + [...r].join()";
    assert_eq!(val(src), "size,has,keys -> 1,2,7");
    // A smaller receiver is walked with has(); a bigger one with keys().
    let src = "var used = []; var other = { size: 10, has(v) { used.push('has'); return true; }, keys() { used.push('keys'); return [].values(); } };
        new Set([1]).intersection(other); var big = { size: 0, has() { used.push('has'); }, keys() { used.push('keys'); return [].values(); } };
        new Set([1]).intersection(big); used.join()";
    assert_eq!(val(src), "has,keys");
    assert_eq!(throws("new Set().union({ size: NaN, has() {}, keys() {} })"), "TypeError");
    assert_eq!(throws("new Set().union({ size: -1, has() {}, keys() {} })"), "RangeError");
    assert_eq!(throws("new Set().union([1, 2])"), "TypeError");
    // -0 from keys() is stored as +0.
    assert_eq!(val("Object.is([...new Set().union({ size: 1, has() {}, keys() { return [-0].values(); } })][0], 0)"), "true");
    // isSupersetOf closes the iterator on an early false.
    let src = "var closed = 0; var other = { size: 1, has() {}, keys() { return { next() { return { value: 9, done: false }; }, return() { closed++; return {}; } }; } };
        new Set([1]).isSupersetOf(other) + ',' + closed";
    assert_eq!(val(src), "false,1");
}

#[test]
fn upsert_methods() {
    let src = "var m = new Map(); var a = m.getOrInsert('x', 1), b = m.getOrInsert('x', 2);
        var c = m.getOrInsertComputed('y', function (k) { return k + '!'; });
        var d = m.getOrInsertComputed('y', function () { throw new Error('no'); });
        [a, b, c, d, m.size].join()";
    assert_eq!(val(src), "1,1,y!,y!,2");
    assert_eq!(val("var m = new Map(); m.getOrInsertComputed(-0, function (k) { return Object.is(k, 0); })"), "true");
    assert_eq!(throws("new Map().getOrInsertComputed(1, 2)"), "TypeError");
    let src = "var w = new WeakMap(), k = {}; w.getOrInsert(k, 5) + w.getOrInsertComputed(k, function () { return 9; })";
    assert_eq!(val(src), "10");
    assert_eq!(throws("new WeakMap().getOrInsert(1, 2)"), "TypeError");
}

#[test]
fn symbols_as_weak_keys() {
    assert_eq!(val("var s = Symbol('k'); var w = new WeakMap([[s, 1]]); w.get(s) + ',' + w.has(s)"), "1,true");
    assert_eq!(val("var s = Symbol.iterator; var ws = new WeakSet([s]); ws.has(s)"), "true");
    // Registered symbols cannot be held weakly.
    assert_eq!(throws("new WeakMap().set(Symbol.for('x'), 1)"), "TypeError");
    assert_eq!(throws("new WeakSet().add(Symbol.for('x'))"), "TypeError");
    assert_eq!(throws("new WeakRef(Symbol.for('x'))"), "TypeError");
    assert_eq!(val("new WeakSet().has(Symbol.for('x'))"), "false");
}

#[test]
fn weak_ref_follows_the_collector() {
    let mut vm = Vm::new();
    // A WeakRef keeps its target only until the job queue drains.
    eval(&mut vm, "var kept = {}; var r1 = new WeakRef(kept); var r2 = new WeakRef({ big: true }); var sym = new WeakRef(Symbol('s'));");
    vm.run_jobs_toplevel().unwrap();
    vm.collect_garbage();
    assert_eq!(eval(&mut vm, "[r1.deref() === kept, r2.deref(), typeof sym.deref()].join()"), "true,,symbol");
    // A target read through deref() survives a collection within the same job.
    eval(&mut vm, "var r3 = new WeakRef({ n: 7 });");
    vm.run_jobs_toplevel().unwrap();
    assert_eq!(eval(&mut vm, "r3.deref().n"), "7");
    vm.run_jobs_toplevel().unwrap();
    vm.collect_garbage();
    assert_eq!(eval(&mut vm, "r3.deref() === undefined"), "true");
}

#[test]
fn finalization_registry_runs_cleanup() {
    let mut vm = Vm::new();
    eval(
        &mut vm,
        "var cleaned = []; var reg = new FinalizationRegistry(function (h) { cleaned.push(h); });
         var live = {}; reg.register(live, 'live'); reg.register({}, 'dead1');
         var token = {}; reg.register({}, 'dropped', token); reg.unregister(token);
         reg.register({}, 'dead2');",
    );
    vm.run_jobs_toplevel().unwrap();
    vm.collect_garbage();
    vm.run_jobs_toplevel().unwrap();
    assert_eq!(eval(&mut vm, "cleaned.sort().join()"), "dead1,dead2");
    // Unregistering still works for live targets, and registry errors are TypeErrors.
    assert_eq!(eval(&mut vm, "var t = {}; reg.register(live, 'x', t); [reg.unregister(t), reg.unregister(t)].join()"), "true,false");
    assert_eq!(throws("new FinalizationRegistry(function () {}).register(1, 2)"), "TypeError");
    assert_eq!(throws("var o = {}; new FinalizationRegistry(function () {}).register(o, o)"), "TypeError");
    assert_eq!(throws("new FinalizationRegistry(function () {}).register({}, 1, 'token')"), "TypeError");
    assert_eq!(throws("new FinalizationRegistry(1)"), "TypeError");
    assert_eq!(throws("FinalizationRegistry.prototype.unregister.call({}, {})"), "TypeError");
}
