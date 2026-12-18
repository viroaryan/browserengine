//! Tier-2 Optimizing JIT runtime execution trampoline, OSR cache, and exact deopt.
//!
//! Pure safe Rust (`#![forbid(unsafe_code)]`), invoking compiled buffers strictly through
//! `exec_mem::ExecMem::call`.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use super::super::BUDGET_STEP;
use super::super::exec_mem::ExecMem;
use super::super::masm::TaKind;
use super::super::osr::OsrOutcome;
use super::super::Exit;
use super::builder::{build_function_ir, build_osr_loop_ir};
use super::ir::{DeoptState, IrFunc, TaBindingDesc, verify_ir};
use super::lower_x64::{
    T2_BUDGET, T2_DEPTH, T2_OSR_BUDGET, T2_OSR_DEOPT, T2_OSR_EXIT, T2_RET, T2_STATUS_BOOL,
    T2_STATUS_BUDGET, T2_STATUS_DEOPT, T2_STATUS_NUM, T2_STATUS_UNDEF, T2Layout,
};
use super::opt::{OptStats, optimize};
use super::regalloc::{RegAllocResult, allocate_registers};
use crate::bytecode::FunctionCode;
use crate::heap::{Heap, ObjectKind, TypedArrayKind};
use crate::value::Val;

const T2_MAX_REC_DEPTH: usize = 128;
const T2_MAX_OSR_ENTRIES: usize = 64;

thread_local! {
    static T2_COMPILED_FNS: Cell<u64> = const { Cell::new(0) };
    static T2_COMPILED_OSR: Cell<u64> = const { Cell::new(0) };
    static T2_OVERRIDE: Cell<Option<bool>> = const { Cell::new(None) };
}

pub fn set_tier2_enabled(on: Option<bool>) {
    T2_OVERRIDE.with(|c| c.set(on));
}

pub fn tier2_enabled() -> bool {
    if !super::super::enabled() {
        return false;
    }
    if let Some(v) = T2_OVERRIDE.with(|c| c.get()) {
        return v;
    }
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENV.get_or_init(|| std::env::var("PRITI12_TIER2").map(|v| v != "0").unwrap_or(true))
}

pub fn tier2_compiled_fn_count() -> u64 {
    T2_COMPILED_FNS.with(|c| c.get())
}

pub fn tier2_compiled_osr_count() -> u64 {
    T2_COMPILED_OSR.with(|c| c.get())
}

/// Compilation artifacts from the Tier-2 pipeline (useful for tests & diagnostics).
pub struct Tier2Artifact {
    pub ir: IrFunc,
    pub opt_stats: OptStats,
    pub regalloc: RegAllocResult,
    pub layout: T2Layout,
    pub code: Vec<u8>,
}

/// Runs the full Tier-2 compiler pipeline (`Bytecode -> SSA IR -> Opt -> Range/BCE -> Verify -> RegAlloc -> MachineCode`).
pub fn compile_pipeline(mut ir: IrFunc) -> Option<Tier2Artifact> {
    let opt_stats = optimize(&mut ir);
    let _loop_stats = super::loop_opt::eliminate_redundant_guards(&mut ir);
    if verify_ir(&ir).is_err() {
        return None;
    }
    let regalloc = allocate_registers(&ir);
    #[cfg(target_arch = "x86_64")]
    let (code, layout) = super::lower_x64::lower_x64(&ir, &regalloc);
    #[cfg(target_arch = "aarch64")]
    let (code, layout) = super::lower_a64::lower_a64(&ir, &regalloc);
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    let (code, layout): (Vec<u8>, T2Layout) = return None;

    Some(Tier2Artifact { ir, opt_stats, regalloc, layout, code })
}

/// Compiled Tier-2 whole-function artifact ready to execute.
pub struct Tier2Compiled {
    mem: ExecMem,
    nargs: u32,
    layout: T2Layout,
    uses_self_call: bool,
    pub(crate) checks_self_global: bool,
    pub(crate) uses_math_intrinsics: bool,
    pub(crate) math_guards: Vec<&'static str>,
    pub opt_stats: OptStats,
    pub regs_used_mask: u8,
    pub num_spills: u32,
    frame: RefCell<Vec<f64>>,
}

