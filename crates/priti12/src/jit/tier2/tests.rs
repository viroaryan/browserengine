//! Comprehensive tests for the Tier-2 Optimizing SSA JIT Compiler:
//! - SSA IR verification, dominator tree, natural loops, induction variables
//! - Optimization passes (constant folding, strength reduction, GVN, LICM, DCE)
//! - Linear-scan register allocator (spill pressure > 8 regs, 2-cycle/3-cycle parallel moves)
//! - End-to-end native execution vs interpreter differential checks (incl. `Math.*`,
//!   monkey-patch guards, `02_loop_math`, `20_sieve`, `13_typed_array`, recursion, and fuzzing).

use super::ir::{
    FBinOp, IrFunc, IrOp, IrType, Phi, Terminator, verify_ir,
};
use super::opt::{DomTree, analyze_ind_vars, analyze_loops, optimize};
use super::regalloc::{FReg, Loc, MoveOp, allocate_registers, resolve_parallel_moves};
use super::runtime::{
    set_tier2_enabled, tier2_compiled_fn_count, tier2_compiled_osr_count,
};
use crate::jit::set_enabled;
use crate::vm::Vm;

fn eval_with_mode(src: &str, jit: bool, tier2: bool) -> String {
    set_enabled(Some(jit));
    set_tier2_enabled(Some(tier2));
    let mut vm = Vm::new();
    let res = vm.eval(src);
    set_enabled(None);
    set_tier2_enabled(None);
    let val = res.unwrap_or_else(|e| panic!("eval failed (jit={jit}, t2={tier2}): {e}\n{src}"));
    vm.to_string(&val).map(|s| s.to_string()).unwrap_or_else(|_| format!("{val:?}"))
}

fn assert_matches_interpreter(src: &str) {
    let interp = eval_with_mode(src, false, false);
    let t2 = eval_with_mode(src, true, true);
    if t2 != interp {
        if let Ok(code) = crate::Vm::precompile_script(src, None) {
            for fc in &code.functions {
                if let Some(mut ir) = super::builder::build_function_ir(fc) {
                    eprintln!("=== BEFORE OPT ===\n{ir}");
                    let stats = super::opt::optimize(&mut ir);
                    eprintln!("=== AFTER OPT ({stats:?}) ===\n{ir}");
                    let ra = super::regalloc::allocate_registers(&ir);
                    eprintln!("=== REGALLOC ===\nlocs={:?}\nedges={:?}", ra.locs, ra.edge_moves);
                }
            }
        }
        assert_eq!(t2, interp, "Tier-2 mismatch vs interpreter on:\n{src}");
    }
}

