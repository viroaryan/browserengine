//! The macro-assembler interface the code generator targets, implemented for x86-64
//! ([`super::x64`]) and ARM64 ([`super::a64`]).
//!
//! Compiled code keeps every JS value in an `f64` slot of the frame (booleans as 0.0
//! and 1.0) and uses a few fixed scratch registers: three floating-point registers
//! `F0..F2` and two 32-bit integer registers `I0`, `I1`. Helper calls take `F0`, `F1`
//! and return in `F0` (or `I0` for the int32 helper), and clobber every scratch
//! register, so the generator reloads from the frame after a call.

/// A floating-point scratch register.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum F {
    F0 = 0,
    F1 = 1,
    F2 = 2,
}

/// A comparison with JS semantics: false whenever either side is NaN, except `Ne`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Cond {
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FOp {
    Add,
    Sub,
    Mul,
    Div,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IOp {
    And,
    Or,
    Xor,
    Shl,
    Sar,
    Shr,
}

/// TypedArray element kinds supported directly in JIT code.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum TaKind {
    Uint8,
    Int32,
    Uint32,
    Float32,
    Float64,
}

/// A position in the code, bound once and jumped to any number of times.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Label(pub u32);

pub trait Masm {
    fn new_label(&mut self) -> Label;
    fn bind(&mut self, l: Label);
    /// Function entry: saves callee-saved registers, keeps the frame pointer and loads
    /// the back-edge budget from slot `budget_slot`.
    fn prologue(&mut self, budget_slot: u32);
    /// Jumps to `l` when the resume argument equals `id`.
    fn dispatch_resume(&mut self, id: u32, l: Label);
    /// Returns `status` to the caller.
    fn exit(&mut self, status: u32);
    fn ld(&mut self, r: F, slot: u32);
    fn st(&mut self, slot: u32, r: F);
    fn ld_imm(&mut self, r: F, v: f64);
    /// `d = d op s`.
    fn fbin(&mut self, op: FOp, d: F, s: F);
    fn fneg(&mut self, r: F);
    fn jmp(&mut self, l: Label);
    /// Jumps to `l` when `(a cond b) == when`.
    fn br_cmp(&mut self, a: F, b: F, cond: Cond, when: bool, l: Label);
    /// Jumps to `l` when `F0`, as a JS number, is falsy (0, -0 or NaN), or truthy.
    fn br_f0_truthiness(&mut self, truthy: bool, l: Label);
    /// Calls `extern "C" fn(f64, f64) -> f64` at `addr` with `F0`, `F1`; result in `F0`.
    fn call_f2(&mut self, addr: usize);
    /// `I0 = ToInt32(F0)`, calling `slow` (`extern "C" fn(f64) -> i32`) when the
    /// inline truncation cannot be used.
    fn to_int32(&mut self, slow: usize);
    /// Stores `I0` (as raw bits) into `slot`, or loads `I0` back from it.
    fn spill_i0(&mut self, slot: u32);
    fn unspill_i0(&mut self, slot: u32);
    /// `I1 = I0`.
    fn mov_i1_i0(&mut self);
    /// `I0 = I0 op I1` (shift counts use the low 5 bits).
    fn ibin(&mut self, op: IOp);
    fn inot(&mut self);
    /// `F0 = I0` read as an int32 (`signed`) or a uint32.
    fn i0_to_f0(&mut self, signed: bool);
    /// Counts one loop iteration; when the budget runs out, returns `status`.
    fn budget_tick(&mut self, status: u32);
    /// Fast exact `F0 = F0 % divisor` for positive finite integer `divisor` (`1 <= divisor <= i32::MAX`),
    /// falling back to `slow` (`extern "sysv64"/"C" fn(f64, f64) -> f64`) for `<= 0`, non-integers, or NaN/Inf.
    fn frem_pos_int(&mut self, divisor: i64, slow: usize);
    /// Inner callable body prologue/epilogue for self-recursive JIT functions.
    fn inner_prologue(&mut self);
    fn inner_ret(&mut self, status: u32);
    fn inner_ret_reg(&mut self);
    /// Outer epilogue returning the status already held in the return register (`eax`/`w0`).
    fn exit_status_reg(&mut self);
    /// Direct native `call`/`bl` to an internal label.
    fn call_label(&mut self, l: Label);
    /// Adjusts the frame pointer register by `delta_bytes` (signed).
    fn shift_frame(&mut self, delta_bytes: i32);
    /// Branches to `l` when the return status register (`eax`/`w0`) is non-zero.
    fn br_status_ne_zero(&mut self, l: Label);
    /// Decrements the budget counter and jumps to `l` when it hits zero.
    fn br_budget_exhausted(&mut self, l: Label);
    /// Bounds-checked TypedArray read: index in `F0`, result in `F0`; jumps to `bail` on
    /// negative, fractional, NaN/Inf, or out-of-bounds index.
    fn ta_load(&mut self, kind: TaKind, ptr_slot: u32, len_slot: u32, bail: Label);
    /// Bounds-checked TypedArray write: value in `F0`, index in `F1`; jumps to `bail` on
    /// negative, fractional, NaN/Inf, or out-of-bounds index without modifying memory.
    fn ta_store(&mut self, kind: TaKind, ptr_slot: u32, len_slot: u32, spill_slot: u32, bail: Label, to_i32_slow: usize);
    /// Resolves jumps and returns the machine code.
    fn finish(self) -> Vec<u8>;
}

/// Byte offset of `slot` in the frame.
pub fn slot_off(slot: u32) -> u32 {
    slot * 8
}
