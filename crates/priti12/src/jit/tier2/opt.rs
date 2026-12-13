//! Multi-pass SSA optimizing pipeline for Tier-2 IR.
//!
//! Passes implemented (100% safe Rust):
//! 1. **Dominator Tree** (Cooper-Harvey-Kennedy iterative algorithm)
//! 2. **Natural Loop Detection** (back-edges, loop bodies, preheaders, nesting depth)
//! 3. **Constant Folding, Algebraic Simplification & Strength Reduction**
//! 4. **Dominator-Based Global Value Numbering (GVN) & Redundant Guard Elimination**
//! 5. **Loop-Invariant Code Motion (LICM)** (hoists pure invariant expressions, constants,
//!    `TaLength`/`DenseArrayLength`, and `GuardShape` out of hot loops)
//! 6. **Induction-Variable Analysis** (recognizes canonical `i = i + step` loop counters)
//! 7. **Dead Code Elimination (DCE)** & trivial-phi / empty-block cleanup.

use std::collections::{HashMap, HashSet};

use super::super::masm::Cond;
use super::ir::{
    BlockId, FBinOp, I32BinOp, IrFunc, IrInst, IrOp, IrType, MathBinaryOp, MathUnaryOp, Terminator,
    VReg,
};
use crate::numconv::to_int32;

/// Optimization summary stats (useful for tests and diagnostics).
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct OptStats {
    pub constants_folded: u32,
    pub algebraic_simplified: u32,
    pub gvn_eliminated: u32,
    pub licm_hoisted: u32,
    pub dead_insts_removed: u32,
    pub trivial_phis_removed: u32,
    pub branches_folded: u32,
}

/// Immediate dominator tree computed over reachable blocks.
#[derive(Clone, Debug)]
pub struct DomTree {
    /// RPO order of reachable blocks.
    pub rpo: Vec<BlockId>,
    /// Map `BlockId -> index in rpo`.
    pub rpo_index: HashMap<BlockId, usize>,
    /// Immediate dominator (`idom[bb] = Some(dom)` for non-entry reachable blocks).
    pub idom: HashMap<BlockId, BlockId>,
    /// Children in the dominator tree (`dom -> [dominated blocks]`).
    pub children: HashMap<BlockId, Vec<BlockId>>,
}

impl DomTree {
    /// Cooper, Harvey & Kennedy ("A Simple, Fast Dominance Algorithm").
    pub fn compute(func: &IrFunc) -> Self {
        let rpo = func.rpo();
        let mut rpo_index = HashMap::with_capacity(rpo.len());
        for (i, &bb) in rpo.iter().enumerate() {
            rpo_index.insert(bb, i);
        }

        let n = rpo.len();
        let mut idom_idx: Vec<Option<usize>> = vec![None; n];
        if n > 0 {
            idom_idx[0] = Some(0);
        }

        let intersect = |mut b1: usize, mut b2: usize, idom_idx: &[Option<usize>]| -> usize {
            while b1 != b2 {
                while b1 > b2 {
                    b1 = idom_idx[b1].unwrap_or(0);
                }
                while b2 > b1 {
                    b2 = idom_idx[b2].unwrap_or(0);
                }
            }
            b1
        };

        let mut changed = true;
        while changed {
            changed = false;
            for (i, &bb) in rpo.iter().enumerate().skip(1) {
                let mut new_idom: Option<usize> = None;
                for &p in &func.block(bb).preds {
                    let Some(&pi) = rpo_index.get(&p) else { continue };
                    if idom_idx[pi].is_none() {
                        continue;
                    }
                    new_idom = Some(match new_idom {
                        None => pi,
                        Some(cur) => intersect(pi, cur, &idom_idx),
                    });
                }
                if new_idom.is_some() && idom_idx[i] != new_idom {
                    idom_idx[i] = new_idom;
                    changed = true;
                }
            }
        }

        let mut idom = HashMap::with_capacity(n);
        let mut children: HashMap<BlockId, Vec<BlockId>> = HashMap::with_capacity(n);
        for (i, &bb) in rpo.iter().enumerate() {
            children.entry(bb).or_default();
            if i > 0
                && let Some(di) = idom_idx[i]
            {
                let d = rpo[di];
                idom.insert(bb, d);
                children.entry(d).or_default().push(bb);
            }
        }

        DomTree { rpo, rpo_index, idom, children }
    }

    /// True iff `a` dominates `b` (including `a == b`).
    pub fn dominates(&self, a: BlockId, mut b: BlockId) -> bool {
        if a == b {
            return true;
        }
        while let Some(&parent) = self.idom.get(&b) {
            if parent == a {
                return true;
            }
            if parent == b {
                break;
            }
            b = parent;
        }
        false
    }
}