#[test]
fn parallel_move_resolver_handles_chains_and_cycles() {
    // Simple chain: r0 <- r1, r1 <- r2 (must execute r0 <- r1 FIRST).
    let chain = resolve_parallel_moves(vec![
        (Loc::Reg(FReg(1)), Loc::Reg(FReg(2))),
        (Loc::Reg(FReg(0)), Loc::Reg(FReg(1))),
    ]);
    assert_eq!(
        chain,
        vec![
            MoveOp::Move { dst: Loc::Reg(FReg(0)), src: Loc::Reg(FReg(1)) },
            MoveOp::Move { dst: Loc::Reg(FReg(1)), src: Loc::Reg(FReg(2)) },
        ]
    );

    // 2-cycle swap: r0 <-> r1
    let swap = resolve_parallel_moves(vec![
        (Loc::Reg(FReg(0)), Loc::Reg(FReg(1))),
        (Loc::Reg(FReg(1)), Loc::Reg(FReg(0))),
    ]);
    // Simulate executing `swap` on [10, 20] and verify result is [20, 10]!
    let mut regs = [10, 20, 30];
    let mut scratch = 0;
    for mv in &swap {
        match *mv {
            MoveOp::SaveToScratch { src: Loc::Reg(FReg(s)) } => scratch = regs[s as usize],
            MoveOp::LoadFromScratch { dst: Loc::Reg(FReg(d)) } => regs[d as usize] = scratch,
            MoveOp::Move { dst: Loc::Reg(FReg(d)), src: Loc::Reg(FReg(s)) } => {
                regs[d as usize] = regs[s as usize];
            }
            _ => unreachable!(),
        }
    }
    assert_eq!((regs[0], regs[1]), (20, 10));

    // 3-cycle rotation: r0 <- r1, r1 <- r2, r2 <- r0
    let rot = resolve_parallel_moves(vec![
        (Loc::Reg(FReg(0)), Loc::Reg(FReg(1))),
        (Loc::Reg(FReg(1)), Loc::Reg(FReg(2))),
        (Loc::Reg(FReg(2)), Loc::Reg(FReg(0))),
    ]);
    let mut r3 = [100, 200, 300];
    for mv in &rot {
        match *mv {
            MoveOp::SaveToScratch { src: Loc::Reg(FReg(s)) } => scratch = r3[s as usize],
            MoveOp::LoadFromScratch { dst: Loc::Reg(FReg(d)) } => r3[d as usize] = scratch,
            MoveOp::Move { dst: Loc::Reg(FReg(d)), src: Loc::Reg(FReg(s)) } => {
                r3[d as usize] = r3[s as usize];
            }
            _ => unreachable!(),
        }
    }
    assert_eq!(r3, [200, 300, 100]);
}

#[test]
fn ssa_optimizer_folds_constants_gvn_licm_and_indvars() {
    let mut f = IrFunc::new("opt_test", 1, 0, false);
    let bb0 = f.new_block(None); // preheader
    let bb1 = f.new_block(None); // loop header
    let bb2 = f.new_block(None); // exit
    f.entry = bb0;

    let p0 = f.emit(bb0, IrType::Float64, IrOp::Param(0));
    let zero = f.emit(bb0, IrType::Float64, IrOp::ConstF64(0.0f64.to_bits()));
    f.block_mut(bb0).term = Terminator::Jump(bb1);

    let phi_i = f.new_vreg(IrType::Float64);
    let phi_sum = f.new_vreg(IrType::Float64);

    // Loop-invariant computation + redundant GVN + constant fold inside loop!
    let c3 = f.emit(bb1, IrType::Float64, IrOp::ConstF64(3.0f64.to_bits()));
    let c4 = f.emit(bb1, IrType::Float64, IrOp::ConstF64(4.0f64.to_bits()));
    let folded = f.emit(bb1, IrType::Float64, IrOp::FBin(FBinOp::Add, c3, c4)); // -> 7.0 + LICM!
    let dup_inv = f.emit(bb1, IrType::Float64, IrOp::FBin(FBinOp::Mul, p0, folded));
    let dup_inv2 = f.emit(bb1, IrType::Float64, IrOp::FBin(FBinOp::Mul, folded, p0)); // GVN commutative!
    let total_inv = f.emit(bb1, IrType::Float64, IrOp::FBin(FBinOp::Add, dup_inv, dup_inv2));
    let next_sum = f.emit(bb1, IrType::Float64, IrOp::FBin(FBinOp::Add, phi_sum, total_inv));
    let one = f.emit(bb1, IrType::Float64, IrOp::ConstF64(1.0f64.to_bits()));
    let next_i = f.emit(bb1, IrType::Float64, IrOp::FBin(FBinOp::Add, phi_i, one));
    let limit = f.emit(bb1, IrType::Float64, IrOp::ConstF64(10.0f64.to_bits()));
    let _dead = f.emit(bb1, IrType::Float64, IrOp::FBin(FBinOp::Sub, p0, one)); // DCE!
    f.block_mut(bb1).term = Terminator::BranchCmp {
        lhs: next_i,
        rhs: limit,
        cond: crate::jit::masm::Cond::Lt,
        then_bb: bb1,
        else_bb: bb2,
    };
    f.block_mut(bb1).phis.push(Phi {
        dst: phi_i,
        ty: IrType::Float64,
        inputs: vec![(bb0, zero), (bb1, next_i)],
        local_slot: None,
    });
    f.block_mut(bb1).phis.push(Phi {
        dst: phi_sum,
        ty: IrType::Float64,
        inputs: vec![(bb0, zero), (bb1, next_sum)],
        local_slot: None,
    });
    f.block_mut(bb2).term = Terminator::Return { val: Some(next_sum), ty: IrType::Float64 };

    f.rebuild_preds();
    verify_ir(&f).expect("valid before opt");

    let stats = optimize(&mut f);
    verify_ir(&f).expect("valid after opt");
    assert!(stats.constants_folded >= 1, "expected const fold: {stats:?}");
    assert!(stats.gvn_eliminated >= 1, "expected GVN hit: {stats:?}");
    assert!(stats.licm_hoisted >= 1, "expected LICM hoist: {stats:?}");
    assert!(stats.dead_insts_removed >= 1, "expected DCE removal: {stats:?}");

    let dom = DomTree::compute(&f);
    let loops = analyze_loops(&mut f, &dom);
    assert_eq!(loops.len(), 1);
    let ivs = analyze_ind_vars(&f, &loops);
    assert_eq!(ivs.len(), 1);
    assert_eq!(ivs[0].step, 1.0);

    let ra = allocate_registers(&f);
    assert_eq!(ra.num_spills, 0, "small loop should fit entirely in 8 FP regs");
}

