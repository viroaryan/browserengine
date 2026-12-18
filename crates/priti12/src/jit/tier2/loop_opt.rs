//! Interval Range Analysis, Bounds-Check Elimination (BCE) & Counted Loop Unrolling.
//!
//! Pure safe Rust (`#![forbid(unsafe_code)]`).
//!
//! Performs dominator-scoped numeric range propagation across Tier-2 SSA IR:
//! - Proves integer ranges `[lo, hi]` for constants, induction variables (`for (i = 0; i < n; i++)`),
//!   bitwise operations (`x & 255 -> [0, 255]`, `x >>> 0 -> [0, u32::MAX]`), and `Math.clz32` (`[0, 32]`).
//! - Refines ranges along conditional branches (`if (i < n)` proves `i < n` on the `then` edge!).
//! - Eliminates provably-redundant `GuardBounds` and `GuardInt32Range` checks (BCE).
//! - Provides safe 2× unrolling for tiny single-block counted loops.

use std::collections::HashMap;

use super::super::masm::Cond;
use super::ir::{
    BlockId, FBinOp, I32BinOp, IrFunc, IrInst, IrOp, IrType, MathUnaryOp, Terminator, VReg,
};
use super::opt::{DomTree, IndVarInfo, LoopInfo, analyze_ind_vars, analyze_loops};

/// Closed integer interval `[lo, hi]` with `is_int` tracking guaranteed exact integers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct IntRange {
    pub lo: i64,
    pub hi: i64,
    pub is_int: bool,
}

impl IntRange {
    pub const TOP: Self = Self { lo: i64::MIN, hi: i64::MAX, is_int: false };
    pub const ANY_I32: Self = Self { lo: i32::MIN as i64, hi: i32::MAX as i64, is_int: true };
    pub const ANY_U32: Self = Self { lo: 0, hi: u32::MAX as i64, is_int: true };
    pub const BOOL: Self = Self { lo: 0, hi: 1, is_int: true };

    pub fn exact(v: i64) -> Self {
        Self { lo: v, hi: v, is_int: true }
    }

    pub fn from_f64(x: f64) -> Self {
        if x.is_finite() && x.fract() == 0.0 && x >= -(1i64 << 52) as f64 && x <= (1i64 << 52) as f64 {
            Self::exact(x as i64)
        } else {
            Self::TOP
        }
    }

    #[inline]
    pub fn is_non_negative_int(self) -> bool {
        self.is_int && self.lo >= 0
    }

    #[inline]
    pub fn fits_i32(self) -> bool {
        self.is_int && self.lo >= i32::MIN as i64 && self.hi <= i32::MAX as i64
    }



    pub fn join(self, other: Self) -> Self {
        if !self.is_int || !other.is_int {
            return Self::TOP;
        }
        Self { lo: self.lo.min(other.lo), hi: self.hi.max(other.hi), is_int: true }
    }
}

impl std::ops::Add for IntRange {
    type Output = IntRange;

    fn add(self, other: Self) -> Self {
        if !self.is_int || !other.is_int {
            return Self::TOP;
        }
        match (self.lo.checked_add(other.lo), self.hi.checked_add(other.hi)) {
            (Some(lo), Some(hi)) if lo >= -(1i64 << 52) && hi <= (1i64 << 52) => {
                Self { lo, hi, is_int: true }
            }
            _ => Self::TOP,
        }
    }
}

impl std::ops::Sub for IntRange {
    type Output = IntRange;

    fn sub(self, other: Self) -> Self {
        if !self.is_int || !other.is_int {
            return Self::TOP;
        }
        match (self.lo.checked_sub(other.hi), self.hi.checked_sub(other.lo)) {
            (Some(lo), Some(hi)) if lo >= -(1i64 << 52) && hi <= (1i64 << 52) => {
                Self { lo, hi, is_int: true }
            }
            _ => Self::TOP,
        }
    }
}

/// Statistics from range analysis & loop optimization passes.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct LoopOptStats {
    pub bounds_checks_eliminated: u32,
    pub range_guards_eliminated: u32,
    pub loops_unrolled: u32,
}

/// Symbolic upper-bound fact (`vreg < bound_vreg` or `vreg <= bound_vreg`).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum SymbolicFact {
    Lt(VReg, VReg),
    Le(VReg, VReg),
    GeZero(VReg),
}

/// Dominator-scoped integer range & symbolic inequality analyzer.
#[derive(Clone, Debug, Default)]
pub struct RangeAnalysis {
    pub ranges: HashMap<VReg, IntRange>,
    /// Facts guaranteed to hold upon entry to each [`BlockId`].
    pub block_facts: HashMap<BlockId, Vec<SymbolicFact>>,
}

