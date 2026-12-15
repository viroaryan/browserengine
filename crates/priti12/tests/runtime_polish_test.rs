#![forbid(unsafe_code)]

use priti12::runtime_polish::{
    BarrierMode, Base64Vlq, BaseOp, BytecodeChunk, CallbackId, EvalCompletion, ExportBinding,
    ExportEntry, FusionConfig, GcColor, GcGeneration, GcObjId, HeldValue, ImportEntry,
    KeepDuringJobSet, LookupBias, ModuleError, ModuleGraphLinker, ModuleStatus, ModuleStep,
    ModuleValue, PromiseId, SourceMapBuilder, SourceMapError, SourceMapV3, StackFrameSymbolicator,
    StructuredWireDecoder, StructuredWireEncoder, SuperOp, SuperVmError, SuperVmExecutor,
    SuperinstructionFuser, TriColorGcBarrier, VmHeap, VmValue, WeakGcCoordinator, WeakGcError,
    WeakMapId, WeakTargetKind, WireCodecLimits, WireError, WireErrorKind, WireGraph,
    WireHeapObject, WireTypedArrayKind, WireValue,
};

// ============================================================================
// 1. WeakRef / FinalizationRegistry / TriColorGcBarrier / EphemeronSolver
// ============================================================================

#[test]
fn weakref_keep_during_job_set_pins_until_job_boundary() {
    let mut coord = WeakGcCoordinator::new(BarrierMode::HybridIncremental);
    let obj = GcObjId(10);
    coord
        .barrier
        .allocate(obj, WeakTargetKind::Object, GcGeneration::Young, 64);

    let wr = coord
        .weak_refs
        .create(obj, WeakTargetKind::Object, &mut coord.kept_set)
        .expect("WeakRef::create");
    assert!(coord.kept_set.contains(obj));

    // GC during the same job turn MUST NOT collect `obj` even with empty strong roots!
    let report1 = coord.run_gc_cycle(&[]).expect("gc cycle 1");
    assert!(report1.reclaimed_objects.is_empty());
    assert!(report1.cleared_weak_refs.is_empty());
    assert_eq!(
        coord.weak_refs.deref(wr, &mut coord.kept_set).unwrap(),
        Some(obj)
    );

    // ClearKeptObjects at job boundary -> next GC reclaims `obj` and clears `wr`.
    let released = coord.end_job_turn();
    assert_eq!(released, 1);
    assert_eq!(coord.kept_set.current_epoch().0, 1);

    let report2 = coord.run_gc_cycle(&[]).expect("gc cycle 2");
    assert_eq!(report2.reclaimed_objects, vec![obj]);
    assert_eq!(report2.cleared_weak_refs, vec![wr]);
    assert_eq!(
        coord.weak_refs.deref(wr, &mut coord.kept_set).unwrap(),
        None
    );
}

#[test]
fn weakref_and_finalization_registry_spec_validation_errors() {
    let mut kept = KeepDuringJobSet::new();
    let mut coord = WeakGcCoordinator::new(BarrierMode::Dijkstra);
    let obj = GcObjId(1);
    let reg = coord.registries.create_registry(CallbackId(7), "res");

    // Registered symbols and primitives cannot be held weakly.
    assert_eq!(
        coord
            .weak_refs
            .create(obj, WeakTargetKind::RegisteredSymbol, &mut kept),
        Err(WeakGcError::InvalidWeakTarget(
            WeakTargetKind::RegisteredSymbol
        ))
    );
    assert_eq!(
        coord
            .weak_refs
            .create(obj, WeakTargetKind::Primitive, &mut kept),
        Err(WeakGcError::InvalidWeakTarget(WeakTargetKind::Primitive))
    );

    // Non-registered symbols ARE allowed (ES2023).
    assert!(coord
        .weak_refs
        .create(GcObjId(2), WeakTargetKind::NonRegisteredSymbol, &mut kept)
        .is_ok());

    // SameValue(target, heldValue) throws TypeError.
    assert_eq!(
        coord.registries.register(
            reg,
            obj,
            WeakTargetKind::Object,
            HeldValue::Object(obj),
            None,
            kept.current_epoch(),
        ),
        Err(WeakGcError::TargetAndHeldValueIdentical(obj))
    );

    // Invalid unregister token throws TypeError.
    assert_eq!(
        coord.registries.register(
            reg,
            obj,
            WeakTargetKind::Object,
            HeldValue::Str("h".to_string()),
            Some((GcObjId(99), WeakTargetKind::RegisteredSymbol)),
            kept.current_epoch(),
        ),
        Err(WeakGcError::InvalidUnregisterToken(
            WeakTargetKind::RegisteredSymbol
        ))
    );
}

#[test]
fn finalization_registry_unregister_and_fifo_cleanup_some() {
    let mut coord = WeakGcCoordinator::new(BarrierMode::HybridIncremental);
    let t1 = GcObjId(101);
    let t2 = GcObjId(102);
    let t3 = GcObjId(103);
    let tok = GcObjId(200);
    let held_obj = GcObjId(300);

    for &id in &[t1, t2, t3, tok, held_obj] {
        coord
            .barrier
            .allocate(id, WeakTargetKind::Object, GcGeneration::Young, 32);
    }

    let reg = coord
        .registries
        .create_registry(CallbackId(42), "handles");
    let epoch = coord.kept_set.current_epoch();
    coord
        .registries
        .register(
            reg,
            t1,
            WeakTargetKind::Object,
            HeldValue::Str("first".into()),
            Some((tok, WeakTargetKind::Object)),
            epoch,
        )
        .unwrap();
    coord
        .registries
        .register(
            reg,
            t2,
            WeakTargetKind::Object,
            HeldValue::Object(held_obj),
            None,
            epoch,
        )
        .unwrap();
    coord
        .registries
        .register(
            reg,
            t3,
            WeakTargetKind::Object,
            HeldValue::Str("third".into()),
            Some((tok, WeakTargetKind::Object)),
            epoch,
        )
        .unwrap();

    // Unregister t1 and t3 via shared token; only t2 remains registered.
    assert!(coord
        .registries
        .unregister(reg, tok, WeakTargetKind::Object)
        .unwrap());
    assert!(!coord
        .registries
        .unregister(reg, tok, WeakTargetKind::Object)
        .unwrap());

    // Run GC with no roots: t1, t2, t3, tok die, while `held_obj` MUST survive
    // because it is strongly referenced as `heldValue` of t2's cell/job!
    let report = coord.run_gc_cycle(&[]).unwrap();
    assert_eq!(report.enqueued_finalizers, 1);
    assert!(!report.reclaimed_objects.contains(&held_obj));
    assert!(report.reclaimed_objects.contains(&t2));

    let mut observed = Vec::new();
    let ran = coord
        .registries
        .cleanup_some(reg, |cb, hv| observed.push((cb, hv)))
        .unwrap();
    assert_eq!(ran, 1);
    assert_eq!(observed, vec![(CallbackId(42), HeldValue::Object(held_obj))]);

    // After cleanup consumes the job, `held_obj` is no longer rooted and is reclaimed.
    let report2 = coord.run_gc_cycle(&[]).unwrap();
    assert_eq!(report2.reclaimed_objects, vec![held_obj]);
}

