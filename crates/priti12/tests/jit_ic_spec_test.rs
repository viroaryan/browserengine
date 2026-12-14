//! Integration tests for Phase 6/10 Part A: `priti12::jit_ic_spec` (`E-01..E-12`).

use std::collections::HashMap;
use std::time::Instant;

use priti12::jit_ic_spec::{
    BYTECODE_ABI_VERSION, BYTECODE_CACHE_MAGIC, BytecodeCodecError, BytecodeDeserializer,
    BytecodeSerializer, CachedConstant, CachedFunctionChunk, CachedOp, CallIcSite, CharClassBitset,
    DeoptMaterializer, DeoptReason, ElementKind, ElementKindIc, EscapeGraph, EscapeState,
    ExecutionTier, FieldRepresentation, InlineCacheTable, IrBinOp, IrFunction,
    IrInst, JsObjectInstance, JsVal, LineMappingEntry, MAX_FAST_PROPERTIES, ObjectId,
    ObservedTypes, PritiJitSpecEngine, PropertyAttributes, PropertyIcEntry, PropertyIcState,
    RegExpDfaCache, RegExpDfaCompiler, RegExpFlags, RegexCompileError, ScalarReplacementPass,
    ShapeHint, ShapeId, ShapeTransitionTable, SourceHash, SpeculationHint, TierUpController,
    TierUpDecision, TierUpPolicy, TypeFeedbackVector, VirtualReg,
};

#[test]
fn test_e01_shape_transition_tree_and_reuse() {
    let mut table = ShapeTransitionTable::new();
    let s1 = table.add_property_transition(ShapeId::EMPTY, "x", PropertyAttributes::DATA_DEFAULT);
    let s2 = table.add_property_transition(s1, "y", PropertyAttributes::DATA_DEFAULT);
    let s3 = table.add_property_transition(s2, "z", PropertyAttributes::DATA_DEFAULT);

    // Repeating the same transition path must reuse exact ShapeIds (transition cache hits).
    let s1_again =
        table.add_property_transition(ShapeId::EMPTY, "x", PropertyAttributes::DATA_DEFAULT);
    let s2_again = table.add_property_transition(s1_again, "y", PropertyAttributes::DATA_DEFAULT);
    assert_eq!(s1, s1_again);
    assert_eq!(s2, s2_again);
    assert_eq!(table.stats().transition_hits, 2);

    // Branch off s1 with a different property "w".
    let s_branch = table.add_property_transition(s1, "w", PropertyAttributes::DATA_DEFAULT);
    assert_ne!(s_branch, s2);
    assert_eq!(table.common_ancestor(s3, s_branch), s1);
    assert_eq!(table.shape_lineage(s3), vec![ShapeId::EMPTY, s1, s2, s3]);

    // Verify deterministic slot offsets.
    let node_s3 = table.get_shape(s3).expect("s3 exists");
    assert_eq!(node_s3.slot_count, 3);
    assert_eq!(
        node_s3
            .lookup_own(table.lookup_key("x").unwrap())
            .unwrap()
            .slot_offset,
        0
    );
    assert_eq!(
        node_s3
            .lookup_own(table.lookup_key("y").unwrap())
            .unwrap()
            .slot_offset,
        1
    );
    assert_eq!(
        node_s3
            .lookup_own(table.lookup_key("z").unwrap())
            .unwrap()
            .slot_offset,
        2
    );
}

#[test]
fn test_e01_delete_property_rollback_and_dictionary_mode() {
    let mut table = ShapeTransitionTable::new();
    let s1 = table.add_property_transition(ShapeId::EMPTY, "a", PropertyAttributes::DATA_DEFAULT);
    let s2 = table.add_property_transition(s1, "b", PropertyAttributes::DATA_DEFAULT);
    let s3 = table.add_property_transition(s2, "c", PropertyAttributes::DATA_DEFAULT);

    // Deleting the most recently added leaf property ("c") rolls back to s2 without dictionary conversion.
    let rolled_back = table.delete_property_to_dictionary(s3, "c");
    assert_eq!(rolled_back, s2);
    assert!(!table.get_shape(rolled_back).unwrap().is_dictionary);

    // Deleting a middle property ("a") converts to dictionary mode.
    let dict_shape = table.delete_property_to_dictionary(s3, "a");
    let dict_node = table.get_shape(dict_shape).unwrap();
    assert!(dict_node.is_dictionary);
    assert!(dict_node.lookup_own(table.lookup_key("a").unwrap()).is_none());
    assert!(dict_node.lookup_own(table.lookup_key("b").unwrap()).is_some());
    assert_eq!(table.stats().dictionary_conversions, 1);

    // Exceeding MAX_FAST_PROPERTIES triggers automatic dictionary conversion.
    let mut cur = ShapeId::EMPTY;
    for i in 0..=MAX_FAST_PROPERTIES {
        cur = table.add_property_transition(
            cur,
            &format!("prop_{}", i),
            PropertyAttributes::DATA_DEFAULT,
        );
    }
    assert!(table.get_shape(cur).unwrap().is_dictionary);
}

