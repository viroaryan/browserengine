//! priti12's baseline JIT compiler (tier 1).
//!
//! Functions that only compute with numbers and booleans (see [`analyze`]) are
//! compiled to native code on their first call and run without the interpreter. The
//! compiled code works on a frame of `f64` slots, returns to the VM every 256 loop
//! iterations so the VM can enforce its time budget, and can be resumed at the loop
//! head it stopped at. Anything the analysis cannot prove keeps running in the
//! interpreter, so the JIT never changes what a program computes, only how fast.
//!
//! Back ends: x86-64 ([`x64`]) and ARM64 ([`a64`]), both on Linux and Android. On other
//! targets nothing is compiled. Set `PRITI12_JIT=0` to turn the JIT off.

pub mod a64;
pub mod analyze;
pub mod codegen;
pub mod exec_mem;
pub mod helpers;
pub mod masm;
pub mod osr;
pub mod tier2;
pub mod x64;

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;

use crate::bytecode::FunctionCode;
use crate::value::Val;
use codegen::{BUDGET, DEPTH, Layout, STATUS_BOOL, STATUS_BUDGET, STATUS_DEOPT, STATUS_NUM, STATUS_UNDEF};
use exec_mem::ExecMem;

/// Loop iterations between two returns to the VM's budget check.
pub const BUDGET_STEP: u64 = 16384;

/// Maximum recursive call depth handled directly inside self-recursive JIT code; deeper
/// calls deopt cleanly to the interpreter (which enforces JS stack limits and RangeError).
const MAX_REC_DEPTH: usize = 128;

/// Native code for one function.
pub struct Compiled {
    mem: ExecMem,
    nargs: u32,
    first_arg: u32,
    uses_self_call: bool,
    pub(crate) checks_self_global: bool,
    frame: RefCell<Vec<f64>>,
}

impl Compiled {
    pub fn code_size(&self) -> usize {
        self.mem.mapped_len()
    }
}

/// Per-function JIT state, kept on [`FunctionCode`].
#[derive(Default)]
pub struct JitSlot {
    compiled: OnceCell<Option<Rc<Compiled>>>,
    pub(crate) osr: osr::OsrCache,
    pub(crate) tier2: tier2::Tier2Slot,
}

impl std::fmt::Debug for JitSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self.compiled.get() {
            None => "untried",
            Some(None) => "interpreted",
            Some(Some(_)) => "compiled",
        };
        write!(f, "JitSlot({s})")
    }
}

impl JitSlot {
    /// Whether the function has been compiled.
    pub fn is_compiled(&self) -> bool {
        matches!(self.compiled.get(), Some(Some(_)))
    }

    /// Whether tier 1 already looked at the function and turned it down: the interpreter's
    /// call path checks this first so rejected functions pay one load per call.
    #[inline(always)]
    pub fn rejected(&self) -> bool {
        matches!(self.compiled.get(), Some(None))
    }
}

thread_local! {
    static OVERRIDE: Cell<Option<bool>> = const { Cell::new(None) };
}

/// Turns the JIT on or off for this thread (tests compare both).
pub fn set_enabled(on: Option<bool>) {
    OVERRIDE.with(|o| o.set(on));
}

pub fn enabled() -> bool {
    if !exec_mem::SUPPORTED {
        return false;
    }
    if let Some(v) = OVERRIDE.with(|o| o.get()) {
        return v;
    }
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENV.get_or_init(|| std::env::var("PRITI12_JIT").map(|v| v != "0").unwrap_or(true))
}

/// Machine code for `code` on this machine, if tier 1 accepts it.
pub fn compile_native(code: &FunctionCode) -> Option<(Vec<u8>, Layout, analyze::Plan)> {
    let plan = analyze::analyze(code)?;
    let lay = Layout::of(&plan);
    #[cfg(target_arch = "x86_64")]
    let bytes = {
        let mut m = x64::X64::new();
        codegen::generate(&mut m, code, &plan);
        masm::Masm::finish(m)
    };
    #[cfg(target_arch = "aarch64")]
    let bytes = {
        let mut m = a64::A64::new();
        codegen::generate(&mut m, code, &plan);
        masm::Masm::finish(m)
    };
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    let bytes: Vec<u8> = return None;
    Some((bytes, lay, plan))
}