#[test]
fn ephemeron_solver_resolves_chains_and_collects_dead_cycles() {
    let mut coord = WeakGcCoordinator::new(BarrierMode::HybridIncremental);

    // WeakMap container object (rooted)
    let wm_obj = GcObjId(1);
    let wm_id = WeakMapId(1);
    coord
        .barrier
        .allocate(wm_obj, WeakTargetKind::Object, GcGeneration::Old, 128);
    coord.barrier.attach_weak_map(wm_obj, wm_id).unwrap();
    coord.ephemerons.create_weak_map(wm_id);

    // Live ephemeron chain: k1 (rooted) -> k2 -> k3 -> leaf
    let (k1, k2, k3, leaf) = (GcObjId(10), GcObjId(11), GcObjId(12), GcObjId(13));
    // Dead ephemeron cycle: c1 -> c2 -> c1 (neither externally reachable)
    let (c1, c2) = (GcObjId(20), GcObjId(21));

    for &id in &[k1, k2, k3, leaf, c1, c2] {
        coord
            .barrier
            .allocate(id, WeakTargetKind::Object, GcGeneration::Young, 32);
    }

    coord
        .ephemerons
        .set_entry(wm_id, k1, WeakTargetKind::Object, k2)
        .unwrap();
    coord
        .ephemerons
        .set_entry(wm_id, k2, WeakTargetKind::Object, k3)
        .unwrap();
    coord
        .ephemerons
        .set_entry(wm_id, k3, WeakTargetKind::Object, leaf)
        .unwrap();

    // Self-supporting dead cycle inside the live WeakMap!
    coord
        .ephemerons
        .set_entry(wm_id, c1, WeakTargetKind::Object, c2)
        .unwrap();
    coord
        .ephemerons
        .set_entry(wm_id, c2, WeakTargetKind::Object, c1)
        .unwrap();

    let report = coord.run_gc_cycle(&[wm_obj, k1]).unwrap();
    // k1, k2, k3, leaf, wm_obj all survive; c1 and c2 MUST be reclaimed!
    assert_eq!(report.surviving_objects, 5);
    assert_eq!(report.reclaimed_objects, vec![c1, c2]);
    assert_eq!(report.ephemeron.values_marked, 3);
    assert_eq!(report.ephemeron.entries_pruned, 2);
    assert_eq!(coord.ephemerons.map_len(wm_id), 3);
}

#[test]
fn tri_color_satb_and_dijkstra_write_barriers_preserve_invariants() {
    let kept = KeepDuringJobSet::new();

    // 1. Dijkstra insertion barrier: writing a white child into a black parent
    //    must shade the child gray so the strong tri-color invariant never breaks.
    let mut dijkstra = TriColorGcBarrier::new(BarrierMode::Dijkstra);
    let (root, child) = (GcObjId(1), GcObjId(2));
    dijkstra.allocate(root, WeakTargetKind::Object, GcGeneration::Old, 64);
    dijkstra.allocate(child, WeakTargetKind::Object, GcGeneration::Young, 32);

    dijkstra.begin_marking(&[root], &kept).unwrap();
    assert_eq!(dijkstra.mark_step(1).unwrap(), 1);
    assert_eq!(dijkstra.get_object(root).unwrap().color, GcColor::Black);
    assert_eq!(dijkstra.get_object(child).unwrap().color, GcColor::White);

    dijkstra
        .write_barrier_field_store(root, 0, Some(child))
        .unwrap();
    assert_eq!(dijkstra.get_object(child).unwrap().color, GcColor::Gray);
    assert_eq!(dijkstra.stats().dijkstra_shades, 1);
    assert!(dijkstra.remembered_set().contains(&root));
    dijkstra.verify_strong_tri_color_invariant().unwrap();
    dijkstra.drain_gray_worklist().unwrap();
    assert!(dijkstra.finish_and_sweep().unwrap().is_empty());

    // 2. SATB deletion barrier: overwriting a pointer to a white object during
    //    marking must shade the overwritten object gray so it survives this cycle.
    let mut satb = TriColorGcBarrier::new(BarrierMode::Satb);
    let (a, b) = (GcObjId(10), GcObjId(11));
    satb.allocate(a, WeakTargetKind::Object, GcGeneration::Old, 64);
    satb.allocate(b, WeakTargetKind::Object, GcGeneration::Young, 32);
    satb.write_barrier_field_store(a, 0, Some(b)).unwrap();

    satb.begin_marking(&[a], &kept).unwrap();
    // Delete edge a -> b before `a` is scanned; SATB must preserve `b`!
    satb.write_barrier_field_store(a, 0, None).unwrap();
    assert_eq!(satb.stats().satb_shades, 1);
    satb.drain_gray_worklist().unwrap();
    let dead = satb.finish_and_sweep().unwrap();
    assert!(dead.is_empty(), "SATB must keep snapshot-live object alive");
}

// ============================================================================
// 2. Superinstruction Bytecode Fuser & Dispatch Engine
// ============================================================================

#[test]
fn superinstruction_fuser_loop_sum_equivalence_and_speedup() {
    // Computes sum_{i=0}^{999} i = 499_500
    // local 0 = i, local 1 = acc
    let mut chunk = BytecodeChunk::new("sum_loop", 2);
    chunk.emit(BaseOp::ConstInt(0)); // 0
    chunk.emit(BaseOp::StoreLocal(0)); // 1
    chunk.emit(BaseOp::ConstInt(0)); // 2
    chunk.emit(BaseOp::StoreLocal(1)); // 3
    // loop_head = 4:
    chunk.emit(BaseOp::LoadLocal(0)); // 4
    chunk.emit(BaseOp::ConstInt(1000)); // 5
    chunk.emit(BaseOp::CmpLt); // 6
    chunk.emit(BaseOp::JumpIfFalse(6)); // 7 -> target 14
    chunk.emit(BaseOp::LoadLocal(1)); // 8
    chunk.emit(BaseOp::LoadLocal(0)); // 9
    chunk.emit(BaseOp::Add); // 10
    chunk.emit(BaseOp::StoreLocal(1)); // 11
    chunk.emit(BaseOp::IncLocal(0)); // 12
    chunk.emit(BaseOp::JumpBack(9)); // 13 -> target 4
    // exit = 14:
    chunk.emit(BaseOp::LoadLocal(1)); // 14
    chunk.emit(BaseOp::Return); // 15

    let fuser = SuperinstructionFuser::default();
    let vm = SuperVmExecutor::default();
    let (unfused, fused, fused_chunk) = vm
        .verify_equivalence(&fuser, &chunk, &[], VmHeap::default())
        .expect("equivalence");

    assert_eq!(unfused.return_value, VmValue::Int(499_500));
    assert_eq!(fused.return_value, VmValue::Int(499_500));
    assert!(fused_chunk.report.fused_len < fused_chunk.report.original_len);
    assert!(fused_chunk.report.super_ops_emitted >= 5);
    assert!(
        fused.steps < unfused.steps / 2,
        "fused steps ({}) should be less than half of unfused steps ({})",
        fused.steps,
        unfused.steps
    );
    assert!(fused.super_steps > 0);
}

#[test]
fn superinstruction_fuser_respects_interior_jump_targets() {
    // Construct a sequence where `LoadLocal(0) + ConstInt(5) + Add` has an
    // interior jump target at `ConstInt(5)`, which MUST prevent fusion!
    let mut chunk = BytecodeChunk::new("jump_into_middle", 2);
    chunk.emit(BaseOp::ConstInt(10)); // 0
    chunk.emit(BaseOp::StoreLocal(0)); // 1
    chunk.emit(BaseOp::ConstInt(100)); // 2
    chunk.emit(BaseOp::Jump(1)); // 3 -> jumps to pc 5 (ConstInt(5))
    chunk.emit(BaseOp::LoadLocal(0)); // 4 (skipped by jump)
    chunk.emit(BaseOp::ConstInt(5)); // 5 (jump target!)
    chunk.emit(BaseOp::Add); // 6
    chunk.emit(BaseOp::Return); // 7

    let fuser = SuperinstructionFuser::default();
    let vm = SuperVmExecutor::default();
    let (unfused, fused, fused_chunk) = vm
        .verify_equivalence(&fuser, &chunk, &[], VmHeap::default())
        .expect("equivalence");

    assert_eq!(unfused.return_value, VmValue::Int(105));
    assert_eq!(fused.return_value, VmValue::Int(105));
    assert!(fused_chunk.report.blocked_by_jump_target >= 1);
    assert!(
        !fused_chunk
            .code
            .iter()
            .any(|op| matches!(op, SuperOp::LoadLocalConstIntAdd(_, _))),
        "must not fuse across jump target"
    );
}