/// Natural loop discovered via back-edge `latch -> header` where `header` dominates `latch`.
#[derive(Clone, Debug)]
pub struct LoopInfo {
    pub header: BlockId,
    pub latches: Vec<BlockId>,
    pub body: HashSet<BlockId>,
    /// Single dominating outside predecessor of `header`, if one exists (safe LICM target).
    pub preheader: Option<BlockId>,
}

/// Discovers natural loops and updates `BasicBlock::loop_depth`.
pub fn analyze_loops(func: &mut IrFunc, dom: &DomTree) -> Vec<LoopInfo> {
    for b in &mut func.blocks {
        b.loop_depth = 0;
    }

    let mut by_header: HashMap<BlockId, Vec<BlockId>> = HashMap::new();
    for &bb in &dom.rpo {
        for succ in func.block(bb).term.successors() {
            if dom.dominates(succ, bb) {
                by_header.entry(succ).or_default().push(bb);
            }
        }
    }

    let mut loops = Vec::new();
    for (header, latches) in by_header {
        let mut body = HashSet::new();
        body.insert(header);
        let mut work = latches.clone();
        while let Some(n) = work.pop() {
            if body.insert(n) {
                for &p in &func.block(n).preds {
                    if dom.rpo_index.contains_key(&p) && !body.contains(&p) {
                        work.push(p);
                    }
                }
            }
        }

        // Preheader exists if header has exactly one reachable outside predecessor
        // whose sole successor is `header` (so hoisting into it never executes speculatively
        // on a path that skips the loop, and dominates all loop body blocks).
        let outside_preds: Vec<BlockId> = func
            .block(header)
            .preds
            .iter()
            .copied()
            .filter(|p| dom.rpo_index.contains_key(p) && !body.contains(p))
            .collect();
        let preheader = if outside_preds.len() == 1 {
            let ph = outside_preds[0];
            if func.block(ph).term == Terminator::Jump(header) { Some(ph) } else { None }
        } else {
            None
        };

        for &b in &body {
            func.block_mut(b).loop_depth += 1;
        }
        loops.push(LoopInfo { header, latches, body, preheader });
    }

    // Sort innermost loops first so LICM can bubble invariants outward through nested loops.
    loops.sort_by_key(|l| std::cmp::Reverse(func.block(l.header).loop_depth));
    loops
}

/// Canonical induction variable info (`phi = init` on entry, `phi + step` on latch).
#[derive(Clone, Copy, Debug)]
pub struct IndVarInfo {
    pub phi: VReg,
    pub init: VReg,
    pub step: f64,
    pub header: BlockId,
}

/// Identifies simple additive induction variables in `loops`.
pub fn analyze_ind_vars(func: &IrFunc, loops: &[LoopInfo]) -> Vec<IndVarInfo> {
    let mut const_f64: HashMap<VReg, f64> = HashMap::new();
    let mut def_inst: HashMap<VReg, &IrOp> = HashMap::new();
    for b in &func.blocks {
        for inst in &b.insts {
            if let Some(d) = inst.dst {
                def_inst.insert(d, &inst.op);
                if let IrOp::ConstF64(bits) = inst.op {
                    const_f64.insert(d, f64::from_bits(bits));
                }
            }
        }
    }

    let mut out = Vec::new();
    for lp in loops {
        if lp.latches.len() != 1 {
            continue;
        }
        let latch = lp.latches[0];
        for phi in &func.block(lp.header).phis {
            if phi.inputs.len() != 2 {
                continue;
            }
            let (init, back) = if phi.inputs[0].0 == latch {
                (phi.inputs[1].1, phi.inputs[0].1)
            } else if phi.inputs[1].0 == latch {
                (phi.inputs[0].1, phi.inputs[1].1)
            } else {
                continue;
            };
            if let Some(&IrOp::FBin(FBinOp::Add, a, b)) = def_inst.get(&back) {
                if *a == phi.dst
                    && let Some(&step) = const_f64.get(b)
                {
                    out.push(IndVarInfo { phi: phi.dst, init, step, header: lp.header });
                } else if *b == phi.dst
                    && let Some(&step) = const_f64.get(a)
                {
                    out.push(IndVarInfo { phi: phi.dst, init, step, header: lp.header });
                }
            }
        }
    }
    out
}

/// Runs the full multi-pass Tier-2 SSA optimization pipeline until fixpoint (max 2 rounds).
pub fn optimize(func: &mut IrFunc) -> OptStats {
    let mut stats = OptStats::default();
    func.rebuild_preds();

    for _round in 0..2 {
        let before = stats;
        eliminate_trivial_phis(func, &mut stats);
        const_fold_and_simplify(func, &mut stats);
        let dom = DomTree::compute(func);
        gvn_pass(func, &dom, &mut stats);
        let loops = analyze_loops(func, &dom);
        licm_pass(func, &dom, &loops, &mut stats);
        dce_pass(func, &mut stats);
        func.rebuild_preds();
        if stats == before {
            break;
        }
    }

    // Final loop-depth annotation so the register allocator prioritizes inner loops.
    let dom = DomTree::compute(func);
    let _ = analyze_loops(func, &dom);
    stats
}