#[test]
fn test_e01_field_representation_widening_and_deprecation() {
    let mut table = ShapeTransitionTable::new();
    let s_smi = table.add_property_transition_with_rep(
        ShapeId::EMPTY,
        "count",
        PropertyAttributes::DATA_DEFAULT,
        FieldRepresentation::Smi,
    );
    let s_dbl = table.deprecate_and_widen_field_rep(s_smi, "count", FieldRepresentation::Double);
    assert_ne!(s_smi, s_dbl);
    assert!(table.get_shape(s_smi).unwrap().deprecated);
    assert_eq!(
        table.get_shape(s_smi).unwrap().deprecated_replacement,
        Some(s_dbl)
    );
    let sym = table.lookup_key("count").unwrap();
    assert_eq!(
        table.get_shape(s_dbl).unwrap().lookup_own(sym).unwrap().field_rep,
        FieldRepresentation::Double
    );

    let s_tagged =
        table.deprecate_and_widen_field_rep(s_dbl, "count", FieldRepresentation::HeapObject);
    assert_eq!(
        table
            .get_shape(s_tagged)
            .unwrap()
            .lookup_own(sym)
            .unwrap()
            .field_rep,
        FieldRepresentation::Tagged
    );
}

#[test]
fn test_e02_prototype_chain_lookup_and_validity_cell_invalidation() {
    let mut table = ShapeTransitionTable::new();
    let proto_root = table.create_root_with_prototype(None, 8, true);
    let proto_with_fn =
        table.add_property_transition(proto_root, "greet", PropertyAttributes::METHOD);
    let cell_id = table.prototype_chain_validity_cell(proto_with_fn);
    assert!(table.get_validity_cell(cell_id).unwrap().valid);

    let inst_root = table.create_root_with_prototype(Some(proto_with_fn), 8, false);
    let inst_shape =
        table.add_property_transition(inst_root, "name", PropertyAttributes::DATA_DEFAULT);

    // Lookup own property vs prototype property.
    let own = table.lookup_property_in_chain(inst_shape, "name").unwrap();
    assert!(own.is_own);
    assert_eq!(own.prototype_depth, 0);
    assert!(own.validity_cell_id.is_none());

    let inherited = table.lookup_property_in_chain(inst_shape, "greet").unwrap();
    assert!(!inherited.is_own);
    assert_eq!(inherited.prototype_depth, 1);
    assert_eq!(inherited.holder_shape, proto_with_fn);
    assert_eq!(inherited.validity_cell_id, Some(cell_id));

    // Register an IC site against the validity cell and then invalidate the prototype.
    table.register_ic_validity_dependency(cell_id, 42);
    let affected = table.invalidate_prototype_chain(proto_with_fn);
    assert_eq!(affected, vec![42]);
    let cell = table.get_validity_cell(cell_id).unwrap();
    assert!(!cell.valid);
    assert!(cell.generation > inherited.validity_generation);
}

#[test]
fn test_e03_property_ic_lifecycle_mono_poly_mega() {
    let mut shapes = ShapeTransitionTable::new();
    let mut ics = InlineCacheTable::new();
    let sym = shapes.intern_key("x");

    // Create 6 distinct shapes that all have property "x" at different offsets.
    let mut test_shapes = Vec::new();
    for i in 0..6 {
        let mut s = ShapeId::EMPTY;
        for j in 0..i {
            s = shapes.add_property_transition(
                s,
                &format!("pad_{}_{}", i, j),
                PropertyAttributes::DATA_DEFAULT,
            );
        }
        s = shapes.add_property_transition(s, "x", PropertyAttributes::DATA_DEFAULT);
        test_shapes.push(s);
    }

    let site_id = 100;
    assert_eq!(ics.load_state(site_id), &PropertyIcState::Uninitialized);

    // 1st shape -> Monomorphic
    let lookup0 = shapes.lookup_property_in_chain(test_shapes[0], "x").unwrap();
    ics.update_load_ic(
        site_id,
        sym,
        PropertyIcEntry {
            receiver_shape: test_shapes[0],
            target_shape: None,
            holder_shape: lookup0.holder_shape,
            slot_offset: lookup0.slot_offset,
            is_in_object: lookup0.is_in_object,
            is_own: true,
            is_accessor: false,
            field_rep: FieldRepresentation::Tagged,
            validity_cell_id: None,
            validity_generation: 0,
            hit_count: 1,
        },
        &mut shapes,
    );
    assert!(ics.load_state(site_id).is_monomorphic());
    assert!(ics.probe_load_ic(site_id, test_shapes[0], sym, &shapes).is_some());
    assert_eq!(ics.stats().mono_hits, 1);

    // 2nd, 3rd, 4th shapes -> Polymorphic (up to 4 entries)
    for &sh in &test_shapes[1..4] {
        let lk = shapes.lookup_property_in_chain(sh, "x").unwrap();
        ics.update_load_ic(
            site_id,
            sym,
            PropertyIcEntry {
                receiver_shape: sh,
                target_shape: None,
                holder_shape: lk.holder_shape,
                slot_offset: lk.slot_offset,
                is_in_object: lk.is_in_object,
                is_own: true,
                is_accessor: false,
                field_rep: FieldRepresentation::Tagged,
                validity_cell_id: None,
                validity_generation: 0,
                hit_count: 1,
            },
            &mut shapes,
        );
        assert!(ics.load_state(site_id).is_polymorphic());
    }
    assert_eq!(ics.load_state(site_id).entry_count(), 4);
    assert!(ics.probe_load_ic(site_id, test_shapes[3], sym, &shapes).is_some());
    assert_eq!(ics.stats().poly_hits, 1);

    // 5th shape -> Megamorphic + shared stub cache fallback
    let lk4 = shapes.lookup_property_in_chain(test_shapes[4], "x").unwrap();
    ics.update_load_ic(
        site_id,
        sym,
        PropertyIcEntry {
            receiver_shape: test_shapes[4],
            target_shape: None,
            holder_shape: lk4.holder_shape,
            slot_offset: lk4.slot_offset,
            is_in_object: lk4.is_in_object,
            is_own: true,
            is_accessor: false,
            field_rep: FieldRepresentation::Tagged,
            validity_cell_id: None,
            validity_generation: 0,
            hit_count: 1,
        },
        &mut shapes,
    );
    assert!(ics.load_state(site_id).is_megamorphic());
    assert!(ics.probe_load_ic(site_id, test_shapes[4], sym, &shapes).is_some());
    assert_eq!(ics.stats().mega_hits, 1);
    assert!(ics.mega_cache().hits >= 1);
}

