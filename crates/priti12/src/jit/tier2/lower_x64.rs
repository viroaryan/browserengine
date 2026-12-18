//! Register-allocated x86-64 (System V ABI, Windows + Linux) native code generator for Tier-2 IR.
//!
//! Pure safe Rust (`#![forbid(unsafe_code)]`) emitting raw x86-64 machine code bytes.
//!
//! Register assignment:
//! - `rbx`          : Tier-2 frame pointer (`*mut f64`, callee-saved)
//! - `r12`          : Back-edge loop budget counter (`u64`, callee-saved)
//! - `xmm0..xmm2`   : Scratch FP registers (also SysV FP arg/return registers)
//! - `xmm3`         : Parallel-move cycle breaker & sign/abs bitmask scratch
//! - `xmm4..xmm11`  : Allocated hot FP registers `FReg(0)..FReg(7)` (pinned in loops!)
//! - `rax, rcx, rdx, rsi, rdi, r8..r11` : Integer scratch registers.

use std::collections::HashMap;

use super::super::helpers;
use super::super::masm::{Cond, TaKind};
use super::ir::{
    BlockId, FBinOp, I32BinOp, IrFunc, IrInst, IrOp, IrType, MathBinaryOp, MathUnaryOp, Terminator,
};
use super::regalloc::{FReg, Loc, MoveOp, NUM_FP_REGS, RegAllocResult};

// Fixed Tier-2 frame header slots (in `f64` units; byte offset = slot * 8).
pub const T2_RET: u32 = 0;
pub const T2_BUDGET: u32 = 1;
pub const T2_DEPTH: u32 = 2;
pub const T2_SCRATCH: u32 = 3;
pub const T2_REG_SAVE: u32 = 4; // 8 slots: 4..12
pub const T2_HEADER_LEN: u32 = 12;

// Exit statuses (whole-function mode).
pub const T2_STATUS_NUM: u32 = 0;
pub const T2_STATUS_BOOL: u32 = 1;
pub const T2_STATUS_UNDEF: u32 = 2;
pub const T2_STATUS_BUDGET: u32 = 3;
pub const T2_STATUS_DEOPT: u32 = 4;

// Exit statuses (OSR mode).
pub const T2_OSR_EXIT: u32 = 0;
pub const T2_OSR_BUDGET: u32 = 1;
pub const T2_OSR_DEOPT: u32 = 2;

/// Concrete frame slot layout shared between Tier-2 codegen and runtime trampoline.
#[derive(Clone, Debug)]
pub struct T2Layout {
    pub first_arg_or_local: u32,
    pub ta_base: u32,
    pub spill_base: u32,
    pub stack_out_base: u32,
    pub frame_len: u32,
}

impl T2Layout {
    pub fn compute(func: &IrFunc, alloc: &RegAllocResult) -> Self {
        let first_arg_or_local = T2_HEADER_LEN;
        let in_count = if func.is_osr { func.nlocals } else { func.nargs };
        let ta_base = first_arg_or_local + in_count;
        let spill_base = ta_base + (func.ta_bindings.len() as u32) * 2;
        let max_deopt_stack = func.deopts.iter().map(|d| d.stack.len() as u32).max().unwrap_or(0);
        let stack_out_base = spill_base + alloc.num_spills;
        let frame_len = stack_out_base + max_deopt_stack + 2;
        Self { first_arg_or_local, ta_base, spill_base, stack_out_base, frame_len }
    }

    #[inline]
    pub fn arg_slot(&self, idx: u32) -> u32 {
        self.first_arg_or_local + idx
    }

    #[inline]
    pub fn osr_local_slot(&self, local: u32) -> u32 {
        self.first_arg_or_local + local
    }

    #[inline]
    pub fn ta_ptr_slot(&self, binding: u16) -> u32 {
        self.ta_base + (binding as u32) * 2
    }

    #[inline]
    pub fn ta_len_slot(&self, binding: u16) -> u32 {
        self.ta_base + (binding as u32) * 2 + 1
    }

    #[inline]
    pub fn spill_slot(&self, s: u32) -> u32 {
        self.spill_base + s
    }

