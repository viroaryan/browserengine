//! Brutal integration and stress test suite for `priti12::ssa_regalloc`:
//! CFG/Dominance/Loops, Cytron SSA Construction, Verifier, GVN/LICM/DCE/BCE/StrengthReduce,
//! Parallel Move Cycles, Extreme Register Pressure (4 regs / 40 live values), and
//! 500-program Differential Fuzzing.

use priti12::ssa_regalloc::{
    AllocatedMachine, BasicBlock, BlockId, BoundsCheckElimPass, CfgBuilder, ConstFoldPass,
    CopyPropPass, DcePass, DifferentialFuzzConfig, DifferentialFuzzRunner, DominanceFrontiers,
    DominatorTree, EdgeKind, ExecOutcome, GraphColoringAllocator, GvnPass, LicmPass,
    LinearScanAllocator, LiveIntervalBuilder, Location, LoopForest, MemoryState,
    OptPipelineConfig, ParallelMove, ParallelMoveResolver, PhysReg, PostDominatorTree,
    RegAllocConfig, RegClass, RuntimeVal, SpillSlot, SsaBuilder, SsaFunction, SsaInterpreter,
    SsaOp, SsaOptimizer, SsaType, SsaVerifier, StrengthReducePass, Terminator, TrapReason,
    VarExpr, VarTerminator,
};

fn assert_returned_i32(outcome: &ExecOutcome, expected: i32) {
    match outcome {
        ExecOutcome::Returned {
            value: RuntimeVal::I32(actual),
            ..
        } => assert_eq!(*actual, expected, "expected i32 {expected}, got {actual}"),
        other => panic!("expected Returned(I32({expected})), got {other:?}"),
    }
}

fn assert_returned_f64(outcome: &ExecOutcome, expected: f64) {
    match outcome {
        ExecOutcome::Returned {
            value: RuntimeVal::F64(actual),
            ..
        } => assert_eq!(
            actual.to_bits(),
            expected.to_bits(),
            "expected f64 {expected}, got {actual}"
        ),
        other => panic!("expected Returned(F64({expected})), got {other:?}"),
    }
}

#[test]
fn test_dom_tree_deep_diamond_cfg() {
    let mut b = CfgBuilder::new("deep_diamond", vec![SsaType::Bool, SsaType::Bool], SsaType::I32);
    let p0 = b.param(0);
    let p1 = b.param(1);
    let bb0 = b.entry_block();
    let bb1 = b.create_block("left");
    let bb2 = b.create_block("right");
    let bb3 = b.create_block("left_inner_a");
    let bb4 = b.create_block("left_inner_b");
    let bb5 = b.create_block("left_merge");
    let bb6 = b.create_block("final_merge");

    b.terminate(Terminator::Branch {
        cond: p0,
        then_bb: bb1,
        else_bb: bb2,
    });

    b.switch_to_block(bb1);
    b.terminate(Terminator::Branch {
        cond: p1,
        then_bb: bb3,
        else_bb: bb4,
    });

    b.switch_to_block(bb3);
    let c3 = b.emit(SsaType::I32, SsaOp::ConstI32(3));
    b.terminate(Terminator::Jump(bb5));

    b.switch_to_block(bb4);
    let c4 = b.emit(SsaType::I32, SsaOp::ConstI32(4));
    b.terminate(Terminator::Jump(bb5));

    b.switch_to_block(bb5);
    let m1 = b.emit_phi(bb5, SsaType::I32, vec![(bb3, c3), (bb4, c4)]);
    b.terminate(Terminator::Jump(bb6));

    b.switch_to_block(bb2);
    let c2 = b.emit(SsaType::I32, SsaOp::ConstI32(2));
    b.terminate(Terminator::Jump(bb6));

    b.switch_to_block(bb6);
    let m2 = b.emit_phi(bb6, SsaType::I32, vec![(bb5, m1), (bb2, c2)]);
    b.terminate(Terminator::Return(Some(m2)));

    let func = b.build();
    SsaVerifier::verify(&func).expect("valid SSA");
    let dom = DominatorTree::compute(&func);

    assert_eq!(dom.idom(bb0), None);
    assert_eq!(dom.idom(bb1), Some(bb0));
    assert_eq!(dom.idom(bb2), Some(bb0));
    assert_eq!(dom.idom(bb3), Some(bb1));
    assert_eq!(dom.idom(bb4), Some(bb1));
    assert_eq!(dom.idom(bb5), Some(bb1));
    assert_eq!(dom.idom(bb6), Some(bb0));

    assert!(dom.strictly_dominates(bb0, bb6));
    assert!(dom.strictly_dominates(bb1, bb5));
    assert!(!dom.dominates(bb3, bb5));
    assert!(!dom.dominates(bb1, bb6));
    assert_eq!(dom.lca(bb3, bb4), Some(bb1));
    assert_eq!(dom.lca(bb5, bb2), Some(bb0));
    assert_eq!(dom.preorder().len(), 7);
}

#[test]
fn test_post_dominator_tree() {
    let mut b = CfgBuilder::new("pdom_test", vec![SsaType::Bool], SsaType::I32);
    let cond = b.param(0);
    let entry = b.entry_block();
    let then_bb = b.create_block("then");
    let else_bb = b.create_block("else");
    let merge = b.create_block("merge");

    b.terminate(Terminator::Branch {
        cond,
        then_bb,
        else_bb,
    });
    b.switch_to_block(then_bb);
    let c1 = b.emit(SsaType::I32, SsaOp::ConstI32(10));
    b.terminate(Terminator::Jump(merge));
    b.switch_to_block(else_bb);
    let c2 = b.emit(SsaType::I32, SsaOp::ConstI32(20));
    b.terminate(Terminator::Jump(merge));
    b.switch_to_block(merge);
    let p = b.emit_phi(merge, SsaType::I32, vec![(then_bb, c1), (else_bb, c2)]);
    b.terminate(Terminator::Return(Some(p)));

    let func = b.build();
    let pdom = PostDominatorTree::compute(&func);
    assert!(pdom.post_dominates(merge, entry));
    assert!(pdom.post_dominates(merge, then_bb));
    assert!(pdom.post_dominates(merge, else_bb));
    assert!(!pdom.post_dominates(then_bb, entry));
}

#[test]
fn test_dominance_frontiers_and_idf() {
    let mut b = CfgBuilder::new("df_test", vec![SsaType::Bool], SsaType::I32);
    let cond = b.param(0);
    let entry = b.entry_block();
    let header = b.create_block("header");
    let left = b.create_block("left");
    let right = b.create_block("right");
    let latch = b.create_block("latch");
    let exit = b.create_block("exit");

    let zero = b.emit(SsaType::I32, SsaOp::ConstI32(0));
    b.terminate(Terminator::Jump(header));

    b.switch_to_block(header);
    b.terminate(Terminator::Branch {
        cond,
        then_bb: left,
        else_bb: right,
    });

    b.switch_to_block(left);
    b.terminate(Terminator::Jump(latch));

    b.switch_to_block(right);
    b.terminate(Terminator::Jump(latch));

    b.switch_to_block(latch);
    b.terminate(Terminator::Branch {
        cond,
        then_bb: header,
        else_bb: exit,
    });

    b.switch_to_block(exit);
    b.terminate(Terminator::Return(Some(zero)));

    let func = b.build();
    let dom = DominatorTree::compute(&func);
    let df = DominanceFrontiers::compute(&func, &dom);

    assert!(df.frontier(entry).is_empty());
    assert!(df.frontier(left).contains(&latch));
    assert!(df.frontier(right).contains(&latch));
    assert!(df.frontier(latch).contains(&header));
    assert!(df.frontier(header).contains(&header));

    let idf_left = df.iterated_dominance_frontier([left]);
    assert!(idf_left.contains(&latch));
    assert!(idf_left.contains(&header));

    let edges = CfgBuilder::classify_edges(&func);
    assert_eq!(edges.get(&(latch, header)), Some(&EdgeKind::Back));
}