#[test]
fn test_e03_property_ic_store_transitions_and_inline_overflow() {
    let mut engine = PritiJitSpecEngine::new();
    let mut obj = JsObjectInstance::new(ObjectId(1), ShapeId::EMPTY, 8);
    let empty_protos = HashMap::new();

    // Store 12 properties (8 in-object + 4 out-of-object overflow).
    for i in 0..12 {
        engine.ic_store_property(200 + i, &mut obj, &format!("k{}", i), JsVal::Smi(i as i32 * 10));
    }
    let node = engine.shapes.get_shape(obj.shape).unwrap();
    assert_eq!(node.slot_count, 12);
    assert_eq!(node.out_of_object_slots(), 4);

    // Verify all 12 properties load back identically via load ICs.
    for i in 0..12 {
        let loaded = engine.ic_load_property(300 + i, &obj, &format!("k{}", i), &empty_protos);
        assert_eq!(loaded, Some(JsVal::Smi(i as i32 * 10)));
    }
}

#[test]
fn test_e04_call_ic_monomorphic_polymorphic_megamorphic() {
    let mut call_ic = CallIcSite::new(1, 0x10);
    for _ in 0..20 {
        call_ic.record_call(7, ShapeId(1), 2);
    }
    assert_eq!(call_ic.monomorphic_inline_candidate(10), Some(7));
    assert_eq!(call_ic.constant_arg_count, Some(2));

    // Add 3 more distinct targets -> still polymorphic, dominant callee is still 7.
    call_ic.record_call(8, ShapeId(2), 2);
    call_ic.record_call(9, ShapeId(3), 2);
    call_ic.record_call(10, ShapeId(4), 3);
    assert!(!call_ic.megamorphic);
    assert_eq!(call_ic.constant_arg_count, None);
    let (dom, share) = call_ic.dominant_callee().unwrap();
    assert_eq!(dom, 7);
    assert!(share > 0.80);

    // 5th distinct target -> megamorphic.
    call_ic.record_call(11, ShapeId(5), 2);
    assert!(call_ic.megamorphic);
    assert!(call_ic.monomorphic_inline_candidate(1).is_none());
}

#[test]
fn test_e05_element_kind_lattice_and_ic_specialization() {
    assert_eq!(
        ElementKind::PackedSmi.join(ElementKind::PackedDouble),
        ElementKind::PackedDouble
    );
    assert_eq!(
        ElementKind::PackedDouble.join(ElementKind::HoleySmi),
        ElementKind::HoleyDouble
    );
    assert_eq!(
        ElementKind::PackedElements.join(ElementKind::HoleyDouble),
        ElementKind::HoleyElements
    );
    assert_eq!(
        ElementKind::HoleyElements.join(ElementKind::Dictionary),
        ElementKind::Dictionary
    );

    let mut arr = JsObjectInstance::new(ObjectId(99), ShapeId::EMPTY, 4);
    arr.set_element(0, JsVal::Smi(1));
    arr.set_element(1, JsVal::Smi(2));
    assert_eq!(arr.element_kind, ElementKind::PackedSmi);

    arr.set_element(2, JsVal::Double(3.5));
    assert_eq!(arr.element_kind, ElementKind::PackedDouble);

    // Creating a hole transitions to HoleyDouble / HoleyElements.
    arr.set_element(5, JsVal::Str("hi".into()));
    assert_eq!(arr.element_kind, ElementKind::HoleyElements);
    assert_eq!(arr.get_element(3), None);
    assert_eq!(arr.get_element(5), Some(&JsVal::Str("hi".into())));

    // Very sparse write converts to Dictionary.
    arr.set_element(50_000, JsVal::Smi(7));
    assert_eq!(arr.element_kind, ElementKind::Dictionary);
    assert_eq!(arr.get_element(50_000), Some(&JsVal::Smi(7)));

    // ElementKindIc tracking.
    let mut elem_ic = ElementKindIc::new(5, 0x40);
    elem_ic.record_access(ElementKind::PackedSmi, 0, false, false);
    elem_ic.record_access(ElementKind::PackedSmi, 1, false, false);
    assert!(elem_ic.is_packed_smi_fast_path());
    assert!(elem_ic.can_omit_hole_check());

    elem_ic.record_access(ElementKind::PackedDouble, 2, false, true);
    assert!(!elem_ic.can_omit_hole_check());
    assert_eq!(elem_ic.observed_kind, Some(ElementKind::HoleyDouble));
}