#[test]
fn tier2_executes_loop_math_math_intrinsics_and_recursion() {
    let before = tier2_compiled_fn_count();

    // 1. 02_loop_math-style tight loop with modulo + register pinning
    assert_matches_interpreter(
        r#"
        function run() {
            let s = 0;
            for (let i = 0; i < 100000; i++) {
                s = (s + i * 7) % 1000003;
            }
            return s;
        }
        run();
        "#,
    );

    // 2. All hardware Math.* intrinsics + IEEE-754 edge cases (-0.0, NaN, Inf)
    assert_matches_interpreter(
        r#"
        function mathAll(x, y) {
            let a = Math.sqrt(Math.abs(x)) + Math.floor(y) + Math.ceil(y) + Math.trunc(y);
            let b = Math.round(x) + Math.round(-0.5) + Math.round(-0.25);
            let c = Math.min(x, y) + Math.max(x, y) + Math.fround(x * 1.3333333333);
            let d = Math.imul(x, y) + Math.clz32(x) + Math.clz32(0) + Math.pow(2, 5);
            return a + b + c + d;
        }
        mathAll(17.75, -3.25) + mathAll(0, 0) + mathAll(-9.5, 4.5);
        "#,
    );

    // 3. Direct self-recursion (Fibonacci)
    assert_matches_interpreter(
        r#"
        function fib(n) {
            if (n < 2) return n;
            return fib(n - 1) + fib(n - 2);
        }
        fib(22);
        "#,
    );

    // 4. High register pressure (> 12 live variables across a loop -> spills + reloads!)
    assert_matches_interpreter(
        r#"
        function highPressure(n) {
            let a0 = 1, a1 = 2, a2 = 3, a3 = 4, a4 = 5, a5 = 6;
            let a6 = 7, a7 = 8, a8 = 9, a9 = 10, a10 = 11, a11 = 12;
            for (let i = 0; i < n; i++) {
                let t = a0;
                a0 = a1 + 1; a1 = a2; a2 = a3; a3 = a4; a4 = a5; a5 = a6;
                a6 = a7; a7 = a8; a8 = a9; a9 = a10; a10 = a11; a11 = t + i;
            }
            return a0 + a1 + a2 + a3 + a4 + a5 + a6 + a7 + a8 + a9 + a10 + a11;
        }
        highPressure(200);
        "#,
    );

    if crate::jit::enabled() {
        assert!(tier2_compiled_fn_count() > before, "expected Tier-2 to compile functions");
    }
}