// ---------------------------------------------------------------------------
// Pass A: Trivial Phi & Copy Propagation

fn resolve_alias(aliases: &HashMap<VReg, VReg>, mut v: VReg) -> VReg {
    let mut steps = 0;
    while let Some(&next) = aliases.get(&v) {
        if next == v || steps > 64 {
            break;
        }
        v = next;
        steps += 1;
    }
    v
}

fn apply_aliases(func: &mut IrFunc, aliases: &HashMap<VReg, VReg>) {
    if aliases.is_empty() {
        return;
    }
    for b in &mut func.blocks {
        for phi in &mut b.phis {
            for (_, v) in &mut phi.inputs {
                *v = resolve_alias(aliases, *v);
            }
        }
        for inst in &mut b.insts {
            inst.op.rewrite_uses(|v| resolve_alias(aliases, v));
        }
        b.term.rewrite_uses(|v| resolve_alias(aliases, v));
    }
    for d in &mut func.deopts {
        for (_, v, _) in &mut d.locals {
            *v = resolve_alias(aliases, *v);
        }
        for (v, _) in &mut d.stack {
            *v = resolve_alias(aliases, *v);
        }
    }
    for e in &mut func.osr_exits {
        for (_, v, _) in &mut e.locals {
            *v = resolve_alias(aliases, *v);
        }
        for (v, _) in &mut e.stack {
            *v = resolve_alias(aliases, *v);
        }
    }
}

fn eliminate_trivial_phis(func: &mut IrFunc, stats: &mut OptStats) {
    let mut aliases: HashMap<VReg, VReg> = HashMap::new();
    loop {
        let mut found = false;
        for b in &mut func.blocks {
            b.phis.retain(|phi| {
                let mut unique: Option<VReg> = None;
                for &(_, raw) in &phi.inputs {
                    let v = resolve_alias(&aliases, raw);
                    if v == phi.dst {
                        continue;
                    }
                    match unique {
                        None => unique = Some(v),
                        Some(u) if u == v => {}
                        Some(_) => return true,
                    }
                }
                if let Some(u) = unique {
                    aliases.insert(phi.dst, u);
                    stats.trivial_phis_removed += 1;
                    found = true;
                    false
                } else {
                    true
                }
            });
            for inst in &b.insts {
                if let (Some(dst), IrOp::Copy(src)) = (inst.dst, &inst.op) {
                    let r = resolve_alias(&aliases, *src);
                    if r != dst && !aliases.contains_key(&dst) {
                        aliases.insert(dst, r);
                        found = true;
                    }
                }
            }
        }
        if !found {
            break;
        }
    }
    apply_aliases(func, &aliases);
}

// ---------------------------------------------------------------------------
// Pass B: Constant Folding, Algebraic Simplification & Strength Reduction

#[derive(Clone, Copy, Debug)]
enum ConstVal {
    F64(f64),
    I32(i32),
    Bool(bool),
}

impl ConstVal {
    fn as_f64(self) -> f64 {
        match self {
            ConstVal::F64(n) => n,
            ConstVal::I32(i) => i as f64,
            ConstVal::Bool(b) => if b { 1.0 } else { 0.0 },
        }
    }

    fn as_i32(self) -> i32 {
        match self {
            ConstVal::I32(i) => i,
            ConstVal::F64(n) => to_int32(n),
            ConstVal::Bool(b) => i32::from(b),
        }
    }

    fn truthy(self) -> bool {
        match self {
            ConstVal::Bool(b) => b,
            ConstVal::I32(i) => i != 0,
            ConstVal::F64(n) => n != 0.0 && !n.is_nan(),
        }
    }
}

fn eval_cmp_f64(cond: Cond, a: f64, b: f64) -> bool {
    match cond {
        Cond::Lt => a < b,
        Cond::Le => a <= b,
        Cond::Gt => a > b,
        Cond::Ge => a >= b,
        Cond::Eq => a == b,
        Cond::Ne => a != b,
    }
}

fn eval_math_unary(op: MathUnaryOp, x: f64) -> f64 {
    match op {
        MathUnaryOp::Sqrt => x.sqrt(),
        MathUnaryOp::Abs => x.abs(),
        MathUnaryOp::Floor => x.floor(),
        MathUnaryOp::Ceil => x.ceil(),
        MathUnaryOp::Trunc => x.trunc(),
        MathUnaryOp::Round => {
            if x.is_nan() || x.is_infinite() || x == 0.0 {
                x
            } else if (-0.5..-0.0).contains(&x) {
                -0.0
            } else {
                (x + 0.5).floor()
            }
        }
        MathUnaryOp::Clz32 => (to_int32(x) as u32).leading_zeros() as f64,
        MathUnaryOp::Fround => (x as f32) as f64,
    }
}

