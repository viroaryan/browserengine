//! Decides whether a function can run as JIT code, and with what static types.
//!
//! Tier 1 compiles functions that only do arithmetic on numbers and booleans held in
//! locals, arguments and the operand stack: no property access, calls, closures,
//! contexts, exceptions or allocation. That makes them pure, so a function can always
//! be run by the interpreter instead, and the compiled code never touches the heap.
//! The analysis is an abstract interpretation over the bytecode that fixes, for every
//! reachable instruction, the operand stack depth and the type of every stack slot
//! and local; any merge of different shapes rejects the function.

use crate::bytecode::{FunctionCode, Op};
use crate::value::Val;

/// Static type of a value. Booleans are stored as 0.0 and 1.0, so they take part in
/// arithmetic exactly as ToNumber would make them; the distinction matters only for
/// `===` and for the type of the returned value.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Ty {
    Num,
    Bool,
    /// Either a number or a boolean depending on the path taken.
    NumOrBool,
    Undef,
    /// A local whose type differs between paths (typically one assigned only inside a
    /// loop): it may be written but never read.
    Unknown,
    /// The temporal-dead-zone marker a `let` starts with; it is only ever overwritten.
    Hole,
    /// A reference to the currently executing function itself (via `Op::Callee` or
    /// `Op::LoadGlobal(self_name)`), usable only as the callee of a direct recursive `Op::Call`.
    SelfFn,
}

impl Ty {
    pub fn numeric(self) -> bool {
        matches!(self, Ty::Num | Ty::Bool | Ty::NumOrBool)
    }

    fn join_stack(self, other: Ty) -> Option<Ty> {
        match (self, other) {
            (a, b) if a == b => Some(a),
            (a, b) if a.numeric() && b.numeric() => Some(Ty::NumOrBool),
            _ => None,
        }
    }

    fn join_local(self, other: Ty) -> Ty {
        match (self, other) {
            (a, b) if a == b => a,
            (a, b) if a.numeric() && b.numeric() => Ty::NumOrBool,
            _ => Ty::Unknown,
        }
    }
}

#[derive(Clone, PartialEq, Debug)]
pub struct State {
    pub stack: Vec<Ty>,
    pub locals: Vec<Ty>,
}

/// What the code generator needs to know about an accepted function.
pub struct Plan {
    /// Entry state of each instruction; None for unreachable ones.
    pub states: Vec<Option<State>>,
    pub nargs: u32,
    pub nlocals: u32,
    pub max_stack: u32,
    /// Instruction indices that are targets of backward jumps (loop heads). Each is a
    /// place the compiled code can stop at to let the VM check its time budget, and
    /// resume from later; the operand stack is empty there.
    pub loop_heads: Vec<u32>,
    /// True when the function contains a direct self-recursive call (`Op::Call` on `SelfFn`).
    pub uses_self_call: bool,
    /// True when `SelfFn` was loaded via `Op::LoadGlobal(code.name)` (requires a global-binding
    /// identity check at entry so shadowing or rebinding falls back to the interpreter).
    pub checks_self_global: bool,
}

/// Limits that keep compiled frames small and every slot addressable on ARM64.
const MAX_OPS: usize = 4000;
const MAX_LOCALS: u32 = 256;
const MAX_ARGS: u32 = 32;
const MAX_STACK: usize = 64;
const MAX_LOOP_HEADS: usize = 200;

fn num_const(code: &FunctionCode, k: u32) -> Option<f64> {
    match code.consts.get(k as usize) {
        Some(Val::Number(n)) => Some(*n),
        _ => None,
    }
}

fn known(t: Ty) -> bool {
    matches!(t, Ty::Num | Ty::Bool)
}

/// The value of a global that no script can change: `NaN`, `Infinity` and `undefined`
/// are non-writable, non-configurable properties of every global object, and a
/// global lexical declaration of these names is an early error.
pub fn constant_global(code: &FunctionCode, k: u32) -> Option<Option<f64>> {
    match code.consts.get(k as usize) {
        Some(Val::String(s)) => match &**s {
            "NaN" => Some(Some(f64::NAN)),
            "Infinity" => Some(Some(f64::INFINITY)),
            "undefined" => Some(None),
            _ => None,
        },
        _ => None,
    }
}

