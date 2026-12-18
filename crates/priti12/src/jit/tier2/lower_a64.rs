//! Register-allocated ARM64 (AAPCS64, Android + Linux) native code generator for Tier-2 IR.
//!
//! Pure safe Rust (`#![forbid(unsafe_code)]`) emitting raw little-endian ARM64 machine words.
//!
//! Register assignment:
//! - `x19`      : Tier-2 frame pointer (`*mut f64`, callee-saved)
//! - `x20`      : Back-edge loop budget counter (`u64`, callee-saved)
//! - `d0..d2`   : Scratch FP registers (also AAPCS64 arg/return FP registers)
//! - `d3`       : Parallel-move cycle breaker (`SCRATCH`)
//! - `d8..d15`  : Allocated hot FP registers `FReg(0)..FReg(7)` (ALL callee-saved in AAPCS64!)
//! - `x9..x12`  : Scratch GPR registers.

use std::collections::HashMap;

use super::super::helpers;
use super::super::masm::{Cond, TaKind};
use super::ir::{
    BlockId, FBinOp, I32BinOp, IrFunc, IrInst, IrOp, IrType, MathBinaryOp, MathUnaryOp, Terminator,
};
use super::lower_x64::{
    T2_BUDGET, T2_DEPTH, T2_OSR_BUDGET, T2_OSR_DEOPT, T2_OSR_EXIT, T2_REG_SAVE, T2_RET,
    T2_SCRATCH, T2_STATUS_BOOL, T2_STATUS_BUDGET, T2_STATUS_DEOPT, T2_STATUS_NUM, T2_STATUS_UNDEF,
    T2Layout,
};
use super::regalloc::{FReg, Loc, MoveOp, NUM_FP_REGS, RegAllocResult};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Lbl(u32);

const EQ: u32 = 0;
const NE: u32 = 1;
const CS: u32 = 2;
const MI: u32 = 4;
const VS: u32 = 6;
const HI: u32 = 8;
const LS: u32 = 9;
const GE: u32 = 10;
const LT: u32 = 11;
const GT: u32 = 12;
const LE: u32 = 13;

const X0: u32 = 0;
const X9: u32 = 9;
const X10: u32 = 10;
const X19: u32 = 19;
const X20: u32 = 20;

const D0: u32 = 0;
const D1: u32 = 1;
const D2: u32 = 2;
const D3: u32 = 3;

#[inline]
fn freg_to_d(r: FReg) -> u32 {
    debug_assert!(r.0 < NUM_FP_REGS);
    8 + r.0 as u32 // d8 .. d15 (callee-saved!)
}

#[inline]
fn imm12(slot: u32) -> u32 {
    assert!(slot < 4096, "Tier-2 ARM64 frame slot out of range");
    slot
}

struct A64Asm {
    code: Vec<u32>,
    labels: Vec<Option<usize>>,
    /// `(word_index, label, is_cond_or_bl)`: `0 = b`, `1 = b.cond`, `2 = bl`.
    fixups: Vec<(usize, Lbl, u8)>,
}

impl A64Asm {
    fn new() -> Self {
        Self { code: Vec::with_capacity(512), labels: Vec::new(), fixups: Vec::new() }
    }

    fn new_label(&mut self) -> Lbl {
        self.labels.push(None);
        Lbl(self.labels.len() as u32 - 1)
    }

    fn bind(&mut self, l: Lbl) {
        debug_assert!(self.labels[l.0 as usize].is_none(), "label bound twice");
        self.labels[l.0 as usize] = Some(self.code.len());
    }

    #[inline]
    fn i(&mut self, w: u32) {
        self.code.push(w);
    }

    fn mov_imm(&mut self, d: u32, v: u64) {
        let mut first = true;
        for hw in 0..4u32 {
            let part = ((v >> (16 * hw)) & 0xffff) as u32;
            if part == 0 && !(first && hw == 3) {
                continue;
            }
            let base = if first { 0xD280_0000 } else { 0xF280_0000 };
            self.i(base | (hw << 21) | (part << 5) | d);
            first = false;
        }
    }

    fn fmov_rr(&mut self, d: u32, s: u32) {
        if d != s {
            self.i(0x1E60_4000 | (s << 5) | d);
        }
    }

    fn ldr_d(&mut self, d: u32, slot: u32) {
        self.i(0xFD40_0000 | (imm12(slot) << 10) | (X19 << 5) | d);
    }

    fn str_d(&mut self, slot: u32, s: u32) {
        self.i(0xFD00_0000 | (imm12(slot) << 10) | (X19 << 5) | s);
    }

    fn fmov_imm(&mut self, d: u32, bits: u64) {
        self.mov_imm(X9, bits);
        self.i(0x9E67_0000 | (X9 << 5) | d);
    }