#[test]
fn test_nested_loop_forest_and_backedges() {
    let mut b = CfgBuilder::new("nested_loops", vec![SsaType::I32], SsaType::I32);
    let n = b.param(0);
    let entry = b.entry_block();
    let zero = b.emit(SsaType::I32, SsaOp::ConstI32(0));
    let one = b.emit(SsaType::I32, SsaOp::ConstI32(1));

    let outer_h = b.create_block("outer_h");
    let inner_h = b.create_block("inner_h");
    let inner_b = b.create_block("inner_b");
    let outer_latch = b.create_block("outer_latch");
    let exit = b.create_block("exit");

    b.terminate(Terminator::Jump(outer_h));

    b.switch_to_block(outer_h);
    let i = b.emit_phi(outer_h, SsaType::I32, vec![(entry, zero)]);
    let acc_out = b.emit_phi(outer_h, SsaType::I32, vec![(entry, zero)]);
    let c_out = b.emit(SsaType::Bool, SsaOp::LtI32(i, n));
    b.terminate(Terminator::Branch {
        cond: c_out,
        then_bb: inner_h,
        else_bb: exit,
    });

    b.switch_to_block(inner_h);
    let j = b.emit_phi(inner_h, SsaType::I32, vec![(outer_h, zero)]);
    let acc_in = b.emit_phi(inner_h, SsaType::I32, vec![(outer_h, acc_out)]);
    let c_in = b.emit(SsaType::Bool, SsaOp::LtI32(j, n));
    b.terminate(Terminator::Branch {
        cond: c_in,
        then_bb: inner_b,
        else_bb: outer_latch,
    });

    b.switch_to_block(inner_b);
    let acc_next = b.emit(SsaType::I32, SsaOp::AddI32(acc_in, one));
    let j_next = b.emit(SsaType::I32, SsaOp::AddI32(j, one));
    b.terminate(Terminator::Jump(inner_h));
    b.add_phi_incoming(inner_h, j, inner_b, j_next);
    b.add_phi_incoming(inner_h, acc_in, inner_b, acc_next);

    b.switch_to_block(outer_latch);
    let i_next = b.emit(SsaType::I32, SsaOp::AddI32(i, one));
    b.terminate(Terminator::Jump(outer_h));
    b.add_phi_incoming(outer_h, i, outer_latch, i_next);
    b.add_phi_incoming(outer_h, acc_out, outer_latch, acc_in);

    b.switch_to_block(exit);
    b.terminate(Terminator::Return(Some(acc_out)));

    let mut func = b.build();
    SsaVerifier::verify(&func).expect("valid nested loop SSA");

    let dom = DominatorTree::compute(&func);
    let forest = LoopForest::compute(&func, &dom);
    assert_eq!(forest.loops.len(), 2);

    let outer_id = forest.header_to_loop[&outer_h];
    let inner_id = forest.header_to_loop[&inner_h];
    assert_eq!(forest.loops[outer_id.index()].depth, 1);
    assert_eq!(forest.loops[inner_id.index()].depth, 2);
    assert_eq!(forest.loops[inner_id.index()].parent, Some(outer_id));
    assert!(forest.loops[outer_id.index()].children.contains(&inner_id));
    assert_eq!(forest.depth(inner_b), 2);
    assert_eq!(forest.depth(outer_latch), 1);
    assert_eq!(forest.depth(exit), 0);

    // Ensure preheader insertion on inner loop keeps SSA valid and preserves N*N result!
    let inner_lp = forest.loops[inner_id.index()].clone();
    let ph = LoopForest::ensure_preheader(&mut func, &inner_lp).expect("preheader created");
    assert_ne!(ph, outer_h);
    SsaVerifier::verify(&func).expect("valid SSA after preheader insertion");

    let interp = SsaInterpreter::default();
    let res = interp.execute(&func, &[RuntimeVal::I32(7)], MemoryState::new());
    assert_returned_i32(&res, 49);
}

#[test]
fn test_critical_edge_detection_and_splitting() {
    let mut b = CfgBuilder::new("crit_edge", vec![SsaType::Bool, SsaType::I32], SsaType::I32);
    let cond = b.param(0);
    let x = b.param(1);
    let entry = b.entry_block();
    let then_bb = b.create_block("then");
    let merge = b.create_block("merge");

    // Edge `entry -> merge` is critical (entry has 2 succs, merge has 2 preds).
    b.terminate(Terminator::Branch {
        cond,
        then_bb,
        else_bb: merge,
    });
    b.switch_to_block(then_bb);
    let ten = b.emit(SsaType::I32, SsaOp::ConstI32(10));
    let t = b.emit(SsaType::I32, SsaOp::AddI32(x, ten));
    b.terminate(Terminator::Jump(merge));

    b.switch_to_block(merge);
    let m = b.emit_phi(merge, SsaType::I32, vec![(entry, x), (then_bb, t)]);
    b.terminate(Terminator::Return(Some(m)));

    let mut func = b.build();
    let crits = CfgBuilder::find_critical_edges(&func);
    assert_eq!(crits, vec![(entry, merge)]);

    let split_count = CfgBuilder::split_critical_edges(&mut func);
    assert_eq!(split_count, 1);
    assert!(CfgBuilder::find_critical_edges(&func).is_empty());
    SsaVerifier::verify(&func).expect("valid SSA after critical edge split");

    let interp = SsaInterpreter::default();
    assert_returned_i32(
        &interp.execute(&func, &[RuntimeVal::Bool(true), RuntimeVal::I32(5)], MemoryState::new()),
        15,
    );
    assert_returned_i32(
        &interp.execute(&func, &[RuntimeVal::Bool(false), RuntimeVal::I32(5)], MemoryState::new()),
        5,
    );
}