#[test]
fn test_e06_escape_analysis_no_escape_scalar_replacement() {
    // function pointSum(a, b) { let p = { x: a, y: b }; return p.x + p.y; }
    let mut func = IrFunction::new(1, "pointSum", 2);
    let bb = func.add_block();
    let p = func.fresh_val();
    let lx = func.fresh_val();
    let ly = func.fresh_val();
    let sum = func.fresh_val();

    let p0 = func.params[0];
    let p1 = func.params[1];
    let b = func.block_mut(bb).unwrap();
    b.push(IrInst::AllocObject {
        dst: p,
        shape: ShapeId(10),
        init_fields: vec![
            (0, "x".into(), p0),
            (1, "y".into(), p1),
        ],
    });
    b.push(IrInst::LoadField {
        dst: lx,
        obj: p,
        field_offset: 0,
        field_name: "x".into(),
    });
    b.push(IrInst::LoadField {
        dst: ly,
        obj: p,
        field_offset: 1,
        field_name: "y".into(),
    });
    b.push(IrInst::BinOp {
        dst: sum,
        op: IrBinOp::Add,
        lhs: lx,
        rhs: ly,
    });
    b.push(IrInst::Return { val: Some(sum) });

    let pass = ScalarReplacementPass::new();
    let res = pass.run(&func);

    assert_eq!(res.stats.total_allocations, 1);
    assert_eq!(res.stats.no_escape_count, 1);
    assert_eq!(res.stats.scalarized_allocations, 1);
    assert_eq!(res.stats.scalarized_fields, 2);
    assert_eq!(res.stats.eliminated_loads, 2);

    // Ensure no AllocObject or LoadField remains in rewritten IR.
    let rewritten_insts = &res.rewritten_function.blocks[0].insts;
    assert!(!rewritten_insts
        .iter()
        .any(|i| matches!(i, IrInst::AllocObject { .. } | IrInst::LoadField { .. })));
    assert!(rewritten_insts
        .iter()
        .any(|i| matches!(i, IrInst::CopyVReg { .. })));
    assert!(rewritten_insts
        .iter()
        .any(|i| matches!(i, IrInst::WriteVReg { .. })));
}

#[test]
fn test_e06_escape_analysis_global_and_arg_escape_propagation() {
    let mut func = IrFunction::new(2, "escapeCases", 0);
    let bb = func.add_block();
    let child = func.fresh_val();
    let parent = func.fresh_val();
    let arg_obj = func.fresh_val();
    let call_res = func.fresh_val();

    let b = func.block_mut(bb).unwrap();
    b.push(IrInst::AllocObject {
        dst: child,
        shape: ShapeId(1),
        init_fields: vec![],
    });
    b.push(IrInst::AllocObject {
        dst: parent,
        shape: ShapeId(2),
        init_fields: vec![(0, "nested".into(), child)],
    });
    b.push(IrInst::AllocObject {
        dst: arg_obj,
        shape: ShapeId(3),
        init_fields: vec![],
    });
    // arg_obj passed to a callee whose arg 0 is marked no-escape -> ArgEscape (not GlobalEscape).
    b.push(IrInst::Call {
        dst: call_res,
        callee_fn_id: 99,
        args: vec![arg_obj],
        callee_no_escape_args: vec![true],
    });
    // Returning parent causes BOTH parent AND nested child to GlobalEscape!
    b.push(IrInst::Return { val: Some(parent) });

    let graph = EscapeGraph::analyze(&func);
    assert_eq!(
        graph.node_for_value(parent).unwrap().escape_state,
        EscapeState::GlobalEscape
    );
    assert_eq!(
        graph.node_for_value(child).unwrap().escape_state,
        EscapeState::GlobalEscape
    );
    assert_eq!(
        graph.node_for_value(arg_obj).unwrap().escape_state,
        EscapeState::ArgEscape
    );
}

#[test]
fn test_e06_escape_analysis_deopt_object_materialization() {
    let mut shapes = ShapeTransitionTable::new();
    let s1 = shapes.add_property_transition(ShapeId::EMPTY, "x", PropertyAttributes::DATA_DEFAULT);
    let s2 = shapes.add_property_transition(s1, "y", PropertyAttributes::DATA_DEFAULT);

    let mut func = IrFunction::new(3, "deoptMat", 2);
    let bb = func.add_block();
    let p = func.fresh_val();
    let lx = func.fresh_val();

    let p0 = func.params[0];
    let p1 = func.params[1];
    let b = func.block_mut(bb).unwrap();
    b.push(IrInst::AllocObject {
        dst: p,
        shape: s2,
        init_fields: vec![
            (0, "x".into(), p0),
            (1, "y".into(), p1),
        ],
    });
    b.push(IrInst::Safepoint {
        bytecode_offset: 0x28,
        live_vals: vec![p],
    });
    b.push(IrInst::LoadField {
        dst: lx,
        obj: p,
        field_offset: 0,
        field_name: "x".into(),
    });
    b.push(IrInst::Return { val: Some(lx) });

    let res = ScalarReplacementPass::new().run(&func);
    assert_eq!(res.stats.deopt_descriptors_emitted, 1);
    let descs = res.deopt_descriptors.get(&0x28).expect("safepoint descs");
    assert_eq!(descs.len(), 1);

    let mut vreg_vals = HashMap::new();
    vreg_vals.insert(VirtualReg(0), JsVal::Smi(42));
    vreg_vals.insert(VirtualReg(1), JsVal::Smi(99));

    let mut next_oid = 1000u64;
    let materialized =
        DeoptMaterializer::materialize_objects(descs, &vreg_vals, &shapes, &mut next_oid);
    let obj = materialized.get(&0).expect("materialized alloc 0");
    assert_eq!(obj.shape, s2);
    assert_eq!(obj.read_slot(0, true), Some(&JsVal::Smi(42)));
    assert_eq!(obj.read_slot(1, true), Some(&JsVal::Smi(99)));
}