thread_local! {
    pub(super) static COMPILED: Cell<u64> = const { Cell::new(0) };
}

/// How many functions / OSR loops this thread has compiled (Tier 1 + Tier 2).
pub fn compiled_count() -> u64 {
    COMPILED.with(|c| c.get())
        + tier2::tier2_compiled_fn_count()
        + tier2::tier2_compiled_osr_count()
}

fn compile(code: &FunctionCode) -> Option<Rc<Compiled>> {
    let (bytes, lay, plan) = compile_native(code)?;
    let total_slots = if plan.uses_self_call {
        (lay.frame_len as usize).checked_mul(MAX_REC_DEPTH)?
    } else {
        lay.frame_len as usize
    };
    let mem = ExecMem::new(&bytes, total_slots)?;
    COMPILED.with(|c| c.set(c.get() + 1));
    Some(Rc::new(Compiled {
        mem,
        nargs: plan.nargs,
        first_arg: lay.first_arg,
        uses_self_call: plan.uses_self_call,
        checks_self_global: plan.checks_self_global,
        frame: RefCell::new(vec![0.0; total_slots]),
    }))
}

/// The compiled form of `code`, compiling it on first use.
pub fn get(code: &FunctionCode) -> Option<Rc<Compiled>> {
    code.jit.compiled
        .get_or_init(|| {
            let c = compile(code);
            if log_enabled() {
                match &c {
                    Some(c) => eprintln!("priti12 jit: compiled {} ({} bytes mapped)", code.name, c.code_size()),
                    None => match analyze::last_reject_ip() {
                        Some(ip) => eprintln!("priti12 jit: interpreting {}: stopped at {ip} {:?}", code.name, code.code[ip]),
                        None => eprintln!("priti12 jit: interpreting {}: whole-function check", code.name),
                    },
                }
            }
            c
        })
        .clone()
}

pub(super) fn log_enabled() -> bool {
    static LOG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *LOG.get_or_init(|| std::env::var_os("PRITI12_JIT_LOG").is_some())
}

/// How a compiled run ended.
pub(crate) enum Exit {
    Done(Val),
    /// The loop budget ran out; call [`run`] again with this resume point after the VM
    /// has counted [`BUDGET_STEP`] ticks.
    Budget(u32),
    /// Self-recursive code hit its depth or budget cap; fall back to the interpreter.
    Deopt,
}

/// Whether `args` can be passed to the compiled code: it reads arguments as numbers.
pub(crate) fn accepts(c: &Compiled, args: &[Val]) -> bool {
    args.len() >= c.nargs as usize && args[..c.nargs as usize].iter().all(|a| matches!(a, Val::Number(_)))
}

/// Starts (`resume == 0`, with `args`) or resumes a run.
pub(crate) fn run(c: &Compiled, args: &[Val], resume: u32, rec_budget: u64) -> Exit {
    let Ok(mut frame) = c.frame.try_borrow_mut() else {
        return Exit::Deopt;
    };
    if resume == 0 {
        if c.uses_self_call {
            frame[DEPTH as usize] = (MAX_REC_DEPTH - 1) as f64;
        } else {
            frame.fill(0.0);
        }
        for i in 0..c.nargs as usize {
            if let Val::Number(n) = args[i] {
                frame[c.first_arg as usize + i] = n;
            }
        }
    }
    let step = if c.uses_self_call { rec_budget.max(1) } else { BUDGET_STEP };
    frame[BUDGET as usize] = f64::from_bits(step);
    let status = c.mem.call(&mut frame, resume);
    match status & 0xff {
        STATUS_NUM => Exit::Done(Val::Number(frame[codegen::RET as usize])),
        STATUS_BOOL => Exit::Done(Val::Bool(frame[codegen::RET as usize] != 0.0)),
        STATUS_UNDEF => Exit::Done(Val::Undefined),
        STATUS_BUDGET => Exit::Budget(status >> 8),
        STATUS_DEOPT => Exit::Deopt,
        s => unreachable!("bad JIT status {s}"),
    }
}

#[cfg(test)]
mod tests;