#[test]
fn superinstruction_fuser_getprop_call_and_array_indexing() {
    fn double_fn(args: &[VmValue]) -> Result<VmValue, SuperVmError> {
        match args.first() {
            Some(VmValue::Int(n)) => Ok(VmValue::Int(n * 2)),
            _ => Ok(VmValue::Int(0)),
        }
    }

    let mut vm = SuperVmExecutor::default();
    vm.register_native(1, double_fn);

    let mut heap = VmHeap::default();
    let obj_h = heap.alloc_object();
    heap.set_prop(obj_h, "dbl", VmValue::NativeFn(1)).unwrap();
    let arr_h = heap.alloc_array(vec![VmValue::Int(7), VmValue::Int(14), VmValue::Int(21)]);

    let mut chunk = BytecodeChunk::new("prop_call_and_elem", 3);
    let prop_dbl = chunk.intern_string("dbl");
    // local 0 = obj, local 1 = arr, local 2 = idx (2)
    // Stack: [obj.dbl, arr[idx]] -> call(1) -> double(21) = 42
    // Wait: LoadLocal(0) + GetProp(dbl) + Call(0) is 0-arg; for 1-arg test
    // GetProp(dbl) + Call(0) vs LoadLocal(1)+LoadLocal(2)+GetElem!
    chunk.emit(BaseOp::LoadLocal(1)); // 0
    chunk.emit(BaseOp::LoadLocal(2)); // 1
    chunk.emit(BaseOp::GetElem); // 2 -> fused SuperOp::LoadLocalLoadLocalGetElem(1, 2)
    chunk.emit(BaseOp::LoadLocal(0)); // 3
    chunk.emit(BaseOp::GetProp(prop_dbl)); // 4
    chunk.emit(BaseOp::Swap); // 5 -> stack: [callee, arg0]
    chunk.emit(BaseOp::Call(1)); // 6 -> 42
    chunk.emit(BaseOp::Return); // 7

    let fuser = SuperinstructionFuser::default();
    let (unfused, fused, fused_chunk) = vm
        .verify_equivalence(
            &fuser,
            &chunk,
            &[VmValue::Object(obj_h), VmValue::Array(arr_h), VmValue::Int(2)],
            heap,
        )
        .expect("equivalence");
    assert_eq!(unfused.return_value, VmValue::Int(42));
    assert_eq!(fused.return_value, VmValue::Int(42));
    assert!(fused_chunk
        .code
        .iter()
        .any(|op| matches!(op, SuperOp::LoadLocalLoadLocalGetElem(1, 2))));

    // Also verify direct 0-arg `LoadLocal + GetProp + Call(0)` fusion.
    fn const_99(_args: &[VmValue]) -> Result<VmValue, SuperVmError> {
        Ok(VmValue::Int(99))
    }
    vm.register_native(2, const_99);
    let mut heap2 = VmHeap::default();
    let o2 = heap2.alloc_object();
    heap2.set_prop(o2, "get", VmValue::NativeFn(2)).unwrap();

    let mut chunk2 = BytecodeChunk::new("zero_arg_method", 1);
    let p_get = chunk2.intern_string("get");
    chunk2.emit(BaseOp::LoadLocal(0));
    chunk2.emit(BaseOp::GetProp(p_get));
    chunk2.emit(BaseOp::Call(0));
    chunk2.emit(BaseOp::Return);

    let (u2, f2, fc2) = vm
        .verify_equivalence(&fuser, &chunk2, &[VmValue::Object(o2)], heap2)
        .expect("equivalence 2");
    assert_eq!(u2.return_value, VmValue::Int(99));
    assert_eq!(f2.return_value, VmValue::Int(99));
    assert!(fc2
        .code
        .iter()
        .any(|op| matches!(op, SuperOp::LoadLocalGetPropCall(0, _, 0))));
}

#[test]
fn superinstruction_fuser_nested_loops_and_partial_config() {
    // Nested loops computing outer*inner accumulations with DecLocal + JumpBack.
    // local 0 = i (5 down to 0), local 1 = j, local 2 = sum
    let mut chunk = BytecodeChunk::new("nested", 3);
    chunk.emit(BaseOp::ConstInt(5)); // 0
    chunk.emit(BaseOp::StoreLocal(0)); // 1
    chunk.emit(BaseOp::ConstInt(0)); // 2
    chunk.emit(BaseOp::StoreLocal(2)); // 3
    // outer = 4:
    chunk.emit(BaseOp::LoadLocal(0)); // 4
    chunk.emit(BaseOp::ConstInt(0)); // 5
    chunk.emit(BaseOp::CmpGt); // 6
    chunk.emit(BaseOp::JumpIfFalse(13)); // 7 -> 21
    chunk.emit(BaseOp::ConstInt(0)); // 8
    chunk.emit(BaseOp::StoreLocal(1)); // 9
    // inner = 10:
    chunk.emit(BaseOp::LoadLocal(1)); // 10
    chunk.emit(BaseOp::ConstInt(4)); // 11
    chunk.emit(BaseOp::CmpLt); // 12
    chunk.emit(BaseOp::JumpIfFalse(6)); // 13 -> 20 (wait: 13+1+6=20 -> 19 is DecLocal)
    chunk.emit(BaseOp::LoadLocal(2)); // 14
    chunk.emit(BaseOp::LoadLocal(0)); // 15
    chunk.emit(BaseOp::Add); // 16
    chunk.emit(BaseOp::StoreLocal(2)); // 17
    chunk.emit(BaseOp::IncLocal(1)); // 18
    chunk.emit(BaseOp::JumpBack(9)); // 19 -> 10
    // after_inner = 20:
    chunk.emit(BaseOp::DecLocal(0)); // 20
    chunk.emit(BaseOp::JumpBack(17)); // 21 -> 4
    // exit = 22:
    chunk.emit(BaseOp::LoadLocal(2)); // 22
    chunk.emit(BaseOp::Return); // 23

    // Fix outer exit offset: 7 + 1 + 14 = 22.
    chunk.code[7] = BaseOp::JumpIfFalse(14);

    let vm = SuperVmExecutor::default();
    let fuser_full = SuperinstructionFuser::default();
    let (u, f, fc) = vm
        .verify_equivalence(&fuser_full, &chunk, &[], VmHeap::default())
        .expect("nested equivalence");
    // sum = 4 * (5 + 4 + 3 + 2 + 1) = 60
    assert_eq!(u.return_value, VmValue::Int(60));
    assert_eq!(f.return_value, VmValue::Int(60));
    assert!(fc
        .code
        .iter()
        .any(|op| matches!(op, SuperOp::DecLocalJumpBack(0, _))));

    // Also verify with branch fusion disabled.
    let fuser_partial = SuperinstructionFuser::new(FusionConfig {
        enable_branch_fusion: false,
        ..FusionConfig::default()
    });
    let (_, f_partial, _) = vm
        .verify_equivalence(&fuser_partial, &chunk, &[], VmHeap::default())
        .expect("partial config equivalence");
    assert_eq!(f_partial.return_value, VmValue::Int(60));
}