#[test]
fn test_e06_escape_analysis_fixed_array_scalarization_vs_dynamic_index() {
    let mut func = IrFunction::new(4, "arrScalar", 1);
    let bb = func.add_block();
    let arr_fixed = func.fresh_val();
    let arr_dyn = func.fresh_val();
    let c10 = func.fresh_val();
    let v0 = func.fresh_val();
    let vd = func.fresh_val();
    let sum = func.fresh_val();

    let p0 = func.params[0];
    let b = func.block_mut(bb).unwrap();
    b.push(IrInst::Const {
        dst: c10,
        val: JsVal::Smi(10),
    });
    b.push(IrInst::AllocArray {
        dst: arr_fixed,
        element_kind: ElementKind::PackedSmi,
        length: 3,
    });
    b.push(IrInst::StoreElement {
        arr: arr_fixed,
        const_index: Some(0),
        idx_val: None,
        val: c10,
    });
    b.push(IrInst::LoadElement {
        dst: v0,
        arr: arr_fixed,
        const_index: Some(0),
        idx_val: None,
    });
    b.push(IrInst::AllocArray {
        dst: arr_dyn,
        element_kind: ElementKind::PackedSmi,
        length: 3,
    });
    b.push(IrInst::LoadElement {
        dst: vd,
        arr: arr_dyn,
        const_index: None,
        idx_val: Some(p0),
    });
    b.push(IrInst::BinOp {
        dst: sum,
        op: IrBinOp::Add,
        lhs: v0,
        rhs: vd,
    });
    b.push(IrInst::Return { val: Some(sum) });

    let res = ScalarReplacementPass::new().run(&func);
    assert_eq!(
        res.escape_graph.node_for_value(arr_fixed).unwrap().escape_state,
        EscapeState::NoEscape
    );
    assert_eq!(
        res.escape_graph.node_for_value(arr_dyn).unwrap().escape_state,
        EscapeState::ArgEscape
    );
    assert_eq!(res.stats.scalarized_allocations, 1);
}

#[test]
fn test_e07_regexp_dfa_literals_classes_alternation_quantifiers() {
    let mut bs = CharClassBitset::digit();
    assert!(bs.contains(b'5'));
    assert!(!bs.contains(b'a'));
    bs.set(b'x');
    assert_eq!(bs.count(), 11);

    let compiler = RegExpDfaCompiler::new();
    let dfa = compiler
        .compile(r"^[a-z_][a-z0-9_]{2,15}$", RegExpFlags::default())
        .expect("compile identifier regex");
    assert!(dfa.is_match("hello_123"));
    assert!(!dfa.is_match("9bad"));
    assert!(!dfa.is_match("ab"));

    let alt = compiler
        .compile(r"(cat|dog|fox)\d+", RegExpFlags::from_str_flags("i"))
        .expect("compile alternation");
    let matches = alt.find_all("CAT12 and Dog99 and bird5 and fox0");
    assert_eq!(matches.len(), 3);
    assert_eq!(matches[0].as_str("CAT12 and Dog99 and bird5 and fox0"), "CAT12");
    assert_eq!(matches[1].as_str("CAT12 and Dog99 and bird5 and fox0"), "Dog99");
    assert_eq!(matches[2].as_str("CAT12 and Dog99 and bird5 and fox0"), "fox0");

    let replaced = alt.replace_all("cat1 dog2", "PET");
    assert_eq!(replaced, "PET PET");
}

#[test]
fn test_e07_regexp_dfa_bmh_prefix_acceleration() {
    let compiler = RegExpDfaCompiler::new();
    let dfa = compiler
        .compile(r"https://[a-z0-9.-]+/[a-z0-9_/]+", RegExpFlags::default())
        .expect("compile url regex");
    assert!(dfa.prefix_accelerator.is_some());
    assert_eq!(
        dfa.prefix_accelerator.as_ref().unwrap().needle(),
        b"https://"
    );

    let mut haystack = "x".repeat(20_000);
    haystack.push_str("visit https://nirvana.dev/engine/priti12 now!");
    let m = dfa.find(&haystack).expect("must find url");
    assert_eq!(m.as_str(&haystack), "https://nirvana.dev/engine/priti12");
}

#[test]
fn test_e07_regexp_dfa_immune_to_catastrophic_redos() {
    let compiler = RegExpDfaCompiler::new();
    // Classic catastrophic backtracking ReDoS pattern!
    let dfa = compiler
        .compile(r"(a+)+b", RegExpFlags::default())
        .expect("DFA compiles ReDoS pattern cleanly");
    assert!(dfa.state_count() <= 8);

    let evil_input = format!("{}c", "a".repeat(50_000));
    let t0 = Instant::now();
    assert!(!dfa.is_match(&evil_input));
    let elapsed = t0.elapsed();
    // Linear-time DFA completes 50k chars in a few milliseconds (backtracking would hang forever).
    assert!(
        elapsed.as_millis() < 500,
        "DFA took too long: {:?}",
        elapsed
    );

    let good_input = format!("{}b", "a".repeat(1000));
    assert!(dfa.is_match(&good_input));
}