/// The jump target of `op`, if it is a jump.
pub fn jump_target(op: &Op) -> Option<u32> {
    match *op {
        Op::Jump(t)
        | Op::JumpIfFalse(t)
        | Op::JumpIfTrue(t)
        | Op::JumpIfFalseKeep(t)
        | Op::JumpIfTrueKeep(t)
        | Op::JumpIfLocalNotLtConst { target: t, .. }
        | Op::JumpIfLocalNotLtLocal { target: t, .. }
        | Op::JumpIfLocalNotLtEqConst { target: t, .. }
        | Op::JumpIfLocalNotLtEqLocal { target: t, .. }
        | Op::JumpIfLocalLtConst { target: t, .. }
        | Op::JumpIfLocalLtLocal { target: t, .. }
        | Op::JumpIfLocalLtEqConst { target: t, .. }
        | Op::JumpIfLocalLtEqLocal { target: t, .. } => Some(t),
        _ => None,
    }
}

thread_local! {
    static LAST_IP: std::cell::Cell<usize> = const { std::cell::Cell::new(usize::MAX) };
}

/// The instruction the last rejected analysis stopped at, for the JIT log (`None`
/// when it was rejected by a check over the whole function).
pub fn last_reject_ip() -> Option<usize> {
    let ip = LAST_IP.with(|c| c.get());
    (ip != usize::MAX).then_some(ip)
}

