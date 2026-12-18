//! The incremental collector runs between tasks while scripts keep changing the heap.
//! These tests interleave real scripts with small mark slices and check that nothing a
//! script can still reach is ever freed.

use priti12::Vm;

/// Runs `setup`, starts an incremental cycle with a tiny mark slice, runs each of
/// `steps` between slices, then finishes the cycle and evaluates `check`.
fn interleave(setup: &str, steps: &[&str], check: &str) -> String {
    let mut vm = Vm::new();
    vm.eval(setup).unwrap();
    // Start a cycle and mark only a little so most of the heap stays white.
    let holder = vm.eval("holder").unwrap().as_object().unwrap();
    let mut guard = 0;
    while vm.gc.obj_colors.get(holder.0 as usize) != Some(&priti12::gc::Color::Black) {
        vm.gc_step(1, 1);
        guard += 1;
        assert!(guard < 100_000, "holder never got marked");
    }
    for s in steps {
        vm.eval(s).unwrap();
        vm.gc_step(1, 1);
    }
    let mut guard = 0;
    while !vm.gc_step(64, 64) {
        guard += 1;
        assert!(guard < 1_000_000, "incremental cycle never finished");
    }
    // Reuse the freed slots so a wrongly freed object would be overwritten.
    vm.eval("globalThis.__junk = []; for (let i = 0; i < 5000; i++) __junk.push({ junk: i, s: 'x' + i });").unwrap();
    format!("{:?}", vm.eval(check).unwrap())
}

#[test]
fn object_moved_into_marked_object_survives() {
    // `holder` is created last so it is scanned (black) first; the tail of the long chain
    // stays white until the move cuts it off from everything not yet scanned.
    let r = interleave(
        "{ let n = { secret: 'kept' }; for (let i = 0; i < 3000; i++) n = { next: n }; globalThis.chain = n; } globalThis.holder = { a: 1 };",
        &[
            "{ let p = chain; while (p.next.next) p = p.next; holder.child = p.next; p.next = null; }",
        ],
        "holder.child.secret",
    );
    assert_eq!(r, "String(\"kept\")");
}

/// Like `interleave`, but drives slices until `marked` (a global) is black first.
fn after_marked(setup: &str, marked: &str, step: &str, check: &str) -> String {
    let mut vm = Vm::new();
    vm.eval(setup).unwrap();
    let target = vm.eval(marked).unwrap().as_object().unwrap();
    let mut guard = 0;
    while vm.gc.obj_colors.get(target.0 as usize) != Some(&priti12::gc::Color::Black) {
        vm.gc_step(1, 1);
        guard += 1;
        assert!(guard < 100_000, "never got marked");
    }
    vm.eval(step).unwrap();
    while !vm.gc_step(16, 16) {}
    vm.eval("globalThis.__junk = []; for (let i = 0; i < 5000; i++) __junk.push({ junk: i, s: 'x' + i });").unwrap();
    format!("{:?}", vm.eval(check).unwrap())
}

const CHAIN: &str = "{ let n = { secret: 'kept' }; for (let i = 0; i < 3000; i++) n = { next: n }; globalThis.chain = n; }";
const CUT_TAIL: &str =
    "let p = chain; while (p.next.next) p = p.next; const t = p.next; p.next = null;";

/// Marks until only the final remark is left. At that point everything reachable is
/// scanned, and an object held only by a `WeakRef` is still unscanned, yet a script can
/// fetch it with `deref()` and store it somewhere already scanned.
fn after_marking(setup: &str, step: &str, check: &str) -> String {
    let mut vm = Vm::new();
    vm.eval(setup).unwrap();
    vm.gc_step(1, 1);
    while vm.gc.phase == priti12::gc::GcPhase::Marking {
        vm.gc_step(1, 1);
    }
    vm.eval(step).unwrap();
    while !vm.gc_step(16, 16) {}
    vm.eval("globalThis.__junk = []; for (let i = 0; i < 5000; i++) __junk.push({ junk: i, s: 'x' + i });").unwrap();
    format!("{:?}", vm.eval(check).unwrap())
}