#[test]
fn test_cytron_ssa_builder_branch_and_loop() {
    // Imperative function computing sum of even numbers < n minus odd numbers < n.
    let mut sb = SsaBuilder::new("cytron_sum", vec![SsaType::I32], SsaType::I32);
    let v_n = sb.declare_var(SsaType::I32);
    let v_i = sb.declare_var(SsaType::I32);
    let v_acc = sb.declare_var(SsaType::I32);
    let v_one = sb.declare_var(SsaType::I32);
    let v_zero = sb.declare_var(SsaType::I32);
    let v_cond = sb.declare_var(SsaType::Bool);
    let v_bit = sb.declare_var(SsaType::I32);
    let v_is_even = sb.declare_var(SsaType::Bool);

    let header = sb.create_block("header");
    let body = sb.create_block("body");
    let even_bb = sb.create_block("even");
    let odd_bb = sb.create_block("odd");
    let latch = sb.create_block("latch");
    let exit = sb.create_block("exit");

    sb.assign(v_n, VarExpr::Param(0));
    sb.assign(v_i, VarExpr::ConstI32(0));
    sb.assign(v_acc, VarExpr::ConstI32(0));
    sb.assign(v_one, VarExpr::ConstI32(1));
    sb.assign(v_zero, VarExpr::ConstI32(0));
    sb.terminate(VarTerminator::Jump(header));

    sb.switch_to_block(header);
    sb.assign(v_cond, VarExpr::LtI32(v_i, v_n));
    sb.terminate(VarTerminator::Branch {
        cond: v_cond,
        then_bb: body,
        else_bb: exit,
    });

    sb.switch_to_block(body);
    sb.assign(v_bit, VarExpr::AndI32(v_i, v_one));
    sb.assign(v_is_even, VarExpr::EqI32(v_bit, v_zero));
    sb.terminate(VarTerminator::Branch {
        cond: v_is_even,
        then_bb: even_bb,
        else_bb: odd_bb,
    });

    sb.switch_to_block(even_bb);
    sb.assign(v_acc, VarExpr::AddI32(v_acc, v_i));
    sb.terminate(VarTerminator::Jump(latch));

    sb.switch_to_block(odd_bb);
    sb.assign(v_acc, VarExpr::SubI32(v_acc, v_i));
    sb.terminate(VarTerminator::Jump(latch));

    sb.switch_to_block(latch);
    sb.assign(v_i, VarExpr::AddI32(v_i, v_one));
    sb.terminate(VarTerminator::Jump(header));

    sb.switch_to_block(exit);
    sb.terminate(VarTerminator::Return(Some(v_acc)));

    let func = sb.build_ssa();
    SsaVerifier::verify(&func).expect("Cytron SSA construction must produce valid SSA");

    let interp = SsaInterpreter::default();
    // 0 - 1 + 2 - 3 + 4 - 5 + 6 - 7 + 8 - 9 = -5
    assert_returned_i32(
        &interp.execute(&func, &[RuntimeVal::I32(10)], MemoryState::new()),
        -5,
    );
    // 0 - 1 + 2 - 3 + 4 = 2
    assert_returned_i32(
        &interp.execute(&func, &[RuntimeVal::I32(5)], MemoryState::new()),
        2,
    );
}

#[test]
fn test_ssa_verifier_catches_dominance_and_type_errors() {
    // 1. Dominance violation: value defined in `then_bb` used in `else_bb`.
    let mut b = CfgBuilder::new("bad_dom", vec![SsaType::Bool], SsaType::I32);
    let cond = b.param(0);
    let then_bb = b.create_block("then");
    let else_bb = b.create_block("else");
    b.terminate(Terminator::Branch {
        cond,
        then_bb,
        else_bb,
    });
    b.switch_to_block(then_bb);
    let v_then = b.emit(SsaType::I32, SsaOp::ConstI32(1));
    b.terminate(Terminator::Return(Some(v_then)));
    b.switch_to_block(else_bb);
    b.terminate(Terminator::Return(Some(v_then))); // invalid dominance!
    let bad_dom = b.build();
    let errs = SsaVerifier::verify(&bad_dom).expect_err("must detect dominance violation");
    assert!(errs.iter().any(|e| format!("{e}").contains("dominance violation")));

    // 2. Type mismatch: returning Bool in I32 function.
    let mut f = SsaFunction::new("bad_type", vec![], SsaType::I32);
    let c = f.push_inst(BlockId(0), SsaType::Bool, SsaOp::ConstBool(true));
    f.set_terminator(BlockId(0), Terminator::Return(Some(c)));
    let errs2 = SsaVerifier::verify(&f).expect_err("must detect type mismatch");
    assert!(errs2.iter().any(|e| format!("{e}").contains("type mismatch")));

    // 3. Phi not at block start.
    let mut f3 = SsaFunction::new("bad_phi_pos", vec![], SsaType::I32);
    let bb1 = f3.add_block("b1");
    let c0 = f3.push_inst(BlockId(0), SsaType::I32, SsaOp::ConstI32(1));
    f3.set_terminator(BlockId(0), Terminator::Jump(bb1));
    let _c1 = f3.push_inst(bb1, SsaType::I32, SsaOp::ConstI32(2));
    // Manually append phi AFTER non-phi instruction.
    let id = f3.fresh_inst_id();
    let pv = f3.fresh_value();
    f3.blocks[bb1.index()]
        .insts
        .push(priti12::ssa_regalloc::SsaInst::with_result(
            id,
            pv,
            SsaType::I32,
            SsaOp::Phi(vec![(BlockId(0), c0)]),
        ));
    f3.set_terminator(bb1, Terminator::Return(Some(pv)));
    let errs3 = SsaVerifier::verify(&f3).expect_err("must detect misplaced phi");
    assert!(errs3.iter().any(|e| format!("{e}").contains("not at start")));
    let _ = BasicBlock::new(BlockId(99), "unused_check");
}

#[test]
fn test_const_fold_and_algebraic_identities() {
    let mut b = CfgBuilder::new("const_fold", vec![SsaType::I32], SsaType::I32);
    let x = b.param(0);
    let c3 = b.emit(SsaType::I32, SsaOp::ConstI32(3));
    let c4 = b.emit(SsaType::I32, SsaOp::ConstI32(4));
    let c7 = b.emit(SsaType::I32, SsaOp::AddI32(c3, c4)); // -> 7
    let zero = b.emit(SsaType::I32, SsaOp::SubI32(x, x)); // -> 0
    let x_plus_0 = b.emit(SsaType::I32, SsaOp::AddI32(x, zero)); // -> Copy(x)
    let c1 = b.emit(SsaType::I32, SsaOp::ConstI32(1));
    let x_mul_1 = b.emit(SsaType::I32, SsaOp::MulI32(x_plus_0, c1)); // -> Copy(x)
    let res = b.emit(SsaType::I32, SsaOp::AddI32(x_mul_1, c7));
    b.terminate(Terminator::Return(Some(res)));

    let mut func = b.build();
    let interp = SsaInterpreter::default();
    let pre = interp.execute(&func, &[RuntimeVal::I32(35)], MemoryState::new());

    let folded = ConstFoldPass::run(&mut func);
    assert!(folded >= 4, "expected >= 4 folds, got {folded}");
    CopyPropPass::run(&mut func);
    DcePass::run(&mut func);
    SsaVerifier::verify(&func).expect("valid after const fold");

    let post = interp.execute(&func, &[RuntimeVal::I32(35)], MemoryState::new());
    assert!(pre.bit_eq(&post));
    assert_returned_i32(&post, 42);
}

#[test]
fn test_copy_prop_and_trivial_phi_elimination() {
    let mut b = CfgBuilder::new("copy_prop", vec![SsaType::Bool, SsaType::I32], SsaType::I32);
    let cond = b.param(0);
    let x = b.param(1);
    let then_bb = b.create_block("then");
    let else_bb = b.create_block("else");
    let merge = b.create_block("merge");

    b.terminate(Terminator::Branch {
        cond,
        then_bb,
        else_bb,
    });
    b.switch_to_block(then_bb);
    let c1 = b.emit(SsaType::I32, SsaOp::Copy(x));
    b.terminate(Terminator::Jump(merge));
    b.switch_to_block(else_bb);
    let c2 = b.emit(SsaType::I32, SsaOp::Copy(x));
    b.terminate(Terminator::Jump(merge));
    b.switch_to_block(merge);
    let p = b.emit_phi(merge, SsaType::I32, vec![(then_bb, c1), (else_bb, c2)]);
    b.terminate(Terminator::Return(Some(p)));

    let mut func = b.build();
    let (copies, phis) = CopyPropPass::run(&mut func);
    assert_eq!(copies, 2);
    assert_eq!(phis, 1);
    SsaVerifier::verify(&func).expect("valid after copy prop");
    assert_eq!(func.blocks[merge.index()].insts.len(), 0);
}