#[test]
fn tier2_math_monkey_patch_guard_deopts_cleanly() {
    assert_matches_interpreter(
        r#"
        function f(x) { return Math.sqrt(x); }
        let r1 = f(16);
        const orig = Math.sqrt;
        Math.sqrt = function(x) { return x * 100; };
        let r2 = f(16);
        Math.sqrt = orig;
        let r3 = f(25);
        r1 + "," + r2 + "," + r3;
        "#,
    );
}

#[test]
fn tier2_osr_typed_array_sieve_and_deopt_match_interpreter() {
    let before_osr = tier2_compiled_osr_count();

    // Sieve of Eratosthenes (exact structure of 20_sieve.js)
    assert_matches_interpreter(
        r#"
        function sieve(n) {
            const a = new Uint8Array(n + 1);
            let c = 0;
            for (let i = 2; i <= n; i++) {
                if (a[i]) continue;
                c++;
                for (let j = i * 2; j <= n; j += i) a[j] = 1;
            }
            return c;
        }
        sieve(20000);
        "#,
    );

    // Float64Array + Int32Array + Math.sqrt inside OSR loop
    assert_matches_interpreter(
        r#"
        function dotAndNorm(n) {
            const x = new Float64Array(n);
            const y = new Float64Array(n);
            for (let i = 0; i < n; i++) {
                x[i] = i * 0.5;
                y[i] = (n - i) * 0.25;
            }
            let sum = 0;
            for (let i = 0; i < n; i++) {
                sum += Math.sqrt(x[i] * x[i] + y[i] * y[i]);
            }
            return Math.round(sum * 1000);
        }
        dotAndNorm(5000);
        "#,
    );

    // Out-of-bounds TypedArray read inside hot OSR loop triggers exact deopt to interpreter!
    assert_matches_interpreter(
        r#"
        function oobDeopt() {
            const a = new Int32Array(200);
            for (let i = 0; i < 200; i++) a[i] = i * 3;
            let s = 0;
            for (let i = 0; i <= 200; i++) {
                const v = a[i];
                s += (v === undefined ? -1 : v);
            }
            return s;
        }
        oobDeopt();
        "#,
    );

    if crate::jit::enabled() {
        assert!(tier2_compiled_osr_count() > before_osr, "expected Tier-2 OSR compilation");
    }
}

#[test]
fn tier2_differential_random_programs_match_interpreter() {
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut next_u64 = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };

    let ops = ["+", "-", "*", "&", "|", "^"];
    for idx in 0..80 {
        let k1 = (next_u64() % 17) as i32 + 1;
        let k2 = (next_u64() % 23) as i32 + 2;
        let m = (next_u64() % 97) as i32 + 3;
        let op1 = ops[(next_u64() as usize) % ops.len()];
        let op2 = ops[(next_u64() as usize) % ops.len()];
        let src = format!(
            r#"
            function fuzz_{idx}(a, b) {{
                let x = a, y = b, acc = 0;
                for (let i = 0; i < 80; i++) {{
                    x = ((x {op1} i) + {k1}) % {m};
                    y = (y {op2} {k2}) | 0;
                    if (x > y) {{
                        acc += Math.abs(x - y);
                    }} else {{
                        acc -= Math.imul(x, 3) & 255;
                    }}
                }}
                return acc + x + y;
            }}
            fuzz_{idx}({}, {});
            "#,
            (next_u64() % 50) as i32 - 20,
            (next_u64() % 50) as i32 - 20,
        );
        assert_matches_interpreter(&src);
    }
}