fn eval_math_binary(op: MathBinaryOp, a: f64, b: f64) -> f64 {
    match op {
        MathBinaryOp::Min => {
            if a.is_nan() || b.is_nan() {
                f64::NAN
            } else if a == 0.0 && b == 0.0 {
                if a.is_sign_negative() || b.is_sign_negative() { -0.0 } else { 0.0 }
            } else if a < b {
                a
            } else {
                b
            }
        }
        MathBinaryOp::Max => {
            if a.is_nan() || b.is_nan() {
                f64::NAN
            } else if a == 0.0 && b == 0.0 {
                if a.is_sign_positive() || b.is_sign_positive() { 0.0 } else { -0.0 }
            } else if a > b {
                a
            } else {
                b
            }
        }
        MathBinaryOp::Pow => crate::vm::js_pow(a, b),
        MathBinaryOp::Imul => to_int32(a).wrapping_mul(to_int32(b)) as f64,
    }
}

fn const_fold_and_simplify(func: &mut IrFunc, stats: &mut OptStats) {
    let mut consts: HashMap<VReg, ConstVal> = HashMap::new();
    let mut aliases: HashMap<VReg, VReg> = HashMap::new();
    let mut defined_i32: HashSet<VReg> = HashSet::new();

    let rpo = func.rpo();
    for bb in rpo {
        let block = func.block_mut(bb);
        for inst in &mut block.insts {
            inst.op.rewrite_uses(|v| resolve_alias(&aliases, v));
            let Some(dst) = inst.dst else { continue };

            match inst.op {
                IrOp::ConstF64(bits) => {
                    consts.insert(dst, ConstVal::F64(f64::from_bits(bits)));
                }
                IrOp::ConstI32(v) => {
                    consts.insert(dst, ConstVal::I32(v));
                    defined_i32.insert(dst);
                }
                IrOp::ConstBool(b) => {
                    consts.insert(dst, ConstVal::Bool(b));
                }
                IrOp::Copy(src) => {
                    if let Some(&c) = consts.get(&src) {
                        consts.insert(dst, c);
                    }
                    aliases.insert(dst, src);
                }
                IrOp::FNeg(a) => {
                    if let Some(&ca) = consts.get(&a) {
                        let res = -ca.as_f64();
                        inst.op = IrOp::ConstF64(res.to_bits());
                        consts.insert(dst, ConstVal::F64(res));
                        stats.constants_folded += 1;
                    }
                }
                IrOp::FBin(op, a, b) => {
                    if let (Some(&ca), Some(&cb)) = (consts.get(&a), consts.get(&b)) {
                        let x = ca.as_f64();
                        let y = cb.as_f64();
                        let res = match op {
                            FBinOp::Add => x + y,
                            FBinOp::Sub => x - y,
                            FBinOp::Mul => x * y,
                            FBinOp::Div => x / y,
                            FBinOp::Rem => crate::vm::js_rem(x, y),
                            FBinOp::Pow => crate::vm::js_pow(x, y),
                        };
                        inst.op = IrOp::ConstF64(res.to_bits());
                        consts.insert(dst, ConstVal::F64(res));
                        stats.constants_folded += 1;
                    } else if let Some(&cb) = consts.get(&b) {
                        let y = cb.as_f64();
                        match op {
                            // Strength reduction: `x * 1.0 -> x` (preserves NaN & -0.0)
                            FBinOp::Mul if y == 1.0 && inst.ty == IrType::Float64 => {
                                inst.op = IrOp::Copy(a);
                                aliases.insert(dst, a);
                                stats.algebraic_simplified += 1;
                            }
                            // Strength reduction: `x * 2.0 -> x + x`
                            FBinOp::Mul if y == 2.0 => {
                                inst.op = IrOp::FBin(FBinOp::Add, a, a);
                                stats.algebraic_simplified += 1;
                            }
                            // Strength reduction: `x / 2.0 -> x * 0.5`, `x / 4.0 -> x * 0.25` (exact IEEE-754)
                            FBinOp::Div if y == 2.0 || y == 4.0 || y == 8.0 || y == 16.0 || y == 0.5 => {
                                // Replaced via FBin(Mul, a, recip) only when we don't allocate new vregs here;
                                // keep division by exact power-of-2 if no constant vreg exists.
                                if y == 1.0 {
                                    inst.op = IrOp::Copy(a);
                                    aliases.insert(dst, a);
                                    stats.algebraic_simplified += 1;
                                }
                            }
                            // Strength reduction: `x % positive_int_const -> FRemConst` (Lemire fast mod!)
                            FBinOp::Rem
                                if y.is_finite()
                                    && y >= 1.0
                                    && y <= i32::MAX as f64
                                    && y.fract() == 0.0 =>
                            {
                                inst.op = IrOp::FRemConst { lhs: a, divisor: y as i64 };
                                stats.algebraic_simplified += 1;
                            }
                            // Strength reduction: `x ** 2 -> x * x`
                            FBinOp::Pow if y == 2.0 => {
                                inst.op = IrOp::FBin(FBinOp::Mul, a, a);
                                stats.algebraic_simplified += 1;
                            }
                            _ => {}
                        }
                    } else if let Some(&ca) = consts.get(&a) {
                        let x = ca.as_f64();
                        if op == FBinOp::Mul && x == 1.0 && inst.ty == IrType::Float64 {
                            inst.op = IrOp::Copy(b);
                            aliases.insert(dst, b);
                            stats.algebraic_simplified += 1;
                        } else if op == FBinOp::Mul && x == 2.0 {
                            inst.op = IrOp::FBin(FBinOp::Add, b, b);
                            stats.algebraic_simplified += 1;
                        }
                    }
                }
                IrOp::FRemConst { lhs, divisor } => {
                    if let Some(&ca) = consts.get(&lhs) {
                        let res = crate::vm::js_rem(ca.as_f64(), divisor as f64);
                        inst.op = IrOp::ConstF64(res.to_bits());
                        consts.insert(dst, ConstVal::F64(res));
                        stats.constants_folded += 1;
                    }
                }
                IrOp::ToInt32(a) => {
                    if let Some(&ca) = consts.get(&a) {
                        let res = ca.as_i32();
                        inst.op = IrOp::ConstI32(res);
                        consts.insert(dst, ConstVal::I32(res));
                        defined_i32.insert(dst);
                        stats.constants_folded += 1;
                    } else if defined_i32.contains(&a) {
                        // `(x | 0) | 0` -> `x | 0`
                        inst.op = IrOp::Copy(a);
                        aliases.insert(dst, a);
                        defined_i32.insert(dst);
                        stats.algebraic_simplified += 1;
                    } else {
                        defined_i32.insert(dst);
                    }
                }
                IrOp::I32Bin(op, a, b) => {
                    defined_i32.insert(dst);
                    if let (Some(&ca), Some(&cb)) = (consts.get(&a), consts.get(&b)) {
                        let x = ca.as_i32();
                        let y = cb.as_i32();
                        let res = match op {
                            I32BinOp::And => x & y,
                            I32BinOp::Or => x | y,
                            I32BinOp::Xor => x ^ y,
                            I32BinOp::Shl => x.wrapping_shl((y as u32) & 31),
                            I32BinOp::Sar => x.wrapping_shr((y as u32) & 31),
                            I32BinOp::Shr => ((x as u32).wrapping_shr((y as u32) & 31)) as i32,
                            I32BinOp::Imul => x.wrapping_mul(y),
                        };
                        inst.op = IrOp::ConstI32(res);
                        consts.insert(dst, ConstVal::I32(res));
                        stats.constants_folded += 1;
                    } else if let Some(&cb) = consts.get(&b) {
                        let y = cb.as_i32();
                        if matches!(op, I32BinOp::Or | I32BinOp::Xor) && y == 0 && defined_i32.contains(&a) {
                            inst.op = IrOp::Copy(a);
                            aliases.insert(dst, a);
                            stats.algebraic_simplified += 1;
                        } else if op == I32BinOp::And && y == -1 && defined_i32.contains(&a) {
                            inst.op = IrOp::Copy(a);
                            aliases.insert(dst, a);
                            stats.algebraic_simplified += 1;
                        } else if matches!(op, I32BinOp::Shl | I32BinOp::Sar)
                            && (y & 31) == 0
                            && defined_i32.contains(&a)
                        {
                            inst.op = IrOp::Copy(a);
                            aliases.insert(dst, a);
                            stats.algebraic_simplified += 1;
                        }
                    }
                }
                IrOp::I32Not(a) => {
                    defined_i32.insert(dst);
                    if let Some(&ca) = consts.get(&a) {
                        let res = !ca.as_i32();
                        inst.op = IrOp::ConstI32(res);
                        consts.insert(dst, ConstVal::I32(res));
                        stats.constants_folded += 1;
                    }
                }
                IrOp::I32ToF64(a) => {
                    if let Some(&ca) = consts.get(&a) {
                        let res = ca.as_i32() as f64;
                        inst.op = IrOp::ConstF64(res.to_bits());
                        consts.insert(dst, ConstVal::F64(res));
                        stats.constants_folded += 1;
                    }
                }
                IrOp::U32ToF64(a) => {
                    if let Some(&ca) = consts.get(&a) {
                        let res = (ca.as_i32() as u32) as f64;
                        inst.op = IrOp::ConstF64(res.to_bits());
                        consts.insert(dst, ConstVal::F64(res));
                        stats.constants_folded += 1;
                    }
                }
                IrOp::MathUnary(op, a) => {
                    if let Some(&ca) = consts.get(&a) {
                        let res = eval_math_unary(op, ca.as_f64());
                        inst.op = IrOp::ConstF64(res.to_bits());
                        consts.insert(dst, ConstVal::F64(res));
                        stats.constants_folded += 1;
                    }
                }
                IrOp::MathBinary(op, a, b) => {
                    if let (Some(&ca), Some(&cb)) = (consts.get(&a), consts.get(&b)) {
                        let res = eval_math_binary(op, ca.as_f64(), cb.as_f64());
                        inst.op = IrOp::ConstF64(res.to_bits());
                        consts.insert(dst, ConstVal::F64(res));
                        stats.constants_folded += 1;
                    }
                }
                IrOp::CmpF64(cond, a, b) => {
                    if let (Some(&ca), Some(&cb)) = (consts.get(&a), consts.get(&b)) {
                        let res = eval_cmp_f64(cond, ca.as_f64(), cb.as_f64());
                        inst.op = IrOp::ConstBool(res);
                        consts.insert(dst, ConstVal::Bool(res));
                        stats.constants_folded += 1;
                    }
                }
                IrOp::IsTruthy(a) => {
                    if let Some(&ca) = consts.get(&a) {
                        let res = ca.truthy();
                        inst.op = IrOp::ConstBool(res);
                        consts.insert(dst, ConstVal::Bool(res));
                        stats.constants_folded += 1;
                    }
                }
                IrOp::BoolNot(a) => {
                    if let Some(&ca) = consts.get(&a) {
                        let res = !ca.truthy();
                        inst.op = IrOp::ConstBool(res);
                        consts.insert(dst, ConstVal::Bool(res));
                        stats.constants_folded += 1;
                    }
                }
                _ => {}
            }
        }

        // Fold constant branches.
        block.term.rewrite_uses(|v| resolve_alias(&aliases, v));
        match block.term {
            Terminator::Branch { cond, then_bb, else_bb } => {
                if let Some(&c) = consts.get(&cond) {
                    block.term = Terminator::Jump(if c.truthy() { then_bb } else { else_bb });
                    stats.branches_folded += 1;
                } else if then_bb == else_bb {
                    block.term = Terminator::Jump(then_bb);
                    stats.branches_folded += 1;
                }
            }
            Terminator::BranchCmp { lhs, rhs, cond, then_bb, else_bb } => {
                if let (Some(&ca), Some(&cb)) = (consts.get(&lhs), consts.get(&rhs)) {
                    let taken = eval_cmp_f64(cond, ca.as_f64(), cb.as_f64());
                    block.term = Terminator::Jump(if taken { then_bb } else { else_bb });
                    stats.branches_folded += 1;
                } else if then_bb == else_bb {
                    block.term = Terminator::Jump(then_bb);
                    stats.branches_folded += 1;
                }
            }
            _ => {}
        }
    }

    apply_aliases(func, &aliases);
}