impl Tier2Compiled {
    pub fn code_size(&self) -> usize {
        self.mem.mapped_len()
    }
}

/// Per-function Tier-2 cache attached to [`super::super::JitSlot`].
#[derive(Default)]
pub struct Tier2Slot {
    compiled: OnceCell<Option<Rc<Tier2Compiled>>>,
    pub(crate) osr: Tier2OsrCache,
}

impl Tier2Slot {
    pub fn is_compiled(&self) -> bool {
        matches!(self.compiled.get(), Some(Some(_)))
    }

    #[inline(always)]
    pub fn rejected(&self) -> bool {
        matches!(self.compiled.get(), Some(None))
    }

    pub fn get_or_compile(&self, code: &FunctionCode) -> Option<Rc<Tier2Compiled>> {
        self.compiled.get_or_init(|| compile_fn(code)).clone()
    }
}

fn compile_fn(code: &FunctionCode) -> Option<Rc<Tier2Compiled>> {
    let ir = build_function_ir(code)?;
    let art = compile_pipeline(ir)?;
    let total_slots = if art.ir.uses_self_call {
        (art.layout.frame_len as usize).checked_mul(T2_MAX_REC_DEPTH)?
    } else {
        art.layout.frame_len as usize
    };
    let mem = ExecMem::new(&art.code, total_slots)?;
    T2_COMPILED_FNS.with(|c| c.set(c.get() + 1));
    Some(Rc::new(Tier2Compiled {
        mem,
        nargs: art.ir.nargs,
        layout: art.layout,
        uses_self_call: art.ir.uses_self_call,
        checks_self_global: art.ir.checks_self_global,
        uses_math_intrinsics: art.ir.uses_math_intrinsics,
        math_guards: art.ir.math_guards,
        opt_stats: art.opt_stats,
        regs_used_mask: art.regalloc.regs_used_mask,
        num_spills: art.regalloc.num_spills,
        frame: RefCell::new(vec![0.0; total_slots]),
    }))
}

pub(crate) fn accepts(c: &Tier2Compiled, args: &[Val]) -> bool {
    args.len() >= c.nargs as usize && args[..c.nargs as usize].iter().all(|a| matches!(a, Val::Number(_)))
}

pub(crate) fn run_fn(c: &Tier2Compiled, args: &[Val], resume: u32, rec_budget: u64) -> Exit {
    let Ok(mut frame) = c.frame.try_borrow_mut() else {
        return Exit::Deopt;
    };
    if resume == 0 {
        if c.uses_self_call {
            frame[T2_DEPTH as usize] = (T2_MAX_REC_DEPTH - 1) as f64;
        } else {
            frame.fill(0.0);
        }
        for i in 0..c.nargs as usize {
            if let Val::Number(n) = args[i] {
                frame[c.layout.arg_slot(i as u32) as usize] = n;
            }
        }
    }
    let step = if c.uses_self_call { rec_budget.max(1) } else { BUDGET_STEP };
    frame[T2_BUDGET as usize] = f64::from_bits(step);
    let status = c.mem.call(&mut frame, resume);
    match status & 0xff {
        T2_STATUS_NUM => Exit::Done(Val::Number(frame[T2_RET as usize])),
        T2_STATUS_BOOL => Exit::Done(Val::Bool(frame[T2_RET as usize] != 0.0)),
        T2_STATUS_UNDEF => Exit::Done(Val::Undefined),
        T2_STATUS_BUDGET => Exit::Budget(status >> 8),
        T2_STATUS_DEOPT => Exit::Deopt,
        s => unreachable!("bad Tier-2 JIT status {s}"),
    }
}

// ---------------------------------------------------------------------------
// Tier-2 OSR Loop Cache & Trampoline

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum OsrKeyTy {
    Num,
    Bool,
    Undef,
    Hole,
    Ta(TaKind),
    Other,
}