#[test]
fn weakly_held_object_stored_after_marking_survives() {
    let setup = "globalThis.wr = new WeakRef({ secret: 'kept' });
        globalThis.box = (() => { let v = null; return { set(x) { v = x; }, get() { return v; } }; })();
        globalThis.holder = { a: 1 }; globalThis.list = [0];";
    for (step, check) in [
        ("box.set(wr.deref());", "box.get().secret"),
        ("holder.x = wr.deref();", "holder.x.secret"),
        ("list[0] = wr.deref();", "list[0].secret"),
        ("list.push(wr.deref());", "list[1].secret"),
    ] {
        assert_eq!(
            after_marking(setup, step, check),
            "String(\"kept\")",
            "{step}"
        );
    }
}

#[test]
fn array_element_map_entry_and_prototype_writes_survive() {
    let setup = format!(
        "{CHAIN} globalThis.arr = [1, 2]; globalThis.map = new Map(); globalThis.o = {{}};"
    );
    for (step, check) in [
        (format!("{{ {CUT_TAIL} arr[1] = t; }}"), "arr[1].secret"),
        (format!("{{ {CUT_TAIL} arr.push(t); }}"), "arr[2].secret"),
        (
            format!("{{ {CUT_TAIL} map.set('k', t); }}"),
            "map.get('k').secret",
        ),
        (
            format!("{{ {CUT_TAIL} Object.setPrototypeOf(o, t); }}"),
            "o.secret",
        ),
        (
            format!("{{ {CUT_TAIL} Object.defineProperty(o, 'g', {{ get: () => t }}); }}"),
            "o.g.secret",
        ),
    ] {
        let marked = match check.split('.').next().unwrap().split('[').next().unwrap() {
            "arr" => "arr",
            "map" => "map",
            _ => "o",
        };
        assert_eq!(
            after_marked(&setup, marked, &step, check),
            "String(\"kept\")",
            "{step}"
        );
    }
}

#[test]
fn objects_and_closures_created_mid_cycle_survive() {
    let mut vm = Vm::new();
    // Leave plenty of freed slots behind so new objects and scopes reuse old slots that the
    // sweep has not reached yet.
    vm.eval("{ const g = []; for (let i = 0; i < 20000; i++) { let c = i; g.push({ i, f: () => c }); } }").unwrap();
    vm.collect_garbage();
    vm.eval(CHAIN).unwrap();
    vm.gc_step(1, 1);
    vm.eval("globalThis.made = []; for (let i = 0; i < 300; i++) { let c = i; made.push({ i, f: () => c * 2 }); }").unwrap();
    // Run until the sweep has started, then allocate again while it runs.
    while vm.gc.phase != priti12::gc::GcPhase::Sweeping {
        vm.gc_step(1, 1);
    }
    vm.eval("globalThis.late = []; for (let i = 0; i < 300; i++) { let c = i; late.push({ i, f: () => c + 1 }); }").unwrap();
    while !vm.gc_step(8, 8) {
        vm.eval("late.push({ i: late.length, f: () => 0 });")
            .unwrap();
    }
    vm.eval("globalThis.__junk = []; for (let i = 0; i < 5000; i++) __junk.push({ junk: i });")
        .unwrap();
    let r = vm.eval("let s = 0; for (const m of made) s += m.f(); for (let i = 0; i < 300; i++) s += late[i].f(); s").unwrap();
    assert_eq!(
        format!("{r:?}"),
        format!(
            "Number({:?})",
            (0..300).map(|c| c * 2 + c + 1).sum::<i32>() as f64
        )
    );
}