#[test]
fn test_gvn_commutative_and_scoped_dominance() {
    let mut b = CfgBuilder::new(
        "gvn_scoped",
        vec![SsaType::Bool, SsaType::I32, SsaType::I32],
        SsaType::I32,
    );
    let cond = b.param(0);
    let a = b.param(1);
    let c = b.param(2);

    let sum1 = b.emit(SsaType::I32, SsaOp::AddI32(a, c));
    let sum2 = b.emit(SsaType::I32, SsaOp::AddI32(c, a)); // commutative duplicate of sum1!
    let then_bb = b.create_block("then");
    let else_bb = b.create_block("else");
    let merge = b.create_block("merge");
    b.terminate(Terminator::Branch {
        cond,
        then_bb,
        else_bb,
    });

    b.switch_to_block(then_bb);
    let prod_t = b.emit(SsaType::I32, SsaOp::MulI32(a, c)); // only in then_bb
    let sum3 = b.emit(SsaType::I32, SsaOp::AddI32(a, c)); // dominated by sum1!
    let t_res = b.emit(SsaType::I32, SsaOp::AddI32(prod_t, sum3));
    b.terminate(Terminator::Jump(merge));

    b.switch_to_block(else_bb);
    // Same expression `a * c` in sibling block: MUST NOT be replaced by `prod_t`!
    let prod_e = b.emit(SsaType::I32, SsaOp::MulI32(c, a));
    let e_res = b.emit(SsaType::I32, SsaOp::SubI32(prod_e, sum2));
    b.terminate(Terminator::Jump(merge));

    b.switch_to_block(merge);
    let m = b.emit_phi(merge, SsaType::I32, vec![(then_bb, t_res), (else_bb, e_res)]);
    let final_v = b.emit(SsaType::I32, SsaOp::AddI32(m, sum1));
    b.terminate(Terminator::Return(Some(final_v)));

    let mut func = b.build();
    let interp = SsaInterpreter::default();
    let pre_t = interp.execute(
        &func,
        &[RuntimeVal::Bool(true), RuntimeVal::I32(6), RuntimeVal::I32(7)],
        MemoryState::new(),
    );
    let pre_f = interp.execute(
        &func,
        &[RuntimeVal::Bool(false), RuntimeVal::I32(6), RuntimeVal::I32(7)],
        MemoryState::new(),
    );

    let eliminated = GvnPass::run(&mut func);
    assert!(eliminated >= 2, "expected >= 2 GVN eliminations, got {eliminated}");
    SsaVerifier::verify(&func).expect("GVN must preserve strict dominance across sibling branches");

    let post_t = interp.execute(
        &func,
        &[RuntimeVal::Bool(true), RuntimeVal::I32(6), RuntimeVal::I32(7)],
        MemoryState::new(),
    );
    let post_f = interp.execute(
        &func,
        &[RuntimeVal::Bool(false), RuntimeVal::I32(6), RuntimeVal::I32(7)],
        MemoryState::new(),
    );
    assert!(pre_t.bit_eq(&post_t));
    assert!(pre_f.bit_eq(&post_f));
}

#[test]
fn test_licm_hoists_invariant_chain_and_inserts_preheader() {
    let mut b = CfgBuilder::new(
        "licm_multi_entry",
        vec![SsaType::Bool, SsaType::I32, SsaType::I32],
        SsaType::I32,
    );
    let cond = b.param(0);
    let x = b.param(1);
    let y = b.param(2);

    let left = b.create_block("left");
    let right = b.create_block("right");
    let header = b.create_block("header");
    let body = b.create_block("body");
    let exit = b.create_block("exit");

    let zero = b.emit(SsaType::I32, SsaOp::ConstI32(0));
    let one = b.emit(SsaType::I32, SsaOp::ConstI32(1));
    let limit = b.emit(SsaType::I32, SsaOp::ConstI32(10));
    b.terminate(Terminator::Branch {
        cond,
        then_bb: left,
        else_bb: right,
    });

    b.switch_to_block(left);
    let init_l = b.emit(SsaType::I32, SsaOp::ConstI32(5));
    b.terminate(Terminator::Jump(header));

    b.switch_to_block(right);
    let init_r = b.emit(SsaType::I32, SsaOp::ConstI32(9));
    b.terminate(Terminator::Jump(header));

    b.switch_to_block(header);
    let iv = b.emit_phi(header, SsaType::I32, vec![(left, zero), (right, zero)]);
    let acc = b.emit_phi(header, SsaType::I32, vec![(left, init_l), (right, init_r)]);
    let lcond = b.emit(SsaType::Bool, SsaOp::LtI32(iv, limit));
    b.terminate(Terminator::Branch {
        cond: lcond,
        then_bb: body,
        else_bb: exit,
    });

    b.switch_to_block(body);
    // 3-instruction loop-invariant chain inside body!
    let inv1 = b.emit(SsaType::I32, SsaOp::MulI32(x, y));
    let inv2 = b.emit(SsaType::I32, SsaOp::AddI32(inv1, x));
    let inv3 = b.emit(SsaType::I32, SsaOp::XorI32(inv2, y));
    let next_acc = b.emit(SsaType::I32, SsaOp::AddI32(acc, inv3));
    let next_iv = b.emit(SsaType::I32, SsaOp::AddI32(iv, one));
    b.terminate(Terminator::Jump(header));

    b.add_phi_incoming(header, iv, body, next_iv);
    b.add_phi_incoming(header, acc, body, next_acc);

    b.switch_to_block(exit);
    b.terminate(Terminator::Return(Some(acc)));

    let mut func = b.build();
    let interp = SsaInterpreter::default();
    let pre = interp.execute(
        &func,
        &[RuntimeVal::Bool(true), RuntimeVal::I32(3), RuntimeVal::I32(4)],
        MemoryState::new(),
    );

    let (hoisted, preheaders) = LicmPass::run(&mut func);
    assert_eq!(preheaders, 1, "expected 1 preheader inserted");
    assert_eq!(hoisted, 3, "expected all 3 invariant ops hoisted");
    SsaVerifier::verify(&func).expect("valid SSA after LICM");

    let post = interp.execute(
        &func,
        &[RuntimeVal::Bool(true), RuntimeVal::I32(3), RuntimeVal::I32(4)],
        MemoryState::new(),
    );
    assert!(pre.bit_eq(&post));
    // inv1 = 12, inv2 = 15, inv3 = 15 ^ 4 = 11, 5 + 10 * 11 = 115
    assert_returned_i32(&post, 115);
}

