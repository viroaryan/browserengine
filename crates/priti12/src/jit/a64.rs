//! ARM64 (AAPCS64) back end of the macro-assembler.
//!
//! Register use: `x19` holds the frame pointer and `x20` the back-edge budget (both
//! callee-saved), `d0..d2` are `F0..F2`, `d3` is a private scratch, `w0`/`w1` are
//! `I0`/`I1`, and `x9` is the scratch for immediates and call targets. Frame slots are
//! addressed as `[x19, #slot*8]`, so a frame has at most 4096 slots.

use super::masm::{Cond, F, FOp, IOp, Label, Masm};

pub struct A64 {
    code: Vec<u32>,
    labels: Vec<Option<usize>>,
    /// `(instruction index, label, is a conditional branch)`.
    fixups: Vec<(usize, Label, bool)>,
}

impl Default for A64 {
    fn default() -> Self {
        Self::new()
    }
}

/// Condition codes.
const EQ: u32 = 0;
const NE: u32 = 1;
const MI: u32 = 4;
const PL: u32 = 5;
const VS: u32 = 6;
const HI: u32 = 8;
const LS: u32 = 9;
const GE: u32 = 10;
const LT: u32 = 11;
const GT: u32 = 12;
const LE: u32 = 13;

const X0: u32 = 0;
const X9: u32 = 9;
const X19: u32 = 19;
const X20: u32 = 20;
const D3: u32 = 3;

/// The slot number as the scaled 12-bit immediate of a 64-bit load or store.
fn imm12(slot: u32) -> u32 {
    assert!(slot < 4096, "JIT frame slot out of range for ARM64 addressing");
    slot
}

impl A64 {
    pub fn new() -> A64 {
        A64 { code: Vec::with_capacity(512), labels: Vec::new(), fixups: Vec::new() }
    }

    fn i(&mut self, w: u32) {
        self.code.push(w);
    }

    /// `mov xd, #v` with `movz` and `movk` for each non-zero half-word.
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
        if first {
            // v == 0 (unreachable given the hw == 3 case above, kept for clarity)
            self.i(0xD280_0000 | d);
        }
    }

    fn bcond(&mut self, cond: u32, l: Label) {
        self.fixups.push((self.code.len(), l, true));
        self.i(0x5400_0000 | cond);
    }

    fn fcmp(&mut self, a: u32, b: u32) {
        self.i(0x1E60_2000 | (b << 16) | (a << 5));
    }

    fn exit_seq(&mut self, status: u32) {
        assert!(status <= 0xffff);
        self.i(0x5280_0000 | (status << 5)); // movz w0, #status
        self.i(0xA941_53F3); // ldp x19, x20, [sp, #16]
        self.i(0xA8C2_7BFD); // ldp x29, x30, [sp], #32
        self.i(0xD65F_03C0); // ret
    }
}

impl Masm for A64 {
    fn new_label(&mut self) -> Label {
        self.labels.push(None);
        Label(self.labels.len() as u32 - 1)
    }

    fn bind(&mut self, l: Label) {
        debug_assert!(self.labels[l.0 as usize].is_none(), "label bound twice");
        self.labels[l.0 as usize] = Some(self.code.len());
    }

    fn prologue(&mut self, budget_slot: u32) {
        self.i(0xA9BE_7BFD); // stp x29, x30, [sp, #-32]!
        self.i(0x9100_03FD); // mov x29, sp
        self.i(0xA901_53F3); // stp x19, x20, [sp, #16]
        self.i(0xAA00_03F3); // mov x19, x0
        self.i(0xF940_0000 | (imm12(budget_slot) << 10) | (X19 << 5) | X20); // ldr x20, [x19, #off]
    }

    fn dispatch_resume(&mut self, id: u32, l: Label) {
        assert!(id < 4096);
        self.i(0x7100_001F | (id << 10) | (1 << 5)); // cmp w1, #id
        self.bcond(EQ, l);
    }

    fn exit(&mut self, status: u32) {
        self.exit_seq(status);
    }

    fn ld(&mut self, r: F, slot: u32) {
        self.i(0xFD40_0000 | (imm12(slot) << 10) | (X19 << 5) | r as u32);
    }

    fn st(&mut self, slot: u32, r: F) {
        self.i(0xFD00_0000 | (imm12(slot) << 10) | (X19 << 5) | r as u32);
    }

    fn ld_imm(&mut self, r: F, v: f64) {
        self.mov_imm(X9, v.to_bits());
        self.i(0x9E67_0000 | (X9 << 5) | r as u32); // fmov dR, x9
    }

    fn fbin(&mut self, op: FOp, d: F, s: F) {
        let base = match op {
            FOp::Add => 0x1E60_2800,
            FOp::Sub => 0x1E60_3800,
            FOp::Mul => 0x1E60_0800,
            FOp::Div => 0x1E60_1800,
        };
        self.i(base | ((s as u32) << 16) | ((d as u32) << 5) | d as u32);
    }

    fn fneg(&mut self, r: F) {
        self.i(0x1E61_4000 | ((r as u32) << 5) | r as u32);
    }