fn classify_osr_locals(locals: &[Val], heap: &Heap) -> Vec<OsrKeyTy> {
    locals
        .iter()
        .map(|v| match v {
            Val::Number(_) => OsrKeyTy::Num,
            Val::Bool(_) => OsrKeyTy::Bool,
            Val::Undefined => OsrKeyTy::Undef,
            Val::Empty => OsrKeyTy::Hole,
            Val::Object(o) => match heap.get(*o).kind {
                ObjectKind::TypedArray { kind: TypedArrayKind::Uint8, .. } => OsrKeyTy::Ta(TaKind::Uint8),
                ObjectKind::TypedArray { kind: TypedArrayKind::Int32, .. } => OsrKeyTy::Ta(TaKind::Int32),
                ObjectKind::TypedArray { kind: TypedArrayKind::Uint32, .. } => OsrKeyTy::Ta(TaKind::Uint32),
                ObjectKind::TypedArray { kind: TypedArrayKind::Float32, .. } => OsrKeyTy::Ta(TaKind::Float32),
                ObjectKind::TypedArray { kind: TypedArrayKind::Float64, .. } => OsrKeyTy::Ta(TaKind::Float64),
                _ => OsrKeyTy::Other,
            },
            _ => OsrKeyTy::Other,
        })
        .collect()
}

pub struct Tier2OsrCompiled {
    mem: ExecMem,
    layout: T2Layout,
    nlocals: usize,
    ta_bindings: Vec<TaBindingDesc>,
    osr_exits: Vec<DeoptState>,
    deopts: Vec<DeoptState>,
    pub(crate) uses_math_intrinsics: bool,
    pub(crate) math_guards: Vec<&'static str>,
    frame: RefCell<Vec<f64>>,
}

/// An OSR cache key: the loop header's bytecode offset and the types of the live values.
type OsrKey = (u32, Vec<OsrKeyTy>);

#[derive(Default)]
pub struct Tier2OsrCache {
    entries: RefCell<HashMap<OsrKey, Option<Rc<Tier2OsrCompiled>>>>,
}

impl Tier2OsrCache {
    pub(crate) fn get_or_compile(
        &self,
        code: &FunctionCode,
        loop_head: u32,
        locals: &[Val],
        heap: &Heap,
    ) -> Option<Rc<Tier2OsrCompiled>> {
        let key = (loop_head, classify_osr_locals(locals, heap));
        if let Some(existing) = self.entries.borrow().get(&key) {
            return existing.clone();
        }
        if self.entries.borrow().len() >= T2_MAX_OSR_ENTRIES {
            return None;
        }
        let compiled = compile_osr(code, loop_head, locals, heap);
        self.entries.borrow_mut().insert(key, compiled.clone());
        compiled
    }
}

fn compile_osr(
    code: &FunctionCode,
    loop_head: u32,
    locals: &[Val],
    heap: &Heap,
) -> Option<Rc<Tier2OsrCompiled>> {
    let ir = build_osr_loop_ir(code, loop_head, locals, heap)?;
    let art = compile_pipeline(ir)?;
    let total_slots = art.layout.frame_len as usize;
    let mem = ExecMem::new(&art.code, total_slots)?;
    T2_COMPILED_OSR.with(|c| c.set(c.get() + 1));
    Some(Rc::new(Tier2OsrCompiled {
        mem,
        layout: art.layout,
        nlocals: code.nlocals as usize,
        ta_bindings: art.ir.ta_bindings,
        osr_exits: art.ir.osr_exits,
        deopts: art.ir.deopts,
        uses_math_intrinsics: art.ir.uses_math_intrinsics,
        math_guards: art.ir.math_guards,
        frame: RefCell::new(vec![0.0; total_slots]),
    }))
}