    #[inline]
    pub fn deopt_stack_slot(&self, idx: u32) -> u32 {
        self.stack_out_base + idx
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Lbl(u32);

const XMM0: u8 = 0;
const XMM1: u8 = 1;
const XMM2: u8 = 2;
const XMM3: u8 = 3;

#[inline]
fn freg_to_xmm(r: FReg) -> u8 {
    debug_assert!(r.0 < NUM_FP_REGS);
    4 + r.0 // xmm4 .. xmm11
}

const JA: u8 = 0x87;
const JAE: u8 = 0x83;
const JB: u8 = 0x82;
const JBE: u8 = 0x86;
const JE: u8 = 0x84;
const JNE: u8 = 0x85;
const JS: u8 = 0x88;
const JP: u8 = 0x8A;

struct X64Asm {
    buf: Vec<u8>,
    labels: Vec<Option<usize>>,
    fixups: Vec<(usize, Lbl)>,
}

impl X64Asm {
    fn new() -> Self {
        Self { buf: Vec::with_capacity(2048), labels: Vec::new(), fixups: Vec::new() }
    }

    fn new_label(&mut self) -> Lbl {
        self.labels.push(None);
        Lbl(self.labels.len() as u32 - 1)
    }

    fn bind(&mut self, l: Lbl) {
        debug_assert!(self.labels[l.0 as usize].is_none(), "label bound twice");
        self.labels[l.0 as usize] = Some(self.buf.len());
    }

    #[inline]
    fn b(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    #[inline]
    fn d32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    #[inline]
    fn d64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn emit_rex(&mut self, w: bool, r_ext: bool, x_ext: bool, b_ext: bool) {
        let rex = 0x40
            | (if w { 0x08 } else { 0 })
            | (if r_ext { 0x04 } else { 0 })
            | (if x_ext { 0x02 } else { 0 })
            | (if b_ext { 0x01 } else { 0 });
        if rex != 0x40 {
            self.buf.push(rex);
        }
    }

    /// `prefix [REX] 0F opc ModRM(reg=xmm_reg, rm=xmm_rm)`.
    fn sse_rr(&mut self, prefix: u8, opc: u8, reg: u8, rm: u8) {
        self.buf.push(prefix);
        self.emit_rex(false, reg >= 8, false, rm >= 8);
        self.buf.push(0x0F);
        self.buf.push(opc);
        self.buf.push(0xC0 | ((reg & 7) << 3) | (rm & 7));
    }

    /// `movsd dst, src` (register-to-register).
    fn movsd_rr(&mut self, dst: u8, src: u8) {
        if dst != src {
            self.sse_rr(0xF2, 0x10, dst, src);
        }
    }

    /// `movsd xmm, [rbx + slot*8]`.
    fn movsd_ld(&mut self, dst: u8, slot: u32) {
        self.buf.push(0xF2);
        self.emit_rex(false, dst >= 8, false, false);
        self.buf.push(0x0F);
        self.buf.push(0x10);
        self.buf.push(0x80 | ((dst & 7) << 3) | 3); // [rbx + disp32]
        self.d32(slot * 8);
    }

    /// `movsd [rbx + slot*8], xmm`.
    fn movsd_st(&mut self, slot: u32, src: u8) {
        self.buf.push(0xF2);
        self.emit_rex(false, src >= 8, false, false);
        self.buf.push(0x0F);
        self.buf.push(0x11);
        self.buf.push(0x80 | ((src & 7) << 3) | 3);
        self.d32(slot * 8);
    }

    fn mov_rax_imm(&mut self, v: u64) {
        self.b(&[0x48, 0xB8]);
        self.d64(v);
    }

    /// Loads immediate `f64` bits into `xmm`.
    fn movsd_imm(&mut self, dst: u8, bits: u64) {
        if bits == 0 {
            // `xorpd dst, dst` (shorter & breaks register dependency)
            self.sse_rr(0x66, 0x57, dst, dst);
        } else {
            self.mov_rax_imm(bits);
            self.buf.push(0x66);
            self.emit_rex(true, dst >= 8, false, false);
            self.b(&[0x0F, 0x6E, 0xC0 | ((dst & 7) << 3)]); // movq xmm, rax
        }
    }

    fn addsd(&mut self, d: u8, s: u8) {
        self.sse_rr(0xF2, 0x58, d, s);
    }
    fn mulsd(&mut self, d: u8, s: u8) {
        self.sse_rr(0xF2, 0x59, d, s);
    }
    fn subsd(&mut self, d: u8, s: u8) {
        self.sse_rr(0xF2, 0x5C, d, s);
    }
    fn divsd(&mut self, d: u8, s: u8) {
        self.sse_rr(0xF2, 0x5E, d, s);
    }
    fn sqrtsd(&mut self, d: u8, s: u8) {
        self.sse_rr(0xF2, 0x51, d, s);
    }
    fn ucomisd(&mut self, a: u8, b: u8) {
        self.sse_rr(0x66, 0x2E, a, b);
    }
    fn xorpd(&mut self, d: u8, s: u8) {
        self.sse_rr(0x66, 0x57, d, s);
    }
    fn andpd(&mut self, d: u8, s: u8) {
        self.sse_rr(0x66, 0x54, d, s);
    }

    fn jmp(&mut self, l: Lbl) {
        self.buf.push(0xE9);
        self.fixups.push((self.buf.len(), l));
        self.d32(0);
    }

    fn jcc(&mut self, cc: u8, l: Lbl) {
        self.b(&[0x0F, cc]);
        self.fixups.push((self.buf.len(), l));
        self.d32(0);
    }

    fn call_label(&mut self, l: Lbl) {
        self.buf.push(0xE8);
        self.fixups.push((self.buf.len(), l));
        self.d32(0);
    }

    fn prologue(&mut self) {
        self.b(&[0x53]); // push rbx
        self.b(&[0x41, 0x54]); // push r12
        self.b(&[0x48, 0x83, 0xEC, 0x08]); // sub rsp, 8 (16-byte stack alignment)
        self.b(&[0x48, 0x89, 0xFB]); // mov rbx, rdi
        self.b(&[0x4C, 0x8B, 0xA3]); // mov r12, [rbx + T2_BUDGET*8]
        self.d32(T2_BUDGET * 8);
    }

    fn epilogue_imm(&mut self, status: u32) {
        self.buf.push(0xB8); // mov eax, imm32
        self.d32(status);
        self.epilogue_reg();
    }

    fn epilogue_reg(&mut self) {
        self.b(&[0x48, 0x83, 0xC4, 0x08]); // add rsp, 8
        self.b(&[0x41, 0x5C]); // pop r12
        self.b(&[0x5B]); // pop rbx
        self.buf.push(0xC3); // ret
    }

    fn save_live_regs(&mut self, mask: u8) {
        for r in 0..NUM_FP_REGS {
            if (mask & (1 << r)) != 0 {
                self.movsd_st(T2_REG_SAVE + r as u32, freg_to_xmm(FReg(r)));
            }
        }
    }

    fn restore_live_regs(&mut self, mask: u8) {
        for r in 0..NUM_FP_REGS {
            if (mask & (1 << r)) != 0 {
                self.movsd_ld(freg_to_xmm(FReg(r)), T2_REG_SAVE + r as u32);
            }
        }
    }

    /// Calls `extern "sysv64"` helper at `addr` (preserving allocated `xmm4..xmm11`).
    fn call_helper(&mut self, addr: usize, live_mask: u8) {
        self.save_live_regs(live_mask);
        self.mov_rax_imm(addr as u64);
        self.b(&[0xFF, 0xD0]); // call rax
        self.restore_live_regs(live_mask);
    }

    /// `eax = ToInt32(xmm0)` inline fast path with helper fallback.
    fn emit_to_int32_xmm0(&mut self, live_mask: u8) {
        let slow = self.new_label();
        let done = self.new_label();
        self.b(&[0xF2, 0x0F, 0x2C, 0xC0]); // cvttsd2si eax, xmm0
        self.b(&[0x3D, 0x00, 0x00, 0x00, 0x80]); // cmp eax, 0x80000000
        self.jcc(JE, slow);
        self.jmp(done);
        self.bind(slow);
        self.call_helper(helpers::to_int32_addr(), live_mask);
        self.bind(done);
    }

    /// Fast exact `xmm0 = xmm0 % divisor` (Lemire 64-bit magic multiplier) with fallback.
    fn frem_pos_int_xmm0(&mut self, divisor: i64, live_mask: u8) {
        let slow = self.new_label();
        let done = self.new_label();

        // Reject negative values AND -0.0 in one sign-bit check so `-0.0 % d === -0.0`.
        self.b(&[0x66, 0x48, 0x0F, 0x7E, 0xC1]); // movq rcx, xmm0
        self.b(&[0x48, 0x85, 0xC9]); // test rcx, rcx
        self.jcc(JS, slow);
        self.b(&[0xF2, 0x48, 0x0F, 0x2C, 0xC0]); // cvttsd2si rax, xmm0
        self.b(&[0xF2, 0x48, 0x0F, 0x2A, 0xC8]); // cvtsi2sd xmm1, rax
        self.ucomisd(XMM0, XMM1);
        self.jcc(JP, slow);
        self.jcc(JNE, slow);

        let d = divisor as u64;
        if d.is_power_of_two() {
            let mask = (d - 1) as u32;
            self.b(&[0x48, 0x25]); // and rax, imm32
            self.d32(mask);
        } else {
            let q_lo = (1u128 << 64) / (d as u128);
            let r_lo = (1u128 << 64) % (d as u128);
            let magic = (q_lo + u128::from(r_lo != 0)) as u64;
            // rcx = rax; rax = magic; mul rcx -> rdx = floor(x / d)
            self.b(&[0x48, 0x89, 0xC1]); // mov rcx, rax
            self.mov_rax_imm(magic);
            self.b(&[0x48, 0xF7, 0xE1]); // mul rcx
            self.b(&[0x48, 0x69, 0xD2]); // imul rdx, rdx, imm32(d)
            self.d32(d as u32);
            self.b(&[0x48, 0x29, 0xD1]); // sub rcx, rdx
            self.b(&[0x48, 0x89, 0xC8]); // mov rax, rcx
        }
        self.b(&[0xF2, 0x48, 0x0F, 0x2A, 0xC0]); // cvtsi2sd xmm0, rax
        self.jmp(done);

        self.bind(slow);
        self.movsd_imm(XMM1, (divisor as f64).to_bits());
        self.call_helper(helpers::rem_addr(), live_mask);
        self.bind(done);
    }

    /// Branch to `l` when `(a cond b) == when` (JS NaN semantics).
    fn br_cmp(&mut self, a: u8, b: u8, cond: Cond, when: bool, l: Lbl) {
        match (cond, when) {
            (Cond::Gt, true) => {
                self.ucomisd(a, b);
                self.jcc(JA, l);
            }
            (Cond::Ge, true) => {
                self.ucomisd(a, b);
                self.jcc(JAE, l);
            }
            (Cond::Lt, true) => {
                self.ucomisd(b, a);
                self.jcc(JA, l);
            }
            (Cond::Le, true) => {
                self.ucomisd(b, a);
                self.jcc(JAE, l);
            }
            (Cond::Eq, true) => {
                self.ucomisd(a, b);
                let skip = self.new_label();
                self.jcc(JP, skip);
                self.jcc(JE, l);
                self.bind(skip);
            }
            (Cond::Ne, true) => {
                self.ucomisd(a, b);
                self.jcc(JP, l);
                self.jcc(JNE, l);
            }
            (Cond::Gt, false) => {
                self.ucomisd(a, b);
                self.jcc(JBE, l);
            }
            (Cond::Ge, false) => {
                self.ucomisd(a, b);
                self.jcc(JB, l);
            }
            (Cond::Lt, false) => {
                self.ucomisd(b, a);
                self.jcc(JBE, l);
            }
            (Cond::Le, false) => {
                self.ucomisd(b, a);
                self.jcc(JB, l);
            }
            (Cond::Eq, false) => {
                self.ucomisd(a, b);
                self.jcc(JP, l);
                self.jcc(JNE, l);
            }
            (Cond::Ne, false) => {
                self.ucomisd(a, b);
                let skip = self.new_label();
                self.jcc(JP, skip);
                self.jcc(JE, l);
                self.bind(skip);
            }
        }
    }

    fn br_truthy(&mut self, reg: u8, truthy: bool, l: Lbl) {
        self.sse_rr(0x66, 0x57, XMM2, XMM2); // xorpd xmm2, xmm2 (0.0)
        self.ucomisd(reg, XMM2);
        if truthy {
            let skip = self.new_label();
            self.jcc(JP, skip);
            self.jcc(JNE, l);
            self.bind(skip);
        } else {
            self.jcc(JP, l);
            self.jcc(JE, l);
        }
    }

    /// Bounds-checked TypedArray load: index in `xmm0`, result in `xmm0`, jumps to `bail` on OOB.
    fn ta_load(&mut self, kind: TaKind, ptr_slot: u32, len_slot: u32, bail: Lbl) {
        self.b(&[0xF2, 0x48, 0x0F, 0x2C, 0xC0]); // cvttsd2si rax, xmm0
        self.b(&[0x48, 0x85, 0xC0]); // test rax, rax
        self.jcc(JS, bail);
        self.b(&[0xF2, 0x48, 0x0F, 0x2A, 0xC8]); // cvtsi2sd xmm1, rax
        self.ucomisd(XMM0, XMM1);
        self.jcc(JP, bail);
        self.jcc(JNE, bail);
        self.b(&[0x48, 0x3B, 0x83]); // cmp rax, [rbx + len_off]
        self.d32(len_slot * 8);
        self.jcc(JAE, bail);
        self.b(&[0x48, 0x8B, 0x8B]); // mov rcx, [rbx + ptr_off]
        self.d32(ptr_slot * 8);
        match kind {
            TaKind::Uint8 => {
                self.b(&[0x0F, 0xB6, 0x04, 0x01]); // movzx eax, byte ptr [rcx + rax]
                self.b(&[0xF2, 0x0F, 0x2A, 0xC0]); // cvtsi2sd xmm0, eax
            }
            TaKind::Int32 => {
                self.b(&[0x8B, 0x04, 0x81]); // mov eax, [rcx + rax*4]
                self.b(&[0xF2, 0x0F, 0x2A, 0xC0]); // cvtsi2sd xmm0, eax
            }
            TaKind::Uint32 => {
                self.b(&[0x8B, 0x04, 0x81]); // mov eax, [rcx + rax*4]
                self.b(&[0xF2, 0x48, 0x0F, 0x2A, 0xC0]); // cvtsi2sd xmm0, rax
            }
            TaKind::Float32 => {
                self.b(&[0xF3, 0x0F, 0x10, 0x04, 0x81]); // movss xmm0, [rcx + rax*4]
                self.b(&[0xF3, 0x0F, 0x5A, 0xC0]); // cvtss2sd xmm0, xmm0
            }
            TaKind::Float64 => {
                self.b(&[0xF2, 0x0F, 0x10, 0x04, 0xC1]); // movsd xmm0, [rcx + rax*8]
            }
        }
    }

    /// Bounds-checked TypedArray store: value in `xmm0`, index in `xmm1`, jumps to `bail` on OOB.
    fn ta_store(&mut self, kind: TaKind, ptr_slot: u32, len_slot: u32, bail: Lbl, live_mask: u8) {
        self.b(&[0xF2, 0x48, 0x0F, 0x2C, 0xC1]); // cvttsd2si rax, xmm1
        self.b(&[0x48, 0x85, 0xC0]); // test rax, rax
        self.jcc(JS, bail);
        self.b(&[0xF2, 0x48, 0x0F, 0x2A, 0xD0]); // cvtsi2sd xmm2, rax
        self.ucomisd(XMM1, XMM2);
        self.jcc(JP, bail);
        self.jcc(JNE, bail);
        self.b(&[0x48, 0x3B, 0x83]); // cmp rax, [rbx + len_off]
        self.d32(len_slot * 8);
        self.jcc(JAE, bail);
        self.b(&[0x48, 0x8B, 0x8B]); // mov rcx, [rbx + ptr_off]
        self.d32(ptr_slot * 8);
        match kind {
            TaKind::Uint8 => {
                self.b(&[0x48, 0x89, 0x83]); // mov [rbx + T2_SCRATCH*8], rax
                self.d32(T2_SCRATCH * 8);
                self.emit_to_int32_xmm0(live_mask);
                self.b(&[0x48, 0x8B, 0x93]); // mov rdx, [rbx + T2_SCRATCH*8]
                self.d32(T2_SCRATCH * 8);
                self.b(&[0x48, 0x8B, 0x8B]); // mov rcx, [rbx + ptr_off]
                self.d32(ptr_slot * 8);
                self.b(&[0x88, 0x04, 0x11]); // mov [rcx + rdx], al
            }
            TaKind::Int32 | TaKind::Uint32 => {
                self.b(&[0x48, 0x89, 0x83]);
                self.d32(T2_SCRATCH * 8);
                self.emit_to_int32_xmm0(live_mask);
                self.b(&[0x48, 0x8B, 0x93]);
                self.d32(T2_SCRATCH * 8);
                self.b(&[0x48, 0x8B, 0x8B]);
                self.d32(ptr_slot * 8);
                self.b(&[0x89, 0x04, 0x91]); // mov [rcx + rdx*4], eax
            }
            TaKind::Float32 => {
                self.b(&[0xF2, 0x0F, 0x5A, 0xC0]); // cvtsd2ss xmm0, xmm0
                self.b(&[0xF3, 0x0F, 0x11, 0x04, 0x81]); // movss [rcx + rax*4], xmm0
            }
            TaKind::Float64 => {
                self.b(&[0xF2, 0x0F, 0x11, 0x04, 0xC1]); // movsd [rcx + rax*8], xmm0
            }
        }
    }

    fn finish(mut self) -> Vec<u8> {
        for (pos, l) in self.fixups {
            let target = self.labels[l.0 as usize].expect("unbound Tier-2 x64 label") as isize;
            let rel = target - (pos as isize + 4);
            let rel32 = i32::try_from(rel).expect("Tier-2 x64 jump offset overflow");
            self.buf[pos..pos + 4].copy_from_slice(&rel32.to_le_bytes());
        }
        self.buf
    }
}

/// Lowers an optimized, register-allocated Tier-2 [`IrFunc`] to x86-64 machine code.
pub fn lower_x64(func: &IrFunc, alloc: &RegAllocResult) -> (Vec<u8>, T2Layout) {
    let lay = T2Layout::compute(func, alloc);
    let mut a = X64Asm::new();
    let live_mask = alloc.regs_used_mask;

    let mut bb_labels: HashMap<BlockId, Lbl> = HashMap::with_capacity(alloc.block_order.len());
    for &bb in &alloc.block_order {
        bb_labels.insert(bb, a.new_label());
    }

    // Reserve labels for OSR deopt stubs (emitted cold at the end of the function).
    let deopt_labels: Vec<Lbl> = (0..func.deopts.len()).map(|_| a.new_label()).collect();
    let mut resume_targets: Vec<(u32, Lbl)> = Vec::new();
    for &bb in &alloc.block_order {
        if let Some(rid) = func.block(bb).resume_id {
            resume_targets.push((rid, bb_labels[&bb]));
        }
    }

    a.prologue();

    // Handle self-recursion inner body wrapper if `uses_self_call`.
    let body_entry = a.new_label();
    if func.uses_self_call {
        a.call_label(body_entry);
        a.epilogue_reg();
        a.bind(body_entry);
        a.b(&[0x48, 0x83, 0xEC, 0x08]); // sub rsp, 8 (align inside recursive call)
    } else if !resume_targets.is_empty() {
        let fresh_entry = a.new_label();
        a.b(&[0x85, 0xF6]); // test esi, esi
        a.jcc(JE, fresh_entry);
        // Cold resume path: restore saved FP registers `xmm4..xmm11` before jumping to loop head!
        a.restore_live_regs(live_mask);
        for &(rid, lbl) in &resume_targets {
            a.b(&[0x81, 0xFE]); // cmp esi, imm32
            a.d32(rid);
            a.jcc(JE, lbl);
        }
        a.bind(fresh_entry);
    }

    // Helpers to read/write allocated `Loc`s.
    let load_loc = |a: &mut X64Asm, dst_xmm: u8, loc: Loc| match loc {
        Loc::Reg(r) => a.movsd_rr(dst_xmm, freg_to_xmm(r)),
        Loc::Spill(s) => a.movsd_ld(dst_xmm, lay.spill_slot(s)),
    };
    let store_loc = |a: &mut X64Asm, loc: Loc, src_xmm: u8| match loc {
        Loc::Reg(r) => a.movsd_rr(freg_to_xmm(r), src_xmm),
        Loc::Spill(s) => a.movsd_st(lay.spill_slot(s), src_xmm),
    };
    let get_xmm = |a: &mut X64Asm, loc: Loc, scratch: u8| -> u8 {
        match loc {
            Loc::Reg(r) => freg_to_xmm(r),
            Loc::Spill(s) => {
                a.movsd_ld(scratch, lay.spill_slot(s));
                scratch
            }
        }
    };

    let emit_edge_moves = |a: &mut X64Asm, pred: BlockId, succ: BlockId| {
        for &mv in alloc.edge_schedule(pred, succ) {
            match mv {
                MoveOp::SaveToScratch { src } => load_loc(a, XMM3, src),
                MoveOp::LoadFromScratch { dst } => store_loc(a, dst, XMM3),
                MoveOp::Move { dst, src } => match (dst, src) {
                    (Loc::Reg(d), Loc::Reg(s)) => a.movsd_rr(freg_to_xmm(d), freg_to_xmm(s)),
                    (Loc::Reg(d), Loc::Spill(s)) => a.movsd_ld(freg_to_xmm(d), lay.spill_slot(s)),
                    (Loc::Spill(d), Loc::Reg(s)) => a.movsd_st(lay.spill_slot(d), freg_to_xmm(s)),
                    (Loc::Spill(d), Loc::Spill(s)) => {
                        a.movsd_ld(XMM0, lay.spill_slot(s));
                        a.movsd_st(lay.spill_slot(d), XMM0);
                    }
                },
            }
        }
    };

    // Emit each basic block in RPO order.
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
            emit_inst(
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
                &get_xmm,
            );
        }

        // Emit block terminator + Phi edge moves.
        match &block.term {
            Terminator::Jump(target) => {
                emit_edge_moves(&mut a, bb, *target);
                if next_bb != Some(*target) {
                    a.jmp(bb_labels[target]);
                }
            }
            Terminator::Branch { cond, then_bb, else_bb } => {
                let c_xmm = get_xmm(&mut a, alloc.loc(*cond), XMM0);
                let has_then_moves = !alloc.edge_schedule(bb, *then_bb).is_empty();
                let has_else_moves = !alloc.edge_schedule(bb, *else_bb).is_empty();
                if !has_then_moves && !has_else_moves {
                    if next_bb == Some(*else_bb) {
                        a.br_truthy(c_xmm, true, bb_labels[then_bb]);
                    } else if next_bb == Some(*then_bb) {
                        a.br_truthy(c_xmm, false, bb_labels[else_bb]);
                    } else {
                        a.br_truthy(c_xmm, true, bb_labels[then_bb]);
                        a.jmp(bb_labels[else_bb]);
                    }
                } else {
                    let then_edge = a.new_label();
                    a.br_truthy(c_xmm, true, then_edge);
                    emit_edge_moves(&mut a, bb, *else_bb);
                    a.jmp(bb_labels[else_bb]);
                    a.bind(then_edge);
                    emit_edge_moves(&mut a, bb, *then_bb);
                    if next_bb != Some(*then_bb) {
                        a.jmp(bb_labels[then_bb]);
                    }
                }
            }
            Terminator::BranchCmp { lhs, rhs, cond, then_bb, else_bb } => {
                let l_xmm = get_xmm(&mut a, alloc.loc(*lhs), XMM0);
                let r_xmm = get_xmm(&mut a, alloc.loc(*rhs), XMM1);
                let has_then_moves = !alloc.edge_schedule(bb, *then_bb).is_empty();
                let has_else_moves = !alloc.edge_schedule(bb, *else_bb).is_empty();
                if !has_then_moves && !has_else_moves {
                    if next_bb == Some(*else_bb) {
                        a.br_cmp(l_xmm, r_xmm, *cond, true, bb_labels[then_bb]);
                    } else if next_bb == Some(*then_bb) {
                        a.br_cmp(l_xmm, r_xmm, *cond, false, bb_labels[else_bb]);
                    } else {
                        a.br_cmp(l_xmm, r_xmm, *cond, true, bb_labels[then_bb]);
                        a.jmp(bb_labels[else_bb]);
                    }
                } else {
                    let then_edge = a.new_label();
                    a.br_cmp(l_xmm, r_xmm, *cond, true, then_edge);
                    emit_edge_moves(&mut a, bb, *else_bb);
                    a.jmp(bb_labels[else_bb]);
                    a.bind(then_edge);
                    emit_edge_moves(&mut a, bb, *then_bb);
                    if next_bb != Some(*then_bb) {
                        a.jmp(bb_labels[then_bb]);
                    }
                }
            }
            Terminator::Return { val, ty } => {
                if let Some(v) = val {
                    load_loc(&mut a, XMM0, alloc.loc(*v));
                    a.movsd_st(T2_RET, XMM0);
                }
                let status = match ty {
                    IrType::Bool => T2_STATUS_BOOL,
                    IrType::Undef => T2_STATUS_UNDEF,
                    _ => T2_STATUS_NUM,
                };
                if func.uses_self_call {
                    a.buf.push(0xB8);
                    a.d32(status);
                    a.b(&[0x48, 0x83, 0xC4, 0x08, 0xC3]); // add rsp, 8; ret
                } else {
                    a.epilogue_imm(status);
                }
            }
            Terminator::OsrExit { exit_id } => {
                if let Some(es) = func.osr_exits.get(*exit_id as usize) {
                    for &(slot, vreg, _) in &es.locals {
                        let reg = get_xmm(&mut a, alloc.loc(vreg), XMM0);
                        a.movsd_st(lay.osr_local_slot(slot), reg);
                    }
                }
                a.epilogue_imm(T2_OSR_EXIT | (*exit_id << 8));
            }
            Terminator::Deopt { deopt_id } => {
                a.jmp(deopt_labels[*deopt_id as usize]);
            }
        }
    }

    // Emit cold deopt writeback stubs at the end of the function.
    for (did, ds) in func.deopts.iter().enumerate() {
        a.bind(deopt_labels[did]);
        for &(slot, vreg, _) in &ds.locals {
            let reg = get_xmm(&mut a, alloc.loc(vreg), XMM0);
            a.movsd_st(lay.osr_local_slot(slot), reg);
        }
        for (si, &(vreg, _)) in ds.stack.iter().enumerate() {
            let reg = get_xmm(&mut a, alloc.loc(vreg), XMM0);
            a.movsd_st(lay.deopt_stack_slot(si as u32), reg);
        }
        let status = if func.is_osr { T2_OSR_DEOPT | ((did as u32) << 8) } else { T2_STATUS_DEOPT };
        a.epilogue_imm(status);
    }

    (a.finish(), lay)
}

#[allow(clippy::too_many_arguments)]
fn emit_inst(
    a: &mut X64Asm,
    func: &IrFunc,
    inst: &IrInst,
    alloc: &RegAllocResult,
    lay: &T2Layout,
    deopt_labels: &[Lbl],
    body_entry: Lbl,
    live_mask: u8,
    load_loc: &impl Fn(&mut X64Asm, u8, Loc),
    store_loc: &impl Fn(&mut X64Asm, Loc, u8),
    get_xmm: &impl Fn(&mut X64Asm, Loc, u8) -> u8,
) {
    let dst_loc = inst.dst.map(|d| alloc.loc(d));

    match &inst.op {
        IrOp::Param(idx) => {
            if let Some(d) = dst_loc {
                match d {
                    Loc::Reg(r) => a.movsd_ld(freg_to_xmm(r), lay.arg_slot(*idx)),
                    Loc::Spill(s) => {
                        a.movsd_ld(XMM0, lay.arg_slot(*idx));
                        a.movsd_st(lay.spill_slot(s), XMM0);
                    }
                }
            }
        }
        IrOp::OsrLocalIn(slot) => {
            if let Some(d) = dst_loc {
                match d {
                    Loc::Reg(r) => a.movsd_ld(freg_to_xmm(r), lay.osr_local_slot(*slot)),
                    Loc::Spill(s) => {
                        a.movsd_ld(XMM0, lay.osr_local_slot(*slot));
                        a.movsd_st(lay.spill_slot(s), XMM0);
                    }
                }
            }
        }
        IrOp::ConstF64(bits) => {
            if let Some(d) = dst_loc {
                match d {
                    Loc::Reg(r) => a.movsd_imm(freg_to_xmm(r), *bits),
                    Loc::Spill(_) => {
                        a.movsd_imm(XMM0, *bits);
                        store_loc(a, d, XMM0);
                    }
                }
            }
        }
        IrOp::ConstI32(v) => {
            if let Some(d) = dst_loc {
                a.movsd_imm(XMM0, (*v as f64).to_bits());
                store_loc(a, d, XMM0);
            }
        }
        IrOp::ConstBool(b) => {
            if let Some(d) = dst_loc {
                let bits = if *b { 1.0f64.to_bits() } else { 0 };
                match d {
                    Loc::Reg(r) => a.movsd_imm(freg_to_xmm(r), bits),
                    Loc::Spill(_) => {
                        a.movsd_imm(XMM0, bits);
                        store_loc(a, d, XMM0);
                    }
                }
            }
        }
        IrOp::ConstUndef => {
            if let Some(d) = dst_loc {
                match d {
                    Loc::Reg(r) => a.movsd_imm(freg_to_xmm(r), 0),
                    Loc::Spill(_) => {
                        a.movsd_imm(XMM0, 0);
                        store_loc(a, d, XMM0);
                    }
                }
            }
        }
        IrOp::Copy(src) => {
            if let Some(d) = dst_loc {
                let s = alloc.loc(*src);
                if d != s {
                    load_loc(a, XMM0, s);
                    store_loc(a, d, XMM0);
                }
            }
        }
        IrOp::FBin(op, lhs, rhs) => {
            let Some(d) = dst_loc else { return };
            match op {
                FBinOp::Add | FBinOp::Sub | FBinOp::Mul | FBinOp::Div => {
                    let l_loc = alloc.loc(*lhs);
                    let r_loc = alloc.loc(*rhs);
                    let r_xmm = get_xmm(a, r_loc, XMM1);
                    // Avoid clobbering `r_xmm` if `d == r_loc`!
                    let dst_xmm = match d {
                        Loc::Reg(r) if freg_to_xmm(r) != r_xmm => {
                            let dx = freg_to_xmm(r);
                            load_loc(a, dx, l_loc);
                            dx
                        }
                        _ => {
                            load_loc(a, XMM0, l_loc);
                            XMM0
                        }
                    };
                    match op {
                        FBinOp::Add => a.addsd(dst_xmm, r_xmm),
                        FBinOp::Sub => a.subsd(dst_xmm, r_xmm),
                        FBinOp::Mul => a.mulsd(dst_xmm, r_xmm),
                        FBinOp::Div => a.divsd(dst_xmm, r_xmm),
                        _ => unreachable!(),
                    }
                    if dst_xmm == XMM0 {
                        store_loc(a, d, XMM0);
                    }
                }
                FBinOp::Rem => {
                    load_loc(a, XMM0, alloc.loc(*lhs));
                    load_loc(a, XMM1, alloc.loc(*rhs));
                    a.call_helper(helpers::rem_addr(), live_mask);
                    store_loc(a, d, XMM0);
                }
                FBinOp::Pow => {
                    load_loc(a, XMM0, alloc.loc(*lhs));
                    load_loc(a, XMM1, alloc.loc(*rhs));
                    a.call_helper(helpers::pow_addr(), live_mask);
                    store_loc(a, d, XMM0);
                }
            }
        }
        IrOp::FNeg(src) => {
            if let Some(d) = dst_loc {
                load_loc(a, XMM0, alloc.loc(*src));
                a.movsd_imm(XMM3, 0x8000_0000_0000_0000);
                a.xorpd(XMM0, XMM3);
                store_loc(a, d, XMM0);
            }
        }
        IrOp::FRemConst { lhs, divisor } => {
            if let Some(d) = dst_loc {
                load_loc(a, XMM0, alloc.loc(*lhs));
                a.frem_pos_int_xmm0(*divisor, live_mask);
                store_loc(a, d, XMM0);
            }
        }
        IrOp::ToInt32(src) => {
            if let Some(d) = dst_loc {
                load_loc(a, XMM0, alloc.loc(*src));
                a.emit_to_int32_xmm0(live_mask);
                a.b(&[0xF2, 0x0F, 0x2A, 0xC0]); // cvtsi2sd xmm0, eax
                store_loc(a, d, XMM0);
            }
        }
        IrOp::I32Bin(op, lhs, rhs) => {
            let Some(d) = dst_loc else { return };
            load_loc(a, XMM0, alloc.loc(*lhs));
            a.emit_to_int32_xmm0(live_mask);
            a.b(&[0x89, 0x83]); // mov [rbx + T2_SCRATCH*8], eax
            a.d32(T2_SCRATCH * 8);
            load_loc(a, XMM0, alloc.loc(*rhs));
            a.emit_to_int32_xmm0(live_mask);
            a.b(&[0x89, 0xC1]); // mov ecx, eax
            a.b(&[0x8B, 0x83]); // mov eax, [rbx + T2_SCRATCH*8]
            a.d32(T2_SCRATCH * 8);
            match op {
                I32BinOp::And => a.b(&[0x21, 0xC8]),       // and eax, ecx
                I32BinOp::Or => a.b(&[0x09, 0xC8]),        // or eax, ecx
                I32BinOp::Xor => a.b(&[0x31, 0xC8]),       // xor eax, ecx
                I32BinOp::Shl => a.b(&[0xD3, 0xE0]),       // shl eax, cl
                I32BinOp::Sar => a.b(&[0xD3, 0xF8]),       // sar eax, cl
                I32BinOp::Shr => a.b(&[0xD3, 0xE8]),       // shr eax, cl
                I32BinOp::Imul => a.b(&[0x0F, 0xAF, 0xC1]), // imul eax, ecx
            }
            if matches!(op, I32BinOp::Shr) {
                a.b(&[0x89, 0xC0]); // zero-extend eax -> rax
                a.b(&[0xF2, 0x48, 0x0F, 0x2A, 0xC0]); // cvtsi2sd xmm0, rax
            } else {
                a.b(&[0xF2, 0x0F, 0x2A, 0xC0]); // cvtsi2sd xmm0, eax
            }
            store_loc(a, d, XMM0);
        }
        IrOp::I32Not(src) => {
            if let Some(d) = dst_loc {
                load_loc(a, XMM0, alloc.loc(*src));
                a.emit_to_int32_xmm0(live_mask);
                a.b(&[0xF7, 0xD0]); // not eax
                a.b(&[0xF2, 0x0F, 0x2A, 0xC0]);
                store_loc(a, d, XMM0);
            }
        }
        IrOp::I32ToF64(src) => {
            if let Some(d) = dst_loc {
                let s = alloc.loc(*src);
                if d != s {
                    load_loc(a, XMM0, s);
                    store_loc(a, d, XMM0);
                }
            }
        }
        IrOp::U32ToF64(src) => {
            if let Some(d) = dst_loc {
                load_loc(a, XMM0, alloc.loc(*src));
                a.emit_to_int32_xmm0(live_mask);
                a.b(&[0x89, 0xC0]); // zero-extend eax -> rax
                a.b(&[0xF2, 0x48, 0x0F, 0x2A, 0xC0]);
                store_loc(a, d, XMM0);
            }
        }
        IrOp::MathUnary(op, src) => {
            let Some(d) = dst_loc else { return };
            match op {
                MathUnaryOp::Sqrt => {
                    let s_xmm = get_xmm(a, alloc.loc(*src), XMM0);
                    match d {
                        Loc::Reg(r) => a.sqrtsd(freg_to_xmm(r), s_xmm),
                        Loc::Spill(_) => {
                            a.sqrtsd(XMM0, s_xmm);
                            store_loc(a, d, XMM0);
                        }
                    }
                }
                MathUnaryOp::Abs => {
                    load_loc(a, XMM0, alloc.loc(*src));
                    a.movsd_imm(XMM3, 0x7FFF_FFFF_FFFF_FFFF);
                    a.andpd(XMM0, XMM3);
                    store_loc(a, d, XMM0);
                }
                MathUnaryOp::Fround => {
                    let s_xmm = get_xmm(a, alloc.loc(*src), XMM0);
                    a.sse_rr(0xF2, 0x5A, XMM0, s_xmm); // cvtsd2ss xmm0, src
                    a.sse_rr(0xF3, 0x5A, XMM0, XMM0); // cvtss2sd xmm0, xmm0
                    store_loc(a, d, XMM0);
                }
                MathUnaryOp::Clz32 => {
                    load_loc(a, XMM0, alloc.loc(*src));
                    a.emit_to_int32_xmm0(live_mask);
                    let is_zero = a.new_label();
                    let done = a.new_label();
                    a.b(&[0x85, 0xC0]); // test eax, eax
                    a.jcc(JE, is_zero);
                    a.b(&[0x0F, 0xBD, 0xC0]); // bsr eax, eax
                    a.b(&[0x83, 0xF0, 0x1F]); // xor eax, 31
                    a.jmp(done);
                    a.bind(is_zero);
                    a.b(&[0xB8]);
                    a.d32(32);
                    a.bind(done);
                    a.b(&[0xF2, 0x0F, 0x2A, 0xC0]); // cvtsi2sd xmm0, eax
                    store_loc(a, d, XMM0);
                }
                MathUnaryOp::Floor => {
                    load_loc(a, XMM0, alloc.loc(*src));
                    a.call_helper(helpers::math_floor_addr(), live_mask);
                    store_loc(a, d, XMM0);
                }
                MathUnaryOp::Ceil => {
                    load_loc(a, XMM0, alloc.loc(*src));
                    a.call_helper(helpers::math_ceil_addr(), live_mask);
                    store_loc(a, d, XMM0);
                }
                MathUnaryOp::Trunc => {
                    load_loc(a, XMM0, alloc.loc(*src));
                    a.call_helper(helpers::math_trunc_addr(), live_mask);
                    store_loc(a, d, XMM0);
                }
                MathUnaryOp::Round => {
                    load_loc(a, XMM0, alloc.loc(*src));
                    a.call_helper(helpers::math_round_addr(), live_mask);
                    store_loc(a, d, XMM0);
                }
            }
        }
        IrOp::MathBinary(op, lhs, rhs) => {
            let Some(d) = dst_loc else { return };
            match op {
                MathBinaryOp::Imul => {
                    load_loc(a, XMM0, alloc.loc(*lhs));
                    a.emit_to_int32_xmm0(live_mask);
                    a.b(&[0x89, 0x83]);
                    a.d32(T2_SCRATCH * 8);
                    load_loc(a, XMM0, alloc.loc(*rhs));
                    a.emit_to_int32_xmm0(live_mask);
                    a.b(&[0x0F, 0xAF, 0x83]); // imul eax, [rbx + T2_SCRATCH*8]
                    a.d32(T2_SCRATCH * 8);
                    a.b(&[0xF2, 0x0F, 0x2A, 0xC0]);
                    store_loc(a, d, XMM0);
                }
                MathBinaryOp::Min => {
                    load_loc(a, XMM0, alloc.loc(*lhs));
                    load_loc(a, XMM1, alloc.loc(*rhs));
                    a.call_helper(helpers::math_min_addr(), live_mask);
                    store_loc(a, d, XMM0);
                }
                MathBinaryOp::Max => {
                    load_loc(a, XMM0, alloc.loc(*lhs));
                    load_loc(a, XMM1, alloc.loc(*rhs));
                    a.call_helper(helpers::math_max_addr(), live_mask);
                    store_loc(a, d, XMM0);
                }
                MathBinaryOp::Pow => {
                    load_loc(a, XMM0, alloc.loc(*lhs));
                    load_loc(a, XMM1, alloc.loc(*rhs));
                    a.call_helper(helpers::pow_addr(), live_mask);
                    store_loc(a, d, XMM0);
                }
            }
        }
        IrOp::CmpF64(cond, lhs, rhs) => {
            let Some(d) = dst_loc else { return };
            let l_xmm = get_xmm(a, alloc.loc(*lhs), XMM0);
            let r_xmm = get_xmm(a, alloc.loc(*rhs), XMM1);
            let t = a.new_label();
            let done = a.new_label();
            a.br_cmp(l_xmm, r_xmm, *cond, true, t);
            a.movsd_imm(XMM0, 0);
            a.jmp(done);
            a.bind(t);
            a.movsd_imm(XMM0, 1.0f64.to_bits());
            a.bind(done);
            store_loc(a, d, XMM0);
        }
        IrOp::IsTruthy(src) => {
            let Some(d) = dst_loc else { return };
            let s_xmm = get_xmm(a, alloc.loc(*src), XMM0);
            let t = a.new_label();
            let done = a.new_label();
            a.br_truthy(s_xmm, true, t);
            a.movsd_imm(XMM0, 0);
            a.jmp(done);
            a.bind(t);
            a.movsd_imm(XMM0, 1.0f64.to_bits());
            a.bind(done);
            store_loc(a, d, XMM0);
        }
        IrOp::BoolNot(src) => {
            let Some(d) = dst_loc else { return };
            let s_xmm = get_xmm(a, alloc.loc(*src), XMM0);
            let t = a.new_label();
            let done = a.new_label();
            a.br_truthy(s_xmm, false, t);
            a.movsd_imm(XMM0, 0);
            a.jmp(done);
            a.bind(t);
            a.movsd_imm(XMM0, 1.0f64.to_bits());
            a.bind(done);
            store_loc(a, d, XMM0);
        }
        IrOp::TaLoad { binding, kind, idx, deopt } => {
            load_loc(a, XMM0, alloc.loc(*idx));
            a.ta_load(*kind, lay.ta_ptr_slot(*binding), lay.ta_len_slot(*binding), deopt_labels[*deopt as usize]);
            if let Some(d) = dst_loc {
                store_loc(a, d, XMM0);
            }
        }
        IrOp::TaStore { binding, kind, idx, val, deopt } => {
            load_loc(a, XMM0, alloc.loc(*val));
            load_loc(a, XMM1, alloc.loc(*idx));
            a.ta_store(*kind, lay.ta_ptr_slot(*binding), lay.ta_len_slot(*binding), deopt_labels[*deopt as usize], live_mask);
        }
        IrOp::TaLength { binding } => {
            if let Some(d) = dst_loc {
                a.b(&[0x48, 0x8B, 0x83]); // mov rax, [rbx + len_off]
                a.d32(lay.ta_len_slot(*binding) * 8);
                a.b(&[0xF2, 0x48, 0x0F, 0x2A, 0xC0]); // cvtsi2sd xmm0, rax
                store_loc(a, d, XMM0);
            }
        }
        IrOp::CallSelf { args, .. } => {
            // Save caller's active regs + check recursion depth & budget.
            let bail_depth = a.new_label();
            let ok_depth = a.new_label();
            a.movsd_ld(XMM0, T2_DEPTH);
            a.movsd_imm(XMM1, 0);
            a.br_cmp(XMM0, XMM1, Cond::Le, true, bail_depth);
            a.b(&[0x49, 0x83, 0xEC, 0x01]); // sub r12, 1
            a.jcc(JE, bail_depth);
            a.jmp(ok_depth);
            a.bind(bail_depth);
            a.buf.push(0xB8);
            a.d32(T2_STATUS_DEOPT);
            a.b(&[0x48, 0x83, 0xC4, 0x08, 0xC3]);
            a.bind(ok_depth);

            a.save_live_regs(live_mask);
            let frame_bytes = (lay.frame_len * 8) as i32;
            // Write child depth & args into child frame `[rbx + frame_bytes]`.
            a.movsd_ld(XMM0, T2_DEPTH);
            a.movsd_imm(XMM1, 1.0f64.to_bits());
            a.subsd(XMM0, XMM1);
            a.movsd_st(lay.frame_len + T2_DEPTH, XMM0);
            for (i, &av) in args.iter().enumerate() {
                load_loc(a, XMM0, alloc.loc(av));
                a.movsd_st(lay.frame_len + lay.arg_slot(i as u32), XMM0);
            }
            // Shift rbx += frame_bytes, call body_entry, shift rbx -= frame_bytes.
            a.b(&[0x48, 0x81, 0xC3]); // add rbx, imm32
            a.d32(frame_bytes as u32);
            a.call_label(body_entry);
            a.b(&[0x48, 0x81, 0xEB]); // sub rbx, imm32
            a.d32(frame_bytes as u32);
            // Propagate non-zero status (e.g. DEOPT).
            let ok_ret = a.new_label();
            a.b(&[0x85, 0xC0]); // test eax, eax
            a.jcc(JE, ok_ret);
            a.b(&[0x48, 0x83, 0xC4, 0x08, 0xC3]);
            a.bind(ok_ret);

            a.restore_live_regs(live_mask);
            a.movsd_ld(XMM0, lay.frame_len + T2_RET);
            if let Some(d) = dst_loc {
                store_loc(a, d, XMM0);
            }
        }
        IrOp::BudgetCheck { resume_id, is_self_rec } => {
            let cont = a.new_label();
            a.b(&[0x49, 0x83, 0xEC, 0x01]); // sub r12, 1
            a.jcc(JNE, cont);
            if *is_self_rec {
                a.buf.push(0xB8);
                a.d32(T2_STATUS_DEOPT);
                a.b(&[0x48, 0x83, 0xC4, 0x08, 0xC3]);
            } else {
                // Cold budget pause: save pinned registers and return `BUDGET | (resume_id << 8)`.
                a.save_live_regs(live_mask);
                let base_status = if func.is_osr { T2_OSR_BUDGET } else { T2_STATUS_BUDGET };
                a.epilogue_imm(base_status | (*resume_id << 8));
            }
            a.bind(cont);
        }
        _ => {}
    }
}