#[test]
fn ic_feedback_lattice_and_unboxed_snapshots_roundtrip() {
    use super::ic::{
        ElemReceiverKind, FeedbackVector, IcState, UnboxedDenseArray, UnboxedObjSlots, ValueTag,
    };
    use crate::heap::{Object, ObjectKind, Property, ShapeId, Slot};
    use crate::value::Val;
    use std::rc::Rc;

    let mut fb = FeedbackVector::new();
    fb.record_prop(10, ShapeId(5), 1, true, &Val::Number(42.0));
    assert_eq!(fb.props[&10].state, IcState::Monomorphic);
    assert_eq!(fb.props[&10].monomorphic_numeric(), Some((ShapeId(5), 1)));

    fb.record_prop(10, ShapeId(6), 2, true, &Val::Number(7.5));
    assert_eq!(fb.props[&10].state, IcState::Polymorphic);
    assert_eq!(fb.props[&10].monomorphic_numeric(), None);

    for s in 7..12 {
        fb.record_prop(10, ShapeId(s), 0, true, &Val::Number(1.0));
    }
    assert_eq!(fb.props[&10].state, IcState::Megamorphic);

    fb.record_elem(20, ElemReceiverKind::DenseNumArray, Some(&Val::Number(3.0)), false);
    assert!(fb.elems[&20].is_dense_numeric_in_bounds());
    assert_eq!(fb.elems[&20].elem_tag, ValueTag::Int32);
    fb.record_elem(20, ElemReceiverKind::DenseNumArray, Some(&Val::Number(3.5)), false);
    assert_eq!(fb.elems[&20].elem_tag, ValueTag::Number);

    // Unboxed dense array snapshot & writeback
    let mut vm = Vm::new();
    let heap = &mut vm.heap;
    let arr = heap.alloc(Object::new(
        None,
        ObjectKind::Array(vec![Val::Number(1.0), Val::Number(2.0), Val::Number(3.0)]),
    ));
    let mut snap = UnboxedDenseArray::try_snapshot(heap, arr, true).expect("dense numeric");
    snap.data[1] = 99.5;
    snap.commit(heap);
    if let ObjectKind::Array(elements) = &heap.get(arr).kind {
        assert!(matches!(elements[1], Val::Number(n) if n == 99.5));
    } else {
        panic!("expected array");
    }

    // Unboxed monomorphic object numeric slot snapshot & commit
    let obj = heap.alloc(Object::new(None, ObjectKind::Ordinary));
    heap.insert_prop(obj, Rc::from("x"), Property::data(Val::Number(10.0)));
    heap.insert_prop(obj, Rc::from("y"), Property::data(Val::Number(20.0)));
    let shape = heap.get(obj).shape;
    let mut osnap = UnboxedObjSlots::try_snapshot(heap, obj, shape, &[0, 1], true).expect("obj slots");
    assert_eq!(osnap.values, vec![10.0, 20.0]);
    osnap.values[0] = 123.0;
    osnap.commit(heap);
    assert!(matches!(heap.get(obj).slots[0], Slot::Data(Val::Number(n)) if n == 123.0));
}