    fn fadd(&mut self, d: u32, a: u32, b: u32) {
        self.i(0x1E60_2800 | (b << 16) | (a << 5) | d);
    }
    fn fsub(&mut self, d: u32, a: u32, b: u32) {
        self.i(0x1E60_3800 | (b << 16) | (a << 5) | d);
    }
    fn fmul(&mut self, d: u32, a: u32, b: u32) {
        self.i(0x1E60_0800 | (b << 16) | (a << 5) | d);
    }
    fn fdiv(&mut self, d: u32, a: u32, b: u32) {
        self.i(0x1E60_1800 | (b << 16) | (a << 5) | d);
    }
    fn fneg(&mut self, d: u32, s: u32) {
        self.i(0x1E61_4000 | (s << 5) | d);
    }
    fn fsqrt(&mut self, d: u32, s: u32) {
        self.i(0x1E61_C000 | (s << 5) | d);
    }
    fn fabs(&mut self, d: u32, s: u32) {
        self.i(0x1E60_C000 | (s << 5) | d);
    }
    fn frintm(&mut self, d: u32, s: u32) {
        self.i(0x1E65_4000 | (s << 5) | d); // floor
    }
    fn frintp(&mut self, d: u32, s: u32) {
        self.i(0x1E64_C000 | (s << 5) | d); // ceil
    }
    fn frintz(&mut self, d: u32, s: u32) {
        self.i(0x1E65_C000 | (s << 5) | d); // trunc
    }
    fn fcmp(&mut self, a: u32, b: u32) {
        self.i(0x1E60_2000 | (b << 16) | (a << 5));
    }

    fn b(&mut self, l: Lbl) {
        self.fixups.push((self.code.len(), l, 0));
        self.i(0x1400_0000);
    }

    fn bcond(&mut self, cond: u32, l: Lbl) {
        self.fixups.push((self.code.len(), l, 1));
        self.i(0x5400_0000 | cond);
    }

    fn bl(&mut self, l: Lbl) {
        self.fixups.push((self.code.len(), l, 2));
        self.i(0x9400_0000);
    }

    fn prologue(&mut self) {
        // Allocate 96-byte stack frame: x29/x30, x19/x20, d8..d15 (all callee-saved!).
        self.i(0xA9BA_7BFD); // stp x29, x30, [sp, #-96]!
        self.i(0x9100_03FD); // mov x29, sp
        self.i(0xA901_53F3); // stp x19, x20, [sp, #16]
        self.i(0x6D02_27E8); // stp d8, d9, [sp, #32]
        self.i(0x6D03_2FEA); // stp d10, d11, [sp, #48]
        self.i(0x6D04_37EC); // stp d12, d13, [sp, #64]
        self.i(0x6D05_3FEE); // stp d14, d15, [sp, #80]
        self.i(0xAA00_03F3); // mov x19, x0
        self.i(0xF940_0000 | (imm12(T2_BUDGET) << 10) | (X19 << 5) | X20); // ldr x20, [x19, #budget]
    }

    fn epilogue_imm(&mut self, status: u32) {
        self.mov_imm(X0, status as u64);
        self.epilogue_reg();
    }

    fn epilogue_reg(&mut self) {
        self.i(0x6D45_3FEE); // ldp d14, d15, [sp, #80]
        self.i(0x6D44_37EC); // ldp d12, d13, [sp, #64]
        self.i(0x6D43_2FEA); // ldp d10, d11, [sp, #48]
        self.i(0x6D42_27E8); // ldp d8, d9, [sp, #32]
        self.i(0xA941_53F3); // ldp x19, x20, [sp, #16]
        self.i(0xA8C6_7BFD); // ldp x29, x30, [sp], #96
        self.i(0xD65F_03C0); // ret
    }

    fn save_live_regs(&mut self, mask: u8) {
        for r in 0..NUM_FP_REGS {
            if (mask & (1 << r)) != 0 {
                self.str_d(T2_REG_SAVE + r as u32, freg_to_d(FReg(r)));
            }
        }
    }

    fn restore_live_regs(&mut self, mask: u8) {
        for r in 0..NUM_FP_REGS {
            if (mask & (1 << r)) != 0 {
                self.ldr_d(freg_to_d(FReg(r)), T2_REG_SAVE + r as u32);
            }
        }
    }

    fn call_helper(&mut self, addr: usize) {
        // d8..d15 are callee-saved on ARM64, so no register spill is needed around C calls!
        self.mov_imm(X9, addr as u64);
        self.i(0xD63F_0000 | (X9 << 5)); // blr x9
    }

    /// `w0 = ToInt32(d0)` inline with fallback.
    fn emit_to_int32_d0(&mut self) {
        let slow = self.new_label();
        let done = self.new_label();
        self.i(0x1E78_0000); // fcvtzs w0, d0
        self.i(0x1E62_0001); // scvtf d1, w0
        self.fcmp(D0, D1);
        self.bcond(NE, slow);
        self.b(done);
        self.bind(slow);
        self.call_helper(helpers::to_int32_addr());
        self.bind(done);
    }

    fn frem_pos_int_d0(&mut self, divisor: i64) {
        let slow = self.new_label();
        let done = self.new_label();
        // Reject negative values AND -0.0 via IEEE-754 sign bit check.
        self.i(0x9E66_0009); // fmov x9, d0
        self.i(0xF100_013F); // cmp x9, #0
        self.bcond(LT, slow);
        self.i(0x9E78_0009); // fcvtzs x9, d0
        self.i(0xF100_013F); // cmp x9, #0
        self.bcond(LT, slow);
        self.i(0x9E62_0121); // scvtf d1, x9
        self.fcmp(D0, D1);
        self.bcond(NE, slow);

        let d = divisor as u64;
        if d.is_power_of_two() {
            self.mov_imm(X10, d - 1);
            self.i(0x8A0A_0129); // and x9, x9, x10
        } else {
            let q_lo = (1u128 << 64) / (d as u128);
            let r_lo = (1u128 << 64) % (d as u128);
            let magic = (q_lo + u128::from(r_lo != 0)) as u64;
            self.mov_imm(X10, magic);
            self.i(0x9BCA_7D2B); // umulh x11, x9, x10
            self.mov_imm(X10, d);
            self.i(0x9B0A_A569); // msub x9, x11, x10, x9
        }
        self.i(0x9E62_0120); // scvtf d0, x9
        self.b(done);

        self.bind(slow);
        self.fmov_imm(D1, (divisor as f64).to_bits());
        self.call_helper(helpers::rem_addr());
        self.bind(done);
    }