// ============================================================================
// 3. ECMA-426 SourceMap v3 VLQ Codec & StackTrace Symbolicator
// ============================================================================

#[test]
fn base64_vlq_roundtrip_extremes_and_error_handling() {
    let samples: &[i64] = &[
        0,
        1,
        -1,
        15,
        -15,
        16,
        -16,
        12345,
        -12345,
        i32::MAX as i64,
        i32::MIN as i64,
        1_000_000_000_000,
        -1_000_000_000_000,
    ];
    let encoded = Base64Vlq::encode_segment(samples);
    let decoded = Base64Vlq::decode_segment(&encoded).expect("decode_segment");
    assert_eq!(decoded, samples);

    // Invalid Base64 character
    assert_eq!(
        Base64Vlq::decode_segment("AA!B"),
        Err(SourceMapError::InvalidBase64Char(b'!'))
    );
    // Truncated continuation bit ('g' = 32 = 0x20, continuation set, no following digit)
    assert_eq!(
        Base64Vlq::decode_segment("g"),
        Err(SourceMapError::UnexpectedEndOfVlq)
    );
}

#[test]
fn sourcemap_v3_json_roundtrip_lookup_and_reverse_lookup() {
    let mut builder = SourceMapBuilder::new(Some("bundle.min.js".to_string()));
    builder.set_source_root("https://cdn.example.com/");
    let s_app = builder.add_source(
        "src/app.ts",
        Some("export function greet(name: string) {\n  throw new Error('boom');\n}\n".to_string()),
    );
    let s_vendor = builder.add_source("node_modules/lib/index.js", None);
    builder.add_to_ignore_list(s_vendor);

    let n_greet = builder.add_name("greet");
    let n_helper = builder.add_name("vendorHelper");

    builder.add_mapping(0, 0, Some(s_app), Some(0), Some(0), Some(n_greet));
    builder.add_mapping(0, 24, Some(s_app), Some(1), Some(2), Some(n_greet));
    builder.add_mapping(1, 5, Some(s_vendor), Some(10), Some(4), Some(n_helper));

    let map = builder.build();
    let json = map.to_json();
    let parsed = SourceMapV3::from_json(&json).expect("SourceMapV3::from_json");
    assert_eq!(parsed, map);

    // GreatestLowerBound between col 24 and end of line 0 -> hits col 24 segment.
    let loc = parsed
        .original_position_for(0, 30, LookupBias::GreatestLowerBound)
        .expect("lookup");
    assert_eq!(loc.source, "https://cdn.example.com/src/app.ts");
    assert_eq!(loc.orig_line, 1);
    assert_eq!(loc.orig_col, 2);
    assert_eq!(loc.name.as_deref(), Some("greet"));
    assert!(!loc.ignored);
    assert_eq!(
        loc.source_line_text.as_deref(),
        Some("  throw new Error('boom');")
    );

    // LeastUpperBound at col 10 on line 0 -> snaps forward to col 24.
    let lub = parsed
        .original_position_for(0, 10, LookupBias::LeastUpperBound)
        .expect("lub");
    assert_eq!(lub.orig_line, 1);

    // IgnoreList flag on vendor frame.
    let vendor_loc = parsed
        .original_position_for(1, 8, LookupBias::GreatestLowerBound)
        .expect("vendor");
    assert!(vendor_loc.ignored);

    // Reverse lookup
    assert_eq!(parsed.generated_position_for("src/app.ts", 1, 2), Some((0, 24)));
}

#[test]
fn stack_frame_symbolicator_rewrites_v8_and_spidermonkey_traces() {
    let mut b = SourceMapBuilder::new(Some("dist/app.js".to_string()));
    let s0 = b.add_source("src/math.ts", Some("line0\nfunction divide(a, b) {\n  return a/b;\n}".into()));
    let s1 = b.add_source("vendor/poly.js", None);
    b.add_to_ignore_list(s1);
    let n_div = b.add_name("divide");
    let n_poly = b.add_name("polyfillCall");

    // Generated line 0 col 10 -> src/math.ts line 2 col 2 (divide)
    b.add_mapping(0, 10, Some(s0), Some(2), Some(2), Some(n_div));
    // Generated line 1 col 0 -> vendor/poly.js line 40 col 6 (polyfillCall)
    b.add_mapping(1, 0, Some(s1), Some(40), Some(6), Some(n_poly));

    let mut sym = StackFrameSymbolicator::new();
    sym.register_map("dist/app.js", b.build());

    let raw_stack = "\
Error: division failed
    at d (dist/app.js:1:15)
    p@dist/app.js:2:4
    at nativeFrame (unknown.js:5:1)";

    let rewritten = sym.symbolicate_stack_trace(raw_stack);
    let lines: Vec<&str> = rewritten.lines().collect();
    assert_eq!(lines[0], "Error: division failed");
    assert_eq!(lines[1], "    at divide (src/math.ts:3:3)");
    assert_eq!(lines[2], "    at polyfillCall (vendor/poly.js:41:7) [ignored]");
    assert_eq!(lines[3], "    at nativeFrame (unknown.js:5:1)");
}

#[test]
fn sourcemap_v3_two_stage_composition() {
    // Stage 1: intermediate.js -> original.ts
    let mut b1 = SourceMapBuilder::new(Some("intermediate.js".to_string()));
    let s_ts = b1.add_source("original.ts", None);
    let n_fn = b1.add_name("computeTotal");
    b1.add_mapping(5, 4, Some(s_ts), Some(20), Some(8), Some(n_fn));
    let map_ts_to_js = b1.build();

    // Stage 2: bundle.min.js -> intermediate.js
    let mut b2 = SourceMapBuilder::new(Some("bundle.min.js".to_string()));
    let s_inter = b2.add_source("intermediate.js", None);
    b2.add_mapping(0, 120, Some(s_inter), Some(5), Some(4), None);
    let map_js_to_min = b2.build();

    let composed = map_js_to_min.compose(&map_ts_to_js);
    let loc = composed
        .original_position_for(0, 120, LookupBias::GreatestLowerBound)
        .expect("composed lookup");
    assert_eq!(loc.source, "original.ts");
    assert_eq!(loc.orig_line, 20);
    assert_eq!(loc.orig_col, 8);
    assert_eq!(loc.name.as_deref(), Some("computeTotal"));
}

// ============================================================================
// 4. Binary Structured Clone Wire Codec
// ============================================================================