#[test]
fn test_licm_nested_loops_bubbles_outward() {
    let mut b = CfgBuilder::new("licm_nested", vec![SsaType::I32, SsaType::I32], SsaType::I32);
    let x = b.param(0);
    let y = b.param(1);
    let entry = b.entry_block();
    let zero = b.emit(SsaType::I32, SsaOp::ConstI32(0));
    let one = b.emit(SsaType::I32, SsaOp::ConstI32(1));
    let lim = b.emit(SsaType::I32, SsaOp::ConstI32(4));

    let outer_h = b.create_block("outer_h");
    let inner_h = b.create_block("inner_h");
    let inner_b = b.create_block("inner_b");
    let outer_l = b.create_block("outer_l");
    let exit = b.create_block("exit");
    b.terminate(Terminator::Jump(outer_h));

    b.switch_to_block(outer_h);
    let i = b.emit_phi(outer_h, SsaType::I32, vec![(entry, zero)]);
    let acc_o = b.emit_phi(outer_h, SsaType::I32, vec![(entry, zero)]);
    let co = b.emit(SsaType::Bool, SsaOp::LtI32(i, lim));
    b.terminate(Terminator::Branch {
        cond: co,
        then_bb: inner_h,
        else_bb: exit,
    });

    b.switch_to_block(inner_h);
    let j = b.emit_phi(inner_h, SsaType::I32, vec![(outer_h, zero)]);
    let acc_i = b.emit_phi(inner_h, SsaType::I32, vec![(outer_h, acc_o)]);
    let ci = b.emit(SsaType::Bool, SsaOp::LtI32(j, lim));
    b.terminate(Terminator::Branch {
        cond: ci,
        then_bb: inner_b,
        else_bb: outer_l,
    });

    b.switch_to_block(inner_b);
    let inv = b.emit(SsaType::I32, SsaOp::MulI32(x, y));
    let acc_next = b.emit(SsaType::I32, SsaOp::AddI32(acc_i, inv));
    let j_next = b.emit(SsaType::I32, SsaOp::AddI32(j, one));
    b.terminate(Terminator::Jump(inner_h));
    b.add_phi_incoming(inner_h, j, inner_b, j_next);
    b.add_phi_incoming(inner_h, acc_i, inner_b, acc_next);

    b.switch_to_block(outer_l);
    let i_next = b.emit(SsaType::I32, SsaOp::AddI32(i, one));
    b.terminate(Terminator::Jump(outer_h));
    b.add_phi_incoming(outer_h, i, outer_l, i_next);
    b.add_phi_incoming(outer_h, acc_o, outer_l, acc_i);

    b.switch_to_block(exit);
    b.terminate(Terminator::Return(Some(acc_o)));

    let mut func = b.build();
    let (hoisted, _) = LicmPass::run(&mut func);
    assert!(hoisted >= 2, "expected invariant to bubble through both loops, got {hoisted}");
    SsaVerifier::verify(&func).expect("valid SSA after nested LICM");

    // Verify `inv` is no longer in `inner_b`.
    let has_mul_in_inner = func.blocks[inner_b.index()]
        .insts
        .iter()
        .any(|inst| matches!(inst.op, SsaOp::MulI32(_, _)));
    assert!(!has_mul_in_inner);

    let interp = SsaInterpreter::default();
    let res = interp.execute(
        &func,
        &[RuntimeVal::I32(5), RuntimeVal::I32(3)],
        MemoryState::new(),
    );
    assert_returned_i32(&res, 16 * 15);
}

#[test]
fn test_bce_eliminates_typed_array_loop_bounds_checks() {
    let mut b = CfgBuilder::new("typed_array_sum", vec![], SsaType::I32);
    let entry = b.entry_block();
    let zero = b.emit(SsaType::I32, SsaOp::ConstI32(0));
    let one = b.emit(SsaType::I32, SsaOp::ConstI32(1));
    let len = b.emit(SsaType::I32, SsaOp::ArrayLen { array: 0 });

    let header = b.create_block("header");
    let body = b.create_block("body");
    let exit = b.create_block("exit");
    b.terminate(Terminator::Jump(header));

    b.switch_to_block(header);
    let iv = b.emit_phi(header, SsaType::I32, vec![(entry, zero)]);
    let sum = b.emit_phi(header, SsaType::I32, vec![(entry, zero)]);
    let cond = b.emit(SsaType::Bool, SsaOp::LtI32(iv, len));
    b.terminate(Terminator::Branch {
        cond,
        then_bb: body,
        else_bb: exit,
    });

    b.switch_to_block(body);
    b.emit_void(SsaOp::BoundsCheck {
        array: 0,
        index: iv,
        length: len,
    });
    let elem = b.emit(SsaType::I32, SsaOp::LoadElemI32 { array: 0, index: iv });
    let next_sum = b.emit(SsaType::I32, SsaOp::AddI32(sum, elem));
    let next_iv = b.emit(SsaType::I32, SsaOp::AddI32(iv, one));
    b.terminate(Terminator::Jump(header));
    b.add_phi_incoming(header, iv, body, next_iv);
    b.add_phi_incoming(header, sum, body, next_sum);

    b.switch_to_block(exit);
    b.terminate(Terminator::Return(Some(sum)));

    let mut func = b.build();
    let eliminated = BoundsCheckElimPass::run(&mut func);
    assert_eq!(eliminated, 1, "BCE must eliminate provably safe IV bounds check");
    SsaVerifier::verify(&func).expect("valid SSA after BCE");

    let mem = MemoryState::new().with_i32_array(0, vec![10, 20, 30, 40, 50]);
    let interp = SsaInterpreter::default();
    assert_returned_i32(&interp.execute(&func, &[], mem), 150);
}

#[test]
fn test_bce_offset_iv_and_dominated_duplicate_checks() {
    let mut b = CfgBuilder::new("bce_offset_and_dup", vec![SsaType::I32], SsaType::I32);
    let user_idx = b.param(0);
    let entry = b.entry_block();
    let zero = b.emit(SsaType::I32, SsaOp::ConstI32(0));
    let one = b.emit(SsaType::I32, SsaOp::ConstI32(1));
    let two = b.emit(SsaType::I32, SsaOp::ConstI32(2));
    let len = b.emit(SsaType::I32, SsaOp::ArrayLen { array: 0 });
    let limit = b.emit(SsaType::I32, SsaOp::SubI32(len, two));

    // Unsafe user check twice: second is dominated duplicate and eliminated, first MUST remain!
    b.emit_void(SsaOp::BoundsCheck {
        array: 0,
        index: user_idx,
        length: len,
    });
    b.emit_void(SsaOp::BoundsCheck {
        array: 0,
        index: user_idx,
        length: len,
    });

    let header = b.create_block("header");
    let body = b.create_block("body");
    let exit = b.create_block("exit");
    b.terminate(Terminator::Jump(header));

    b.switch_to_block(header);
    let iv = b.emit_phi(header, SsaType::I32, vec![(entry, zero)]);
    let sum = b.emit_phi(header, SsaType::I32, vec![(entry, zero)]);
    let cond = b.emit(SsaType::Bool, SsaOp::LtI32(iv, limit));
    b.terminate(Terminator::Branch {
        cond,
        then_bb: body,
        else_bb: exit,
    });

    b.switch_to_block(body);
    let idx_plus_2 = b.emit(SsaType::I32, SsaOp::AddI32(iv, two));
    b.emit_void(SsaOp::BoundsCheck {
        array: 0,
        index: idx_plus_2,
        length: len,
    });
    let elem = b.emit(
        SsaType::I32,
        SsaOp::LoadElemI32 {
            array: 0,
            index: idx_plus_2,
        },
    );
    let next_sum = b.emit(SsaType::I32, SsaOp::AddI32(sum, elem));
    let next_iv = b.emit(SsaType::I32, SsaOp::AddI32(iv, one));
    b.terminate(Terminator::Jump(header));
    b.add_phi_incoming(header, iv, body, next_iv);
    b.add_phi_incoming(header, sum, body, next_sum);

    b.switch_to_block(exit);
    b.terminate(Terminator::Return(Some(sum)));

    let mut func = b.build();
    let eliminated = BoundsCheckElimPass::run(&mut func);
    assert_eq!(eliminated, 2, "expected 1 duplicate + 1 offset IV check eliminated");
    SsaVerifier::verify(&func).expect("valid SSA after BCE");

    let interp = SsaInterpreter::default();
    let mem = MemoryState::new().with_i32_array(0, vec![1, 2, 3, 4, 5]);
    // Valid user_idx = 1 -> sums elements [2..5] = 3 + 4 + 5 = 12.
    assert_returned_i32(&interp.execute(&func, &[RuntimeVal::I32(1)], mem.clone()), 12);
    // Out-of-bounds user_idx = 99 -> MUST still trap!
    match interp.execute(&func, &[RuntimeVal::I32(99)], mem) {
        ExecOutcome::Trapped {
            reason: TrapReason::OutOfBounds,
            ..
        } => {}
        other => panic!("expected OutOfBounds trap, got {other:?}"),
    }
}