    fn br_cmp(&mut self, a: u32, b: u32, cond: Cond, when: bool, l: Lbl) {
        self.fcmp(a, b);
        let c = match (cond, when) {
            (Cond::Lt, true) => MI,
            (Cond::Le, true) => LS,
            (Cond::Gt, true) => GT,
            (Cond::Ge, true) => GE,
            (Cond::Eq, true) => EQ,
            (Cond::Ne, true) => NE,
            (Cond::Lt, false) => CS,
            (Cond::Le, false) => HI,
            (Cond::Gt, false) => LE,
            (Cond::Ge, false) => LT,
            (Cond::Eq, false) => NE,
            (Cond::Ne, false) => EQ,
        };
        self.bcond(c, l);
    }

    fn br_truthy(&mut self, d: u32, truthy: bool, l: Lbl) {
        self.i(0x1E60_2008 | (d << 5)); // fcmp d, #0.0
        if truthy {
            let skip = self.new_label();
            self.bcond(VS, skip);
            self.bcond(NE, l);
            self.bind(skip);
        } else {
            self.bcond(VS, l);
            self.bcond(EQ, l);
        }
    }

    fn ta_load(&mut self, kind: TaKind, ptr_slot: u32, len_slot: u32, bail: Lbl) {
        self.i(0x9E78_0009); // fcvtzs x9, d0
        self.i(0xF100_013F); // cmp x9, #0
        self.bcond(LT, bail);
        self.i(0x9E62_0121); // scvtf d1, x9
        self.fcmp(D0, D1);
        self.bcond(NE, bail);
        self.i(0xF940_0000 | (imm12(len_slot) << 10) | (X19 << 5) | X10); // ldr x10, [x19, #len]
        self.i(0xEB0A_013F); // cmp x9, x10
        self.bcond(CS, bail);
        self.i(0xF940_0000 | (imm12(ptr_slot) << 10) | (X19 << 5) | X10); // ldr x10, [x19, #ptr]
        match kind {
            TaKind::Uint8 => {
                self.i(0x3869_6949); // ldrb w9, [x10, x9]
                self.i(0x9E62_0120); // scvtf d0, x9
            }
            TaKind::Int32 => {
                self.i(0xB869_7949); // ldr w9, [x10, x9, lsl #2]
                self.i(0x1E62_0120); // scvtf d0, w9
            }
            TaKind::Uint32 => {
                self.i(0xB869_7949); // ldr w9, [x10, x9, lsl #2]
                self.i(0x9E62_0120); // scvtf d0, x9
            }
            TaKind::Float32 => {
                self.i(0xBC69_7940); // ldr s0, [x10, x9, lsl #2]
                self.i(0x1E22_C000); // fcvt d0, s0
            }
            TaKind::Float64 => {
                self.i(0xFC69_7940); // ldr d0, [x10, x9, lsl #3]
            }
        }
    }

    fn ta_store(&mut self, kind: TaKind, ptr_slot: u32, len_slot: u32, bail: Lbl) {
        self.i(0x9E78_0029); // fcvtzs x9, d1
        self.i(0xF100_013F); // cmp x9, #0
        self.bcond(LT, bail);
        self.i(0x9E62_0122); // scvtf d2, x9
        self.fcmp(D1, D2);
        self.bcond(NE, bail);
        self.i(0xF940_0000 | (imm12(len_slot) << 10) | (X19 << 5) | X10);
        self.i(0xEB0A_013F); // cmp x9, x10
        self.bcond(CS, bail);
        self.i(0xF940_0000 | (imm12(ptr_slot) << 10) | (X19 << 5) | X10);
        match kind {
            TaKind::Uint8 => {
                self.i(0xF900_0000 | (imm12(T2_SCRATCH) << 10) | (X19 << 5) | X9); // str x9
                self.emit_to_int32_d0();
                self.i(0xF940_0000 | (imm12(T2_SCRATCH) << 10) | (X19 << 5) | X9);
                self.i(0xF940_0000 | (imm12(ptr_slot) << 10) | (X19 << 5) | X10);
                self.i(0x3829_6940); // strb w0, [x10, x9]
            }
            TaKind::Int32 | TaKind::Uint32 => {
                self.i(0xF900_0000 | (imm12(T2_SCRATCH) << 10) | (X19 << 5) | X9);
                self.emit_to_int32_d0();
                self.i(0xF940_0000 | (imm12(T2_SCRATCH) << 10) | (X19 << 5) | X9);
                self.i(0xF940_0000 | (imm12(ptr_slot) << 10) | (X19 << 5) | X10);
                self.i(0xB829_7940); // str w0, [x10, x9, lsl #2]
            }
            TaKind::Float32 => {
                self.i(0x1E62_4000); // fcvt s0, d0
                self.i(0xBC29_7940); // str s0, [x10, x9, lsl #2]
            }
            TaKind::Float64 => {
                self.i(0xFC29_7940); // str d0, [x10, x9, lsl #3]
            }
        }
    }