#[test]
fn full_collection_during_an_incremental_cycle_is_safe() {
    let mut vm = Vm::new();
    vm.eval(CHAIN).unwrap();
    vm.gc_step(1, 1);
    vm.eval("globalThis.keep = { v: 41 };").unwrap();
    vm.collect_garbage();
    assert_eq!(vm.gc.phase, priti12::gc::GcPhase::Idle);
    vm.eval("keep.v++").unwrap();
    while !vm.gc_step(8, 8) {}
    assert_eq!(
        format!("{:?}", vm.eval("keep.v + (chain ? 0 : 1)").unwrap()),
        "Number(42.0)"
    );
}

/// Many small "tasks" reshuffle a graph while tiny GC slices run between them. The result
/// must match the same tasks run with no GC at all, and after every slice no scanned
/// object may point at an unscanned one.
#[test]
fn reshuffled_graph_matches_a_run_without_gc() {
    let setup = "globalThis.rng = 12345; globalThis.R = () => (rng = (rng * 1103515245 + 12345) % 2147483648) / 2147483648;
        globalThis.nodes = []; for (let i = 0; i < 400; i++) nodes.push({ id: i, kids: [], tag: 'n' + i });
        globalThis.vars = (() => { let a = null, b = null; return { put(x) { b = a; a = x; }, both() { return [a, b]; } }; })();";
    let task = "for (let k = 0; k < 40; k++) {
          const a = nodes[Math.floor(R() * nodes.length)], b = nodes[Math.floor(R() * nodes.length)];
          const r = R();
          if (r < 0.3) a.kids.push(b);
          else if (r < 0.5) { a.kids.length = 0; }
          else if (r < 0.7) { const fresh = { id: -1, kids: [a], tag: 'f' + k }; nodes[Math.floor(R() * nodes.length)] = fresh; }
          else if (r < 0.85) { vars.put(b); nodes[b.id >= 0 ? b.id : 0] = { id: b.id, kids: [], tag: 'r' }; }
          else { const m = new Map([[a.tag, b]]); a.m = m; }
        }";
    let checksum = "{ let s = 0, seen = new Set(); const walk = (n, d) => { if (!n || seen.has(n) || d > 50) return; seen.add(n); s = (s * 31 + n.tag.length + n.kids.length + (n.m ? n.m.size : 0)) % 1000000007; for (const k of n.kids) walk(k, d + 1); if (n.m) for (const v of n.m.values()) walk(v, d + 1); };
          for (const n of nodes) walk(n, 0); for (const v of vars.both()) walk(v, 0); s }";

    let mut plain = Vm::new();
    plain.eval(setup).unwrap();
    for _ in 0..600 {
        plain.eval(task).unwrap();
    }
    let want = plain.eval(checksum).unwrap();

    let mut vm = Vm::new();
    vm.eval("{ const g = []; for (let i = 0; i < 20000; i++) { let c = i; g.push({ i, f: () => c }); } }").unwrap();
    vm.collect_garbage();
    vm.eval(setup).unwrap();
    let mut cycles = 0;
    for i in 0..600 {
        vm.eval(task).unwrap();
        if vm.gc_step(3 + i % 5, 5) {
            cycles += 1;
        }
        let bad = priti12::gc_stress::audit_tri_color_invariant(&vm.heap, &vm.gc);
        assert!(
            bad.is_empty(),
            "scanned object points at unscanned one after task {i}: {bad:?}"
        );
        if i % 10 == 0 {
            vm.eval("for (let j = 0; j < 200; j++) ({ junk: j });")
                .unwrap();
        }
    }
    while !vm.gc_step(64, 64) {}
    vm.eval("globalThis.__junk = []; for (let i = 0; i < 5000; i++) __junk.push({ junk: i });")
        .unwrap();
    assert_eq!(
        format!("{:?}", vm.eval(checksum).unwrap()),
        format!("{want:?}")
    );
    assert!(cycles + vm.gc.stats.completed_cycles as usize > 0);
}
