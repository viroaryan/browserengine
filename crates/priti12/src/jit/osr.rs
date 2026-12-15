//! On-Stack Replacement (OSR) JIT for hot loops, including direct TypedArray access.
//!
//! When an interpreted function spends enough iterations in a loop (for example a function
//! that allocates a `Uint8Array` or `Float64Array` before entering a tight `for` loop),
//! tier 1's whole-function analysis rejects the allocation prologue. OSR compiles just the
//! hot loop region `[loop_head ..= end_ip]` using the live runtime types of the locals at
//! the back-edge, enters native code directly at `loop_head`, and writes modified locals
//! back on loop exit or exact deoptimization.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use super::analyze::{constant_global, jump_target};
use super::exec_mem::ExecMem;
use super::helpers;
use super::masm::{Cond, F, FOp, IOp, Label, Masm, TaKind};
#[cfg(target_arch = "aarch64")]
use super::a64;
#[cfg(target_arch = "x86_64")]
use super::x64;
use super::BUDGET_STEP;
use crate::bytecode::{FunctionCode, Op};
use crate::heap::{Heap, ObjectKind, TypedArrayKind};
use crate::value::Val;

const OSR_BUDGET: u32 = 1;
const OSR_SPILL: u32 = 2;
const OSR_FIRST_LOCAL: u32 = 3;

const STATUS_EXIT: u32 = 0;
const STATUS_BUDGET: u32 = 1;
const STATUS_DEOPT: u32 = 2;