    fn finish(mut self) -> Vec<u8> {
        for (pos, l, kind) in self.fixups {
            let target = self.labels[l.0 as usize].expect("unbound Tier-2 ARM64 label") as isize;
            let diff = target - pos as isize;
            match kind {
                1 => {
                    assert!((-262_144..262_144).contains(&diff), "ARM64 b.cond offset overflow");
                    let imm19 = (diff as u32) & 0x7_ffff;
                    self.code[pos] |= imm19 << 5;
                }
                _ => {
                    let imm26 = (diff as u32) & 0x03ff_ffff;
                    self.code[pos] |= imm26;
                }
            }
        }
        let mut out = Vec::with_capacity(self.code.len() * 4);
        for w in self.code {
            out.extend_from_slice(&w.to_le_bytes());
        }
        out
    }
}

/// Lowers an optimized, register-allocated Tier-2 [`IrFunc`] to ARM64 machine code.
pub fn lower_a64(func: &IrFunc, alloc: &RegAllocResult) -> (Vec<u8>, T2Layout) {
    let lay = T2Layout::compute(func, alloc);
    let mut a = A64Asm::new();
    let live_mask = alloc.regs_used_mask;

    let mut bb_labels: HashMap<BlockId, Lbl> = HashMap::with_capacity(alloc.block_order.len());
    for &bb in &alloc.block_order {
        bb_labels.insert(bb, a.new_label());
    }
    let deopt_labels: Vec<Lbl> = (0..func.deopts.len()).map(|_| a.new_label()).collect();
    let mut resume_targets: Vec<(u32, Lbl)> = Vec::new();
    for &bb in &alloc.block_order {
        if let Some(rid) = func.block(bb).resume_id {
            resume_targets.push((rid, bb_labels[&bb]));
        }
    }

    a.prologue();

    let body_entry = a.new_label();
    if func.uses_self_call {
        a.bl(body_entry);
        a.epilogue_reg();
        a.bind(body_entry);
        a.i(0xA9BF_7BFD); // stp x29, x30, [sp, #-16]!
    } else if !resume_targets.is_empty() {
        let fresh = a.new_label();
        a.i(0x7100_003F); // cmp w1, #0
        a.bcond(EQ, fresh);
        a.restore_live_regs(live_mask);
        for &(rid, lbl) in &resume_targets {
            a.i(0x7100_001F | ((rid & 0xfff) << 10) | (1 << 5)); // cmp w1, #rid
            a.bcond(EQ, lbl);
        }
        a.bind(fresh);
    }

    let load_loc = |a: &mut A64Asm, dst: u32, loc: Loc| match loc {
        Loc::Reg(r) => a.fmov_rr(dst, freg_to_d(r)),
        Loc::Spill(s) => a.ldr_d(dst, lay.spill_slot(s)),
    };
    let store_loc = |a: &mut A64Asm, loc: Loc, src: u32| match loc {
        Loc::Reg(r) => a.fmov_rr(freg_to_d(r), src),
        Loc::Spill(s) => a.str_d(lay.spill_slot(s), src),
    };
    let get_d = |a: &mut A64Asm, loc: Loc, scratch: u32| -> u32 {
        match loc {
            Loc::Reg(r) => freg_to_d(r),
            Loc::Spill(s) => {
                a.ldr_d(scratch, lay.spill_slot(s));
                scratch
            }
        }
    };

    let emit_edge_moves = |a: &mut A64Asm, pred: BlockId, succ: BlockId| {
        for &mv in alloc.edge_schedule(pred, succ) {
            match mv {
                MoveOp::SaveToScratch { src } => load_loc(a, D3, src),
                MoveOp::LoadFromScratch { dst } => store_loc(a, dst, D3),
                MoveOp::Move { dst, src } => match (dst, src) {
                    (Loc::Reg(d), Loc::Reg(s)) => a.fmov_rr(freg_to_d(d), freg_to_d(s)),
                    (Loc::Reg(d), Loc::Spill(s)) => a.ldr_d(freg_to_d(d), lay.spill_slot(s)),
                    (Loc::Spill(d), Loc::Reg(s)) => a.str_d(lay.spill_slot(d), freg_to_d(s)),
                    (Loc::Spill(d), Loc::Spill(s)) => {
                        a.ldr_d(D0, lay.spill_slot(s));
                        a.str_d(lay.spill_slot(d), D0);
                    }
                },
            }
        }
    };

    for (bidx, &bb) in alloc.block_order.iter().enumerate() {
        a.bind(bb_labels[&bb]);
        let next_bb = alloc.block_order.get(bidx + 1).copied();
        let block = func.block(bb);

        // The budget check sits at the top of the loop header, not on the back edge: a
        // resumed run re-enters at the header label, where every live value (the header's
        // phis included) is already in its location. A check on the back edge would resume
        // before that edge's phi moves ran, re-reading stale or reused locations (a loop
        // with `i < a.length` then never finished).
        let header_check = block.resume_id.map(|rid| IrInst {
            dst: None,
            ty: IrType::Undef,
            op: IrOp::BudgetCheck { resume_id: rid, is_self_rec: func.uses_self_call },
        });
        for inst in header_check.iter().chain(block.insts.iter().filter(|i| !matches!(i.op, IrOp::BudgetCheck { .. }))) {
            emit_inst_a64(
                &mut a,
                func,
                inst,
                alloc,
                &lay,
                &deopt_labels,
                body_entry,
                live_mask,
                &load_loc,
                &store_loc,
                &get_d,
            );
        }

        match &block.term {
            Terminator::Jump(target) => {
                emit_edge_moves(&mut a, bb, *target);
                if next_bb != Some(*target) {
                    a.b(bb_labels[target]);
                }
            }
            Terminator::Branch { cond, then_bb, else_bb } => {
                let c_d = get_d(&mut a, alloc.loc(*cond), D0);
                let has_moves = !alloc.edge_schedule(bb, *then_bb).is_empty()
                    || !alloc.edge_schedule(bb, *else_bb).is_empty();
                if !has_moves {
                    if next_bb == Some(*else_bb) {
                        a.br_truthy(c_d, true, bb_labels[then_bb]);
                    } else if next_bb == Some(*then_bb) {
                        a.br_truthy(c_d, false, bb_labels[else_bb]);
                    } else {
                        a.br_truthy(c_d, true, bb_labels[then_bb]);
                        a.b(bb_labels[else_bb]);
                    }
                } else {
                    let then_edge = a.new_label();
                    a.br_truthy(c_d, true, then_edge);
                    emit_edge_moves(&mut a, bb, *else_bb);
                    a.b(bb_labels[else_bb]);
                    a.bind(then_edge);
                    emit_edge_moves(&mut a, bb, *then_bb);
                    if next_bb != Some(*then_bb) {
                        a.b(bb_labels[then_bb]);
                    }
                }
            }
            Terminator::BranchCmp { lhs, rhs, cond, then_bb, else_bb } => {
                let l_d = get_d(&mut a, alloc.loc(*lhs), D0);
                let r_d = get_d(&mut a, alloc.loc(*rhs), D1);
                let has_moves = !alloc.edge_schedule(bb, *then_bb).is_empty()
                    || !alloc.edge_schedule(bb, *else_bb).is_empty();
                if !has_moves {
                    if next_bb == Some(*else_bb) {
                        a.br_cmp(l_d, r_d, *cond, true, bb_labels[then_bb]);
                    } else if next_bb == Some(*then_bb) {
                        a.br_cmp(l_d, r_d, *cond, false, bb_labels[else_bb]);
                    } else {
                        a.br_cmp(l_d, r_d, *cond, true, bb_labels[then_bb]);
                        a.b(bb_labels[else_bb]);
                    }
                } else {
                    let then_edge = a.new_label();
                    a.br_cmp(l_d, r_d, *cond, true, then_edge);
                    emit_edge_moves(&mut a, bb, *else_bb);
                    a.b(bb_labels[else_bb]);
                    a.bind(then_edge);
                    emit_edge_moves(&mut a, bb, *then_bb);
                    if next_bb != Some(*then_bb) {
                        a.b(bb_labels[then_bb]);
                    }
                }
            }
            Terminator::Return { val, ty } => {
                if let Some(v) = val {
                    load_loc(&mut a, D0, alloc.loc(*v));
                    a.str_d(T2_RET, D0);
                }
                let status = match ty {
                    IrType::Bool => T2_STATUS_BOOL,
                    IrType::Undef => T2_STATUS_UNDEF,
                    _ => T2_STATUS_NUM,
                };
                if func.uses_self_call {
                    a.mov_imm(X0, status as u64);
                    a.i(0xA8C1_7BFD); // ldp x29, x30, [sp], #16
                    a.i(0xD65F_03C0); // ret
                } else {
                    a.epilogue_imm(status);
                }
            }
            Terminator::OsrExit { exit_id } => {
                if let Some(es) = func.osr_exits.get(*exit_id as usize) {
                    for &(slot, vreg, _) in &es.locals {
                        let reg = get_d(&mut a, alloc.loc(vreg), D0);
                        a.str_d(lay.osr_local_slot(slot), reg);
                    }
                }
                a.epilogue_imm(T2_OSR_EXIT | (*exit_id << 8));
            }
            Terminator::Deopt { deopt_id } => {
                a.b(deopt_labels[*deopt_id as usize]);
            }
        }
    }

    for (did, ds) in func.deopts.iter().enumerate() {
        a.bind(deopt_labels[did]);
        for &(slot, vreg, _) in &ds.locals {
            let reg = get_d(&mut a, alloc.loc(vreg), D0);
            a.str_d(lay.osr_local_slot(slot), reg);
        }
        for (si, &(vreg, _)) in ds.stack.iter().enumerate() {
            let reg = get_d(&mut a, alloc.loc(vreg), D0);
            a.str_d(lay.deopt_stack_slot(si as u32), reg);
        }
        let status = if func.is_osr { T2_OSR_DEOPT | ((did as u32) << 8) } else { T2_STATUS_DEOPT };
        a.epilogue_imm(status);
    }

    (a.finish(), lay)
}