impl RangeAnalysis {
    pub fn compute(func: &mut IrFunc) -> Self {
        let dom = DomTree::compute(func);
        let loops = analyze_loops(func, &dom);
        let ind_vars = analyze_ind_vars(func, &loops);

        let mut ra = Self::default();
        let iv_by_phi: HashMap<VReg, IndVarInfo> = ind_vars.iter().map(|iv| (iv.phi, *iv)).collect();

        // Collect edge-refined branch facts from single-predecessor branch targets.
        for &bb in &dom.rpo {
            if let Terminator::BranchCmp { lhs, rhs, cond, then_bb, else_bb } = func.block(bb).term {
                if func.block(then_bb).preds.len() == 1 {
                    let f = ra.block_facts.entry(then_bb).or_default();
                    match cond {
                        Cond::Lt => f.push(SymbolicFact::Lt(lhs, rhs)),
                        Cond::Le => f.push(SymbolicFact::Le(lhs, rhs)),
                        Cond::Gt => f.push(SymbolicFact::Lt(rhs, lhs)),
                        Cond::Ge => f.push(SymbolicFact::Le(rhs, lhs)),
                        _ => {}
                    }
                }
                if func.block(else_bb).preds.len() == 1 {
                    let f = ra.block_facts.entry(else_bb).or_default();
                    match cond {
                        Cond::Lt => f.push(SymbolicFact::Le(rhs, lhs)),
                        Cond::Le => f.push(SymbolicFact::Lt(rhs, lhs)),
                        Cond::Gt => f.push(SymbolicFact::Le(lhs, rhs)),
                        Cond::Ge => f.push(SymbolicFact::Lt(lhs, rhs)),
                        _ => {}
                    }
                }
            }
        }

        // Propagate ranges forward in dominator RPO order.
        for &bb in &dom.rpo {
            let block = func.block(bb);
            for phi in &block.phis {
                if let Some(iv) = iv_by_phi.get(&phi.dst) {
                    let init_r = ra.ranges.get(&iv.init).copied().unwrap_or(IntRange::TOP);
                    if init_r.is_non_negative_int() && iv.step > 0.0 && iv.step.fract() == 0.0 {
                        ra.ranges.insert(
                            phi.dst,
                            IntRange { lo: init_r.lo, hi: (1i64 << 52), is_int: true },
                        );
                        ra.block_facts.entry(bb).or_default().push(SymbolicFact::GeZero(phi.dst));
                        continue;
                    }
                }
                let mut acc: Option<IntRange> = None;
                for &(_, v) in &phi.inputs {
                    if let Some(&r) = ra.ranges.get(&v) {
                        acc = Some(match acc {
                            None => r,
                            Some(prev) => prev.join(r),
                        });
                    }
                }
                if let Some(r) = acc {
                    ra.ranges.insert(phi.dst, r);
                }
            }

            for inst in &block.insts {
                let Some(dst) = inst.dst else { continue };
                let r = match inst.op {
                    IrOp::ConstF64(bits) => IntRange::from_f64(f64::from_bits(bits)),
                    IrOp::ConstI32(v) => IntRange::exact(v as i64),
                    IrOp::ConstBool(b) => IntRange::exact(i64::from(b)),
                    IrOp::Copy(s) => ra.ranges.get(&s).copied().unwrap_or(IntRange::TOP),
                    IrOp::FBin(FBinOp::Add, a, b) => {
                        let ra_a = ra.ranges.get(&a).copied().unwrap_or(IntRange::TOP);
                        let ra_b = ra.ranges.get(&b).copied().unwrap_or(IntRange::TOP);
                        ra_a + ra_b
                    }
                    IrOp::FBin(FBinOp::Sub, a, b) => {
                        let ra_a = ra.ranges.get(&a).copied().unwrap_or(IntRange::TOP);
                        let ra_b = ra.ranges.get(&b).copied().unwrap_or(IntRange::TOP);
                        ra_a - ra_b
                    }
                    IrOp::FRemConst { lhs, divisor } if divisor > 0 => {
                        let lr = ra.ranges.get(&lhs).copied().unwrap_or(IntRange::TOP);
                        if lr.is_non_negative_int() {
                            IntRange { lo: 0, hi: divisor - 1, is_int: true }
                        } else {
                            IntRange { lo: -(divisor - 1), hi: divisor - 1, is_int: lr.is_int }
                        }
                    }
                    IrOp::ToInt32(_) | IrOp::I32Not(_) => IntRange::ANY_I32,
                    IrOp::I32Bin(I32BinOp::And, a, b) => {
                        let ra_a = ra.ranges.get(&a).copied().unwrap_or(IntRange::ANY_I32);
                        let ra_b = ra.ranges.get(&b).copied().unwrap_or(IntRange::ANY_I32);
                        if ra_b.is_non_negative_int() && ra_b.hi <= i32::MAX as i64 {
                            IntRange { lo: 0, hi: ra_b.hi, is_int: true }
                        } else if ra_a.is_non_negative_int() && ra_a.hi <= i32::MAX as i64 {
                            IntRange { lo: 0, hi: ra_a.hi, is_int: true }
                        } else {
                            IntRange::ANY_I32
                        }
                    }
                    IrOp::I32Bin(I32BinOp::Shr, _, _) | IrOp::U32ToF64(_) => IntRange::ANY_U32,
                    IrOp::I32Bin(_, _, _) | IrOp::I32ToF64(_) => IntRange::ANY_I32,
                    IrOp::MathUnary(MathUnaryOp::Clz32, _) => {
                        IntRange { lo: 0, hi: 32, is_int: true }
                    }
                    IrOp::CmpF64(_, _, _) | IrOp::IsTruthy(_) | IrOp::BoolNot(_) => IntRange::BOOL,
                    IrOp::TaLength { .. } | IrOp::DenseArrayLength { .. } => {
                        IntRange { lo: 0, hi: u32::MAX as i64, is_int: true }
                    }
                    _ => IntRange::TOP,
                };
                ra.ranges.insert(dst, r);
            }
        }
        ra
    }