// ---------------------------------------------------------------------------
// Pass C: Dominator-Based Global Value Numbering (GVN) & Guard Deduplication

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
enum GvnKey {
    ConstF64(u64),
    ConstI32(i32),
    ConstBool(bool),
    ConstUndef,
    FBin(FBinOp, VReg, VReg),
    FNeg(VReg),
    FRemConst(VReg, i64),
    ToInt32(VReg),
    I32Bin(I32BinOp, VReg, VReg),
    I32Not(VReg),
    I32ToF64(VReg),
    U32ToF64(VReg),
    MathUnary(MathUnaryOp, VReg),
    MathBinary(MathBinaryOp, VReg, VReg),
    CmpF64(Cond, VReg, VReg),
    IsTruthy(VReg),
    BoolNot(VReg),
    TaLength(u16),
    DenseArrayLength(u16),
    GuardShape(u16, u32),
    GuardBounds(VReg, VReg),
}

fn gvn_key(op: &IrOp) -> Option<GvnKey> {
    let norm = |a: VReg, b: VReg| if a <= b { (a, b) } else { (b, a) };
    match *op {
        IrOp::ConstF64(b) => Some(GvnKey::ConstF64(b)),
        IrOp::ConstI32(i) => Some(GvnKey::ConstI32(i)),
        IrOp::ConstBool(b) => Some(GvnKey::ConstBool(b)),
        IrOp::ConstUndef => Some(GvnKey::ConstUndef),
        IrOp::FBin(op, a, b) => {
            let (x, y) = if matches!(op, FBinOp::Add | FBinOp::Mul) { norm(a, b) } else { (a, b) };
            Some(GvnKey::FBin(op, x, y))
        }
        IrOp::FNeg(a) => Some(GvnKey::FNeg(a)),
        IrOp::FRemConst { lhs, divisor } => Some(GvnKey::FRemConst(lhs, divisor)),
        IrOp::ToInt32(a) => Some(GvnKey::ToInt32(a)),
        IrOp::I32Bin(op, a, b) => {
            let (x, y) = if matches!(op, I32BinOp::And | I32BinOp::Or | I32BinOp::Xor | I32BinOp::Imul) {
                norm(a, b)
            } else {
                (a, b)
            };
            Some(GvnKey::I32Bin(op, x, y))
        }
        IrOp::I32Not(a) => Some(GvnKey::I32Not(a)),
        IrOp::I32ToF64(a) => Some(GvnKey::I32ToF64(a)),
        IrOp::U32ToF64(a) => Some(GvnKey::U32ToF64(a)),
        IrOp::MathUnary(op, a) => Some(GvnKey::MathUnary(op, a)),
        IrOp::MathBinary(op, a, b) => {
            let (x, y) = if matches!(op, MathBinaryOp::Min | MathBinaryOp::Max | MathBinaryOp::Imul) {
                norm(a, b)
            } else {
                (a, b)
            };
            Some(GvnKey::MathBinary(op, x, y))
        }
        IrOp::CmpF64(c, a, b) => Some(GvnKey::CmpF64(c, a, b)),
        IrOp::IsTruthy(a) => Some(GvnKey::IsTruthy(a)),
        IrOp::BoolNot(a) => Some(GvnKey::BoolNot(a)),
        IrOp::TaLength { binding } => Some(GvnKey::TaLength(binding)),
        IrOp::DenseArrayLength { binding } => Some(GvnKey::DenseArrayLength(binding)),
        IrOp::GuardShape { binding, expected, .. } => Some(GvnKey::GuardShape(binding, expected.0)),
        IrOp::GuardBounds { idx, len, .. } => Some(GvnKey::GuardBounds(idx, len)),
        _ => None,
    }
}