#[test]
fn test_e07_regexp_dfa_rejects_backreferences_and_lookahead() {
    let mut cache = RegExpDfaCache::new(16);
    let err1 = cache.get_or_compile(r"(a)\1", RegExpFlags::default()).unwrap_err();
    assert!(matches!(err1, RegexCompileError::UnsupportedForDfa(_)));
    let err2 = cache
        .get_or_compile(r"foo(?=bar)", RegExpFlags::default())
        .unwrap_err();
    assert!(matches!(err2, RegexCompileError::UnsupportedForDfa(_)));
    assert_eq!(cache.compile_fallbacks, 2);

    // Valid pattern caches cleanly and hits on second lookup.
    assert!(cache.get_or_compile(r"\d+", RegExpFlags::default()).is_ok());
    assert!(cache.get_or_compile(r"\d+", RegExpFlags::default()).is_ok());
    assert_eq!(cache.cache_hits, 1);
    assert_eq!(cache.len(), 1);
}

#[test]
fn test_e08_bytecode_cache_roundtrip_and_determinism() {
    let src = b"function add(a, b) { return a + b; }";
    let hash = SourceHash::compute(src);
    assert_eq!(hash.to_hex().len(), 64);

    let chunks = vec![CachedFunctionChunk {
        name: "add".into(),
        param_count: 2,
        local_count: 2,
        max_stack: 4,
        feedback_slot_count: 3,
        is_strict: true,
        is_generator: false,
        is_async: false,
        ops: vec![
            CachedOp::LoadLocal(0),
            CachedOp::LoadLocal(1),
            CachedOp::Add { fb_slot: 0 },
            CachedOp::Return,
        ],
        constants: vec![
            CachedConstant::Int32(42),
            CachedConstant::Float64(std::f64::consts::PI),
            CachedConstant::String("hello".into()),
            CachedConstant::RegExp {
                pattern: "[a-z]+".into(),
                flags: "gi".into(),
            },
        ],
        shape_hints: vec![ShapeHint {
            hint_id: 1,
            property_names: vec!["x".into(), "y".into()],
            in_object_slots: 8,
            element_kind: ElementKind::PackedSmi,
        }],
        line_map: vec![
            LineMappingEntry {
                bytecode_offset: 0,
                line: 1,
                column: 22,
            },
            LineMappingEntry {
                bytecode_offset: 3,
                line: 1,
                column: 34,
            },
        ],
    }];

    let blob1 = BytecodeSerializer::serialize(hash, &chunks).expect("serialize 1");
    let blob2 = BytecodeSerializer::serialize(hash, &chunks).expect("serialize 2");
    assert_eq!(blob1.bytes, blob2.bytes);
    assert_eq!(blob1.header.magic, BYTECODE_CACHE_MAGIC);
    assert_eq!(blob1.header.abi_version, BYTECODE_ABI_VERSION);
    assert!(blob1
        .disk_cache_key("https://example.com/app.js")
        .starts_with("priti12:bcc:v1:"));

    let (hdr, decoded) =
        BytecodeDeserializer::deserialize(&blob1.bytes, Some(hash)).expect("deserialize");
    assert_eq!(hdr.chunk_count, 1);
    assert_eq!(decoded, chunks);
}

#[test]
fn test_e08_bytecode_cache_integrity_corruption_detection() {
    let hash = SourceHash::compute(b"const x = 1;");
    let chunk = CachedFunctionChunk {
        name: "top".into(),
        param_count: 0,
        local_count: 1,
        max_stack: 2,
        feedback_slot_count: 1,
        is_strict: false,
        is_generator: false,
        is_async: false,
        ops: vec![CachedOp::Const(0), CachedOp::StoreLocal(0), CachedOp::Return],
        constants: vec![CachedConstant::Int32(1)],
        shape_hints: vec![],
        line_map: vec![],
    };
    let blob = BytecodeSerializer::serialize(hash, &[chunk]).unwrap();

    // Flip a bit in the payload -> CRC-32 mismatch.
    let mut corrupted = blob.bytes.clone();
    let last = corrupted.len() - 1;
    corrupted[last] ^= 0x01;
    assert!(matches!(
        BytecodeDeserializer::deserialize(&corrupted, Some(hash)),
        Err(BytecodeCodecError::ChecksumMismatch { .. })
    ));

    // Bad magic.
    let mut bad_magic = blob.bytes.clone();
    bad_magic[0] = b'X';
    assert_eq!(
        BytecodeDeserializer::deserialize(&bad_magic, None).unwrap_err(),
        BytecodeCodecError::InvalidMagic
    );

    // ABI version mismatch.
    let mut bad_abi = blob.bytes.clone();
    bad_abi[8..12].copy_from_slice(&999u32.to_le_bytes());
    assert!(matches!(
        BytecodeDeserializer::deserialize(&bad_abi, None),
        Err(BytecodeCodecError::AbiVersionMismatch { .. })
    ));

    // Source hash mismatch.
    let wrong_hash = SourceHash::compute(b"const x = 2;");
    assert_eq!(
        BytecodeDeserializer::deserialize(&blob.bytes, Some(wrong_hash)).unwrap_err(),
        BytecodeCodecError::SourceHashMismatch
    );

    // Truncated input.
    assert_eq!(
        BytecodeDeserializer::deserialize(&blob.bytes[..10], None).unwrap_err(),
        BytecodeCodecError::UnexpectedEof
    );

    // Trailing garbage byte.
    let mut trailing = blob.bytes.clone();
    trailing.push(0xFF);
    assert_eq!(
        BytecodeDeserializer::deserialize(&trailing, None).unwrap_err(),
        BytecodeCodecError::TrailingBytes(1)
    );
}