#[test]
fn structured_wire_roundtrip_all_types_and_shared_arraybuffer() {
    let mut g = WireGraph::new(WireValue::Undefined);
    let ab = g.alloc(WireHeapObject::ArrayBuffer(vec![
        0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15,
    ]));
    let ta_u32 = g.alloc(WireHeapObject::TypedArray {
        kind: WireTypedArrayKind::Uint32,
        buffer_id: ab,
        byte_offset: 4,
        byte_length: 8,
    });
    let ta_dv = g.alloc(WireHeapObject::TypedArray {
        kind: WireTypedArrayKind::DataView,
        buffer_id: ab,
        byte_offset: 1,
        byte_length: 10,
    });
    let err_inner = g.alloc(WireHeapObject::Error {
        kind: WireErrorKind::TypeError,
        message: Some("bad arg".into()),
        stack: Some("TypeError: bad arg\n    at f (a.js:1:1)".into()),
        cause: None,
    });
    let err_outer = g.alloc(WireHeapObject::Error {
        kind: WireErrorKind::Error,
        message: Some("wrapper".into()),
        stack: None,
        cause: Some(WireValue::HeapRef(err_inner)),
    });
    let sparse_arr = g.alloc(WireHeapObject::Array(vec![
        Some(WireValue::Int32(-42)),
        None,
        Some(WireValue::Float64(-0.0)),
        Some(WireValue::Float64(f64::NAN)),
    ]));

    let root = g.alloc(WireHeapObject::Object(vec![
        ("undef".into(), WireValue::Undefined),
        ("nil".into(), WireValue::Null),
        ("t".into(), WireValue::Bool(true)),
        ("f".into(), WireValue::Bool(false)),
        (
            "big".into(),
            WireValue::BigInt {
                negative: true,
                limbs: vec![0xDEAD_BEEF_CAFE_BABE, 0x0123_4567_89AB_CDEF],
            },
        ),
        ("str".into(), WireValue::String("héllo 🚀".into())),
        ("date".into(), WireValue::Date(1_700_000_000_000.0)),
        (
            "re".into(),
            WireValue::RegExp {
                pattern: "^[a-z]+$".into(),
                flags: "giu".into(),
            },
        ),
        ("ab".into(), WireValue::HeapRef(ab)),
        ("u32".into(), WireValue::HeapRef(ta_u32)),
        ("dv".into(), WireValue::HeapRef(ta_dv)),
        ("err".into(), WireValue::HeapRef(err_outer)),
        ("arr".into(), WireValue::HeapRef(sparse_arr)),
    ]));
    g.root = WireValue::HeapRef(root);

    let enc = StructuredWireEncoder::default();
    let dec = StructuredWireDecoder::default();
    let bytes = enc.encode(&g).expect("encode");
    let decoded = dec.decode(&bytes).expect("decode");
    assert!(g.deep_equals(&decoded));

    // Verify both TypedArrays share the EXACT same decoded ArrayBuffer ID!
    let WireValue::HeapRef(dec_root) = decoded.root else {
        panic!("expected HeapRef");
    };
    let WireHeapObject::Object(props) = decoded.get(dec_root).unwrap() else {
        panic!("expected Object");
    };
    let u32_id = match props.iter().find(|(k, _)| k == "u32").unwrap().1 {
        WireValue::HeapRef(id) => id,
        _ => panic!("expected u32 HeapRef"),
    };
    let dv_id = match props.iter().find(|(k, _)| k == "dv").unwrap().1 {
        WireValue::HeapRef(id) => id,
        _ => panic!("expected dv HeapRef"),
    };
    let (b1, b2) = match (decoded.get(u32_id).unwrap(), decoded.get(dv_id).unwrap()) {
        (
            WireHeapObject::TypedArray { buffer_id: a, .. },
            WireHeapObject::TypedArray { buffer_id: b, .. },
        ) => (*a, *b),
        _ => panic!("expected TypedArrays"),
    };
    assert_eq!(b1, b2, "shared ArrayBuffer identity must be preserved");
}

#[test]
fn structured_wire_cyclic_object_array_map_set_roundtrip() {
    let mut g = WireGraph::new(WireValue::Undefined);
    let obj_id = g.alloc(WireHeapObject::Object(Vec::new()));
    let arr_id = g.alloc(WireHeapObject::Array(Vec::new()));
    let map_id = g.alloc(WireHeapObject::Map(Vec::new()));
    let set_id = g.alloc(WireHeapObject::Set(Vec::new()));

    // Self-referential and mutually cyclic topology:
    // obj.self = obj; obj.arr = arr; arr[0] = arr; arr[1] = map;
    // map.set(map, set); map.set(obj, arr); set.add(set); set.add(obj);
    g.set_object(
        obj_id,
        WireHeapObject::Object(vec![
            ("self".into(), WireValue::HeapRef(obj_id)),
            ("arr".into(), WireValue::HeapRef(arr_id)),
        ]),
    );
    g.set_object(
        arr_id,
        WireHeapObject::Array(vec![
            Some(WireValue::HeapRef(arr_id)),
            Some(WireValue::HeapRef(map_id)),
        ]),
    );
    g.set_object(
        map_id,
        WireHeapObject::Map(vec![
            (WireValue::HeapRef(map_id), WireValue::HeapRef(set_id)),
            (WireValue::HeapRef(obj_id), WireValue::HeapRef(arr_id)),
        ]),
    );
    g.set_object(
        set_id,
        WireHeapObject::Set(vec![
            WireValue::HeapRef(set_id),
            WireValue::HeapRef(obj_id),
        ]),
    );
    g.root = WireValue::HeapRef(obj_id);

    let bytes = StructuredWireEncoder::default().encode(&g).expect("encode cyclic");
    let decoded = StructuredWireDecoder::default().decode(&bytes).expect("decode cyclic");
    assert!(g.deep_equals(&decoded));
}

#[test]
fn structured_wire_fuzz_corruption_and_limit_rejection() {
    let mut g = WireGraph::new(WireValue::String("structured-clone-fuzz-target".into()));
    let obj = g.alloc(WireHeapObject::Object(vec![
        ("a".into(), WireValue::Int32(12345)),
        ("b".into(), WireValue::String("hello".into())),
    ]));
    g.root = WireValue::HeapRef(obj);

    let enc = StructuredWireEncoder::default();
    let dec = StructuredWireDecoder::default();
    let valid = enc.encode(&g).unwrap();

    // 1. Every truncation prefix must fail cleanly with UnexpectedEof.
    for cut in 0..valid.len() {
        let res = dec.decode(&valid[..cut]);
        assert!(res.is_err(), "truncation at {} must fail", cut);
    }

    // 2. Trailing garbage bytes must fail with TrailingBytes.
    let mut with_trailing = valid.clone();
    with_trailing.push(0xAA);
    assert_eq!(dec.decode(&with_trailing), Err(WireError::TrailingBytes(1)));

    // 3. Bad magic & unsupported version.
    let mut bad_magic = valid.clone();
    bad_magic[0] = b'X';
    assert_eq!(dec.decode(&bad_magic), Err(WireError::InvalidMagic));

    let mut bad_ver = valid.clone();
    bad_ver[4] = 99;
    assert_eq!(dec.decode(&bad_ver), Err(WireError::UnsupportedVersion(99)));

    // 4. Deterministic byte-flip fuzzing must never panic.
    for i in 0..valid.len() {
        let mut mutated = valid.clone();
        mutated[i] ^= 0xFF;
        let _ = dec.decode(&mutated);
    }

    // 5. Depth limit enforcement.
    let mut deep = WireGraph::new(WireValue::Undefined);
    let mut cur = WireValue::Int32(1);
    for _ in 0..20 {
        let id = deep.alloc(WireHeapObject::Array(vec![Some(cur)]));
        cur = WireValue::HeapRef(id);
    }
    deep.root = cur;
    let tight_limits = WireCodecLimits {
        max_depth: 10,
        ..WireCodecLimits::default()
    };
    assert_eq!(
        StructuredWireEncoder::new(tight_limits).encode(&deep),
        Err(WireError::MaxDepthExceeded(10))
    );
}

#[test]
fn structured_wire_rejects_invalid_regexp_flags_and_typedarray_bounds() {
    let mut g = WireGraph::new(WireValue::RegExp {
        pattern: "a".into(),
        flags: "uv".into(), // u and v are mutually exclusive in ES2024
    });
    assert_eq!(
        StructuredWireEncoder::default().encode(&g),
        Err(WireError::InvalidRegExpFlags("uv".into()))
    );

    // Unaligned Float64Array offset must be rejected.
    let ab = g.alloc(WireHeapObject::ArrayBuffer(vec![0u8; 16]));
    let bad_ta = g.alloc(WireHeapObject::TypedArray {
        kind: WireTypedArrayKind::Float64,
        buffer_id: ab,
        byte_offset: 3, // not divisible by 8
        byte_length: 8,
    });
    g.root = WireValue::HeapRef(bad_ta);
    assert_eq!(
        StructuredWireEncoder::default().encode(&g),
        Err(WireError::InvalidTypedArrayBounds)
    );
}

