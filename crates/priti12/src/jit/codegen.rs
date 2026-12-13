//! Turns an analysed function ([`super::analyze::Plan`]) into machine code through the
//! [`Masm`] interface, so one generator serves every back end.
//!
//! Frame layout, in `f64` slots: [`RET`] (the returned value), [`BUDGET`] (loop
//! iterations left before the code must stop to let the VM check its time budget, as
//! an integer), [`SPILL`] (scratch for int32 operations), then the locals, the
//! arguments and the operand stack. Every value lives in its slot between
//! instructions, so the code can stop at any loop head and be resumed there.

use super::analyze::{Plan, Ty, jump_target};
use super::helpers;
use super::masm::{Cond, F, FOp, IOp, Label, Masm};
use crate::bytecode::{FunctionCode, Op};
use crate::value::Val;

pub const RET: u32 = 0;
pub const BUDGET: u32 = 1;
pub const SPILL: u32 = 2;
pub const DEPTH: u32 = 3;
pub const FIRST_LOCAL: u32 = 4;

/// Exit status of compiled code. The low byte says why it returned; for a budget stop
/// the bits above it name the resume point to enter with next.
pub const STATUS_NUM: u32 = 0;
pub const STATUS_BOOL: u32 = 1;
pub const STATUS_UNDEF: u32 = 2;
pub const STATUS_BUDGET: u32 = 3;
pub const STATUS_DEOPT: u32 = 4;

pub struct Layout {
    pub first_arg: u32,
    pub first_stack: u32,
    pub frame_len: u32,
}

impl Layout {
    pub fn of(plan: &Plan) -> Layout {
        let first_arg = FIRST_LOCAL + plan.nlocals;
        let first_stack = first_arg + plan.nargs;
        Layout { first_arg, first_stack, frame_len: first_stack + plan.max_stack + 1 }
    }
}

fn num_const(code: &FunctionCode, k: u32) -> f64 {
    match code.consts[k as usize] {
        Val::Number(n) => n,
        _ => unreachable!("analysis accepts only number constants"),
    }
}