#[test]
fn test_e09_type_feedback_vector_profiling_and_stability() {
    let mut fb = TypeFeedbackVector::new(10);
    for _ in 0..100 {
        fb.record_binary_op(
            0x04,
            ObservedTypes::INT32,
            ObservedTypes::INT32,
            ObservedTypes::INT32,
        );
        fb.record_branch(0x0C, true);
        fb.record_backedge(0x02);
    }
    fb.record_branch(0x0C, false);

    let add_slot = fb.slot_at_offset(0x04).unwrap();
    assert!(add_slot.can_specialize_int32());
    assert_eq!(
        add_slot.lhs_types.specialization_hint(),
        SpeculationHint::SignedInt32
    );

    let br_slot = fb.slot_at_offset(0x0C).unwrap();
    assert!(br_slot.taken_probability() > 0.95);
    assert_eq!(fb.type_stability_score(), 1.0);
    assert_eq!(fb.hot_loop_headers(50), vec![(0x02, 100)]);

    // Observing a String on the Int32 add slot breaks Int32 specialization.
    fb.record_binary_op(
        0x04,
        ObservedTypes::STRING,
        ObservedTypes::INT32,
        ObservedTypes::STRING,
    );
    assert!(!fb.slot_at_offset(0x04).unwrap().can_specialize_int32());
}

#[test]
fn test_e10_e12_osr_loop_tier_up_and_deopt_bailout_cap() {
    let policy = TierUpPolicy {
        tier1_invocation_threshold: 5,
        tier2_invocation_threshold: 15,
        tier1_osr_backedge_threshold: 10,
        tier2_osr_backedge_threshold: 30,
        max_deopts_before_bailout: 4,
        max_deopts_per_reason: 2,
        cooldown_invocations_after_deopt: 3,
        min_type_stability_for_tier2: 0.70,
    };
    let mut ctrl = TierUpController::with_policy(policy);
    let mut fb = TypeFeedbackVector::new(77);
    fb.record_binary_op(
        0x10,
        ObservedTypes::INT32,
        ObservedTypes::INT32,
        ObservedTypes::INT32,
    );

    // Hot loop backedges trigger Tier-1 OSR at 10, then Tier-2 OSR at 30.
    let live = vec![(0u16, ObservedTypes::INT32)];
    let mut hit_tier1_osr = false;
    let mut hit_tier2_osr = false;
    for _ in 0..35 {
        fb.record_backedge(0x08);
        match ctrl.evaluate_loop_backedge(77, 0x08, &fb, &live, 2) {
            TierUpDecision::OsrLoopEntry(desc) => {
                if desc.target_tier == ExecutionTier::Tier1BaselineJit {
                    hit_tier1_osr = true;
                } else if desc.target_tier == ExecutionTier::Tier2OptimizingJit {
                    hit_tier2_osr = true;
                }
            }
            _ => {}
        }
    }
    assert!(hit_tier1_osr);
    assert!(hit_tier2_osr);
    assert_eq!(ctrl.current_tier(77), ExecutionTier::Tier2OptimizingJit);

    // Triggering 2 SmiOverflow deopts hits max_deopts_per_reason -> permanent bailout!
    let t1 = ctrl.record_deopt(77, 0x10, DeoptReason::SmiOverflow, 10, 1);
    assert_eq!(t1, ExecutionTier::Tier1BaselineJit);
    let t2 = ctrl.record_deopt(77, 0x10, DeoptReason::SmiOverflow, 15, 0);
    assert_eq!(t2, ExecutionTier::Tier0Interpreter);

    let decision = ctrl.evaluate_function_entry(77, &fb);
    assert_eq!(
        decision,
        TierUpDecision::BailedOut {
            reason: DeoptReason::SmiOverflow,
            total_deopts: 2,
        }
    );
    assert_eq!(ctrl.stats().bailed_out_functions, 1);
}