// ============================================================================
// 5. ES Module Graph Linker & Top-Level `await` Evaluator
// ============================================================================

#[test]
fn es_module_tarjan_scc_cyclic_linking_and_live_bindings() {
    let mut linker = ModuleGraphLinker::new();

    // Cyclic pair: a.js <-> b.js
    // a.js imports { bVal } from b.js, exports aVal (starts 10, updated to 42).
    // b.js imports { aVal } from a.js, exports bVal = 7.
    let mod_a = linker.register_module("./a.js", |m| {
        m.add_import(ImportEntry::Named {
            module_request: "./b.js".into(),
            import_name: "bVal".into(),
            local_name: "bVal".into(),
        });
        m.add_export(ExportEntry::Local {
            export_name: "aVal".into(),
            local_name: "aVal".into(),
        });
        m.add_export(ExportEntry::Local {
            export_name: "seenB".into(),
            local_name: "seenB".into(),
        });
        m.add_step(ModuleStep::Trace("eval a".into()));
        m.add_step(ModuleStep::SetLocal {
            local_name: "aVal".into(),
            value: ModuleValue::Int(10),
        });
        m.add_step(ModuleStep::CopyImportToLocal {
            import_local: "bVal".into(),
            target_local: "seenB".into(),
        });
        m.add_step(ModuleStep::SetLocal {
            local_name: "aVal".into(),
            value: ModuleValue::Int(42),
        });
    });

    let mod_b = linker.register_module("./b.js", |m| {
        m.add_import(ImportEntry::Named {
            module_request: "./a.js".into(),
            import_name: "aVal".into(),
            local_name: "aVal".into(),
        });
        m.add_export(ExportEntry::Local {
            export_name: "bVal".into(),
            local_name: "bVal".into(),
        });
        m.add_step(ModuleStep::Trace("eval b".into()));
        m.add_step(ModuleStep::SetLocal {
            local_name: "bVal".into(),
            value: ModuleValue::Int(7),
        });
    });

    let sccs = linker.link(mod_a).expect("link cyclic graph");
    assert_eq!(sccs.len(), 1, "a and b must form a single Tarjan SCC");
    assert_eq!(sccs[0].len(), 2);
    assert_eq!(linker.get_module(mod_a).unwrap().status, ModuleStatus::Linked);
    assert_eq!(linker.get_module(mod_b).unwrap().status, ModuleStatus::Linked);

    let res = linker.evaluate(mod_a).expect("evaluate cyclic graph");
    assert_eq!(res.completion, EvalCompletion::Fulfilled);
    // Depth-first post-order: b evaluates before a.
    assert_eq!(res.execution_trace, vec!["eval b", "eval a"]);
    assert_eq!(
        linker.read_live_export(mod_a, "seenB").unwrap(),
        ModuleValue::Int(7)
    );
    // Live binding: reading `aVal` via `a.js` sees the updated value 42.
    assert_eq!(
        linker.read_live_export(mod_a, "aVal").unwrap(),
        ModuleValue::Int(42)
    );
}

#[test]
fn es_module_star_reexports_diamond_dedup_and_ambiguity_detection() {
    let mut linker = ModuleGraphLinker::new();

    // Base module exports `shared` and `default`
    linker.register_module("./base.js", |m| {
        m.add_export(ExportEntry::Local {
            export_name: "shared".into(),
            local_name: "shared".into(),
        });
        m.add_export(ExportEntry::Local {
            export_name: "default".into(),
            local_name: "def".into(),
        });
    });

    // Left and Right both star-re-export ./base.js AND each defines its own `conflict`
    linker.register_module("./left.js", |m| {
        m.add_export(ExportEntry::Star {
            module_request: "./base.js".into(),
        });
        m.add_export(ExportEntry::Local {
            export_name: "conflict".into(),
            local_name: "c_left".into(),
        });
    });
    linker.register_module("./right.js", |m| {
        m.add_export(ExportEntry::Star {
            module_request: "./base.js".into(),
        });
        m.add_export(ExportEntry::Local {
            export_name: "conflict".into(),
            local_name: "c_right".into(),
        });
    });

    // Barrel re-exports * from left and right
    let barrel = linker.register_module("./barrel.js", |m| {
        m.add_export(ExportEntry::Star {
            module_request: "./left.js".into(),
        });
        m.add_export(ExportEntry::Star {
            module_request: "./right.js".into(),
        });
    });

    // `shared` resolves unambiguously via diamond deduplication to ./base.js!
    let base_id = linker.get_id("./base.js").unwrap();
    assert_eq!(
        linker.resolve_export(barrel, "shared").unwrap(),
        ExportBinding::Resolved {
            module_id: base_id,
            binding_name: "shared".into(),
        }
    );
    // `default` is NEVER re-exported by `export * from`!
    assert_eq!(
        linker.resolve_export(barrel, "default").unwrap(),
        ExportBinding::NotFound
    );
    // `conflict` MUST be detected as Ambiguous!
    assert_eq!(
        linker.resolve_export(barrel, "conflict").unwrap(),
        ExportBinding::Ambiguous
    );

    // Consumer importing `conflict` from barrel must fail linking with AmbiguousStarExport
    // and roll back cleanly to Unlinked!
    let consumer = linker.register_module("./consumer.js", |m| {
        m.add_import(ImportEntry::Named {
            module_request: "./barrel.js".into(),
            import_name: "conflict".into(),
            local_name: "c".into(),
        });
    });
    assert_eq!(
        linker.link(consumer),
        Err(ModuleError::AmbiguousStarExport {
            module: "./barrel.js".into(),
            export_name: "conflict".into(),
        })
    );
    assert_eq!(
        linker.get_module(consumer).unwrap().status,
        ModuleStatus::Unlinked
    );
}

#[test]
fn es_module_diamond_top_level_await_evaluation_order() {
    let mut linker = ModuleGraphLinker::new();
    let p_left = PromiseId(10);
    let p_right = PromiseId(20);

    let mod_left = linker.register_module("./tla_left.js", |m| {
        m.add_export(ExportEntry::Local {
            export_name: "x".into(),
            local_name: "x".into(),
        });
        m.add_step(ModuleStep::Trace("left:start".into()));
        m.add_step(ModuleStep::AwaitPromise {
            promise_id: p_left,
            result_local: "x".into(),
        });
        m.add_step(ModuleStep::Trace("left:done".into()));
    });

    let mod_right = linker.register_module("./tla_right.js", |m| {
        m.add_export(ExportEntry::Local {
            export_name: "y".into(),
            local_name: "y".into(),
        });
        m.add_step(ModuleStep::Trace("right:start".into()));
        m.add_step(ModuleStep::AwaitPromise {
            promise_id: p_right,
            result_local: "y".into(),
        });
        m.add_step(ModuleStep::Trace("right:done".into()));
    });

    let mod_entry = linker.register_module("./entry.js", |m| {
        m.add_import(ImportEntry::Named {
            module_request: "./tla_left.js".into(),
            import_name: "x".into(),
            local_name: "x".into(),
        });
        m.add_import(ImportEntry::Named {
            module_request: "./tla_right.js".into(),
            import_name: "y".into(),
            local_name: "y".into(),
        });
        m.add_export(ExportEntry::Local {
            export_name: "total".into(),
            local_name: "total".into(),
        });
        m.add_step(ModuleStep::Trace("entry:run".into()));
        m.add_step(ModuleStep::AddImportInt {
            import_local: "x".into(),
            delta: 100,
            target_local: "total".into(),
        });
    });

    linker.link(mod_entry).unwrap();

    // Start evaluation: both left and right begin and suspend on their promises;
    // entry does NOT execute yet because pending_async_dependencies == 2.
    let r1 = linker.evaluate(mod_entry).unwrap();
    assert_eq!(
        r1.completion,
        EvalCompletion::Pending {
            pending_promises: vec![p_left, p_right]
        }
    );
    assert_eq!(r1.execution_trace, vec!["left:start", "right:start"]);
    assert_eq!(
        linker.get_module(mod_entry).unwrap().status,
        ModuleStatus::EvaluatingAsync
    );

    // Resolve right first: right completes, but entry still waits on left!
    let r2 = linker
        .resolve_promise(mod_entry, p_right, ModuleValue::Int(5))
        .unwrap();
    assert_eq!(
        r2.completion,
        EvalCompletion::Pending {
            pending_promises: vec![p_left]
        }
    );
    assert_eq!(
        linker.get_module(mod_right).unwrap().status,
        ModuleStatus::Evaluated
    );
    assert_eq!(
        linker.get_module(mod_entry).unwrap().status,
        ModuleStatus::EvaluatingAsync
    );

    // Resolve left: left completes, unblocks entry, entry computes total = 23 + 100 = 123!
    let r3 = linker
        .resolve_promise(mod_entry, p_left, ModuleValue::Int(23))
        .unwrap();
    assert_eq!(r3.completion, EvalCompletion::Fulfilled);
    assert_eq!(
        r3.execution_trace,
        vec![
            "left:start",
            "right:start",
            "right:done",
            "left:done",
            "entry:run"
        ]
    );
    assert_eq!(
        linker.get_module(mod_left).unwrap().status,
        ModuleStatus::Evaluated
    );
    assert_eq!(
        linker.read_live_export(mod_entry, "total").unwrap(),
        ModuleValue::Int(123)
    );
}