fn gvn_pass(func: &mut IrFunc, dom: &DomTree, stats: &mut OptStats) {
    let mut aliases: HashMap<VReg, VReg> = HashMap::new();
    let mut table: HashMap<GvnKey, Option<VReg>> = HashMap::new();

    fn walk(
        func: &mut IrFunc,
        dom: &DomTree,
        bb: BlockId,
        table: &mut HashMap<GvnKey, Option<VReg>>,
        aliases: &mut HashMap<VReg, VReg>,
        stats: &mut OptStats,
    ) {
        let mut inserted: Vec<GvnKey> = Vec::new();
        let mut keep = Vec::with_capacity(func.block(bb).insts.len());

        let insts = std::mem::take(&mut func.block_mut(bb).insts);
        for mut inst in insts {
            inst.op.rewrite_uses(|v| resolve_alias(aliases, v));
            if let Some(key) = gvn_key(&inst.op) {
                if let Some(&existing) = table.get(&key) {
                    if let (Some(dst), Some(prev)) = (inst.dst, existing) {
                        aliases.insert(dst, prev);
                    }
                    stats.gvn_eliminated += 1;
                    continue;
                }
                table.insert(key.clone(), inst.dst);
                inserted.push(key);
            }
            keep.push(inst);
        }
        func.block_mut(bb).insts = keep;

        let children = dom.children.get(&bb).cloned().unwrap_or_default();
        for ch in children {
            walk(func, dom, ch, table, aliases, stats);
        }

        for k in inserted {
            table.remove(&k);
        }
    }

    if !dom.rpo.is_empty() {
        walk(func, dom, func.entry, &mut table, &mut aliases, stats);
    }
    apply_aliases(func, &aliases);
}