#[test]
fn test_strength_reduce_pow2_small_consts_f64_and_loop_iv() {
    let mut b = CfgBuilder::new("strength_reduce", vec![SsaType::I32, SsaType::F64], SsaType::F64);
    let x = b.param(0);
    let f = b.param(1);
    let c8 = b.emit(SsaType::I32, SsaOp::ConstI32(8));
    let c5 = b.emit(SsaType::I32, SsaOp::ConstI32(5));
    let c2f = b.emit(SsaType::F64, SsaOp::ConstF64(2.0_f64.to_bits()));

    let m8 = b.emit(SsaType::I32, SsaOp::MulI32(x, c8));
    let m5 = b.emit(SsaType::I32, SsaOp::MulI32(x, c5));
    let sum_i = b.emit(SsaType::I32, SsaOp::AddI32(m8, m5));
    let sum_f = b.emit(SsaType::F64, SsaOp::I32ToF64(sum_i));
    let f2 = b.emit(SsaType::F64, SsaOp::MulF64(f, c2f));
    let res = b.emit(SsaType::F64, SsaOp::AddF64(sum_f, f2));
    b.terminate(Terminator::Return(Some(res)));

    let mut func = b.build();
    let reduced = StrengthReducePass::run(&mut func);
    assert_eq!(reduced, 3, "expected *8, *5, and *2.0 all strength-reduced");
    SsaVerifier::verify(&func).expect("valid SSA after strength reduction");

    // No MulI32 or MulF64 should remain.
    for inst in &func.blocks[0].insts {
        assert!(!matches!(inst.op, SsaOp::MulI32(_, _) | SsaOp::MulF64(_, _)));
    }

    let interp = SsaInterpreter::default();
    let out = interp.execute(
        &func,
        &[RuntimeVal::I32(10), RuntimeVal::F64(3.25)],
        MemoryState::new(),
    );
    assert_returned_f64(&out, 130.0 + 6.5);
}

#[test]
fn test_sparse_dce_eliminates_dead_chains_preserves_side_effects() {
    let mut b = CfgBuilder::new("dce_test", vec![SsaType::I32], SsaType::I32);
    let x = b.param(0);
    let c1 = b.emit(SsaType::I32, SsaOp::ConstI32(1));
    let c2 = b.emit(SsaType::I32, SsaOp::ConstI32(2));
    let d1 = b.emit(SsaType::I32, SsaOp::AddI32(x, c1));
    let d2 = b.emit(SsaType::I32, SsaOp::MulI32(d1, c2));
    let _d3 = b.emit(SsaType::I32, SsaOp::XorI32(d2, d1)); // entire chain is dead!

    // Side-effecting store must survive.
    let zero = b.emit(SsaType::I32, SsaOp::ConstI32(0));
    b.emit_void(SsaOp::StoreElemI32 {
        array: 0,
        index: zero,
        value: x,
    });
    b.terminate(Terminator::Return(Some(x)));

    let mut func = b.build();
    let removed = DcePass::run(&mut func);
    assert_eq!(removed, 5, "expected c1, c2, d1, d2, d3 removed");
    SsaVerifier::verify(&func).expect("valid SSA after DCE");

    let mem = MemoryState::new().with_i32_array(0, vec![0]);
    let interp = SsaInterpreter::default();
    match interp.execute(&func, &[RuntimeVal::I32(77)], mem) {
        ExecOutcome::Returned {
            value: RuntimeVal::I32(77),
            memory,
            ..
        } => assert_eq!(memory.i32_arrays[&0][0], 77),
        other => panic!("unexpected outcome: {other:?}"),
    }
}

#[test]
fn test_parallel_move_resolver_cycles_and_fanout() {
    let r = |i| Location::Reg(PhysReg::gp(i));
    let s = |i| Location::Spill(SpillSlot::new(RegClass::Gp, i));

    // 1. 2-cycle swap
    let m2 = vec![
        ParallelMove { dst: r(0), src: r(1) },
        ParallelMove { dst: r(1), src: r(0) },
    ];
    let seq2 = ParallelMoveResolver::resolve(&m2);
    assert!(ParallelMoveResolver::verify(&m2, &seq2));

    // 2. 5-cycle across registers and spill slots
    let m5 = vec![
        ParallelMove { dst: r(0), src: r(1) },
        ParallelMove { dst: r(1), src: r(2) },
        ParallelMove { dst: r(2), src: s(0) },
        ParallelMove { dst: s(0), src: s(1) },
        ParallelMove { dst: s(1), src: r(0) },
    ];
    let seq5 = ParallelMoveResolver::resolve(&m5);
    assert!(ParallelMoveResolver::verify(&m5, &seq5));

    // 3. Combined: 3-cycle + 2-cycle + fan-out tree + chain + self-move
    let complex = vec![
        ParallelMove { dst: r(0), src: r(1) },
        ParallelMove { dst: r(1), src: r(2) },
        ParallelMove { dst: r(2), src: r(0) },
        ParallelMove { dst: r(3), src: r(4) },
        ParallelMove { dst: r(4), src: r(3) },
        ParallelMove { dst: r(5), src: r(0) },
        ParallelMove { dst: r(6), src: r(5) },
        ParallelMove { dst: r(7), src: r(5) },
        ParallelMove { dst: r(8), src: r(8) }, // self-move
    ];
    let seq_c = ParallelMoveResolver::resolve(&complex);
    assert!(ParallelMoveResolver::verify(&complex, &seq_c));
}

#[test]
fn test_live_intervals_across_loops_and_holes() {
    let mut b = CfgBuilder::new("live_holes", vec![SsaType::I32], SsaType::I32);
    let n = b.param(0);
    let entry = b.entry_block();
    let zero = b.emit(SsaType::I32, SsaOp::ConstI32(0));
    let one = b.emit(SsaType::I32, SsaOp::ConstI32(1));
    let outer_val = b.emit(SsaType::I32, SsaOp::AddI32(n, one));

    let header = b.create_block("header");
    let body = b.create_block("body");
    let exit = b.create_block("exit");
    b.terminate(Terminator::Jump(header));

    b.switch_to_block(header);
    let iv = b.emit_phi(header, SsaType::I32, vec![(entry, zero)]);
    let cond = b.emit(SsaType::Bool, SsaOp::LtI32(iv, n));
    b.terminate(Terminator::Branch {
        cond,
        then_bb: body,
        else_bb: exit,
    });

    b.switch_to_block(body);
    let next_iv = b.emit(SsaType::I32, SsaOp::AddI32(iv, one));
    b.terminate(Terminator::Jump(header));
    b.add_phi_incoming(header, iv, body, next_iv);

    b.switch_to_block(exit);
    let res = b.emit(SsaType::I32, SsaOp::AddI32(iv, outer_val));
    b.terminate(Terminator::Return(Some(res)));

    let func = b.build();
    let analysis = LiveIntervalBuilder::build(&func);
    // `outer_val` must be live across the entire loop so it survives to `exit`.
    let iv_outer = &analysis.intervals[&outer_val];
    let (h_start, _) = analysis.order.block_bounds[&header];
    let (b_start, _) = analysis.order.block_bounds[&body];
    assert!(iv_outer.covers(h_start));
    assert!(iv_outer.covers(b_start));
}