pub(crate) fn prepare_osr_entry(
    c: &Tier2OsrCompiled,
    stack: &[Val],
    base: usize,
    heap: &mut Heap,
) -> bool {
    let Ok(mut frame) = c.frame.try_borrow_mut() else {
        return false;
    };
    frame.fill(0.0);

    for slot in 0..c.nlocals {
        match stack[base + slot] {
            Val::Number(n) => frame[c.layout.osr_local_slot(slot as u32) as usize] = n,
            Val::Bool(b) => frame[c.layout.osr_local_slot(slot as u32) as usize] = if b { 1.0 } else { 0.0 },
            _ => {}
        }
    }

    for (bi, binding) in c.ta_bindings.iter().enumerate() {
        let Val::Object(ta_obj) = stack[base + binding.local_slot as usize] else {
            return false;
        };
        let ObjectKind::TypedArray { kind, buffer, byte_offset, length } = heap.get(ta_obj).kind else {
            return false;
        };
        let expected_bpe = match (binding.kind, kind) {
            (TaKind::Uint8, TypedArrayKind::Uint8) => 1usize,
            (TaKind::Int32, TypedArrayKind::Int32) => 4,
            (TaKind::Uint32, TypedArrayKind::Uint32) => 4,
            (TaKind::Float32, TypedArrayKind::Float32) => 4,
            (TaKind::Float64, TypedArrayKind::Float64) => 8,
            _ => return false,
        };
        let ObjectKind::ArrayBuffer { data: crate::shared_memory::BufData::Local(data), detached, immutable, .. } = &mut heap.get_mut(buffer).kind else {
            return false;
        };
        if *detached || (binding.written && *immutable) {
            return false;
        }
        let avail_bytes = data.len().saturating_sub(byte_offset);
        let elem_len = match length {
            Some(l) if l.saturating_mul(expected_bpe) <= avail_bytes => l,
            None => avail_bytes / expected_bpe,
            _ => return false,
        };
        let ptr_addr = if elem_len == 0 {
            data.as_mut_ptr() as usize
        } else {
            data[byte_offset..].as_mut_ptr() as usize
        };
        frame[c.layout.ta_ptr_slot(bi as u16) as usize] = f64::from_bits(ptr_addr as u64);
        frame[c.layout.ta_len_slot(bi as u16) as usize] = f64::from_bits(elem_len as u64);
    }

    true
}

pub(crate) fn step_osr(
    c: &Tier2OsrCompiled,
    stack: &mut Vec<Val>,
    base: usize,
    resume: u32,
) -> OsrOutcome {
    let Ok(mut frame) = c.frame.try_borrow_mut() else {
        return OsrOutcome::GuardFailed;
    };
    frame[T2_BUDGET as usize] = f64::from_bits(BUDGET_STEP);
    let status = c.mem.call(&mut frame, resume);
    match status & 0xff {
        T2_OSR_EXIT => {
            let exit_id = (status >> 8) as usize;
            let es = &c.osr_exits[exit_id];
            for &(slot, _, is_bool) in &es.locals {
                let raw = frame[c.layout.osr_local_slot(slot) as usize];
                stack[base + slot as usize] = if is_bool { Val::Bool(raw != 0.0) } else { Val::Number(raw) };
            }
            OsrOutcome::Exit(es.resume_ip)
        }
        T2_OSR_BUDGET => OsrOutcome::Budget(status >> 8),
        T2_OSR_DEOPT => {
            let deopt_id = (status >> 8) as usize;
            let ds = &c.deopts[deopt_id];
            for &(slot, _, is_bool) in &ds.locals {
                let raw = frame[c.layout.osr_local_slot(slot) as usize];
                stack[base + slot as usize] = if is_bool { Val::Bool(raw != 0.0) } else { Val::Number(raw) };
            }
            for (si, &(_, is_bool)) in ds.stack.iter().enumerate() {
                let raw = frame[c.layout.deopt_stack_slot(si as u32) as usize];
                stack.push(if is_bool { Val::Bool(raw != 0.0) } else { Val::Number(raw) });
            }
            OsrOutcome::Deopt(ds.resume_ip)
        }
        s => unreachable!("bad Tier-2 OSR status {s}"),
    }
}