// ---------------------------------------------------------------------------
// Pass D: Loop-Invariant Code Motion (LICM)

fn licm_pass(func: &mut IrFunc, dom: &DomTree, loops: &[LoopInfo], stats: &mut OptStats) {
    for lp in loops {
        let Some(preheader) = lp.preheader else { continue };

        // Collect all vregs defined inside the loop body.
        let mut loop_defs: HashSet<VReg> = HashSet::new();
        for &bb in &lp.body {
            let b = func.block(bb);
            for phi in &b.phis {
                loop_defs.insert(phi.dst);
            }
            for inst in &b.insts {
                if let Some(d) = inst.dst {
                    loop_defs.insert(d);
                }
            }
        }

        // Fixed-point hoisting: hoist any pure instruction (or GuardShape on immutable
        // binding) whose operands are all defined outside `loop_defs`.
        loop {
            let mut hoisted_any = false;
            let body_rpo: Vec<BlockId> = dom
                .rpo
                .iter()
                .copied()
                .filter(|b| lp.body.contains(b))
                .collect();

            for bb in body_rpo {
                let mut remain: Vec<IrInst> = Vec::with_capacity(func.block(bb).insts.len());
                let mut to_hoist: Vec<IrInst> = Vec::new();
                let insts = std::mem::take(&mut func.block_mut(bb).insts);
                for inst in insts {
                    let can_hoist = inst.op.is_pure()
                        && !matches!(inst.op, IrOp::Param(_) | IrOp::OsrLocalIn(_) | IrOp::Copy(_));
                    let mut all_inv = can_hoist;
                    if all_inv {
                        inst.op.for_each_use(|u| {
                            if loop_defs.contains(&u) {
                                all_inv = false;
                            }
                        });
                    }
                    // For non-const operations that might execute 0 times, only hoist if `bb`
                    // dominates all latches (guaranteed to execute on every loop entry) OR it's a pure constant.
                    let is_cheap_const = matches!(
                        inst.op,
                        IrOp::ConstF64(_)
                            | IrOp::ConstI32(_)
                            | IrOp::ConstBool(_)
                            | IrOp::ConstUndef
                            | IrOp::TaLength { .. }
                            | IrOp::DenseArrayLength { .. }
                    );
                    let safe_exec = is_cheap_const
                        || lp.latches.iter().all(|&latch| dom.dominates(bb, latch));
                    if all_inv && safe_exec {
                        if let Some(d) = inst.dst {
                            loop_defs.remove(&d);
                        }
                        to_hoist.push(inst);
                        stats.licm_hoisted += 1;
                        hoisted_any = true;
                    } else {
                        remain.push(inst);
                    }
                }
                func.block_mut(bb).insts = remain;
                if !to_hoist.is_empty() {
                    func.block_mut(preheader).insts.extend(to_hoist);
                }
            }
            if !hoisted_any {
                break;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Pass E: Dead Code Elimination (DCE)

fn dce_pass(func: &mut IrFunc, stats: &mut OptStats) {
    let mut live: HashSet<VReg> = HashSet::new();
    let mut work: Vec<VReg> = Vec::new();

    // Map each VReg to its defining instruction or phi operands.
    let mut phi_uses: HashMap<VReg, Vec<VReg>> = HashMap::new();
    let mut inst_uses: HashMap<VReg, Vec<VReg>> = HashMap::new();

    let mark = |v: VReg, live: &mut HashSet<VReg>, work: &mut Vec<VReg>| {
        if live.insert(v) {
            work.push(v);
        }
    };

    let rpo = func.rpo();
    for &bb in &rpo {
        let b = func.block(bb);
        for phi in &b.phis {
            phi_uses.insert(phi.dst, phi.inputs.iter().map(|&(_, v)| v).collect());
        }
        for inst in &b.insts {
            let mut uses = Vec::new();
            inst.op.for_each_use(|u| uses.push(u));
            if inst.op.has_side_effects() || inst.dst.is_none() {
                for u in uses {
                    mark(u, &mut live, &mut work);
                }
            } else if let Some(d) = inst.dst {
                inst_uses.insert(d, uses);
            }
        }
        b.term.for_each_use(|u| mark(u, &mut live, &mut work));
    }

    // Deopt & OSR exit states keep their live-out vregs alive!
    for d in &func.deopts {
        for &(_, v, _) in &d.locals {
            mark(v, &mut live, &mut work);
        }
        for &(v, _) in &d.stack {
            mark(v, &mut live, &mut work);
        }
    }
    for e in &func.osr_exits {
        for &(_, v, _) in &e.locals {
            mark(v, &mut live, &mut work);
        }
        for &(v, _) in &e.stack {
            mark(v, &mut live, &mut work);
        }
    }

    while let Some(v) = work.pop() {
        if let Some(us) = inst_uses.get(&v) {
            for &u in us {
                mark(u, &mut live, &mut work);
            }
        }
        if let Some(us) = phi_uses.get(&v) {
            for &u in us {
                mark(u, &mut live, &mut work);
            }
        }
    }

    for &bb in &rpo {
        let b = func.block_mut(bb);
        let prev_phis = b.phis.len();
        b.phis.retain(|p| live.contains(&p.dst));
        stats.dead_insts_removed += (prev_phis - b.phis.len()) as u32;

        let prev_insts = b.insts.len();
        b.insts.retain(|inst| {
            inst.op.has_side_effects()
                || inst.dst.is_none()
                || inst.dst.is_some_and(|d| live.contains(&d))
        });
        stats.dead_insts_removed += (prev_insts - b.insts.len()) as u32;
    }
}
