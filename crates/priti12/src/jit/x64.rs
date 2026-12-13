//! x86-64 (System V ABI) back end of the macro-assembler.
//!
//! Register use: `rbx` holds the frame pointer, `r12` the back-edge budget,
//! `xmm0..xmm2` are `F0..F2`, `xmm3` is a private scratch, `eax`/`ecx` are `I0`/`I1`,
//! and `rax` doubles as the scratch for immediates and call targets. Memory operands
//! are always `[rbx + disp32]`.

use super::masm::{Cond, F, FOp, IOp, Label, Masm, TaKind, slot_off};

pub struct X64 {
    buf: Vec<u8>,
    labels: Vec<Option<usize>>,
    /// `(offset of a rel32 field, label)`.
    fixups: Vec<(usize, Label)>,
}

impl Default for X64 {
    fn default() -> Self {
        Self::new()
    }
}

impl X64 {
    pub fn new() -> X64 {
        X64 { buf: Vec::with_capacity(1024), labels: Vec::new(), fixups: Vec::new() }
    }

    fn b(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    fn d32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    /// `prefix.. 0F op` with ModRM `[rbx + disp32]` and register `r`.
    fn mem_op(&mut self, prefix: &[u8], op: &[u8], r: u8, slot: u32) {
        self.b(prefix);
        self.b(op);
        self.b(&[0x80 | (r << 3) | 3]);
        self.d32(slot_off(slot));
    }

    fn mov_rax_imm(&mut self, v: u64) {
        self.b(&[0x48, 0xB8]);
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    /// `jcc rel32` (`cc` is the second opcode byte, 0x80..0x8F) to `l`.
    fn jcc(&mut self, cc: u8, l: Label) {
        self.b(&[0x0F, cc]);
        self.fixups.push((self.buf.len(), l));
        self.d32(0);
    }

    fn ucomisd(&mut self, a: F, b: F) {
        self.b(&[0x66, 0x0F, 0x2E, 0xC0 | ((a as u8) << 3) | b as u8]);
    }

    fn exit_seq(&mut self, status: u32) {
        self.b(&[0xB8]);
        self.d32(status);
        self.b(&[0x48, 0x83, 0xC4, 0x08]); // add rsp, 8
        self.b(&[0x41, 0x5C]); // pop r12
        self.b(&[0x5B]); // pop rbx
        self.b(&[0xC3]); // ret
    }
}

const JA: u8 = 0x87;
const JAE: u8 = 0x83;
const JB: u8 = 0x82;
const JBE: u8 = 0x86;
const JE: u8 = 0x84;
const JNE: u8 = 0x85;
const JS: u8 = 0x88;
const JP: u8 = 0x8A;

impl Masm for X64 {
    fn new_label(&mut self) -> Label {
        self.labels.push(None);
        Label(self.labels.len() as u32 - 1)
    }

    fn bind(&mut self, l: Label) {
        debug_assert!(self.labels[l.0 as usize].is_none(), "label bound twice");
        self.labels[l.0 as usize] = Some(self.buf.len());
    }

    fn prologue(&mut self, budget_slot: u32) {
        self.b(&[0x53]); // push rbx
        self.b(&[0x41, 0x54]); // push r12
        self.b(&[0x48, 0x83, 0xEC, 0x08]); // sub rsp, 8 (16-byte alignment for calls)
        self.b(&[0x48, 0x89, 0xFB]); // mov rbx, rdi
        self.b(&[0x4C, 0x8B, 0xA3]); // mov r12, [rbx + disp32]
        self.d32(slot_off(budget_slot));
    }

    fn dispatch_resume(&mut self, id: u32, l: Label) {
        self.b(&[0x81, 0xFE]); // cmp esi, imm32
        self.d32(id);
        self.jcc(JE, l);
    }

    fn exit(&mut self, status: u32) {
        self.exit_seq(status);
    }

    fn ld(&mut self, r: F, slot: u32) {
        self.mem_op(&[0xF2, 0x0F], &[0x10], r as u8, slot);
    }

    fn st(&mut self, slot: u32, r: F) {
        self.mem_op(&[0xF2, 0x0F], &[0x11], r as u8, slot);
    }

    fn ld_imm(&mut self, r: F, v: f64) {
        self.mov_rax_imm(v.to_bits());
        self.b(&[0x66, 0x48, 0x0F, 0x6E, 0xC0 | ((r as u8) << 3)]); // movq xmmR, rax
    }

    fn fbin(&mut self, op: FOp, d: F, s: F) {
        let opc = match op {
            FOp::Add => 0x58,
            FOp::Mul => 0x59,
            FOp::Sub => 0x5C,
            FOp::Div => 0x5E,
        };
        self.b(&[0xF2, 0x0F, opc, 0xC0 | ((d as u8) << 3) | s as u8]);
    }

    fn fneg(&mut self, r: F) {
        self.mov_rax_imm(0x8000_0000_0000_0000);
        self.b(&[0x66, 0x48, 0x0F, 0x6E, 0xD8]); // movq xmm3, rax
        self.b(&[0x66, 0x0F, 0x57, 0xC3 | ((r as u8) << 3)]); // xorpd xmmR, xmm3
    }

    fn jmp(&mut self, l: Label) {
        self.b(&[0xE9]);
        self.fixups.push((self.buf.len(), l));
        self.d32(0);
    }

    fn br_cmp(&mut self, a: F, b: F, cond: Cond, when: bool, l: Label) {
        // ucomisd x, y: CF=1 if x < y or unordered, ZF=1 if equal or unordered, PF=1
        // if unordered. "above" (CF=0, ZF=0) is therefore an ordered strict greater.
        match (cond, when) {
            (Cond::Lt, w) => {
                self.ucomisd(b, a);
                self.jcc(if w { JA } else { JBE }, l);
            }
            (Cond::Le, w) => {
                self.ucomisd(b, a);
                self.jcc(if w { JAE } else { JB }, l);
            }
            (Cond::Gt, w) => {
                self.ucomisd(a, b);
                self.jcc(if w { JA } else { JBE }, l);
            }
            (Cond::Ge, w) => {
                self.ucomisd(a, b);
                self.jcc(if w { JAE } else { JB }, l);
            }
            (Cond::Eq, true) | (Cond::Ne, false) => {
                self.ucomisd(a, b);
                self.b(&[0x7A, 0x06]); // jp over the je below (unordered is not equal)
                self.jcc(JE, l);
            }
            (Cond::Eq, false) | (Cond::Ne, true) => {
                self.ucomisd(a, b);
                self.jcc(JNE, l);
                self.jcc(JP, l);
            }
        }
    }

    fn br_f0_truthiness(&mut self, truthy: bool, l: Label) {
        self.b(&[0x66, 0x0F, 0x57, 0xDB]); // xorpd xmm3, xmm3
        self.b(&[0x66, 0x0F, 0x2E, 0xC3]); // ucomisd xmm0, xmm3: ZF=1 for 0, -0 and NaN
        self.jcc(if truthy { JNE } else { JE }, l);
    }

    fn call_f2(&mut self, addr: usize) {
        self.mov_rax_imm(addr as u64);
        self.b(&[0xFF, 0xD0]); // call rax
    }

    fn to_int32(&mut self, slow: usize) {
        // cvttsd2si gives 0x8000000000000000 for NaN, infinities and |x| >= 2^63;
        // otherwise its low 32 bits are exactly ToInt32(x).
        self.b(&[0xF2, 0x48, 0x0F, 0x2C, 0xC0]); // cvttsd2si rax, xmm0
        self.b(&[0x48, 0xB9]); // mov rcx, imm64
        self.buf.extend_from_slice(&0x8000_0000_0000_0000u64.to_le_bytes());
        self.b(&[0x48, 0x39, 0xC8]); // cmp rax, rcx
        self.b(&[0x75, 0x0C]); // jne over the 12-byte slow call
        self.mov_rax_imm(slow as u64);
        self.b(&[0xFF, 0xD0]); // call rax
    }

    fn spill_i0(&mut self, slot: u32) {
        self.b(&[0x48, 0x89, 0x83]); // mov [rbx + disp32], rax
        self.d32(slot_off(slot));
    }

    fn unspill_i0(&mut self, slot: u32) {
        self.b(&[0x48, 0x8B, 0x83]); // mov rax, [rbx + disp32]
        self.d32(slot_off(slot));
    }

    fn mov_i1_i0(&mut self) {
        self.b(&[0x89, 0xC1]); // mov ecx, eax
    }

    fn ibin(&mut self, op: IOp) {
        match op {
            IOp::And => self.b(&[0x21, 0xC8]),
            IOp::Or => self.b(&[0x09, 0xC8]),
            IOp::Xor => self.b(&[0x31, 0xC8]),
            IOp::Shl => self.b(&[0xD3, 0xE0]),
            IOp::Sar => self.b(&[0xD3, 0xF8]),
            IOp::Shr => self.b(&[0xD3, 0xE8]),
        }
    }

    fn inot(&mut self) {
        self.b(&[0xF7, 0xD0]); // not eax
    }

    fn i0_to_f0(&mut self, signed: bool) {
        if signed {
            self.b(&[0xF2, 0x0F, 0x2A, 0xC0]); // cvtsi2sd xmm0, eax
        } else {
            self.b(&[0x89, 0xC0]); // mov eax, eax (zero-extends into rax)
            self.b(&[0xF2, 0x48, 0x0F, 0x2A, 0xC0]); // cvtsi2sd xmm0, rax
        }
    }

    fn budget_tick(&mut self, status: u32) {
        self.b(&[0x49, 0xFF, 0xCC]); // dec r12
        self.b(&[0x75, 0x0D]); // jnz over the 13-byte exit sequence
        self.exit_seq(status);
    }

    fn frem_pos_int(&mut self, divisor: i64, slow: usize) {
        let slow_l = self.new_label();
        let done_l = self.new_label();
        self.b(&[0xF2, 0x48, 0x0F, 0x2C, 0xC0]); // cvttsd2si rax, xmm0
        self.b(&[0x48, 0x85, 0xC0]); // test rax, rax
        self.jcc(0x8E, slow_l); // jle slow_l (<= 0, -0.0, NaN/Inf/overflow)
        self.b(&[0xF2, 0x48, 0x0F, 0x2A, 0xD8]); // cvtsi2sd xmm3, rax
        self.b(&[0x66, 0x0F, 0x2E, 0xC3]); // ucomisd xmm0, xmm3
        self.jcc(JNE, slow_l);
        self.jcc(JP, slow_l);
        if divisor == 1 {
            self.b(&[0x66, 0x0F, 0x57, 0xC0]); // xorpd xmm0, xmm0
        } else {
            // Exact Lemire magic-multiplier modulo for 0 < x < 2^32 and 2 <= d <= i32::MAX:
            // q = high64(x * ceil(2^64 / d)) == x / d, rem = x - q * d (zero hardware `div`).
            let big_l = self.new_label();
            self.b(&[0x48, 0x89, 0xC1]); // mov rcx, rax
            self.b(&[0x48, 0xC1, 0xE9, 0x20]); // shr rcx, 32
            self.jcc(JNE, big_l); // x >= 2^32 -> hardware div fallback
            let d = divisor as u128;
            let magic = (((1u128 << 64) + d - 1) / d) as u64;
            self.b(&[0x49, 0x89, 0xC0]); // mov r8, rax (save x)
            self.b(&[0x48, 0xB9]); // mov rcx, magic
            self.buf.extend_from_slice(&magic.to_le_bytes());
            self.b(&[0x48, 0xF7, 0xE1]); // mul rcx -> rdx = high64(x * magic) = q
            self.b(&[0x48, 0x69, 0xD2]); // imul rdx, rdx, imm32 (divisor)
            self.d32(divisor as u32);
            self.b(&[0x49, 0x29, 0xD0]); // sub r8, rdx -> r8 = x - q * d
            self.b(&[0xF2, 0x49, 0x0F, 0x2A, 0xC0]); // cvtsi2sd xmm0, r8
            self.jmp(done_l);
            self.bind(big_l);
            self.b(&[0x31, 0xD2]); // xor edx, edx
            self.b(&[0x48, 0xB9]); // mov rcx, divisor
            self.buf.extend_from_slice(&(divisor as u64).to_le_bytes());
            self.b(&[0x48, 0xF7, 0xF1]); // div rcx
            self.b(&[0xF2, 0x48, 0x0F, 0x2A, 0xC2]); // cvtsi2sd xmm0, rdx
        }
        self.jmp(done_l);
        self.bind(slow_l);
        self.ld_imm(F::F1, divisor as f64);
        self.call_f2(slow);
        self.bind(done_l);
    }

    fn inner_prologue(&mut self) {
        self.b(&[0x48, 0x83, 0xEC, 0x08]); // sub rsp, 8 (keep 16B alignment after call)
    }

    fn inner_ret(&mut self, status: u32) {
        self.b(&[0xB8]);
        self.d32(status);
        self.b(&[0x48, 0x83, 0xC4, 0x08, 0xC3]); // add rsp, 8; ret
    }

    fn inner_ret_reg(&mut self) {
        self.b(&[0x48, 0x83, 0xC4, 0x08, 0xC3]); // add rsp, 8; ret
    }

    fn exit_status_reg(&mut self) {
        self.b(&[0x48, 0x83, 0xC4, 0x08]); // add rsp, 8
        self.b(&[0x41, 0x5C]); // pop r12
        self.b(&[0x5B]); // pop rbx
        self.b(&[0xC3]); // ret
    }

    fn call_label(&mut self, l: Label) {
        self.b(&[0xE8]); // call rel32
        self.fixups.push((self.buf.len(), l));
        self.d32(0);
    }

    fn shift_frame(&mut self, delta_bytes: i32) {
        if delta_bytes >= 0 {
            self.b(&[0x48, 0x81, 0xC3]); // add rbx, imm32
            self.d32(delta_bytes as u32);
        } else {
            self.b(&[0x48, 0x81, 0xEB]); // sub rbx, imm32
            self.d32((-delta_bytes) as u32);
        }
    }

    fn br_status_ne_zero(&mut self, l: Label) {
        self.b(&[0x85, 0xC0]); // test eax, eax
        self.jcc(JNE, l);
    }

    fn br_budget_exhausted(&mut self, l: Label) {
        self.b(&[0x49, 0xFF, 0xCC]); // dec r12
        self.jcc(JE, l);
    }

    fn ta_load(&mut self, kind: TaKind, ptr_slot: u32, len_slot: u32, bail: Label) {
        self.b(&[0xF2, 0x48, 0x0F, 0x2C, 0xC0]); // cvttsd2si rax, xmm0
        self.b(&[0x48, 0x85, 0xC0]); // test rax, rax
        self.jcc(JS, bail);
        self.b(&[0xF2, 0x48, 0x0F, 0x2A, 0xD8]); // cvtsi2sd xmm3, rax
        self.b(&[0x66, 0x0F, 0x2E, 0xC3]); // ucomisd xmm0, xmm3
        self.jcc(JNE, bail);
        self.jcc(JP, bail);
        self.mem_op(&[0x48], &[0x8B], 1, len_slot); // mov rcx, [rbx + len_slot*8]
        self.b(&[0x48, 0x39, 0xC8]); // cmp rax, rcx
        self.jcc(JAE, bail);
        self.mem_op(&[0x48], &[0x8B], 1, ptr_slot); // mov rcx, [rbx + ptr_slot*8]
        match kind {
            TaKind::Uint8 => {
                self.b(&[0x0F, 0xB6, 0x04, 0x01]); // movzx eax, byte ptr [rcx + rax]
                self.b(&[0xF2, 0x0F, 0x2A, 0xC0]); // cvtsi2sd xmm0, eax
            }
            TaKind::Int32 => {
                self.b(&[0x8B, 0x04, 0x81]); // mov eax, dword ptr [rcx + rax*4]
                self.b(&[0xF2, 0x0F, 0x2A, 0xC0]); // cvtsi2sd xmm0, eax
            }
            TaKind::Uint32 => {
                self.b(&[0x8B, 0x04, 0x81]); // mov eax, dword ptr [rcx + rax*4] (zero-extends to rax)
                self.b(&[0xF2, 0x48, 0x0F, 0x2A, 0xC0]); // cvtsi2sd xmm0, rax
            }
            TaKind::Float32 => {
                self.b(&[0xF3, 0x0F, 0x10, 0x04, 0x81]); // movss xmm0, dword ptr [rcx + rax*4]
                self.b(&[0xF3, 0x0F, 0x5A, 0xC0]); // cvtss2sd xmm0, xmm0
            }
            TaKind::Float64 => {
                self.b(&[0xF2, 0x0F, 0x10, 0x04, 0xC1]); // movsd xmm0, qword ptr [rcx + rax*8]
            }
        }
    }

    fn ta_store(&mut self, kind: TaKind, ptr_slot: u32, len_slot: u32, spill_slot: u32, bail: Label, to_i32_slow: usize) {
        self.b(&[0xF2, 0x48, 0x0F, 0x2C, 0xC1]); // cvttsd2si rax, xmm1
        self.b(&[0x48, 0x85, 0xC0]); // test rax, rax
        self.jcc(JS, bail);
        self.b(&[0xF2, 0x48, 0x0F, 0x2A, 0xD8]); // cvtsi2sd xmm3, rax
        self.b(&[0x66, 0x0F, 0x2E, 0xCB]); // ucomisd xmm1, xmm3
        self.jcc(JNE, bail);
        self.jcc(JP, bail);
        self.mem_op(&[0x48], &[0x8B], 1, len_slot); // mov rcx, [rbx + len_slot*8]
        self.b(&[0x48, 0x39, 0xC8]); // cmp rax, rcx
        self.jcc(JAE, bail);
        match kind {
            TaKind::Float64 => {
                self.mem_op(&[0x48], &[0x8B], 1, ptr_slot); // mov rcx, [rbx + ptr_slot*8]
                self.b(&[0xF2, 0x0F, 0x11, 0x04, 0xC1]); // movsd qword ptr [rcx + rax*8], xmm0
            }
            TaKind::Float32 => {
                self.mem_op(&[0x48], &[0x8B], 1, ptr_slot); // mov rcx, [rbx + ptr_slot*8]
                self.b(&[0xF2, 0x0F, 0x5A, 0xD8]); // cvtsd2ss xmm3, xmm0
                self.b(&[0xF3, 0x0F, 0x11, 0x1C, 0x81]); // movss dword ptr [rcx + rax*4], xmm3
            }
            TaKind::Uint8 | TaKind::Int32 | TaKind::Uint32 => {
                // Fast inline ToInt32(xmm0) -> edx with zero memory spill on the hot path.
                let ok = self.new_label();
                self.b(&[0xF2, 0x48, 0x0F, 0x2C, 0xD0]); // cvttsd2si rdx, xmm0
                self.b(&[0x48, 0xB9]); // mov rcx, imm64
                self.buf.extend_from_slice(&0x8000_0000_0000_0000u64.to_le_bytes());
                self.b(&[0x48, 0x39, 0xCA]); // cmp rdx, rcx
                self.jcc(JNE, ok);
                self.spill_i0(spill_slot); // preserve idx across slow call
                self.mov_rax_imm(to_i32_slow as u64);
                self.b(&[0xFF, 0xD0]); // call rax
                self.b(&[0x89, 0xC2]); // mov edx, eax
                self.unspill_i0(spill_slot); // restore idx -> rax
                self.bind(ok);
                self.mem_op(&[0x48], &[0x8B], 1, ptr_slot); // mov rcx, [rbx + ptr_slot*8]
                if kind == TaKind::Uint8 {
                    self.b(&[0x88, 0x14, 0x01]); // mov byte ptr [rcx + rax], dl
                } else {
                    self.b(&[0x89, 0x14, 0x81]); // mov dword ptr [rcx + rax*4], edx
                }
            }
        }
    }

    fn finish(mut self) -> Vec<u8> {
        for (at, l) in std::mem::take(&mut self.fixups) {
            let target = self.labels[l.0 as usize].expect("unbound label");
            let rel = target as i64 - (at as i64 + 4);
            self.buf[at..at + 4].copy_from_slice(&(rel as i32).to_le_bytes());
        }
        self.buf
    }
}