#[test]
fn es_module_tla_deterministic_rejection_propagation() {
    let mut linker = ModuleGraphLinker::new();
    let p_db = PromiseId(77);

    let db = linker.register_module("./db.js", |m| {
        m.add_step(ModuleStep::Trace("db:connect".into()));
        m.add_step(ModuleStep::AwaitPromise {
            promise_id: p_db,
            result_local: "conn".into(),
        });
        m.add_step(ModuleStep::Trace("db:unreachable".into()));
    });
    let svc = linker.register_module("./service.js", |m| {
        m.add_import(ImportEntry::SideEffect {
            module_request: "./db.js".into(),
        });
        m.add_step(ModuleStep::Trace("service:unreachable".into()));
    });
    let app = linker.register_module("./app.js", |m| {
        m.add_import(ImportEntry::SideEffect {
            module_request: "./service.js".into(),
        });
        m.add_step(ModuleStep::Trace("app:unreachable".into()));
    });

    linker.link(app).unwrap();
    let r1 = linker.evaluate(app).unwrap();
    assert!(matches!(r1.completion, EvalCompletion::Pending { .. }));

    // Reject db's promise -> must propagate deterministically to db, service, and app!
    let r2 = linker.reject_promise(app, p_db, "ECONNREFUSED").unwrap();
    let expected_err = ModuleError::EvaluationRejected {
        module: "./db.js".into(),
        reason: "ECONNREFUSED".into(),
    };
    assert_eq!(r2.completion, EvalCompletion::Rejected(expected_err.clone()));
    assert_eq!(
        linker.get_module(db).unwrap().status,
        ModuleStatus::EvaluationError
    );
    assert_eq!(
        linker.get_module(svc).unwrap().status,
        ModuleStatus::EvaluationError
    );
    assert_eq!(
        linker.get_module(app).unwrap().status,
        ModuleStatus::EvaluationError
    );
    assert_eq!(r2.execution_trace, vec!["db:connect"]);

    // Subsequent re-evaluation of `app` must deterministically return the exact same error.
    let r3 = linker.evaluate(app).unwrap();
    assert_eq!(r3.completion, EvalCompletion::Rejected(expected_err));
}

#[test]
fn es_module_namespace_object_and_exported_names() {
    let mut linker = ModuleGraphLinker::new();
    let math = linker.register_module("./math.js", |m| {
        m.add_export(ExportEntry::Local {
            export_name: "PI".into(),
            local_name: "PI".into(),
        });
        m.add_export(ExportEntry::Local {
            export_name: "E".into(),
            local_name: "E".into(),
        });
        m.add_step(ModuleStep::SetLocal {
            local_name: "PI".into(),
            value: ModuleValue::Int(3),
        });
        m.add_step(ModuleStep::SetLocal {
            local_name: "E".into(),
            value: ModuleValue::Int(2),
        });
    });

    let wrapper = linker.register_module("./wrapper.js", |m| {
        m.add_export(ExportEntry::StarAsNamespace {
            module_request: "./math.js".into(),
            export_name: "mathNs".into(),
        });
    });

    linker.link(wrapper).unwrap();
    linker.evaluate(wrapper).unwrap();

    assert_eq!(
        linker.get_exported_names(math).unwrap(),
        vec!["E".to_string(), "PI".to_string()]
    );
    assert_eq!(
        linker.read_live_export(wrapper, "mathNs").unwrap(),
        ModuleValue::Namespace(math)
    );
}

// ============================================================================
// 6. Stress & Edge-Case Integration Tests (Bringing Suite to 23+ Tests)
// ============================================================================

#[test]
fn stress_weak_gc_coordinator_500_ephemerons_and_weakrefs() {
    let mut coord = WeakGcCoordinator::new(BarrierMode::HybridIncremental);
    let wm_obj = GcObjId(1);
    let wm_id = WeakMapId(1);
    coord
        .barrier
        .allocate(wm_obj, WeakTargetKind::Object, GcGeneration::Old, 256);
    coord.barrier.attach_weak_map(wm_obj, wm_id).unwrap();
    coord.ephemerons.create_weak_map(wm_id);

    let reg = coord.registries.create_registry(CallbackId(1), "stress");
    let mut live_roots = vec![wm_obj];
    let mut weak_refs = Vec::new();

    for i in 0..250u64 {
        let key = GcObjId(1000 + i * 2);
        let val = GcObjId(1001 + i * 2);
        coord
            .barrier
            .allocate(key, WeakTargetKind::Object, GcGeneration::Young, 32);
        coord
            .barrier
            .allocate(val, WeakTargetKind::Object, GcGeneration::Young, 32);
        coord
            .ephemerons
            .set_entry(wm_id, key, WeakTargetKind::Object, val)
            .unwrap();
        let wr = coord
            .weak_refs
            .create(val, WeakTargetKind::Object, &mut coord.kept_set)
            .unwrap();
        weak_refs.push((i, wr, val));
        coord
            .registries
            .register(
                reg,
                key,
                WeakTargetKind::Object,
                HeldValue::Number(i as f64),
                None,
                coord.kept_set.current_epoch(),
            )
            .unwrap();
        if i % 2 == 0 {
            live_roots.push(key);
        }
    }

    // End turn so KeptObjects doesn't pin odd keys/values.
    coord.end_job_turn();
    let report = coord.run_gc_cycle(&live_roots).unwrap();

    // 125 even keys + 125 even values + 1 wm_obj = 251 surviving; 250 odd objects reclaimed!
    assert_eq!(report.surviving_objects, 251);
    assert_eq!(report.reclaimed_objects.len(), 250);
    assert_eq!(report.enqueued_finalizers, 125);
    assert_eq!(report.cleared_weak_refs.len(), 125);

    for (i, wr, val) in weak_refs {
        let d = coord.weak_refs.deref(wr, &mut coord.kept_set).unwrap();
        if i % 2 == 0 {
            assert_eq!(d, Some(val));
        } else {
            assert_eq!(d, None);
        }
    }
}