#[test]
fn test_unified_priti_jit_spec_engine_end_to_end() {
    let mut engine = PritiJitSpecEngine::new();
    let protos = HashMap::new();

    // 1. Create objects with identical layout -> share exact ShapeId.
    let obj_a = engine.create_object(&[("x", JsVal::Smi(1)), ("y", JsVal::Smi(2))]);
    let obj_b = engine.create_object(&[("x", JsVal::Smi(10)), ("y", JsVal::Smi(20))]);
    assert_eq!(obj_a.shape, obj_b.shape);

    // 2. Load via IC (miss -> monomorphic -> hit).
    assert_eq!(engine.ic_load_property(1, &obj_a, "x", &protos), Some(JsVal::Smi(1)));
    assert_eq!(engine.ic_load_property(1, &obj_b, "x", &protos), Some(JsVal::Smi(10)));
    assert!(engine.ics.load_state(1).is_monomorphic());

    // 3. Call & Element ICs.
    engine.ic_record_call(2, 0x20, 5, obj_a.shape, 2);
    engine.ic_record_element(3, 0x30, ElementKind::PackedSmi, 0, false, false);

    // 4. RegExp DFA cache.
    let dfa = engine
        .compile_regexp(r"nirvana_[0-9]+", RegExpFlags::default())
        .expect("compile");
    assert!(dfa.is_match("engine: nirvana_2026"));

    // 5. Bytecode cache roundtrip.
    let src = b"export function f() { return 1; }";
    let chunk = CachedFunctionChunk {
        name: "f".into(),
        param_count: 0,
        local_count: 0,
        max_stack: 1,
        feedback_slot_count: 0,
        is_strict: true,
        is_generator: false,
        is_async: false,
        ops: vec![CachedOp::Const(0), CachedOp::Return],
        constants: vec![CachedConstant::Int32(1)],
        shape_hints: vec![],
        line_map: vec![],
    };
    engine.cache_bytecode(src, &[chunk.clone()]).expect("cache");
    let loaded = engine.load_cached_bytecode(src).expect("load");
    assert_eq!(loaded, vec![chunk]);

    // 6. Tier-up & diagnostics snapshot.
    for _ in 0..60 {
        let _ = engine.tick_function_entry(1);
    }
    assert_eq!(
        engine.tier_up.current_tier(1),
        ExecutionTier::Tier1BaselineJit
    );

    let diag = engine.diagnostics();
    assert!(diag.shape_stats.total_shapes >= 3);
    assert!(diag.ic_stats.mono_hits >= 1);
    assert_eq!(diag.regexp_cache_size, 1);
    assert_eq!(diag.bytecode_cache_entries, 1);
    assert_eq!(diag.tier_up_stats.tier1_compilations, 1);
}

#[test]
fn test_e02_e06_e12_engine_prototype_invalidation_and_deopt_materialization() {
    let mut engine = PritiJitSpecEngine::new();

    // Create a prototype with method "run", plus an instance inheriting from it.
    let proto_root = engine.shapes.create_root_with_prototype(None, 8, true);
    let proto_shape =
        engine
            .shapes
            .add_property_transition(proto_root, "run", PropertyAttributes::METHOD);
    let _cell_id = engine.shapes.prototype_chain_validity_cell(proto_shape);

    let mut proto_obj = JsObjectInstance::new(ObjectId(500), proto_shape, 8);
    proto_obj.write_slot(0, true, JsVal::Function(42));
    let mut protos = HashMap::new();
    protos.insert(proto_shape, proto_obj);

    let inst_root = engine
        .shapes
        .create_root_with_prototype(Some(proto_shape), 8, false);
    let inst_shape =
        engine
            .shapes
            .add_property_transition(inst_root, "id", PropertyAttributes::DATA_DEFAULT);
    let mut inst_obj = JsObjectInstance::new(ObjectId(501), inst_shape, 8);
    inst_obj.write_slot(0, true, JsVal::Smi(7));

    // Load inherited "run" through IC site 77 -> populates monomorphic IC with validity cell.
    assert_eq!(
        engine.ic_load_property(77, &inst_obj, "run", &protos),
        Some(JsVal::Function(42))
    );
    assert!(engine.ics.load_state(77).is_monomorphic());

    // Invalidating prototype clears IC site 77.
    let cleared = engine.invalidate_prototype(proto_shape);
    assert!(cleared >= 1);
    assert_eq!(engine.ics.load_state(77), &PropertyIcState::Uninitialized);

    // Deleting a property on a multi-property object via engine transitions to dictionary mode.
    let mut multi = engine.create_object(&[
        ("a", JsVal::Smi(1)),
        ("b", JsVal::Smi(2)),
        ("c", JsVal::Smi(3)),
    ]);
    engine.delete_property(&mut multi, "a");
    assert!(engine.shapes.get_shape(multi.shape).unwrap().is_dictionary);
    assert_eq!(
        engine.ic_load_property(88, &multi, "b", &protos),
        Some(JsVal::Smi(2))
    );
    assert_eq!(engine.ic_load_property(88, &multi, "a", &protos), None);

    // Run escape analysis via engine and materialize on deopt.
    let mut func = IrFunction::new(55, "hotPair", 2);
    let bb = func.add_block();
    let pair = func.fresh_val();
    let p0 = func.params[0];
    let b = func.block_mut(bb).unwrap();
    b.push(IrInst::AllocObject {
        dst: pair,
        shape: inst_shape,
        init_fields: vec![(0, "id".into(), p0)],
    });
    b.push(IrInst::Safepoint {
        bytecode_offset: 0x12,
        live_vals: vec![pair],
    });
    b.push(IrInst::Return { val: None });

    let esc = engine.run_escape_analysis(&func);
    assert_eq!(esc.stats.scalarized_allocations, 1);

    let mut vregs = HashMap::new();
    vregs.insert(VirtualReg(0), JsVal::Smi(1234));
    let mat = engine.materialize_deopt_objects(55, 0x12, &vregs);
    assert_eq!(mat.len(), 1);
    assert_eq!(mat[&0].read_slot(0, true), Some(&JsVal::Smi(1234)));

    let tier_after_deopt =
        engine.trigger_deopt(55, 0x12, DeoptReason::PrototypeInvalidated, mat.len() as u32);
    assert_eq!(tier_after_deopt, ExecutionTier::Tier0Interpreter);
}