#[test]
fn ssa_inliner_inlines_callee_and_unlocks_constant_folding() {
    use super::inline::{InlinePolicy, InlineStats, inline_at_site};

    // Callee: `fn add_double(x, y) { return x + y + y; }`
    let mut callee = IrFunc::new("add_double", 2, 0, false);
    let c0 = callee.new_block(None);
    callee.entry = c0;
    let px = callee.emit(c0, IrType::Float64, IrOp::Param(0));
    let py = callee.emit(c0, IrType::Float64, IrOp::Param(1));
    let t1 = callee.emit(c0, IrType::Float64, IrOp::FBin(FBinOp::Add, px, py));
    let t2 = callee.emit(c0, IrType::Float64, IrOp::FBin(FBinOp::Add, t1, py));
    callee.block_mut(c0).term = Terminator::Return { val: Some(t2), ty: IrType::Float64 };
    callee.rebuild_preds();

    // Caller: `fn main() { return add_double(10, 5) + 1; }`
    let mut caller = IrFunc::new("main", 0, 0, false);
    let b0 = caller.new_block(None);
    caller.entry = b0;
    let c10 = caller.emit(b0, IrType::Float64, IrOp::ConstF64(10.0f64.to_bits()));
    let c5 = caller.emit(b0, IrType::Float64, IrOp::ConstF64(5.0f64.to_bits()));
    let call_res = caller.emit(b0, IrType::Float64, IrOp::CallSelf { args: vec![c10, c5], deopt: 0 });
    let c1 = caller.emit(b0, IrType::Float64, IrOp::ConstF64(1.0f64.to_bits()));
    let final_v = caller.emit(b0, IrType::Float64, IrOp::FBin(FBinOp::Add, call_res, c1));
    caller.block_mut(b0).term = Terminator::Return { val: Some(final_v), ty: IrType::Float64 };
    caller.rebuild_preds();

    let mut stats = InlineStats::default();
    let cont = inline_at_site(&mut caller, b0, 2, &[c10, c5], &callee, &InlinePolicy::default(), &mut stats)
        .expect("inline succeeded");
    assert_eq!(stats.sites_inlined, 1);
    verify_ir(&caller).expect("valid SSA after inlining");

    let opt_stats = optimize(&mut caller);
    verify_ir(&caller).expect("valid SSA after post-inline opt");
    assert!(opt_stats.constants_folded >= 3, "inlining should unlock full constant folding: {opt_stats:?}");
    let _ = cont;
}

#[test]
fn range_analysis_eliminates_redundant_bounds_and_i32_guards() {
    use super::loop_opt::{eliminate_redundant_guards, find_unrollable_loops};

    let mut f = IrFunc::new("bce_test", 0, 0, true);
    let pre = f.new_block(None);
    let hdr = f.new_block(None);
    let body = f.new_block(None);
    let exit = f.new_block(None);
    f.entry = pre;

    let zero = f.emit(pre, IrType::Float64, IrOp::ConstF64(0.0f64.to_bits()));
    let len = f.emit(pre, IrType::Float64, IrOp::TaLength { binding: 0 });
    let one = f.emit(pre, IrType::Float64, IrOp::ConstF64(1.0f64.to_bits()));
    f.block_mut(pre).term = Terminator::Jump(hdr);

    let phi_i = f.new_vreg(IrType::Float64);
    f.block_mut(hdr).term = Terminator::BranchCmp {
        lhs: phi_i,
        rhs: len,
        cond: crate::jit::masm::Cond::Lt,
        then_bb: body,
        else_bb: exit,
    };

    // Inside `body`, `phi_i` is proven `>= 0` (induction variable from 0, step 1) and `< len`!
    f.emit_void(body, IrOp::GuardBounds { idx: phi_i, len, deopt: 0 });
    let mask = f.emit(body, IrType::Int32, IrOp::ConstI32(255));
    let i32_v = f.emit(body, IrType::Int32, IrOp::ToInt32(phi_i));
    let masked = f.emit(body, IrType::Int32, IrOp::I32Bin(super::ir::I32BinOp::And, i32_v, mask));
    f.emit_void(body, IrOp::GuardInt32Range { val: masked, deopt: 0 });
    let next_i = f.emit(body, IrType::Float64, IrOp::FBin(FBinOp::Add, phi_i, one));
    f.block_mut(body).term = Terminator::Jump(hdr);

    f.block_mut(hdr).phis.push(Phi {
        dst: phi_i,
        ty: IrType::Float64,
        inputs: vec![(pre, zero), (body, next_i)],
        local_slot: None,
    });
    f.block_mut(exit).term = Terminator::Return { val: Some(phi_i), ty: IrType::Float64 };
    f.rebuild_preds();
    verify_ir(&f).expect("valid before BCE");

    let stats = eliminate_redundant_guards(&mut f);
    assert_eq!(stats.bounds_checks_eliminated, 1, "expected GuardBounds eliminated");
    assert_eq!(stats.range_guards_eliminated, 1, "expected GuardInt32Range eliminated");
    verify_ir(&f).expect("valid after BCE");
    let _ = find_unrollable_loops(&mut f);
}