#[test]
fn stress_superinstruction_fuser_randomized_arith_branches() {
    let fuser = SuperinstructionFuser::default();
    let vm = SuperVmExecutor::default();

    // Build a multi-branch loop with arithmetic, bitwise, and compare-branch patterns.
    // local 0 = i, local 1 = acc, local 2 = limit
    let mut chunk = BytecodeChunk::new("stress_arith", 3);
    chunk.emit(BaseOp::ConstInt(0)); // 0
    chunk.emit(BaseOp::StoreLocal(0)); // 1
    chunk.emit(BaseOp::ConstInt(1)); // 2
    chunk.emit(BaseOp::StoreLocal(1)); // 3
    // head = 4:
    chunk.emit(BaseOp::LoadLocal(0)); // 4
    chunk.emit(BaseOp::LoadLocal(2)); // 5
    chunk.emit(BaseOp::CmpLt); // 6
    chunk.emit(BaseOp::JumpIfFalse(13)); // 7 -> 21
    chunk.emit(BaseOp::LoadLocal(1)); // 8
    chunk.emit(BaseOp::LoadLocal(0)); // 9
    chunk.emit(BaseOp::Add); // 10
    chunk.emit(BaseOp::StoreLocal(1)); // 11
    chunk.emit(BaseOp::LoadLocal(1)); // 12
    chunk.emit(BaseOp::ConstInt(3)); // 13
    chunk.emit(BaseOp::Add); // 14
    chunk.emit(BaseOp::StoreLocal(1)); // 15
    chunk.emit(BaseOp::LoadLocal(0)); // 16
    chunk.emit(BaseOp::ConstInt(1)); // 17
    chunk.emit(BaseOp::Add); // 18
    chunk.emit(BaseOp::StoreLocal(0)); // 19
    chunk.emit(BaseOp::JumpBack(16)); // 20 -> 4
    // exit = 21:
    chunk.emit(BaseOp::LoadLocal(1)); // 21
    chunk.emit(BaseOp::Return); // 22

    for limit in [0i64, 1, 10, 50, 200] {
        let (u, f, fc) = vm
            .verify_equivalence(
                &fuser,
                &chunk,
                &[VmValue::Int(0), VmValue::Int(0), VmValue::Int(limit)],
                VmHeap::default(),
            )
            .expect("equivalence");
        assert_eq!(u.return_value, f.return_value);
        assert!(fc.report.reduction_ratio() > 0.4);
    }
}

#[test]
fn stress_sourcemap_v3_large_mapping_table_binary_search() {
    let mut b = SourceMapBuilder::new(Some("big.js".into()));
    let s0 = b.add_source("a.ts", None);
    let s1 = b.add_source("b.ts", None);

    for line in 0..50u32 {
        for col_idx in 0..40u32 {
            let gen_col = col_idx * 5;
            let src = if (line + col_idx) % 2 == 0 { s0 } else { s1 };
            b.add_mapping(line, gen_col, Some(src), Some(line * 2), Some(col_idx), None);
        }
    }

    let map = b.build();
    assert_eq!(map.segment_count(), 2000);
    let json = map.to_json();
    let decoded = SourceMapV3::from_json(&json).expect("roundtrip 2000 segments");
    assert_eq!(decoded.segment_count(), 2000);

    // Spot-check binary search between columns on every line.
    for line in 0..50u32 {
        let loc = decoded
            .original_position_for(line, 103, LookupBias::GreatestLowerBound)
            .expect("lookup");
        // col 103 snaps to gen_col 100 => col_idx = 20
        assert_eq!(loc.orig_line, line * 2);
        assert_eq!(loc.orig_col, 20);
    }
}

#[test]
fn stress_structured_wire_large_dag_and_object_limit() {
    let mut g = WireGraph::new(WireValue::Undefined);
    let shared_leaf = g.alloc(WireHeapObject::Object(vec![(
        "leaf".into(),
        WireValue::String("shared-payload".into()),
    )]));
    let mut elems = Vec::with_capacity(500);
    for i in 0..500i32 {
        if i % 2 == 0 {
            elems.push(Some(WireValue::HeapRef(shared_leaf)));
        } else {
            elems.push(Some(WireValue::Int32(i)));
        }
    }
    let root_arr = g.alloc(WireHeapObject::Array(elems));
    g.root = WireValue::HeapRef(root_arr);

    let bytes = StructuredWireEncoder::default().encode(&g).unwrap();
    // Because `shared_leaf` is referenced 250 times via compact TAG_OBJECT_REF,
    // total wire size stays tiny (< 2 KB)!
    assert!(bytes.len() < 2048, "wire payload too large: {}", bytes.len());
    let decoded = StructuredWireDecoder::default().decode(&bytes).unwrap();
    assert!(g.deep_equals(&decoded));

    // Verify max_objects limit triggers cleanly on decode.
    let tiny_limits = WireCodecLimits {
        max_objects: 1,
        ..WireCodecLimits::default()
    };
    assert_eq!(
        StructuredWireDecoder::new(tiny_limits).decode(&bytes),
        Err(WireError::MaxObjectsExceeded(1))
    );
}

#[test]
fn es_module_tdz_access_and_missing_export_errors() {
    let mut linker = ModuleGraphLinker::new();
    let _a = linker.register_module("./only_x.js", |m| {
        m.add_export(ExportEntry::Local {
            export_name: "x".into(),
            local_name: "x".into(),
        });
    });
    let b = linker.register_module("./wants_y.js", |m| {
        m.add_import(ImportEntry::Named {
            module_request: "./only_x.js".into(),
            import_name: "y".into(),
            local_name: "y".into(),
        });
    });

    assert_eq!(
        linker.link(b),
        Err(ModuleError::UnresolvedExport {
            importer: "./wants_y.js".into(),
            target: "./only_x.js".into(),
            export_name: "y".into(),
        })
    );

    // TDZ check: reading an exported binding after link() but before evaluate()
    // must raise ReferenceError (`ModuleError::TdzAccess`).
    let a_id = linker.get_id("./only_x.js").unwrap();
    linker.link(a_id).unwrap();
    assert_eq!(
        linker.read_live_export(a_id, "x"),
        Err(ModuleError::TdzAccess {
            module: "./only_x.js".into(),
            binding: "x".into(),
        })
    );
}

#[test]
fn es_module_duplicate_export_and_sync_throw_rejection() {
    let mut linker = ModuleGraphLinker::new();
    let dup = linker.register_module("./dup.js", |m| {
        m.add_export(ExportEntry::Local {
            export_name: "foo".into(),
            local_name: "foo1".into(),
        });
        m.add_export(ExportEntry::Local {
            export_name: "foo".into(),
            local_name: "foo2".into(),
        });
    });
    assert_eq!(
        linker.link(dup),
        Err(ModuleError::DuplicateExport {
            module: "./dup.js".into(),
            export_name: "foo".into(),
        })
    );

    // Synchronous throw in leaf propagates to importer.
    let _leaf = linker.register_module("./boom.js", |m| {
        m.add_step(ModuleStep::Throw("sync failure".into()));
    });
    let root = linker.register_module("./root_boom.js", |m| {
        m.add_import(ImportEntry::SideEffect {
            module_request: "./boom.js".into(),
        });
    });
    linker.link(root).unwrap();
    let res = linker.evaluate(root).unwrap();
    assert_eq!(
        res.completion,
        EvalCompletion::Rejected(ModuleError::EvaluationRejected {
            module: "./boom.js".into(),
            reason: "sync failure".into(),
        })
    );
    assert_eq!(
        linker.get_module(root).unwrap().status,
        ModuleStatus::EvaluationError
    );
}