#[allow(clippy::too_many_arguments)]
fn emit_inst_a64(
    a: &mut A64Asm,
    func: &IrFunc,
    inst: &IrInst,
    alloc: &RegAllocResult,
    lay: &T2Layout,
    deopt_labels: &[Lbl],
    body_entry: Lbl,
    live_mask: u8,
    load_loc: &impl Fn(&mut A64Asm, u32, Loc),
    store_loc: &impl Fn(&mut A64Asm, Loc, u32),
    get_d: &impl Fn(&mut A64Asm, Loc, u32) -> u32,
) {
    let dst_loc = inst.dst.map(|d| alloc.loc(d));

    match &inst.op {
        IrOp::Param(idx) => {
            if let Some(d) = dst_loc {
                match d {
                    Loc::Reg(r) => a.ldr_d(freg_to_d(r), lay.arg_slot(*idx)),
                    Loc::Spill(s) => {
                        a.ldr_d(D0, lay.arg_slot(*idx));
                        a.str_d(lay.spill_slot(s), D0);
                    }
                }
            }
        }
        IrOp::OsrLocalIn(slot) => {
            if let Some(d) = dst_loc {
                match d {
                    Loc::Reg(r) => a.ldr_d(freg_to_d(r), lay.osr_local_slot(*slot)),
                    Loc::Spill(s) => {
                        a.ldr_d(D0, lay.osr_local_slot(*slot));
                        a.str_d(lay.spill_slot(s), D0);
                    }
                }
            }
        }
        IrOp::ConstF64(bits) => {
            if let Some(d) = dst_loc {
                match d {
                    Loc::Reg(r) => a.fmov_imm(freg_to_d(r), *bits),
                    Loc::Spill(_) => {
                        a.fmov_imm(D0, *bits);
                        store_loc(a, d, D0);
                    }
                }
            }
        }
        IrOp::ConstI32(v) => {
            if let Some(d) = dst_loc {
                a.fmov_imm(D0, (*v as f64).to_bits());
                store_loc(a, d, D0);
            }
        }
        IrOp::ConstBool(b) => {
            if let Some(d) = dst_loc {
                let bits = if *b { 1.0f64.to_bits() } else { 0 };
                match d {
                    Loc::Reg(r) => a.fmov_imm(freg_to_d(r), bits),
                    Loc::Spill(_) => {
                        a.fmov_imm(D0, bits);
                        store_loc(a, d, D0);
                    }
                }
            }
        }
        IrOp::ConstUndef => {
            if let Some(d) = dst_loc {
                a.fmov_imm(D0, 0);
                store_loc(a, d, D0);
            }
        }
        IrOp::Copy(src) => {
            if let Some(d) = dst_loc {
                let s = alloc.loc(*src);
                if d != s {
                    load_loc(a, D0, s);
                    store_loc(a, d, D0);
                }
            }
        }
        IrOp::FBin(op, lhs, rhs) => {
            let Some(d) = dst_loc else { return };
            match op {
                FBinOp::Add | FBinOp::Sub | FBinOp::Mul | FBinOp::Div => {
                    let ld = get_d(a, alloc.loc(*lhs), D0);
                    let rd = get_d(a, alloc.loc(*rhs), D1);
                    let target = match d {
                        Loc::Reg(r) => freg_to_d(r),
                        Loc::Spill(_) => D0,
                    };
                    match op {
                        FBinOp::Add => a.fadd(target, ld, rd),
                        FBinOp::Sub => a.fsub(target, ld, rd),
                        FBinOp::Mul => a.fmul(target, ld, rd),
                        FBinOp::Div => a.fdiv(target, ld, rd),
                        _ => unreachable!(),
                    }
                    if matches!(d, Loc::Spill(_)) {
                        store_loc(a, d, D0);
                    }
                }
                FBinOp::Rem => {
                    load_loc(a, D0, alloc.loc(*lhs));
                    load_loc(a, D1, alloc.loc(*rhs));
                    a.call_helper(helpers::rem_addr());
                    store_loc(a, d, D0);
                }
                FBinOp::Pow => {
                    load_loc(a, D0, alloc.loc(*lhs));
                    load_loc(a, D1, alloc.loc(*rhs));
                    a.call_helper(helpers::pow_addr());
                    store_loc(a, d, D0);
                }
            }
        }
        IrOp::FNeg(src) => {
            if let Some(d) = dst_loc {
                let sd = get_d(a, alloc.loc(*src), D0);
                match d {
                    Loc::Reg(r) => a.fneg(freg_to_d(r), sd),
                    Loc::Spill(_) => {
                        a.fneg(D0, sd);
                        store_loc(a, d, D0);
                    }
                }
            }
        }
        IrOp::FRemConst { lhs, divisor } => {
            if let Some(d) = dst_loc {
                load_loc(a, D0, alloc.loc(*lhs));
                a.frem_pos_int_d0(*divisor);
                store_loc(a, d, D0);
            }
        }
        IrOp::ToInt32(src) => {
            if let Some(d) = dst_loc {
                load_loc(a, D0, alloc.loc(*src));
                a.emit_to_int32_d0();
                a.i(0x1E62_0000); // scvtf d0, w0
                store_loc(a, d, D0);
            }
        }
        IrOp::I32Bin(op, lhs, rhs) => {
            let Some(d) = dst_loc else { return };
            load_loc(a, D0, alloc.loc(*lhs));
            a.emit_to_int32_d0();
            a.i(0xB900_0000 | (imm12(T2_SCRATCH * 2) << 10) | (X19 << 5) | X0); // str w0
            load_loc(a, D0, alloc.loc(*rhs));
            a.emit_to_int32_d0();
            a.i(0x2A00_03E1); // mov w1, w0
            a.i(0xB940_0000 | (imm12(T2_SCRATCH * 2) << 10) | (X19 << 5) | X0); // ldr w0
            match op {
                I32BinOp::And => a.i(0x0A01_0000),  // and w0, w0, w1
                I32BinOp::Or => a.i(0x2A01_0000),   // orr w0, w0, w1
                I32BinOp::Xor => a.i(0x4A01_0000),  // eor w0, w0, w1
                I32BinOp::Shl => a.i(0x1AC1_2000),  // lslv w0, w0, w1
                I32BinOp::Sar => a.i(0x1AC1_2800),  // asrv w0, w0, w1
                I32BinOp::Shr => a.i(0x1AC1_2400),  // lsrv w0, w0, w1
                I32BinOp::Imul => a.i(0x1B01_7C00), // mul w0, w0, w1
            }
            if matches!(op, I32BinOp::Shr) {
                a.i(0x1E63_0000); // ucvtf d0, w0
            } else {
                a.i(0x1E62_0000); // scvtf d0, w0
            }
            store_loc(a, d, D0);
        }
        IrOp::I32Not(src) => {
            if let Some(d) = dst_loc {
                load_loc(a, D0, alloc.loc(*src));
                a.emit_to_int32_d0();
                a.i(0x2A20_03E0); // mvn w0, w0
                a.i(0x1E62_0000);
                store_loc(a, d, D0);
            }
        }
        IrOp::I32ToF64(src) => {
            if let Some(d) = dst_loc {
                let s = alloc.loc(*src);
                if d != s {
                    load_loc(a, D0, s);
                    store_loc(a, d, D0);
                }
            }
        }
        IrOp::U32ToF64(src) => {
            if let Some(d) = dst_loc {
                load_loc(a, D0, alloc.loc(*src));
                a.emit_to_int32_d0();
                a.i(0x1E63_0000); // ucvtf d0, w0
                store_loc(a, d, D0);
            }
        }
        IrOp::MathUnary(op, src) => {
            let Some(d) = dst_loc else { return };
            let sd = get_d(a, alloc.loc(*src), D0);
            let target = match d {
                Loc::Reg(r) => freg_to_d(r),
                Loc::Spill(_) => D0,
            };
            match op {
                MathUnaryOp::Sqrt => a.fsqrt(target, sd),
                MathUnaryOp::Abs => a.fabs(target, sd),
                MathUnaryOp::Floor => a.frintm(target, sd),
                MathUnaryOp::Ceil => a.frintp(target, sd),
                MathUnaryOp::Trunc => a.frintz(target, sd),
                MathUnaryOp::Fround => {
                    a.i(0x1E62_4000 | (sd << 5)); // fcvt s0, d_src
                    a.i(0x1E22_C000 | target); // fcvt d_target, s0
                }
                MathUnaryOp::Clz32 => {
                    load_loc(a, D0, alloc.loc(*src));
                    a.emit_to_int32_d0();
                    a.i(0x5AC0_1000); // clz w0, w0
                    a.i(0x1E62_0000 | target); // scvtf d_target, w0
                }
                MathUnaryOp::Round => {
                    load_loc(a, D0, alloc.loc(*src));
                    a.call_helper(helpers::math_round_addr());
                    a.fmov_rr(target, D0);
                }
            }
            if matches!(d, Loc::Spill(_)) {
                store_loc(a, d, D0);
            }
        }
        IrOp::MathBinary(op, lhs, rhs) => {
            let Some(d) = dst_loc else { return };
            match op {
                MathBinaryOp::Imul => {
                    load_loc(a, D0, alloc.loc(*lhs));
                    a.emit_to_int32_d0();
                    a.i(0xB900_0000 | (imm12(T2_SCRATCH * 2) << 10) | (X19 << 5) | X0);
                    load_loc(a, D0, alloc.loc(*rhs));
                    a.emit_to_int32_d0();
                    a.i(0xB940_0000 | (imm12(T2_SCRATCH * 2) << 10) | (X19 << 5) | 1); // ldr w1
                    a.i(0x1B01_7C00); // mul w0, w0, w1
                    a.i(0x1E62_0000);
                    store_loc(a, d, D0);
                }
                MathBinaryOp::Min => {
                    load_loc(a, D0, alloc.loc(*lhs));
                    load_loc(a, D1, alloc.loc(*rhs));
                    a.call_helper(helpers::math_min_addr());
                    store_loc(a, d, D0);
                }
                MathBinaryOp::Max => {
                    load_loc(a, D0, alloc.loc(*lhs));
                    load_loc(a, D1, alloc.loc(*rhs));
                    a.call_helper(helpers::math_max_addr());
                    store_loc(a, d, D0);
                }
                MathBinaryOp::Pow => {
                    load_loc(a, D0, alloc.loc(*lhs));
                    load_loc(a, D1, alloc.loc(*rhs));
                    a.call_helper(helpers::pow_addr());
                    store_loc(a, d, D0);
                }
            }
        }
        IrOp::CmpF64(cond, lhs, rhs) => {
            let Some(d) = dst_loc else { return };
            let ld = get_d(a, alloc.loc(*lhs), D0);
            let rd = get_d(a, alloc.loc(*rhs), D1);
            let t = a.new_label();
            let done = a.new_label();
            a.br_cmp(ld, rd, *cond, true, t);
            a.fmov_imm(D0, 0);
            a.b(done);
            a.bind(t);
            a.fmov_imm(D0, 1.0f64.to_bits());
            a.bind(done);
            store_loc(a, d, D0);
        }
        IrOp::IsTruthy(src) => {
            let Some(d) = dst_loc else { return };
            let sd = get_d(a, alloc.loc(*src), D0);
            let t = a.new_label();
            let done = a.new_label();
            a.br_truthy(sd, true, t);
            a.fmov_imm(D0, 0);
            a.b(done);
            a.bind(t);
            a.fmov_imm(D0, 1.0f64.to_bits());
            a.bind(done);
            store_loc(a, d, D0);
        }
        IrOp::BoolNot(src) => {
            let Some(d) = dst_loc else { return };
            let sd = get_d(a, alloc.loc(*src), D0);
            let t = a.new_label();
            let done = a.new_label();
            a.br_truthy(sd, false, t);
            a.fmov_imm(D0, 0);
            a.b(done);
            a.bind(t);
            a.fmov_imm(D0, 1.0f64.to_bits());
            a.bind(done);
            store_loc(a, d, D0);
        }
        IrOp::TaLoad { binding, kind, idx, deopt } => {
            load_loc(a, D0, alloc.loc(*idx));
            a.ta_load(*kind, lay.ta_ptr_slot(*binding), lay.ta_len_slot(*binding), deopt_labels[*deopt as usize]);
            if let Some(d) = dst_loc {
                store_loc(a, d, D0);
            }
        }
        IrOp::TaStore { binding, kind, idx, val, deopt } => {
            load_loc(a, D0, alloc.loc(*val));
            load_loc(a, D1, alloc.loc(*idx));
            a.ta_store(*kind, lay.ta_ptr_slot(*binding), lay.ta_len_slot(*binding), deopt_labels[*deopt as usize]);
        }
        IrOp::TaLength { binding } => {
            if let Some(d) = dst_loc {
                a.i(0xF940_0000 | (imm12(lay.ta_len_slot(*binding)) << 10) | (X19 << 5) | X9);
                a.i(0x9E62_0120); // scvtf d0, x9
                store_loc(a, d, D0);
            }
        }
        IrOp::CallSelf { args, .. } => {
            let bail = a.new_label();
            let ok = a.new_label();
            a.ldr_d(D0, T2_DEPTH);
            a.fmov_imm(D1, 0);
            a.br_cmp(D0, D1, Cond::Le, true, bail);
            a.i(0xF100_0694); // subs x20, x20, #1
            a.bcond(EQ, bail);
            a.b(ok);
            a.bind(bail);
            a.mov_imm(X0, T2_STATUS_DEOPT as u64);
            a.i(0xA8C1_7BFD);
            a.i(0xD65F_03C0);
            a.bind(ok);

            a.save_live_regs(live_mask);
            let frame_bytes = (lay.frame_len * 8) as u64;
            a.ldr_d(D0, T2_DEPTH);
            a.fmov_imm(D1, 1.0f64.to_bits());
            a.fsub(D0, D0, D1);
            a.str_d(lay.frame_len + T2_DEPTH, D0);
            for (i, &av) in args.iter().enumerate() {
                load_loc(a, D0, alloc.loc(av));
                a.str_d(lay.frame_len + lay.arg_slot(i as u32), D0);
            }
            a.mov_imm(X9, frame_bytes);
            a.i(0x8B09_0273); // add x19, x19, x9
            a.bl(body_entry);
            a.mov_imm(X9, frame_bytes);
            a.i(0xCB09_0273); // sub x19, x19, x9
            let ok_ret = a.new_label();
            a.i(0x7100_001F); // cmp w0, #0
            a.bcond(EQ, ok_ret);
            a.i(0xA8C1_7BFD);
            a.i(0xD65F_03C0);
            a.bind(ok_ret);

            a.restore_live_regs(live_mask);
            a.ldr_d(D0, lay.frame_len + T2_RET);
            if let Some(d) = dst_loc {
                store_loc(a, d, D0);
            }
        }
        IrOp::BudgetCheck { resume_id, is_self_rec } => {
            let cont = a.new_label();
            a.i(0xF100_0694); // subs x20, x20, #1
            a.bcond(NE, cont);
            if *is_self_rec {
                a.mov_imm(X0, T2_STATUS_DEOPT as u64);
                a.i(0xA8C1_7BFD);
                a.i(0xD65F_03C0);
            } else {
                a.save_live_regs(live_mask);
                let base_status = if func.is_osr { T2_OSR_BUDGET } else { T2_STATUS_BUDGET };
                a.epilogue_imm(base_status | (*resume_id << 8));
            }
            a.bind(cont);
        }
        _ => {}
    }
}