const MAX_LOOP_OPS: usize = 2000;
const MAX_LOCALS: u32 = 256;
const MAX_STACK: usize = 64;
const MAX_ENTRIES: usize = 200;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub(crate) enum EntryTy {
    Num,
    Bool,
    Undef,
    Hole,
    TypedArr(TaKind),
    Other,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum OsrTy {
    Num,
    Bool,
    NumOrBool,
    Undef,
    Hole,
    /// A read-only local slot holding a validated TypedArray of `TaKind`.
    TypedArr(u32, TaKind),
    Other,
}

impl OsrTy {
    fn numeric(self) -> bool {
        matches!(self, OsrTy::Num | OsrTy::Bool | OsrTy::NumOrBool)
    }

    fn known_prim(self) -> bool {
        matches!(self, OsrTy::Num | OsrTy::Bool)
    }

    fn join_stack(self, other: OsrTy) -> Option<OsrTy> {
        match (self, other) {
            (a, b) if a == b => Some(a),
            (a, b) if a.numeric() && b.numeric() => Some(OsrTy::NumOrBool),
            _ => None,
        }
    }

    fn join_local(self, other: OsrTy) -> OsrTy {
        match (self, other) {
            (a, b) if a == b => a,
            (a, b) if a.numeric() && b.numeric() => OsrTy::NumOrBool,
            _ => OsrTy::Other,
        }
    }
}

#[derive(Clone, PartialEq, Debug)]
struct OsrState {
    stack: Vec<OsrTy>,
    locals: Vec<OsrTy>,
}

#[derive(Clone, Copy, Debug)]
struct TaBinding {
    local_slot: u32,
    kind: TaKind,
    ptr_slot: u32,
    len_slot: u32,
    written: bool,
}

#[derive(Clone, Debug)]
struct ExitInfo {
    target_ip: u32,
    /// `(local_slot, is_bool)` for every local written in the loop.
    writebacks: Vec<(u32, bool)>,
}

#[derive(Clone, Debug)]
struct DeoptInfo {
    ip: u32,
    writebacks: Vec<(u32, bool)>,
    stack_types: Vec<DeoptStackSlot>,
}

#[derive(Clone, Copy, Debug)]
enum DeoptStackSlot {
    Num,
    Bool,
    Undef,
    TypedArrLocal(u32),
}

struct OsrPlan {
    loop_head: u32,
    end_ip: u32,
    states: Vec<Option<OsrState>>,
    loop_heads: Vec<u32>,
    exits: Vec<ExitInfo>,
    deopts: Vec<DeoptInfo>,
    read_num_locals: Vec<(u32, bool /* expect_bool */)>,
    ta_bindings: Vec<TaBinding>,
    first_stack: u32,
    frame_len: u32,
}

/// Compiled native code for one hot loop inside a function.
pub struct OsrLoop {
    mem: ExecMem,
    exits: Vec<ExitInfo>,
    deopts: Vec<DeoptInfo>,
    read_num_locals: Vec<(u32, bool)>,
    ta_bindings: Vec<TaBinding>,
    first_stack: u32,
    frame: RefCell<Vec<f64>>,
}

/// Per-function OSR cache keyed by `loop_head` bytecode offset.
#[derive(Default)]
pub struct OsrCache {
    loops: RefCell<HashMap<u32, Option<Rc<OsrLoop>>>>,
}

impl OsrCache {
    pub(crate) fn get_or_compile(
        &self,
        code: &FunctionCode,
        loop_head: u32,
        locals: &[Val],
        heap: &Heap,
    ) -> Option<Rc<OsrLoop>> {
        if let Some(cached) = self.loops.borrow().get(&loop_head) {
            return cached.clone();
        }
        let compiled = compile_osr(code, loop_head, locals, heap);
        if super::log_enabled() {
            match &compiled {
                Some(c) => eprintln!(
                    "priti12 osr: compiled {}@ip={} ({} bytes mapped, {} typed arrays)",
                    code.name,
                    loop_head,
                    c.mem.mapped_len(),
                    c.ta_bindings.len()
                ),
                None => eprintln!("priti12 osr: rejected {}@ip={}", code.name, loop_head),
            }
        }
        self.loops.borrow_mut().insert(loop_head, compiled.clone());
        compiled
    }
}

pub(crate) enum OsrOutcome {
    /// Loop exited cleanly to `target_ip`; all written locals are already restored.
    Exit(u32),
    /// Exact deopt at `ip`; locals and operand stack are restored to execute `ops[ip]`.
    Deopt(u32),
    /// Loop hit the VM budget; `resume` can re-enter after budget check, or VM can stop.
    Budget(u32),
    /// Entry type guards did not match the compiled specialization; stay in interpreter.
    GuardFailed,
}

fn ta_kind_from_heap(k: TypedArrayKind) -> Option<TaKind> {
    match k {
        TypedArrayKind::Uint8 => Some(TaKind::Uint8),
        TypedArrayKind::Int32 => Some(TaKind::Int32),
        TypedArrayKind::Uint32 => Some(TaKind::Uint32),
        TypedArrayKind::Float32 => Some(TaKind::Float32),
        TypedArrayKind::Float64 => Some(TaKind::Float64),
        _ => None,
    }
}

fn classify_entry_locals(locals: &[Val], heap: &Heap) -> Vec<EntryTy> {
    locals
        .iter()
        .map(|v| match v {
            Val::Number(_) => EntryTy::Num,
            Val::Bool(_) => EntryTy::Bool,
            Val::Undefined => EntryTy::Undef,
            Val::Empty => EntryTy::Hole,
            Val::Object(obj) => match heap.get(*obj).kind {
                ObjectKind::TypedArray { kind, length: Some(_), .. } => {
                    ta_kind_from_heap(kind).map_or(EntryTy::Other, EntryTy::TypedArr)
                }
                _ => EntryTy::Other,
            },
            _ => EntryTy::Other,
        })
        .collect()
}

/// Conservatively checks whether `slot` may be read before being unconditionally
/// overwritten along any execution path starting at `start_ip`.
fn is_local_live_from(ops: &[Op], start_ip: usize, slot: u32) -> bool {
    let mut visited = vec![false; ops.len()];
    let mut work = vec![start_ip];
    while let Some(ip) = work.pop() {
        if ip >= ops.len() || visited[ip] {
            continue;
        }
        visited[ip] = true;
        let op = ops[ip];
        let reads = match op {
            Op::LoadLocal(i)
            | Op::LoadLocalChecked(i, _)
            | Op::StoreLocalChecked(i, _)
            | Op::UpdateLocal { slot: i, .. }
            | Op::IncLocal(i)
            | Op::DecLocal(i) => i == slot,
            Op::AddLocalConst { slot: i, .. }
            | Op::AddToLocalPop(i)
            | Op::AddLocal(i)
            | Op::SubLocal(i)
            | Op::MulLocal(i)
            | Op::LoadLocalGetProp { slot: i, .. }
            | Op::ThisSetPropLocal { slot: i, .. }
            | Op::JumpIfLocalNotLtConst { slot: i, .. }
            | Op::JumpIfLocalNotLtEqConst { slot: i, .. }
            | Op::JumpIfLocalLtConst { slot: i, .. }
            | Op::JumpIfLocalLtEqConst { slot: i, .. } => u32::from(i) == slot,
            Op::AddLocalLocal { dst, src } => u32::from(dst) == slot || u32::from(src) == slot,
            Op::GetElemLocal { arr, idx } | Op::SetElemLocalConst { arr, idx, .. } => {
                u32::from(arr) == slot || u32::from(idx) == slot
            }
            Op::SetElemLocalLocal { arr, idx, val } => {
                u32::from(arr) == slot || u32::from(idx) == slot || u32::from(val) == slot
            }
            Op::JumpIfLocalNotLtLocal { a, b, .. }
            | Op::JumpIfLocalNotLtEqLocal { a, b, .. }
            | Op::JumpIfLocalLtLocal { a, b, .. }
            | Op::JumpIfLocalLtEqLocal { a, b, .. } => u32::from(a) == slot || u32::from(b) == slot,
            Op::IterStepTracked(i) | Op::IterCloseIfNotDone(i) => i == slot,
            _ => false,
        };
        if reads {
            return true;
        }
        // Unconditional overwrite kills `slot` along this path.
        match op {
            Op::StoreLocal(i) if i == slot => continue,
            Op::StorePopLocal(i) if u32::from(i) == slot => continue,
            Op::ArgToLocal { slot: i, .. } if u32::from(i) == slot => continue,
            Op::Return | Op::ReturnUndefined | Op::Throw => continue,
            // Conservative on exception handlers.
            Op::EnterTry(_) => return true,
            _ => {}
        }
        if let Some(t) = jump_target(&op) {
            work.push(t as usize);
            if matches!(op, Op::Jump(_)) {
                continue;
            }
        } else {
            match op {
                Op::JumpIfNotNullishPop(t)
                | Op::JumpIfNullishPop(t)
                | Op::JumpIfNotNullishKeep(t)
                | Op::JumpIfNotNullish(t)
                | Op::JumpIfNotUndefinedKeep(t)
                | Op::JumpIfEmpty(t)
                | Op::IterNext(t)
                | Op::GenReturnCheck(t) => work.push(t as usize),
                _ => {}
            }
        }
        if ip + 1 < ops.len() {
            work.push(ip + 1);
        }
    }
    false
}

fn num_const(code: &FunctionCode, k: u32) -> Option<f64> {
    match code.consts.get(k as usize) {
        Some(Val::Number(n)) => Some(*n),
        _ => None,
    }
}

fn analyze_loop(code: &FunctionCode, loop_head: u32, entry: &[EntryTy]) -> Option<OsrPlan> {
    if code.is_generator || code.is_async || code.nlocals > MAX_LOCALS {
        return None;
    }
    let ops = &code.code;
    let head = loop_head as usize;
    if head >= ops.len() || entry.len() != code.nlocals as usize {
        return None;
    }
    let end_ip = ops
        .iter()
        .enumerate()
        .skip(head)
        .filter(|(_, op)| jump_target(op) == Some(loop_head))
        .map(|(i, _)| i)
        .max()?;
    let region_len = end_ip - head + 1;
    if region_len > MAX_LOOP_OPS {
        return None;
    }
    let in_region = |t: usize| t >= head && t <= end_ip;

    let init_locals: Vec<OsrTy> = entry
        .iter()
        .enumerate()
        .map(|(i, &t)| match t {
            EntryTy::Num => OsrTy::Num,
            EntryTy::Bool => OsrTy::Bool,
            EntryTy::Undef => OsrTy::Undef,
            EntryTy::Hole => OsrTy::Hole,
            EntryTy::TypedArr(k) => OsrTy::TypedArr(i as u32, k),
            EntryTy::Other => OsrTy::Other,
        })
        .collect();

    let mut states: Vec<Option<OsrState>> = vec![None; region_len];
    states[0] = Some(OsrState { stack: Vec::new(), locals: init_locals });
    let mut work = vec![head];
    let mut max_stack = 0usize;
    let mut exit_targets: Vec<(u32, Vec<OsrTy>)> = Vec::new();
    let mut deopt_ips: Vec<u32> = Vec::new();
    let mut read_locals = vec![false; code.nlocals as usize];
    let mut written_locals_mask = vec![false; code.nlocals as usize];
    let mut ta_read_mask = vec![None::<TaKind>; code.nlocals as usize];
    let mut ta_written_mask = vec![false; code.nlocals as usize];

    fn flow(
        head: usize,
        end_ip: usize,
        states: &mut [Option<OsrState>],
        work: &mut Vec<usize>,
        exit_targets: &mut Vec<(u32, Vec<OsrTy>)>,
        at: usize,
        st: &OsrState,
    ) -> Option<()> {
        if at < head || at > end_ip {
            if !st.stack.is_empty() {
                return None;
            }
            if let Some((_, existing)) = exit_targets.iter_mut().find(|(t, _)| *t == at as u32) {
                for (a, b) in existing.iter_mut().zip(&st.locals) {
                    *a = a.join_local(*b);
                }
            } else {
                exit_targets.push((at as u32, st.locals.clone()));
            }
            return Some(());
        }
        let slot = &mut states[at - head];
        match slot {
            None => {
                *slot = Some(st.clone());
                work.push(at);
            }
            Some(old) => {
                if old.stack.len() != st.stack.len() {
                    return None;
                }
                let mut changed = false;
                for (a, b) in old.stack.iter_mut().zip(&st.stack) {
                    let j = a.join_stack(*b)?;
                    if j != *a {
                        *a = j;
                        changed = true;
                    }
                }
                for (a, b) in old.locals.iter_mut().zip(&st.locals) {
                    let j = a.join_local(*b);
                    if j != *a {
                        *a = j;
                        changed = true;
                    }
                }
                if changed {
                    work.push(at);
                }
            }
        }
        Some(())
    }

    while let Some(ip) = work.pop() {
        let mut st = states[ip - head].clone()?;
        let op = ops[ip];
        let pop = |st: &mut OsrState| st.stack.pop();
        let need_local = |st: &OsrState, i: u32| st.locals.get(i as usize).copied();

        macro_rules! read_num_local {
            ($i:expr) => {{
                let idx = $i as u32;
                if !need_local(&st, idx)?.numeric() {
                    return None;
                }
                read_locals[idx as usize] = true;
            }};
        }
        macro_rules! write_local {
            ($i:expr, $ty:expr) => {{
                let idx = $i as usize;
                if matches!(entry.get(idx), Some(EntryTy::TypedArr(_))) {
                    return None;
                }
                if !matches!($ty, OsrTy::Num | OsrTy::Bool | OsrTy::NumOrBool | OsrTy::Hole | OsrTy::Undef) {
                    return None;
                }
                *st.locals.get_mut(idx)? = $ty;
                written_locals_mask[idx] = true;
            }};
        }
        macro_rules! bin_num {
            () => {{
                let b = pop(&mut st)?;
                let a = pop(&mut st)?;
                if !a.numeric() || !b.numeric() {
                    return None;
                }
                st.stack.push(OsrTy::Num);
            }};
        }
        macro_rules! un_num {
            () => {{
                let a = pop(&mut st)?;
                if !a.numeric() {
                    return None;
                }
                st.stack.push(OsrTy::Num);
            }};
        }

        let mut falls_through = true;
        match op {
            Op::Const(k) => {
                num_const(code, k)?;
                st.stack.push(OsrTy::Num);
            }
            Op::True | Op::False => st.stack.push(OsrTy::Bool),
            Op::Undefined => st.stack.push(OsrTy::Undef),
            Op::Empty => st.stack.push(OsrTy::Hole),
            Op::LoadGlobal(k) => match constant_global(code, k) {
                Some(Some(_)) => st.stack.push(OsrTy::Num),
                Some(None) => st.stack.push(OsrTy::Undef),
                None => return None,
            },
            Op::Pop => {
                pop(&mut st)?;
            }
            Op::Dup => {
                let a = *st.stack.last()?;
                st.stack.push(a);
            }
            Op::Dup2 => {
                let n = st.stack.len();
                if n < 2 {
                    return None;
                }
                let (a, b) = (st.stack[n - 2], st.stack[n - 1]);
                st.stack.push(a);
                st.stack.push(b);
            }
            Op::Swap => {
                let n = st.stack.len();
                if n < 2 {
                    return None;
                }
                st.stack.swap(n - 1, n - 2);
            }
            Op::Rot3 | Op::Rot4 => {
                let k = if matches!(op, Op::Rot3) { 3 } else { 4 };
                let n = st.stack.len();
                if n < k {
                    return None;
                }
                let v = st.stack.pop()?;
                st.stack.insert(n - k, v);
            }
            Op::LoadLocal(i) | Op::LoadLocalChecked(i, _) => {
                let t = need_local(&st, i)?;
                match t {
                    OsrTy::Num | OsrTy::Bool | OsrTy::NumOrBool => {
                        read_locals[i as usize] = true;
                        st.stack.push(t);
                    }
                    OsrTy::TypedArr(slot, kind) => {
                        ta_read_mask[slot as usize] = Some(kind);
                        st.stack.push(t);
                    }
                    OsrTy::Undef => st.stack.push(OsrTy::Undef),
                    OsrTy::Hole | OsrTy::Other => return None,
                }
            }
            Op::StoreLocal(i) | Op::StoreLocalChecked(i, _) => {
                // Checked store only safe if entry local was initialized (not Other/Hole).
                if matches!(op, Op::StoreLocalChecked(_, _)) && !need_local(&st, i)?.numeric() {
                    return None;
                }
                let t = *st.stack.last()?;
                write_local!(i, t);
            }
            Op::StorePopLocal(i) => {
                let t = pop(&mut st)?;
                write_local!(i, t);
            }
            Op::GetElemLocal { arr, idx } => {
                let OsrTy::TypedArr(slot, kind) = need_local(&st, arr as u32)? else {
                    return None;
                };
                read_num_local!(idx);
                ta_read_mask[slot as usize] = Some(kind);
                if !deopt_ips.contains(&(ip as u32)) {
                    deopt_ips.push(ip as u32);
                }
                st.stack.push(OsrTy::Num);
            }
            Op::GetElem => {
                let idx_ty = pop(&mut st)?;
                let arr_ty = pop(&mut st)?;
                let OsrTy::TypedArr(slot, kind) = arr_ty else {
                    return None;
                };
                if !idx_ty.numeric() {
                    return None;
                }
                ta_read_mask[slot as usize] = Some(kind);
                if !deopt_ips.contains(&(ip as u32)) {
                    deopt_ips.push(ip as u32);
                }
                st.stack.push(OsrTy::Num);
            }
            Op::SetElemLocalConst { arr, idx, k } => {
                let OsrTy::TypedArr(slot, kind) = need_local(&st, arr as u32)? else {
                    return None;
                };
                read_num_local!(idx);
                num_const(code, k as u32)?;
                ta_read_mask[slot as usize] = Some(kind);
                ta_written_mask[slot as usize] = true;
                if !deopt_ips.contains(&(ip as u32)) {
                    deopt_ips.push(ip as u32);
                }
            }
            Op::SetElemLocalLocal { arr, idx, val } => {
                let OsrTy::TypedArr(slot, kind) = need_local(&st, arr as u32)? else {
                    return None;
                };
                read_num_local!(idx);
                read_num_local!(val);
                ta_read_mask[slot as usize] = Some(kind);
                ta_written_mask[slot as usize] = true;
                if !deopt_ips.contains(&(ip as u32)) {
                    deopt_ips.push(ip as u32);
                }
            }
            Op::SetElem | Op::SetElemPop => {
                let val_ty = pop(&mut st)?;
                let idx_ty = pop(&mut st)?;
                let arr_ty = pop(&mut st)?;
                let OsrTy::TypedArr(slot, kind) = arr_ty else {
                    return None;
                };
                if !idx_ty.numeric() || !val_ty.numeric() {
                    return None;
                }
                ta_read_mask[slot as usize] = Some(kind);
                ta_written_mask[slot as usize] = true;
                if !deopt_ips.contains(&(ip as u32)) {
                    deopt_ips.push(ip as u32);
                }
                if matches!(op, Op::SetElem) {
                    st.stack.push(val_ty);
                }
            }
            Op::EqNull | Op::NotEqNull | Op::StrictEqNull | Op::StrictNotEqNull => {
                if !pop(&mut st)?.numeric() {
                    return None;
                }
                st.stack.push(OsrTy::Bool);
            }
            Op::UpdateLocal { slot, .. } => {
                read_num_local!(slot);
                write_local!(slot, OsrTy::Num);
                st.stack.push(OsrTy::Num);
            }
            Op::IncLocal(s) | Op::DecLocal(s) => {
                read_num_local!(s);
                write_local!(s, OsrTy::Num);
            }
            Op::AddLocalConst { slot, k } => {
                read_num_local!(slot);
                num_const(code, k as u32)?;
                write_local!(slot, OsrTy::Num);
            }
            Op::AddLocalLocal { dst, src } => {
                read_num_local!(dst);
                read_num_local!(src);
                write_local!(dst, OsrTy::Num);
            }
            Op::AddToLocalPop(s) => {
                read_num_local!(s);
                if !pop(&mut st)?.numeric() {
                    return None;
                }
                write_local!(s, OsrTy::Num);
            }
            Op::AddConst(k) | Op::SubConst(k) | Op::MulConst(k) | Op::ModConst(k) | Op::BitAndConst(k) => {
                num_const(code, k as u32)?;
                un_num!();
            }
            Op::AddLocal(s) | Op::SubLocal(s) | Op::MulLocal(s) => {
                read_num_local!(s);
                un_num!();
            }
            Op::Add
            | Op::Sub
            | Op::Mul
            | Op::Div
            | Op::Mod
            | Op::Exp
            | Op::Shl
            | Op::Shr
            | Op::UShr
            | Op::BitAnd
            | Op::BitOr
            | Op::BitXor => bin_num!(),
            Op::Neg | Op::Plus | Op::ToNumeric | Op::Inc | Op::Dec | Op::BitNot => un_num!(),
            Op::Not => {
                if !pop(&mut st)?.numeric() {
                    return None;
                }
                st.stack.push(OsrTy::Bool);
            }
            Op::Lt | Op::LtEq | Op::Gt | Op::GtEq | Op::Eq | Op::NotEq => {
                let b = pop(&mut st)?;
                let a = pop(&mut st)?;
                if !a.numeric() || !b.numeric() {
                    return None;
                }
                st.stack.push(OsrTy::Bool);
            }
            Op::StrictEq | Op::StrictNotEq => {
                let b = pop(&mut st)?;
                let a = pop(&mut st)?;
                if !a.known_prim() || !b.known_prim() {
                    return None;
                }
                st.stack.push(OsrTy::Bool);
            }
            Op::Jump(t) => {
                flow(head, end_ip, &mut states, &mut work, &mut exit_targets, t as usize, &st)?;
                falls_through = false;
            }
            Op::JumpIfFalse(t) | Op::JumpIfTrue(t) => {
                if !pop(&mut st)?.numeric() {
                    return None;
                }
                flow(head, end_ip, &mut states, &mut work, &mut exit_targets, t as usize, &st)?;
            }
            Op::JumpIfFalseKeep(t) | Op::JumpIfTrueKeep(t) => {
                if !st.stack.last()?.numeric() {
                    return None;
                }
                flow(head, end_ip, &mut states, &mut work, &mut exit_targets, t as usize, &st)?;
                pop(&mut st)?;
            }
            Op::JumpIfLocalNotLtConst { slot, k, target }
            | Op::JumpIfLocalNotLtEqConst { slot, k, target }
            | Op::JumpIfLocalLtConst { slot, k, target }
            | Op::JumpIfLocalLtEqConst { slot, k, target } => {
                read_num_local!(slot);
                num_const(code, k as u32)?;
                flow(head, end_ip, &mut states, &mut work, &mut exit_targets, target as usize, &st)?;
            }
            Op::JumpIfLocalNotLtLocal { a, b, target }
            | Op::JumpIfLocalNotLtEqLocal { a, b, target }
            | Op::JumpIfLocalLtLocal { a, b, target }
            | Op::JumpIfLocalLtEqLocal { a, b, target } => {
                read_num_local!(a);
                read_num_local!(b);
                flow(head, end_ip, &mut states, &mut work, &mut exit_targets, target as usize, &st)?;
            }
            Op::Return | Op::ReturnUndefined => {
                // Early return inside loop: deopt cleanly at this instruction so the
                // interpreter handles returning to the caller.
                if !deopt_ips.contains(&(ip as u32)) {
                    deopt_ips.push(ip as u32);
                }
                falls_through = false;
            }
            _ => return None,
        }
        max_stack = max_stack.max(st.stack.len());
        if max_stack > MAX_STACK {
            return None;
        }
        if falls_through {
            flow(head, end_ip, &mut states, &mut work, &mut exit_targets, ip + 1, &st)?;
        }
    }

    // Collect loop heads inside region (all backward jumps within `[head ..= end_ip]`).
    let mut loop_heads = Vec::new();
    for ip in head..=end_ip {
        if states[ip - head].is_none() {
            continue;
        }
        if let Some(t) = jump_target(&ops[ip])
            && in_region(t as usize)
            && (t as usize) <= ip
        {
            if !states[t as usize - head].as_ref()?.stack.is_empty() {
                return None;
            }
            if !loop_heads.contains(&t) {
                loop_heads.push(t);
            }
        }
    }
    if loop_heads.len() > MAX_ENTRIES || exit_targets.len() > MAX_ENTRIES || deopt_ips.len() > MAX_ENTRIES {
        return None;
    }

    // Verify StrictEq/StrictNotEq final types (joins may have widened them to NumOrBool).
    for ip in head..=end_ip {
        if let (Op::StrictEq | Op::StrictNotEq, Some(s)) = (ops[ip], &states[ip - head]) {
            let n = s.stack.len();
            if n < 2 || !s.stack[n - 1].known_prim() || !s.stack[n - 2].known_prim() {
                return None;
            }
        }
    }

    let written_locals: Vec<u32> = written_locals_mask
        .iter()
        .enumerate()
        .filter_map(|(i, &w)| w.then_some(i as u32))
        .collect();

    let mut exits = Vec::with_capacity(exit_targets.len());
    for (target_ip, locals_at_exit) in exit_targets {
        let mut writebacks = Vec::with_capacity(written_locals.len());
        for &slot in &written_locals {
            if !is_local_live_from(ops, target_ip as usize, slot) {
                continue;
            }
            match locals_at_exit[slot as usize] {
                OsrTy::Num => writebacks.push((slot, false)),
                OsrTy::Bool => writebacks.push((slot, true)),
                _ => return None,
            }
        }
        exits.push(ExitInfo { target_ip, writebacks });
    }

    let mut deopts = Vec::with_capacity(deopt_ips.len());
    for dip in deopt_ips {
        let st = states[dip as usize - head].as_ref()?;
        let mut writebacks = Vec::with_capacity(written_locals.len());
        for &slot in &written_locals {
            if !is_local_live_from(ops, dip as usize, slot) {
                continue;
            }
            match st.locals[slot as usize] {
                OsrTy::Num => writebacks.push((slot, false)),
                OsrTy::Bool => writebacks.push((slot, true)),
                _ => return None,
            }
        }
        let mut stack_types = Vec::with_capacity(st.stack.len());
        for &ty in &st.stack {
            match ty {
                OsrTy::Num => stack_types.push(DeoptStackSlot::Num),
                OsrTy::Bool => stack_types.push(DeoptStackSlot::Bool),
                OsrTy::Undef => stack_types.push(DeoptStackSlot::Undef),
                OsrTy::TypedArr(slot, _) => stack_types.push(DeoptStackSlot::TypedArrLocal(slot)),
                _ => return None,
            }
        }
        deopts.push(DeoptInfo { ip: dip, writebacks, stack_types });
    }

    // Read-on-entry numeric/bool locals: only locals actually live-in at `loop_head`
    // (read before overwritten) need to be copied from the VM stack on OSR entry.
    let mut read_num_locals = Vec::new();
    for (i, &ent) in entry.iter().enumerate() {
        if (read_locals[i] || written_locals_mask[i]) && is_local_live_from(ops, head, i as u32) {
            match ent {
                EntryTy::Num => read_num_locals.push((i as u32, false)),
                EntryTy::Bool => read_num_locals.push((i as u32, true)),
                _ => return None,
            }
        }
    }

    let first_ta = OSR_FIRST_LOCAL + code.nlocals;
    let mut ta_bindings = Vec::new();
    for (i, kind_opt) in ta_read_mask.iter().enumerate() {
        if let Some(kind) = *kind_opt {
            let idx = ta_bindings.len() as u32;
            ta_bindings.push(TaBinding {
                local_slot: i as u32,
                kind,
                ptr_slot: first_ta + idx * 2,
                len_slot: first_ta + idx * 2 + 1,
                written: ta_written_mask[i],
            });
        }
    }
    let first_stack = first_ta + (ta_bindings.len() as u32) * 2;
    let frame_len = first_stack + max_stack as u32 + 1;
    if frame_len >= 4096 {
        return None;
    }

    Some(OsrPlan {
        loop_head,
        end_ip: end_ip as u32,
        states,
        loop_heads,
        exits,
        deopts,
        read_num_locals,
        ta_bindings,
        first_stack,
        frame_len,
    })
}

fn generate_osr<M: Masm>(m: &mut M, code: &FunctionCode, plan: &OsrPlan) {
    let head = plan.loop_head as usize;
    let end_ip = plan.end_ip as usize;
    let region_len = end_ip - head + 1;
    let local = |i: u32| OSR_FIRST_LOCAL + i;
    let sk = |d: usize| plan.first_stack + d as u32;
    let ops = &code.code;
    let labels: Vec<Label> = (0..region_len).map(|_| m.new_label()).collect();
    let exit_labels: Vec<Label> = (0..plan.exits.len()).map(|_| m.new_label()).collect();
    let deopt_labels: Vec<Label> = (0..plan.deopts.len()).map(|_| m.new_label()).collect();

    let ta_of = |slot: u32| -> TaBinding {
        *plan.ta_bindings.iter().find(|b| b.local_slot == slot).expect("TA binding")
    };
    let exit_label_for = |target: u32| -> Label {
        let idx = plan.exits.iter().position(|e| e.target_ip == target).expect("exit target");
        exit_labels[idx]
    };
    let deopt_label_for = |ip: u32| -> Label {
        let idx = plan.deopts.iter().position(|d| d.ip == ip).expect("deopt ip");
        deopt_labels[idx]
    };
    let resume_id = |t: u32| plan.loop_heads.iter().position(|&h| h == t).expect("loop head") as u32 + 1;
    let in_region = |t: usize| t >= head && t <= end_ip;

    m.prologue(OSR_BUDGET);
    for (i, &h) in plan.loop_heads.iter().enumerate() {
        m.dispatch_resume(i as u32 + 1, labels[h as usize - head]);
    }

    for ip in head..=end_ip {
        m.bind(labels[ip - head]);
        let Some(st) = &plan.states[ip - head] else { continue };
        let sp = st.stack.len();
        let op = ops[ip];

        macro_rules! mov {
            ($to:expr, $from:expr) => {{
                m.ld(F::F0, $from);
                m.st($to, F::F0);
            }};
        }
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
        macro_rules! cond_jump {
            ($target:expr, |$when:ident, $l:ident| $branch:expr) => {{
                let target: u32 = $target;
                if in_region(target as usize) && (target as usize) <= ip {
                    let skip = m.new_label();
                    {
                        let $when = false;
                        let $l = skip;
                        $branch;
                    }
                    m.budget_tick(STATUS_BUDGET | (resume_id(target) << 8));
                    m.jmp(labels[target as usize - head]);
                    m.bind(skip);
                } else {
                    let $when = true;
                    let $l = if in_region(target as usize) {
                        labels[target as usize - head]
                    } else {
                        exit_label_for(target)
                    };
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
        macro_rules! ibin {
            ($op:expr, $to:expr, $a:expr, $b:expr, $signed:expr) => {{
                to_i32!($a);
                m.spill_i0(OSR_SPILL);
                to_i32!($b);
                m.mov_i1_i0();
                m.unspill_i0(OSR_SPILL);
                m.ibin($op);
                m.i0_to_f0($signed);
                m.st($to, F::F0);
            }};
        }
        macro_rules! ibin_imm {
            ($op:expr, $to:expr, $a:expr, $v:expr) => {{
                m.ld_imm(F::F0, $v);
                m.to_int32(helpers::to_int32_addr());
                m.spill_i0(OSR_SPILL);
                to_i32!($a);
                m.mov_i1_i0();
                m.unspill_i0(OSR_SPILL);
                m.ibin($op);
                m.i0_to_f0(true);
                m.st($to, F::F0);
            }};
        }

        match op {
            Op::Const(k) => {
                m.ld_imm(F::F0, num_const(code, k).expect("num const"));
                m.st(sk(sp), F::F0);
            }
            Op::LoadGlobal(k) => {
                if let Some(Some(v)) = constant_global(code, k) {
                    m.ld_imm(F::F0, v);
                    m.st(sk(sp), F::F0);
                }
            }
            Op::True | Op::False => {
                m.ld_imm(F::F0, if matches!(op, Op::True) { 1.0 } else { 0.0 });
                m.st(sk(sp), F::F0);
            }
            Op::Undefined | Op::Empty | Op::Pop | Op::Plus | Op::ToNumeric => {}
            Op::Dup => {
                if st.stack[sp - 1].numeric() {
                    mov!(sk(sp), sk(sp - 1));
                }
            }
            Op::Dup2 => {
                if st.stack[sp - 2].numeric() {
                    mov!(sk(sp), sk(sp - 2));
                }
                if st.stack[sp - 1].numeric() {
                    mov!(sk(sp + 1), sk(sp - 1));
                }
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
            Op::LoadLocal(i) | Op::LoadLocalChecked(i, _) => {
                if st.locals[i as usize].numeric() {
                    mov!(sk(sp), local(i));
                }
            }
            Op::StoreLocal(i) | Op::StoreLocalChecked(i, _) => {
                if st.stack[sp - 1].numeric() {
                    mov!(local(i), sk(sp - 1));
                }
            }
            Op::StorePopLocal(i) => {
                if st.stack[sp - 1].numeric() {
                    mov!(local(i as u32), sk(sp - 1));
                }
            }
            Op::GetElemLocal { arr, idx } => {
                let b = ta_of(arr as u32);
                m.ld(F::F0, local(idx as u32));
                m.ta_load(b.kind, b.ptr_slot, b.len_slot, deopt_label_for(ip as u32));
                m.st(sk(sp), F::F0);
            }
            Op::GetElem => {
                let OsrTy::TypedArr(slot, _) = st.stack[sp - 2] else {
                    unreachable!();
                };
                let b = ta_of(slot);
                m.ld(F::F0, sk(sp - 1));
                m.ta_load(b.kind, b.ptr_slot, b.len_slot, deopt_label_for(ip as u32));
                m.st(sk(sp - 2), F::F0);
            }
            Op::SetElemLocalConst { arr, idx, k } => {
                let b = ta_of(arr as u32);
                m.ld_imm(F::F0, num_const(code, k as u32).expect("num const"));
                m.ld(F::F1, local(idx as u32));
                m.ta_store(
                    b.kind,
                    b.ptr_slot,
                    b.len_slot,
                    OSR_SPILL,
                    deopt_label_for(ip as u32),
                    helpers::to_int32_addr(),
                );
            }
            Op::SetElemLocalLocal { arr, idx, val } => {
                let b = ta_of(arr as u32);
                m.ld(F::F0, local(val as u32));
                m.ld(F::F1, local(idx as u32));
                m.ta_store(
                    b.kind,
                    b.ptr_slot,
                    b.len_slot,
                    OSR_SPILL,
                    deopt_label_for(ip as u32),
                    helpers::to_int32_addr(),
                );
            }
            Op::SetElem | Op::SetElemPop => {
                let OsrTy::TypedArr(slot, _) = st.stack[sp - 3] else {
                    unreachable!();
                };
                let b = ta_of(slot);
                m.ld(F::F0, sk(sp - 1));
                m.ld(F::F1, sk(sp - 2));
                m.ta_store(
                    b.kind,
                    b.ptr_slot,
                    b.len_slot,
                    OSR_SPILL,
                    deopt_label_for(ip as u32),
                    helpers::to_int32_addr(),
                );
                if matches!(op, Op::SetElem) {
                    mov!(sk(sp - 3), sk(sp - 1));
                }
            }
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
                fbin_imm!(FOp::Add, s, s, num_const(code, k as u32).expect("num const"));
            }
            Op::AddLocalLocal { dst, src } => {
                let d = local(dst as u32);
                fbin!(FOp::Add, d, d, local(src as u32));
            }
            Op::AddToLocalPop(s) => {
                let s = local(s as u32);
                fbin!(FOp::Add, s, s, sk(sp - 1));
            }
            Op::AddConst(k) => fbin_imm!(FOp::Add, sk(sp - 1), sk(sp - 1), num_const(code, k as u32).expect("num")),
            Op::SubConst(k) => fbin_imm!(FOp::Sub, sk(sp - 1), sk(sp - 1), num_const(code, k as u32).expect("num")),
            Op::MulConst(k) => fbin_imm!(FOp::Mul, sk(sp - 1), sk(sp - 1), num_const(code, k as u32).expect("num")),
            Op::ModConst(k) => {
                let c = num_const(code, k as u32).expect("num");
                m.ld(F::F0, sk(sp - 1));
                if c.is_finite() && c >= 1.0 && c <= i32::MAX as f64 && c.fract() == 0.0 {
                    m.frem_pos_int(c as i64, helpers::rem_addr());
                    m.st(sk(sp - 1), F::F0);
                } else {
                    m.ld_imm(F::F1, c);
                    m.call_f2(helpers::rem_addr());
                    m.st(sk(sp - 1), F::F0);
                }
            }
            Op::BitAndConst(k) => ibin_imm!(IOp::And, sk(sp - 1), sk(sp - 1), num_const(code, k as u32).expect("num")),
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
                m.call_f2(if matches!(op, Op::Mod) { helpers::rem_addr() } else { helpers::pow_addr() });
                m.st(sk(sp - 2), F::F0);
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
                    m.ld_imm(F::F0, if matches!(op, Op::StrictEq) { 0.0 } else { 1.0 });
                    m.st(sk(sp - 2), F::F0);
                } else {
                    m.ld(F::F0, sk(sp - 2));
                    m.ld(F::F1, sk(sp - 1));
                    set_bool!(sk(sp - 2), |l| m.br_cmp(F::F0, F::F1, cond, true, l));
                }
            }
            Op::Jump(t) => {
                if in_region(t as usize) {
                    if (t as usize) <= ip {
                        m.budget_tick(STATUS_BUDGET | (resume_id(t) << 8));
                    }
                    m.jmp(labels[t as usize - head]);
                } else {
                    m.jmp(exit_label_for(t));
                }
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
                m.ld_imm(F::F1, num_const(code, k as u32).expect("num"));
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
            Op::Return | Op::ReturnUndefined => {
                m.jmp(deopt_label_for(ip as u32));
            }
            _ => unreachable!("OSR analysis rejected {op:?}"),
        }
    }

    // Fallthrough past `end_ip` is an exit to `end_ip + 1` if reachable.
    if let Some(exit_idx) = plan.exits.iter().position(|e| e.target_ip == (end_ip + 1) as u32) {
        m.jmp(exit_labels[exit_idx]);
    }

    for (i, &l) in exit_labels.iter().enumerate() {
        m.bind(l);
        m.exit(STATUS_EXIT | ((i as u32) << 8));
    }
    for (i, &l) in deopt_labels.iter().enumerate() {
        m.bind(l);
        m.exit(STATUS_DEOPT | ((i as u32) << 8));
    }
}

fn compile_osr(code: &FunctionCode, loop_head: u32, locals: &[Val], heap: &Heap) -> Option<Rc<OsrLoop>> {
    let entry = classify_entry_locals(locals, heap);
    let plan = analyze_loop(code, loop_head, &entry)?;
    #[cfg(target_arch = "x86_64")]
    let bytes = {
        let mut m = x64::X64::new();
        generate_osr(&mut m, code, &plan);
        Masm::finish(m)
    };
    #[cfg(target_arch = "aarch64")]
    let bytes = {
        let mut m = a64::A64::new();
        generate_osr(&mut m, code, &plan);
        Masm::finish(m)
    };
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    let bytes: Vec<u8> = return None;

    let mem = ExecMem::new(&bytes, plan.frame_len as usize)?;
    super::COMPILED.with(|c| c.set(c.get() + 1));
    Some(Rc::new(OsrLoop {
        mem,
        exits: plan.exits,
        deopts: plan.deopts,
        read_num_locals: plan.read_num_locals,
        ta_bindings: plan.ta_bindings,
        first_stack: plan.first_stack,
        frame: RefCell::new(vec![0.0; plan.frame_len as usize]),
    }))
}

/// Validates entry types and populates the OSR frame (locals + TypedArray `(ptr, len)` pairs).
pub(crate) fn prepare_entry(
    osr: &OsrLoop,
    stack: &[Val],
    base: usize,
    heap: &mut Heap,
) -> bool {
    let Ok(mut frame) = osr.frame.try_borrow_mut() else {
        return false;
    };
    // Guard and copy numeric/bool locals.
    for &(slot, expect_bool) in &osr.read_num_locals {
        match (&stack[base + slot as usize], expect_bool) {
            (Val::Number(n), false) => frame[(OSR_FIRST_LOCAL + slot) as usize] = *n,
            (Val::Bool(b), true) => frame[(OSR_FIRST_LOCAL + slot) as usize] = if *b { 1.0 } else { 0.0 },
            _ => return false,
        }
    }
    // Validate TypedArrays and resolve unique backing ArrayBuffer raw pointers.
    // Collect `(buffer_obj, byte_offset, len, bpe, binding_idx)` first so we borrow
    // each unique ArrayBuffer mutably at most once (zero aliasing mutable borrows).
    let mut resolved: Vec<(crate::heap::ObjRef, usize, usize, usize, usize)> =
        Vec::with_capacity(osr.ta_bindings.len());
    for (bi, b) in osr.ta_bindings.iter().enumerate() {
        let Val::Object(obj) = stack[base + b.local_slot as usize] else {
            return false;
        };
        let ObjectKind::TypedArray { kind, buffer, byte_offset, length: Some(len) } = heap.get(obj).kind else {
            return false;
        };
        if ta_kind_from_heap(kind) != Some(b.kind) {
            return false;
        }
        let bpe = kind.bytes_per_element();
        let Some(end) = len.checked_mul(bpe).and_then(|n| byte_offset.checked_add(n)) else {
            return false;
        };
        let ObjectKind::ArrayBuffer { data: ref data @ crate::shared_memory::BufData::Local(_), detached: false, max_byte_length: None, immutable, .. } =
            heap.get(buffer).kind
        else {
            return false;
        };
        if (b.written && immutable) || end > data.len() {
            return false;
        }
        resolved.push((buffer, byte_offset, len, bpe, bi));
    }
    // Extract raw pointers (one mutable borrow per unique ArrayBuffer).
    let mut buf_ptrs: Vec<(crate::heap::ObjRef, usize)> = Vec::with_capacity(resolved.len());
    for &(buf, byte_offset, len, _, bi) in &resolved {
        let base_ptr = if let Some(&(_, p)) = buf_ptrs.iter().find(|&&(o, _)| o == buf) {
            p
        } else {
            let ObjectKind::ArrayBuffer { data: crate::shared_memory::BufData::Local(ref mut data), .. } = heap.get_mut(buf).kind else {
                return false;
            };
            let p = data.as_mut_ptr() as usize;
            buf_ptrs.push((buf, p));
            p
        };
        let elem_ptr = base_ptr + byte_offset;
        let b = &osr.ta_bindings[bi];
        frame[b.ptr_slot as usize] = f64::from_bits(elem_ptr as u64);
        frame[b.len_slot as usize] = f64::from_bits(len as u64);
    }
    true
}

/// Runs (or resumes) a prepared OSR loop for up to `BUDGET_STEP` back-edges.
pub(crate) fn step(osr: &OsrLoop, stack: &mut Vec<Val>, base: usize, resume: u32) -> OsrOutcome {
    let Ok(mut frame) = osr.frame.try_borrow_mut() else {
        return OsrOutcome::GuardFailed;
    };
    frame[OSR_BUDGET as usize] = f64::from_bits(BUDGET_STEP);
    let status = osr.mem.call(&mut frame, resume);
    match status & 0xff {
        STATUS_EXIT => {
            let info = &osr.exits[(status >> 8) as usize];
            for &(slot, is_bool) in &info.writebacks {
                let raw = frame[(OSR_FIRST_LOCAL + slot) as usize];
                stack[base + slot as usize] = if is_bool { Val::Bool(raw != 0.0) } else { Val::Number(raw) };
            }
            OsrOutcome::Exit(info.target_ip)
        }
        STATUS_DEOPT => {
            let info = &osr.deopts[(status >> 8) as usize];
            for &(slot, is_bool) in &info.writebacks {
                let raw = frame[(OSR_FIRST_LOCAL + slot) as usize];
                stack[base + slot as usize] = if is_bool { Val::Bool(raw != 0.0) } else { Val::Number(raw) };
            }
            for (d, &slot_ty) in info.stack_types.iter().enumerate() {
                let v = match slot_ty {
                    DeoptStackSlot::Num => Val::Number(frame[(osr.first_stack as usize) + d]),
                    DeoptStackSlot::Bool => Val::Bool(frame[(osr.first_stack as usize) + d] != 0.0),
                    DeoptStackSlot::Undef => Val::Undefined,
                    DeoptStackSlot::TypedArrLocal(loc) => stack[base + loc as usize].clone(),
                };
                stack.push(v);
            }
            OsrOutcome::Deopt(info.ip)
        }
        STATUS_BUDGET => OsrOutcome::Budget(status >> 8),
        s => unreachable!("bad OSR status {s}"),
    }
}