    fn jmp(&mut self, l: Label) {
        self.fixups.push((self.code.len(), l, false));
        self.i(0x1400_0000);
    }

    fn br_cmp(&mut self, a: F, b: F, cond: Cond, when: bool, l: Label) {
        // After fcmp an unordered result sets N=0 Z=0 C=1 V=1; each code below is
        // false on unordered when `when` is true (except NE) and true when it is false.
        self.fcmp(a as u32, b as u32);
        let cc = match (cond, when) {
            (Cond::Lt, true) => MI,
            (Cond::Lt, false) => PL,
            (Cond::Le, true) => LS,
            (Cond::Le, false) => HI,
            (Cond::Gt, true) => GT,
            (Cond::Gt, false) => LE,
            (Cond::Ge, true) => GE,
            (Cond::Ge, false) => LT,
            (Cond::Eq, true) | (Cond::Ne, false) => EQ,
            (Cond::Eq, false) | (Cond::Ne, true) => NE,
        };
        self.bcond(cc, l);
    }

    fn br_f0_truthiness(&mut self, truthy: bool, l: Label) {
        self.i(0x1E60_2008); // fcmp d0, #0.0
        if truthy {
            self.i(0x5400_0000 | (3 << 5) | EQ); // b.eq +12 (falsy: skip)
            self.i(0x5400_0000 | (2 << 5) | VS); // b.vs +8
            self.jmp(l);
        } else {
            self.bcond(EQ, l);
            self.bcond(VS, l);
        }
    }

    fn call_f2(&mut self, addr: usize) {
        self.mov_imm(X9, addr as u64);
        self.i(0xD63F_0000 | (X9 << 5)); // blr x9
    }

    fn to_int32(&mut self, slow: usize) {
        // fcvtzs saturates to i64::MIN or i64::MAX for infinities and |x| >= 2^63
        // (NaN gives 0, which is already right); below that, the low 32 bits are
        // exactly ToInt32(x).
        let call = self.new_label();
        let done = self.new_label();
        self.i(0x9E78_0000 | X0); // fcvtzs x0, d0
        self.mov_imm(X9, i64::MAX as u64);
        self.i(0xEB09_001F); // cmp x0, x9
        self.bcond(EQ, call);
        self.mov_imm(X9, i64::MIN as u64);
        self.i(0xEB09_001F); // cmp x0, x9
        self.bcond(NE, done);
        self.bind(call);
        self.mov_imm(X9, slow as u64);
        self.i(0xD63F_0000 | (X9 << 5)); // blr x9
        self.bind(done);
    }

    fn spill_i0(&mut self, slot: u32) {
        self.i(0xF900_0000 | (imm12(slot) << 10) | (X19 << 5) | X0); // str x0, [x19, #off]
    }

    fn unspill_i0(&mut self, slot: u32) {
        self.i(0xF940_0000 | (imm12(slot) << 10) | (X19 << 5) | X0); // ldr x0, [x19, #off]
    }

    fn mov_i1_i0(&mut self) {
        self.i(0x2A00_03E1); // mov w1, w0
    }

    fn ibin(&mut self, op: IOp) {
        self.i(match op {
            IOp::And => 0x0A01_0000, // and w0, w0, w1
            IOp::Or => 0x2A01_0000,  // orr w0, w0, w1
            IOp::Xor => 0x4A01_0000, // eor w0, w0, w1
            IOp::Shl => 0x1AC1_2000, // lsl w0, w0, w1
            IOp::Sar => 0x1AC1_2800, // asr w0, w0, w1
            IOp::Shr => 0x1AC1_2400, // lsr w0, w0, w1
        });
    }

    fn inot(&mut self) {
        self.i(0x2A20_03E0); // mvn w0, w0
    }

    fn i0_to_f0(&mut self, signed: bool) {
        self.i(if signed { 0x1E62_0000 } else { 0x1E63_0000 }); // scvtf / ucvtf d0, w0
    }

    fn budget_tick(&mut self, status: u32) {
        self.i(0xF100_0000 | (1 << 10) | (X20 << 5) | X20); // subs x20, x20, #1
        self.i(0x5400_0000 | (5 << 5) | NE); // b.ne over the 4-instruction exit
        self.exit_seq(status);
    }

    fn finish(mut self) -> Vec<u8> {
        for (at, l, cond) in std::mem::take(&mut self.fixups) {
            let target = self.labels[l.0 as usize].expect("unbound label");
            let rel = target as i64 - at as i64;
            if cond {
                assert!((-(1 << 18)..(1 << 18)).contains(&rel), "branch out of range");
                self.code[at] |= ((rel as u32) & 0x7FFFF) << 5;
            } else {
                assert!((-(1 << 25)..(1 << 25)).contains(&rel), "branch out of range");
                self.code[at] |= (rel as u32) & 0x3FF_FFFF;
            }
        }
        let _ = D3;
        self.code.iter().flat_map(|w| w.to_le_bytes()).collect()
    }
}