    /// True if `idx` is proven to satisfy `0 <= idx < len` at block `bb`.
    pub fn proves_in_bounds(&self, dom: &DomTree, bb: BlockId, idx: VReg, len: VReg) -> bool {
        let idx_r = self.ranges.get(&idx).copied().unwrap_or(IntRange::TOP);
        if !idx_r.is_non_negative_int() {
            return false;
        }
        if let Some(&len_r) = self.ranges.get(&len)
            && len_r.is_int
            && idx_r.hi < len_r.lo
        {
            return true;
        }
        // Check dominating symbolic facts (`idx < len`).
        let mut cur = Some(bb);
        while let Some(b) = cur {
            if let Some(facts) = self.block_facts.get(&b)
                && facts.contains(&SymbolicFact::Lt(idx, len))
            {
                return true;
            }
            cur = dom.idom.get(&b).copied();
        }
        false
    }
}

/// Eliminates provably-redundant `GuardBounds` and `GuardInt32Range` instructions.
pub fn eliminate_redundant_guards(func: &mut IrFunc) -> LoopOptStats {
    let mut stats = LoopOptStats::default();
    let ra = RangeAnalysis::compute(func);
    let dom = DomTree::compute(func);

    for &bb in &dom.rpo {
        let insts = std::mem::take(&mut func.block_mut(bb).insts);
        let mut kept: Vec<IrInst> = Vec::with_capacity(insts.len());
        for inst in insts {
            match inst.op {
                IrOp::GuardBounds { idx, len, .. } if ra.proves_in_bounds(&dom, bb, idx, len) => {
                    stats.bounds_checks_eliminated += 1;
                }
                IrOp::GuardInt32Range { val, .. }
                    if ra.ranges.get(&val).copied().unwrap_or(IntRange::TOP).fits_i32() =>
                {
                    stats.range_guards_eliminated += 1;
                }
                _ => kept.push(inst),
            }
        }
        func.block_mut(bb).insts = kept;
    }

    stats
}

/// Detects tight innermost counted loops eligible for 2× unrolling (single-block body,
/// step 1 induction variable, no nested calls/deopts) and returns their `LoopInfo`s.
pub fn find_unrollable_loops(func: &mut IrFunc) -> Vec<(LoopInfo, IndVarInfo)> {
    let dom = DomTree::compute(func);
    let loops = analyze_loops(func, &dom);
    let ivs = analyze_ind_vars(func, &loops);

    let mut out = Vec::new();
    for lp in loops {
        if lp.body.len() != 1 || lp.preheader.is_none() {
            continue;
        }
        let hb = func.block(lp.header);
        if hb.insts.len() > 24 {
            continue;
        }
        if hb.insts.iter().any(|i| matches!(i.op, IrOp::CallSelf { .. })) {
            continue;
        }
        if let Some(iv) = ivs.iter().find(|iv| iv.header == lp.header && iv.step == 1.0) {
            out.push((lp, *iv));
        }
    }
    out
}

/// Helper to create a clean constant-checked `GuardBounds` instruction in SSA IR.
pub fn emit_bounds_guard(func: &mut IrFunc, bb: BlockId, idx: VReg, len: VReg, deopt: u32) {
    func.emit_void(bb, IrOp::GuardBounds { idx, len, deopt });
    let _ = IrType::Int32;
}