/// Analyses `code`; None if tier 1 cannot compile it.
pub fn analyze(code: &FunctionCode) -> Option<Plan> {
    LAST_IP.with(|c| c.set(usize::MAX));
    if code.is_generator || code.is_async || code.is_derived_constructor || code.is_class_constructor {
        return None;
    }
    let ops = &code.code;
    if ops.is_empty() || ops.len() > MAX_OPS || code.nlocals > MAX_LOCALS {
        return None;
    }
    // Arguments read, and constants that must be numbers.
    let mut nargs = 0u32;
    for op in ops {
        match *op {
            Op::LoadArg(i) => nargs = nargs.max(i + 1),
            Op::ArgToLocal { arg, .. } => nargs = nargs.max(u32::from(arg) + 1),
            _ => {}
        }
    }
    if nargs > MAX_ARGS {
        return None;
    }
    let nlocals = code.nlocals;
    let mut states: Vec<Option<State>> = vec![None; ops.len()];
    states[0] = Some(State { stack: Vec::new(), locals: vec![Ty::Undef; nlocals as usize] });
    let mut work = vec![0usize];
    let mut max_stack = 0usize;
    let mut uses_self_call = false;
    let mut checks_self_global = false;

    // Merges `st` into the entry state of `at`, queueing it when it changed.
    fn flow(states: &mut [Option<State>], work: &mut Vec<usize>, at: usize, st: &State) -> Option<()> {
        let slot = states.get_mut(at)?;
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
        LAST_IP.with(|c| c.set(ip));
        let mut st = states[ip].clone()?;
        let op = ops[ip];
        let pop = |st: &mut State| st.stack.pop();
        let need_local = |st: &State, i: u32| st.locals.get(i as usize).copied();
        // Pops two numeric operands and pushes a number.
        macro_rules! bin_num {
            () => {{
                let b = pop(&mut st)?;
                let a = pop(&mut st)?;
                if !a.numeric() || !b.numeric() {
                    return None;
                }
                st.stack.push(Ty::Num);
            }};
        }
        macro_rules! un_num {
            () => {{
                let a = pop(&mut st)?;
                if !a.numeric() {
                    return None;
                }
                st.stack.push(Ty::Num);
            }};
        }
        macro_rules! local_num {
            ($i:expr) => {{
                if !need_local(&st, $i as u32)?.numeric() {
                    return None;
                }
            }};
        }
        let mut falls_through = true;
        match op {
            Op::Const(k) => {
                num_const(code, k)?;
                st.stack.push(Ty::Num);
            }
            Op::True | Op::False => st.stack.push(Ty::Bool),
            Op::Undefined => st.stack.push(Ty::Undef),
            Op::LoadGlobal(k) => match constant_global(code, k) {
                Some(Some(_)) => st.stack.push(Ty::Num),
                Some(None) => st.stack.push(Ty::Undef),
                None if !code.name.is_empty()
                    && matches!(code.consts.get(k as usize), Some(Val::String(s)) if &**s == &*code.name) =>
                {
                    checks_self_global = true;
                    st.stack.push(Ty::SelfFn);
                }
                None => return None,
            },
            Op::Callee => {
                st.stack.push(Ty::SelfFn);
            }
            Op::Call(argc) => {
                if u32::from(argc) != nargs {
                    return None;
                }
                for _ in 0..argc {
                    if !pop(&mut st)?.numeric() {
                        return None;
                    }
                }
                // `Op::Call(argc)` stack: `[callee, this, a0..a_{n-1}]`.
                if pop(&mut st)? != Ty::Undef {
                    return None;
                }
                if pop(&mut st)? != Ty::SelfFn {
                    return None;
                }
                uses_self_call = true;
                st.stack.push(Ty::Num);
            }
            Op::Empty => st.stack.push(Ty::Hole),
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
            Op::LoadLocal(i) => {
                let t = need_local(&st, i)?;
                if matches!(t, Ty::Unknown | Ty::Hole) {
                    return None;
                }
                st.stack.push(t);
            }
            Op::StoreLocal(i) => {
                let t = *st.stack.last()?;
                *st.locals.get_mut(i as usize)? = t;
            }
            Op::StorePopLocal(i) => {
                let t = pop(&mut st)?;
                *st.locals.get_mut(i as usize)? = t;
            }
            Op::LoadArg(_) => st.stack.push(Ty::Num),
            Op::ArgToLocal { slot, .. } => *st.locals.get_mut(slot as usize)? = Ty::Num,
            Op::EqNull | Op::NotEqNull | Op::StrictEqNull | Op::StrictNotEqNull => {
                // Numbers and booleans are never `== null`.
                if !pop(&mut st)?.numeric() {
                    return None;
                }
                st.stack.push(Ty::Bool);
            }
            Op::UpdateLocal { slot, .. } => {
                local_num!(slot);
                st.locals[slot as usize] = Ty::Num;
                st.stack.push(Ty::Num);
            }
            Op::IncLocal(s) | Op::DecLocal(s) => {
                local_num!(s);
                st.locals[s as usize] = Ty::Num;
            }
            Op::AddLocalConst { slot, k } => {
                local_num!(slot);
                num_const(code, k as u32)?;
                st.locals[slot as usize] = Ty::Num;
            }
            Op::AddLocalLocal { dst, src } => {
                local_num!(dst);
                local_num!(src);
                st.locals[dst as usize] = Ty::Num;
            }
            Op::AddToLocalPop(s) => {
                local_num!(s);
                if !pop(&mut st)?.numeric() {
                    return None;
                }
                st.locals[s as usize] = Ty::Num;
            }
            Op::AddConst(k) | Op::SubConst(k) | Op::MulConst(k) | Op::ModConst(k) | Op::BitAndConst(k) => {
                num_const(code, k as u32)?;
                un_num!();
            }
            Op::AddLocal(s) | Op::SubLocal(s) | Op::MulLocal(s) => {
                local_num!(s);
                un_num!();
            }
            Op::Add | Op::Sub | Op::Mul | Op::Div | Op::Mod | Op::Exp | Op::Shl | Op::Shr | Op::UShr | Op::BitAnd | Op::BitOr | Op::BitXor => {
                bin_num!()
            }
            Op::Neg | Op::Plus | Op::ToNumeric | Op::Inc | Op::Dec | Op::BitNot => un_num!(),
            Op::Not => {
                if !pop(&mut st)?.numeric() {
                    return None;
                }
                st.stack.push(Ty::Bool);
            }
            Op::Lt | Op::LtEq | Op::Gt | Op::GtEq | Op::Eq | Op::NotEq => {
                let b = pop(&mut st)?;
                let a = pop(&mut st)?;
                if !a.numeric() || !b.numeric() {
                    return None;
                }
                st.stack.push(Ty::Bool);
            }
            Op::StrictEq | Op::StrictNotEq => {
                let b = pop(&mut st)?;
                let a = pop(&mut st)?;
                // The answer depends on the runtime types unless both are known.
                if !known(a) || !known(b) {
                    return None;
                }
                st.stack.push(Ty::Bool);
            }
            Op::Jump(t) => {
                flow(&mut states, &mut work, t as usize, &st)?;
                falls_through = false;
            }
            Op::JumpIfFalse(t) | Op::JumpIfTrue(t) => {
                if !pop(&mut st)?.numeric() {
                    return None;
                }
                flow(&mut states, &mut work, t as usize, &st)?;
            }
            Op::JumpIfFalseKeep(t) | Op::JumpIfTrueKeep(t) => {
                if !st.stack.last()?.numeric() {
                    return None;
                }
                flow(&mut states, &mut work, t as usize, &st)?;
                pop(&mut st)?;
            }
            Op::JumpIfLocalNotLtConst { slot, k, target }
            | Op::JumpIfLocalNotLtEqConst { slot, k, target }
            | Op::JumpIfLocalLtConst { slot, k, target }
            | Op::JumpIfLocalLtEqConst { slot, k, target } => {
                local_num!(slot);
                num_const(code, k as u32)?;
                flow(&mut states, &mut work, target as usize, &st)?;
            }
            Op::JumpIfLocalNotLtLocal { a, b, target }
            | Op::JumpIfLocalNotLtEqLocal { a, b, target }
            | Op::JumpIfLocalLtLocal { a, b, target }
            | Op::JumpIfLocalLtEqLocal { a, b, target } => {
                local_num!(a);
                local_num!(b);
                flow(&mut states, &mut work, target as usize, &st)?;
            }
            Op::Return => {
                if !matches!(pop(&mut st)?, Ty::Num | Ty::Bool | Ty::Undef) {
                    return None;
                }
                falls_through = false;
            }
            Op::ReturnUndefined => falls_through = false,
            _ => return None,
        }
        max_stack = max_stack.max(st.stack.len());
        if max_stack > MAX_STACK {
            return None;
        }
        if falls_through {
            // Running off the end would return undefined; keep it to explicit returns.
            if ip + 1 >= ops.len() {
                return None;
            }
            flow(&mut states, &mut work, ip + 1, &st)?;
        }
    }

    LAST_IP.with(|c| c.set(usize::MAX));
    // Loop heads: backward jump targets, which must have an empty operand stack.
    let mut loop_heads = Vec::new();
    for (ip, op) in ops.iter().enumerate() {
        if states[ip].is_none() {
            continue;
        }
        if let Some(t) = jump_target(op)
            && (t as usize) <= ip
        {
            if !states[t as usize].as_ref()?.stack.is_empty() {
                return None;
            }
            if !loop_heads.contains(&t) {
                loop_heads.push(t);
            }
        }
    }
    if loop_heads.len() > MAX_LOOP_HEADS {
        return None;
    }
    // A Return of a NumOrBool value was rejected while it was being analysed, but a
    // later merge can still widen a returned value; check the final states once more.
    for (ip, op) in ops.iter().enumerate() {
        if let (Op::Return, Some(s)) = (op, &states[ip]) {
            if uses_self_call {
                if !matches!(s.stack.last(), Some(Ty::Num)) {
                    return None;
                }
            } else if !matches!(s.stack.last(), Some(Ty::Num | Ty::Bool | Ty::Undef)) {
                return None;
            }
        }
        if uses_self_call && matches!(op, Op::ReturnUndefined) && states[ip].is_some() {
            return None;
        }
        if let (Op::StrictEq | Op::StrictNotEq, Some(s)) = (op, &states[ip]) {
            let n = s.stack.len();
            if n < 2 || !known(s.stack[n - 1]) || !known(s.stack[n - 2]) {
                return None;
            }
        }
    }
    // Self-recursive functions keep their call frames contiguous (4096-slot ARM64 imm12 cap
    // requires `2 * frame_len < 4096` so child frame slots stay directly addressable).
    if uses_self_call && (4 + nlocals + nargs + max_stack as u32 + 1) * 2 >= 4096 {
        return None;
    }
    Some(Plan {
        states,
        nargs,
        nlocals,
        max_stack: max_stack as u32,
        loop_heads,
        uses_self_call,
        checks_self_global,
    })
}