fn build_40_live_pressure_function() -> SsaFunction {
    let mut b = CfgBuilder::new("pressure_40", vec![SsaType::I32, SsaType::I32], SsaType::I32);
    let p0 = b.param(0);
    let p1 = b.param(1);
    let entry = b.entry_block();

    // Create 40 distinct live values before entering a loop, then consume ALL 40 inside & after!
    let mut vals = Vec::with_capacity(40);
    for i in 0..40 {
        let k = b.emit(SsaType::I32, SsaOp::ConstI32(i + 1));
        let v = if i % 2 == 0 {
            b.emit(SsaType::I32, SsaOp::AddI32(p0, k))
        } else {
            b.emit(SsaType::I32, SsaOp::XorI32(p1, k))
        };
        vals.push(v);
    }

    let zero = b.emit(SsaType::I32, SsaOp::ConstI32(0));
    let one = b.emit(SsaType::I32, SsaOp::ConstI32(1));
    let lim = b.emit(SsaType::I32, SsaOp::ConstI32(4));

    let header = b.create_block("header");
    let body = b.create_block("body");
    let exit = b.create_block("exit");
    b.terminate(Terminator::Jump(header));

    b.switch_to_block(header);
    let iv = b.emit_phi(header, SsaType::I32, vec![(entry, zero)]);
    let acc = b.emit_phi(header, SsaType::I32, vec![(entry, zero)]);
    let cond = b.emit(SsaType::Bool, SsaOp::LtI32(iv, lim));
    b.terminate(Terminator::Branch {
        cond,
        then_bb: body,
        else_bb: exit,
    });

    b.switch_to_block(body);
    let mut sum = acc;
    for &v in &vals[..20] {
        sum = b.emit(SsaType::I32, SsaOp::AddI32(sum, v));
    }
    let next_iv = b.emit(SsaType::I32, SsaOp::AddI32(iv, one));
    b.terminate(Terminator::Jump(header));
    b.add_phi_incoming(header, iv, body, next_iv);
    b.add_phi_incoming(header, acc, body, sum);

    b.switch_to_block(exit);
    let mut final_sum = acc;
    for &v in &vals[20..] {
        final_sum = b.emit(SsaType::I32, SsaOp::AddI32(final_sum, v));
    }
    b.terminate(Terminator::Return(Some(final_sum)));

    let func = b.build();
    SsaVerifier::verify(&func).expect("valid 40-live pressure function");
    func
}

#[test]
fn test_extreme_register_pressure_linear_scan_4_regs_40_live() {
    let func = build_40_live_pressure_function();
    let cfg = RegAllocConfig {
        num_gp_regs: 4,
        num_fp_regs: 2,
        enable_coalescing: true,
        enable_splitting: true,
    };
    let analysis = LiveIntervalBuilder::build(&func);
    let alloc = LinearScanAllocator::new(cfg.clone()).allocate_with_analysis(&func, &analysis);
    alloc
        .verify_allocation(&analysis, &cfg)
        .expect("linear scan 4-reg/40-live must have zero interference");
    assert!(alloc.stats.gp_regs_used <= 4);
    assert!(alloc.stats.spilled_values >= 30);

    let params = vec![RuntimeVal::I32(17), RuntimeVal::I32(29)];
    let ref_out = SsaInterpreter::default().execute(&func, &params, MemoryState::new());
    let mach_out =
        AllocatedMachine::default().execute(&func, &alloc, &cfg, &params, MemoryState::new());
    assert!(
        ref_out.bit_eq(&mach_out),
        "linear scan mismatch: ref={ref_out:?} vs mach={mach_out:?}"
    );
}

#[test]
fn test_extreme_register_pressure_graph_coloring_4_regs_40_live() {
    let func = build_40_live_pressure_function();
    let cfg = RegAllocConfig {
        num_gp_regs: 4,
        num_fp_regs: 2,
        enable_coalescing: true,
        enable_splitting: false,
    };
    let analysis = LiveIntervalBuilder::build(&func);
    let alloc = GraphColoringAllocator::new(cfg.clone()).allocate_with_analysis(&func, &analysis);
    alloc
        .verify_allocation(&analysis, &cfg)
        .expect("graph coloring 4-reg/40-live must have zero interference");
    assert!(alloc.stats.gp_regs_used <= 4);
    assert!(alloc.stats.spilled_values >= 30);

    let params = vec![RuntimeVal::I32(17), RuntimeVal::I32(29)];
    let ref_out = SsaInterpreter::default().execute(&func, &params, MemoryState::new());
    let mach_out =
        AllocatedMachine::default().execute(&func, &alloc, &cfg, &params, MemoryState::new());
    assert!(
        ref_out.bit_eq(&mach_out),
        "graph coloring mismatch: ref={ref_out:?} vs mach={mach_out:?}"
    );
}

#[test]
fn test_linear_scan_vs_graph_coloring_on_phi_swap_loop() {
    // Fibonacci loop: `(a, b) = (b, a + b)` — creates cyclic parallel phi moves on backedge!
    let mut b = CfgBuilder::new("fib_swap", vec![SsaType::I32], SsaType::I32);
    let n = b.param(0);
    let entry = b.entry_block();
    let zero = b.emit(SsaType::I32, SsaOp::ConstI32(0));
    let one = b.emit(SsaType::I32, SsaOp::ConstI32(1));

    let header = b.create_block("header");
    let body = b.create_block("body");
    let exit = b.create_block("exit");
    b.terminate(Terminator::Jump(header));

    b.switch_to_block(header);
    let i = b.emit_phi(header, SsaType::I32, vec![(entry, zero)]);
    let a = b.emit_phi(header, SsaType::I32, vec![(entry, zero)]);
    let bv = b.emit_phi(header, SsaType::I32, vec![(entry, one)]);
    let cond = b.emit(SsaType::Bool, SsaOp::LtI32(i, n));
    b.terminate(Terminator::Branch {
        cond,
        then_bb: body,
        else_bb: exit,
    });

    b.switch_to_block(body);
    let sum = b.emit(SsaType::I32, SsaOp::AddI32(a, bv));
    let next_i = b.emit(SsaType::I32, SsaOp::AddI32(i, one));
    b.terminate(Terminator::Jump(header));
    b.add_phi_incoming(header, i, body, next_i);
    b.add_phi_incoming(header, a, body, bv);
    b.add_phi_incoming(header, bv, body, sum);

    b.switch_to_block(exit);
    b.terminate(Terminator::Return(Some(a)));

    let func = b.build();
    SsaVerifier::verify(&func).expect("valid fib SSA");

    let cfg = RegAllocConfig {
        num_gp_regs: 2, // Extreme: only 2 GP regs for 4 live loop values!
        num_fp_regs: 1,
        enable_coalescing: true,
        enable_splitting: true,
    };
    let analysis = LiveIntervalBuilder::build(&func);
    let ls = LinearScanAllocator::new(cfg.clone()).allocate_with_analysis(&func, &analysis);
    let gc = GraphColoringAllocator::new(cfg.clone()).allocate_with_analysis(&func, &analysis);
    ls.verify_allocation(&analysis, &cfg).expect("ls valid");
    gc.verify_allocation(&analysis, &cfg).expect("gc valid");

    let params = vec![RuntimeVal::I32(15)];
    let ref_out = SsaInterpreter::default().execute(&func, &params, MemoryState::new());
    let ls_out = AllocatedMachine::default().execute(&func, &ls, &cfg, &params, MemoryState::new());
    let gc_out = AllocatedMachine::default().execute(&func, &gc, &cfg, &params, MemoryState::new());
    assert_returned_i32(&ref_out, 610);
    assert!(ref_out.bit_eq(&ls_out));
    assert!(ref_out.bit_eq(&gc_out));
}