/// Emits the whole function. `loop_heads[i]` is resume point `i + 1`.
pub fn generate<M: Masm>(m: &mut M, code: &FunctionCode, plan: &Plan) {
    let lay = Layout::of(plan);
    let local = |i: u32| FIRST_LOCAL + i;
    let arg = |i: u32| lay.first_arg + i;
    let sk = |d: usize| lay.first_stack + d as u32;
    let ops = &code.code;
    let labels: Vec<Label> = (0..ops.len()).map(|_| m.new_label()).collect();

    m.prologue(BUDGET);
    let body_entry = m.new_label();
    if plan.uses_self_call {
        m.call_label(body_entry);
        m.exit_status_reg();
        m.bind(body_entry);
        m.inner_prologue();
    } else {
        for (i, &h) in plan.loop_heads.iter().enumerate() {
            m.dispatch_resume(i as u32 + 1, labels[h as usize]);
        }
    }
    let resume_id = |t: u32| plan.loop_heads.iter().position(|&h| h == t).expect("loop head") as u32 + 1;

    for (ip, op) in ops.iter().enumerate() {
        m.bind(labels[ip]);
        let Some(st) = &plan.states[ip] else { continue };
        let sp = st.stack.len();
        // Copies slot `from` into slot `to`.
        macro_rules! mov {
            ($to:expr, $from:expr) => {{
                m.ld(F::F0, $from);
                m.st($to, F::F0);
            }};
        }
        // `to = a op b` for floating-point operations.
        macro_rules! fbin {
            ($op:expr, $to:expr, $a:expr, $b:expr) => {{
                m.ld(F::F0, $a);
                m.ld(F::F1, $b);
                m.fbin($op, F::F0, F::F1);
                m.st($to, F::F0);
            }};
        }
        macro_rules! fbin_imm {
            ($op:expr, $to:expr, $a:expr, $v:expr) => {{
                m.ld(F::F0, $a);
                m.ld_imm(F::F1, $v);
                m.fbin($op, F::F0, F::F1);
                m.st($to, F::F0);
            }};
        }
        // `to = helper(F0, F1)`.
        macro_rules! call2 {
            ($addr:expr, $to:expr) => {{
                m.call_f2($addr);
                m.st($to, F::F0);
            }};
        }
        // Stores 1.0 or 0.0 into `to` depending on a branch emitted by `$branch`,
        // which jumps to its label argument when the result is true.
        macro_rules! set_bool {
            ($to:expr, |$l:ident| $branch:expr) => {{
                let t = m.new_label();
                let done = m.new_label();
                {
                    let $l = t;
                    $branch;
                }
                m.ld_imm(F::F0, 0.0);
                m.st($to, F::F0);
                m.jmp(done);
                m.bind(t);
                m.ld_imm(F::F0, 1.0);
                m.st($to, F::F0);
                m.bind(done);
            }};
        }
        // A jump to `target`; for a backward jump the loop budget is counted on the
        // taken path, so `$branch` gets an inverted sense and a skip label.
        macro_rules! cond_jump {
            ($target:expr, |$when:ident, $l:ident| $branch:expr) => {{
                let target: u32 = $target;
                if (target as usize) <= ip {
                    let skip = m.new_label();
                    {
                        let $when = false;
                        let $l = skip;
                        $branch;
                    }
                    if plan.uses_self_call {
                        let bail = m.new_label();
                        let cont = m.new_label();
                        m.br_budget_exhausted(bail);
                        m.jmp(cont);
                        m.bind(bail);
                        m.inner_ret(STATUS_DEOPT);
                        m.bind(cont);
                    } else {
                        m.budget_tick(STATUS_BUDGET | (resume_id(target) << 8));
                    }
                    m.jmp(labels[target as usize]);
                    m.bind(skip);
                } else {
                    let $when = true;
                    let $l = labels[target as usize];
                    $branch;
                }
            }};
        }
        macro_rules! to_i32 {
            ($slot:expr) => {{
                m.ld(F::F0, $slot);
                m.to_int32(helpers::to_int32_addr());
            }};
        }
        // `to = ToInt32(a) op ToInt32(b)` as int32 (or uint32 for `>>>`).
        macro_rules! ibin {
            ($op:expr, $to:expr, $a:expr, $b:expr, $signed:expr) => {{
                to_i32!($a);
                m.spill_i0(SPILL);
                to_i32!($b);
                m.mov_i1_i0();
                m.unspill_i0(SPILL);
                m.ibin($op);
                m.i0_to_f0($signed);
                m.st($to, F::F0);
            }};
        }
        macro_rules! ibin_imm {
            ($op:expr, $to:expr, $a:expr, $v:expr) => {{
                m.ld_imm(F::F0, $v);
                m.to_int32(helpers::to_int32_addr());
                m.spill_i0(SPILL);
                to_i32!($a);
                m.mov_i1_i0();
                m.unspill_i0(SPILL);
                // `I0` holds the constant, `I1` the value; And is commutative.
                m.ibin($op);
                m.i0_to_f0(true);
                m.st($to, F::F0);
            }};
        }

        match *op {
            Op::Const(k) => {
                m.ld_imm(F::F0, num_const(code, k));
                m.st(sk(sp), F::F0);
            }
            Op::LoadGlobal(k) => {
                if let Some(Some(v)) = super::analyze::constant_global(code, k) {
                    m.ld_imm(F::F0, v);
                    m.st(sk(sp), F::F0);
                }
            }
            Op::True | Op::False => {
                m.ld_imm(F::F0, if matches!(op, Op::True) { 1.0 } else { 0.0 });
                m.st(sk(sp), F::F0);
            }
            Op::Undefined | Op::Empty | Op::Pop | Op::Plus | Op::ToNumeric | Op::Callee => {}
            Op::Call(argc) => {
                let argc = argc as usize;
                let bail = m.new_label();
                let ok = m.new_label();
                m.br_budget_exhausted(bail);
                m.ld(F::F0, DEPTH);
                m.ld_imm(F::F1, 0.0);
                m.br_cmp(F::F0, F::F1, Cond::Le, true, bail);
                m.ld_imm(F::F1, 1.0);
                m.fbin(FOp::Sub, F::F0, F::F1);
                m.st(lay.frame_len + DEPTH, F::F0);
                for i in 0..argc {
                    mov!(lay.frame_len + arg(i as u32), sk(sp - argc + i));
                }
                let shift = (lay.frame_len * 8) as i32;
                m.shift_frame(shift);
                m.call_label(body_entry);
                m.shift_frame(-shift);
                m.br_status_ne_zero(bail);
                mov!(sk(sp - argc - 2), lay.frame_len + RET);
                m.jmp(ok);
                m.bind(bail);
                m.inner_ret(STATUS_DEOPT);
                m.bind(ok);
            }
            Op::Dup => mov!(sk(sp), sk(sp - 1)),
            Op::Dup2 => {
                mov!(sk(sp), sk(sp - 2));
                mov!(sk(sp + 1), sk(sp - 1));
            }
            Op::Swap => {
                m.ld(F::F0, sk(sp - 1));
                m.ld(F::F1, sk(sp - 2));
                m.st(sk(sp - 1), F::F1);
                m.st(sk(sp - 2), F::F0);
            }
            Op::Rot3 | Op::Rot4 => {
                let k = if matches!(op, Op::Rot3) { 3 } else { 4 };
                m.ld(F::F1, sk(sp - 1));
                for d in (sp - k + 1..sp).rev() {
                    mov!(sk(d), sk(d - 1));
                }
                m.st(sk(sp - k), F::F1);
            }
            Op::LoadLocal(i) => mov!(sk(sp), local(i)),
            Op::StoreLocal(i) => mov!(local(i), sk(sp - 1)),
            Op::StorePopLocal(i) => mov!(local(i as u32), sk(sp - 1)),
            Op::LoadArg(i) => mov!(sk(sp), arg(i)),
            Op::ArgToLocal { arg: a, slot } => mov!(local(u32::from(slot)), arg(u32::from(a))),
            Op::EqNull | Op::NotEqNull | Op::StrictEqNull | Op::StrictNotEqNull => {
                m.ld_imm(F::F0, if matches!(op, Op::EqNull | Op::StrictEqNull) { 0.0 } else { 1.0 });
                m.st(sk(sp - 1), F::F0);
            }
            Op::UpdateLocal { slot, inc, prefix } => {
                m.ld(F::F0, local(slot));
                if !prefix {
                    m.st(sk(sp), F::F0);
                }
                m.ld_imm(F::F1, 1.0);
                m.fbin(if inc { FOp::Add } else { FOp::Sub }, F::F0, F::F1);
                m.st(local(slot), F::F0);
                if prefix {
                    m.st(sk(sp), F::F0);
                }
            }
            Op::IncLocal(s) => fbin_imm!(FOp::Add, local(s), local(s), 1.0),
            Op::DecLocal(s) => fbin_imm!(FOp::Sub, local(s), local(s), 1.0),
            Op::AddLocalConst { slot, k } => {
                let s = local(slot as u32);
                fbin_imm!(FOp::Add, s, s, num_const(code, k as u32))
            }
            Op::AddLocalLocal { dst, src } => {
                let d = local(dst as u32);
                fbin!(FOp::Add, d, d, local(src as u32))
            }
            Op::AddToLocalPop(s) => {
                let s = local(s as u32);
                fbin!(FOp::Add, s, s, sk(sp - 1))
            }
            Op::AddConst(k) => fbin_imm!(FOp::Add, sk(sp - 1), sk(sp - 1), num_const(code, k as u32)),
            Op::SubConst(k) => fbin_imm!(FOp::Sub, sk(sp - 1), sk(sp - 1), num_const(code, k as u32)),
            Op::MulConst(k) => fbin_imm!(FOp::Mul, sk(sp - 1), sk(sp - 1), num_const(code, k as u32)),
            Op::ModConst(k) => {
                let c = num_const(code, k as u32);
                m.ld(F::F0, sk(sp - 1));
                if c.is_finite() && c >= 1.0 && c <= i32::MAX as f64 && c.fract() == 0.0 {
                    m.frem_pos_int(c as i64, helpers::rem_addr());
                    m.st(sk(sp - 1), F::F0);
                } else {
                    m.ld_imm(F::F1, c);
                    call2!(helpers::rem_addr(), sk(sp - 1));
                }
            }
            Op::BitAndConst(k) => ibin_imm!(IOp::And, sk(sp - 1), sk(sp - 1), num_const(code, k as u32)),
            Op::AddLocal(s) => fbin!(FOp::Add, sk(sp - 1), sk(sp - 1), local(s as u32)),
            Op::SubLocal(s) => fbin!(FOp::Sub, sk(sp - 1), sk(sp - 1), local(s as u32)),
            Op::MulLocal(s) => fbin!(FOp::Mul, sk(sp - 1), sk(sp - 1), local(s as u32)),
            Op::Add => fbin!(FOp::Add, sk(sp - 2), sk(sp - 2), sk(sp - 1)),
            Op::Sub => fbin!(FOp::Sub, sk(sp - 2), sk(sp - 2), sk(sp - 1)),
            Op::Mul => fbin!(FOp::Mul, sk(sp - 2), sk(sp - 2), sk(sp - 1)),
            Op::Div => fbin!(FOp::Div, sk(sp - 2), sk(sp - 2), sk(sp - 1)),
            Op::Mod | Op::Exp => {
                m.ld(F::F0, sk(sp - 2));
                m.ld(F::F1, sk(sp - 1));
                let f = if matches!(op, Op::Mod) { helpers::rem_addr() } else { helpers::pow_addr() };
                call2!(f, sk(sp - 2));
            }
            Op::BitAnd => ibin!(IOp::And, sk(sp - 2), sk(sp - 2), sk(sp - 1), true),
            Op::BitOr => ibin!(IOp::Or, sk(sp - 2), sk(sp - 2), sk(sp - 1), true),
            Op::BitXor => ibin!(IOp::Xor, sk(sp - 2), sk(sp - 2), sk(sp - 1), true),
            Op::Shl => ibin!(IOp::Shl, sk(sp - 2), sk(sp - 2), sk(sp - 1), true),
            Op::Shr => ibin!(IOp::Sar, sk(sp - 2), sk(sp - 2), sk(sp - 1), true),
            Op::UShr => ibin!(IOp::Shr, sk(sp - 2), sk(sp - 2), sk(sp - 1), false),
            Op::Neg => {
                m.ld(F::F0, sk(sp - 1));
                m.fneg(F::F0);
                m.st(sk(sp - 1), F::F0);
            }
            Op::Inc => fbin_imm!(FOp::Add, sk(sp - 1), sk(sp - 1), 1.0),
            Op::Dec => fbin_imm!(FOp::Sub, sk(sp - 1), sk(sp - 1), 1.0),
            Op::BitNot => {
                to_i32!(sk(sp - 1));
                m.inot();
                m.i0_to_f0(true);
                m.st(sk(sp - 1), F::F0);
            }
            Op::Not => {
                m.ld(F::F0, sk(sp - 1));
                set_bool!(sk(sp - 1), |l| m.br_f0_truthiness(false, l));
            }
            Op::Lt | Op::LtEq | Op::Gt | Op::GtEq | Op::Eq | Op::NotEq | Op::StrictEq | Op::StrictNotEq => {
                let cond = match op {
                    Op::Lt => Cond::Lt,
                    Op::LtEq => Cond::Le,
                    Op::Gt => Cond::Gt,
                    Op::GtEq => Cond::Ge,
                    Op::Eq | Op::StrictEq => Cond::Eq,
                    _ => Cond::Ne,
                };
                let (ta, tb) = (st.stack[sp - 2], st.stack[sp - 1]);
                if matches!(op, Op::StrictEq | Op::StrictNotEq) && ta != tb {
                    // A number is never strictly equal to a boolean.
                    m.ld_imm(F::F0, if matches!(op, Op::StrictEq) { 0.0 } else { 1.0 });
                    m.st(sk(sp - 2), F::F0);
                } else {
                    m.ld(F::F0, sk(sp - 2));
                    m.ld(F::F1, sk(sp - 1));
                    set_bool!(sk(sp - 2), |l| m.br_cmp(F::F0, F::F1, cond, true, l));
                }
            }
            Op::Jump(t) => {
                if (t as usize) <= ip {
                    if plan.uses_self_call {
                        let bail = m.new_label();
                        let cont = m.new_label();
                        m.br_budget_exhausted(bail);
                        m.jmp(cont);
                        m.bind(bail);
                        m.inner_ret(STATUS_DEOPT);
                        m.bind(cont);
                    } else {
                        m.budget_tick(STATUS_BUDGET | (resume_id(t) << 8));
                    }
                }
                m.jmp(labels[t as usize]);
            }
            Op::JumpIfFalse(t) | Op::JumpIfTrue(t) | Op::JumpIfFalseKeep(t) | Op::JumpIfTrueKeep(t) => {
                let on_truthy = matches!(op, Op::JumpIfTrue(_) | Op::JumpIfTrueKeep(_));
                m.ld(F::F0, sk(sp - 1));
                cond_jump!(t, |when, l| m.br_f0_truthiness(on_truthy == when, l));
            }
            Op::JumpIfLocalNotLtConst { slot, k, target }
            | Op::JumpIfLocalNotLtEqConst { slot, k, target }
            | Op::JumpIfLocalLtConst { slot, k, target }
            | Op::JumpIfLocalLtEqConst { slot, k, target } => {
                let (cond, sense) = match op {
                    Op::JumpIfLocalNotLtConst { .. } => (Cond::Lt, false),
                    Op::JumpIfLocalNotLtEqConst { .. } => (Cond::Le, false),
                    Op::JumpIfLocalLtConst { .. } => (Cond::Lt, true),
                    _ => (Cond::Le, true),
                };
                m.ld(F::F0, local(slot as u32));
                m.ld_imm(F::F1, num_const(code, k as u32));
                cond_jump!(target, |when, l| m.br_cmp(F::F0, F::F1, cond, sense == when, l));
            }
            Op::JumpIfLocalNotLtLocal { a, b, target }
            | Op::JumpIfLocalNotLtEqLocal { a, b, target }
            | Op::JumpIfLocalLtLocal { a, b, target }
            | Op::JumpIfLocalLtEqLocal { a, b, target } => {
                let (cond, sense) = match op {
                    Op::JumpIfLocalNotLtLocal { .. } => (Cond::Lt, false),
                    Op::JumpIfLocalNotLtEqLocal { .. } => (Cond::Le, false),
                    Op::JumpIfLocalLtLocal { .. } => (Cond::Lt, true),
                    _ => (Cond::Le, true),
                };
                m.ld(F::F0, local(a as u32));
                m.ld(F::F1, local(b as u32));
                cond_jump!(target, |when, l| m.br_cmp(F::F0, F::F1, cond, sense == when, l));
            }
            Op::ReturnUndefined => m.exit(STATUS_UNDEF),
            Op::Return => {
                let status = match st.stack[sp - 1] {
                    Ty::Num => STATUS_NUM,
                    Ty::Bool => STATUS_BOOL,
                    _ => STATUS_UNDEF,
                };
                if status != STATUS_UNDEF {
                    mov!(RET, sk(sp - 1));
                }
                if plan.uses_self_call {
                    m.inner_ret(status);
                } else {
                    m.exit(status);
                }
            }
            _ => unreachable!("analysis rejected {op:?}"),
        }
        debug_assert!(jump_target(op).is_none_or(|t| (t as usize) < ops.len()));
    }
}