#[test]
fn test_mixed_gp_and_fp_register_banks_under_pressure() {
    let mut b = CfgBuilder::new(
        "mixed_gp_fp",
        vec![SsaType::I32, SsaType::F64, SsaType::F64],
        SsaType::F64,
    );
    let n = b.param(0);
    let f0 = b.param(1);
    let f1 = b.param(2);

    let mut fvals = Vec::new();
    for i in 0..8 {
        let k = b.emit(SsaType::F64, SsaOp::ConstF64(((i + 1) as f64).to_bits()));
        let v = b.emit(SsaType::F64, SsaOp::AddF64(f0, k));
        let w = b.emit(SsaType::F64, SsaOp::MulF64(v, f1));
        fvals.push(w);
    }
    let nf = b.emit(SsaType::F64, SsaOp::I32ToF64(n));
    let mut acc = nf;
    for &fv in &fvals {
        acc = b.emit(SsaType::F64, SsaOp::AddF64(acc, fv));
    }
    b.terminate(Terminator::Return(Some(acc)));

    let func = b.build();
    let cfg = RegAllocConfig {
        num_gp_regs: 2,
        num_fp_regs: 3,
        enable_coalescing: true,
        enable_splitting: true,
    };
    let analysis = LiveIntervalBuilder::build(&func);
    let ls = LinearScanAllocator::new(cfg.clone()).allocate_with_analysis(&func, &analysis);
    let gc = GraphColoringAllocator::new(cfg.clone()).allocate_with_analysis(&func, &analysis);
    ls.verify_allocation(&analysis, &cfg).expect("ls valid");
    gc.verify_allocation(&analysis, &cfg).expect("gc valid");

    let params = vec![
        RuntimeVal::I32(5),
        RuntimeVal::F64(1.5),
        RuntimeVal::F64(2.25),
    ];
    let ref_out = SsaInterpreter::default().execute(&func, &params, MemoryState::new());
    let ls_out = AllocatedMachine::default().execute(&func, &ls, &cfg, &params, MemoryState::new());
    let gc_out = AllocatedMachine::default().execute(&func, &gc, &cfg, &params, MemoryState::new());
    assert!(ref_out.bit_eq(&ls_out));
    assert!(ref_out.bit_eq(&gc_out));
}

#[test]
fn test_full_pipeline_end_to_end_typed_array_kernel() {
    // Build a TypedArray Float64Array scale-and-sum kernel via SsaBuilder -> SsaOptimizer -> RegAlloc!
    let mut sb = SsaBuilder::new("f64_scale_sum", vec![SsaType::F64], SsaType::F64);
    let v_scale = sb.declare_var(SsaType::F64);
    let v_i = sb.declare_var(SsaType::I32);
    let v_len = sb.declare_var(SsaType::I32);
    let v_one = sb.declare_var(SsaType::I32);
    let v_sum = sb.declare_var(SsaType::F64);
    let v_cond = sb.declare_var(SsaType::Bool);
    let v_elem = sb.declare_var(SsaType::F64);
    let v_scaled = sb.declare_var(SsaType::F64);

    let header = sb.create_block("header");
    let body = sb.create_block("body");
    let exit = sb.create_block("exit");

    sb.assign(v_scale, VarExpr::Param(0));
    sb.assign(v_i, VarExpr::ConstI32(0));
    sb.assign(v_one, VarExpr::ConstI32(1));
    sb.assign(v_len, VarExpr::ArrayLen { array: 0 });
    sb.assign(v_sum, VarExpr::ConstF64(0.0));
    sb.terminate(VarTerminator::Jump(header));

    sb.switch_to_block(header);
    sb.assign(v_cond, VarExpr::LtI32(v_i, v_len));
    sb.terminate(VarTerminator::Branch {
        cond: v_cond,
        then_bb: body,
        else_bb: exit,
    });

    sb.switch_to_block(body);
    sb.bounds_check(0, v_i, v_len);
    sb.assign(v_elem, VarExpr::LoadElemF64 { array: 0, index: v_i });
    sb.assign(v_scaled, VarExpr::MulF64(v_elem, v_scale));
    sb.store_f64(0, v_i, v_scaled);
    sb.assign(v_sum, VarExpr::AddF64(v_sum, v_scaled));
    sb.assign(v_i, VarExpr::AddI32(v_i, v_one));
    sb.terminate(VarTerminator::Jump(header));

    sb.switch_to_block(exit);
    sb.terminate(VarTerminator::Return(Some(v_sum)));

    let pre_func = sb.build_ssa();
    SsaVerifier::verify(&pre_func).expect("valid pre-opt SSA");

    let mut post_func = pre_func.clone();
    let stats = SsaOptimizer::default()
        .optimize(&mut post_func)
        .expect("opt must succeed");
    assert!(stats.bce_eliminated >= 1, "BCE should eliminate loop bounds check");

    let mem = MemoryState::new().with_f64_array(0, vec![1.0, 2.0, 3.0, 4.0, 5.0]);
    let params = vec![RuntimeVal::F64(2.5)];

    let pre_out = SsaInterpreter::default().execute(&pre_func, &params, mem.clone());
    let post_out = SsaInterpreter::default().execute(&post_func, &params, mem.clone());
    assert!(pre_out.bit_eq(&post_out));
    assert_returned_f64(&post_out, 37.5);

    let cfg = RegAllocConfig {
        num_gp_regs: 4,
        num_fp_regs: 4,
        enable_coalescing: true,
        enable_splitting: true,
    };
    let ls = LinearScanAllocator::new(cfg.clone()).allocate(&post_func);
    let gc = GraphColoringAllocator::new(cfg.clone()).allocate(&post_func);
    let ls_out = AllocatedMachine::default().execute(&post_func, &ls, &cfg, &params, mem.clone());
    let gc_out = AllocatedMachine::default().execute(&post_func, &gc, &cfg, &params, mem);
    assert!(post_out.bit_eq(&ls_out));
    assert!(post_out.bit_eq(&gc_out));
}

#[test]
fn test_500_program_differential_fuzzing() {
    let config = DifferentialFuzzConfig {
        seed: 0xC0DE_55A0_1234_5678u64,
        num_programs: 500,
        regalloc_config: RegAllocConfig {
            num_gp_regs: 5,
            num_fp_regs: 3,
            enable_coalescing: true,
            enable_splitting: true,
        },
        opt_config: OptPipelineConfig::default(),
    };
    let runner = DifferentialFuzzRunner::new(config);
    let report = runner.run().unwrap_or_else(|mismatch| {
        panic!(
            "Differential mismatch on program #{}: [{}] {}\nPRE-OPT:\n{}\nPOST-OPT:\n{}",
            mismatch.program_index,
            mismatch.kind,
            mismatch.detail,
            mismatch.pre_opt_ir,
            mismatch.post_opt_ir
        );
    });

    assert_eq!(report.programs_tested, 500);
    assert!(report.total_gvn_eliminated > 0, "GVN must fire in fuzz suite");
    assert!(report.total_licm_hoisted > 0, "LICM must fire in fuzz suite");
    assert!(report.total_bce_eliminated > 0, "BCE must fire in fuzz suite");
    assert!(report.total_dce_removed > 0, "DCE must fire in fuzz suite");
    assert!(
        report.total_strength_reduced > 0,
        "StrengthReduce must fire in fuzz suite"
    );
    assert!(
        report.linear_scan_spills > 0 && report.graph_color_spills > 0,
        "Tight 5-reg pressure must trigger spills in both allocators"
    );
    assert!(
        report.graph_color_coalesced > 0,
        "Graph coloring must coalesce moves"
    );
}
