//! Native-stack budget for the recursive parts of the engine.
//!
//! The parser, the compiler, `JSON.parse`/`JSON.stringify` and the RegExp parser
//! are recursive. A hostile page (`((((...))))` nested 10^5 deep) must get a
//! catchable error, never a native stack overflow that aborts the whole browser
//! process. Each recursive component records the stack address when it starts and
//! stops once it has used more than the budget below.

use std::sync::atomic::{AtomicUsize, Ordering};

/// Stack bytes a single parse, compile or JSON/RegExp operation may use by default.
/// Comfortably inside a 4 MiB thread even when entered from deep inside the VM.
pub const DEFAULT_STACK_BUDGET: usize = 1024 * 1024;

static BUDGET: AtomicUsize = AtomicUsize::new(DEFAULT_STACK_BUDGET);

/// Sets the stack budget (bytes) for recursive engine phases on every thread.
/// Embedders that run the engine on a large-stack thread may raise it.
pub fn set_stack_budget(bytes: usize) {
    BUDGET.store(bytes.max(64 * 1024), Ordering::Relaxed);
}

/// The current per-operation stack budget in bytes.
pub fn stack_budget() -> usize {
    BUDGET.load(Ordering::Relaxed)
}

/// Address of a local on the current stack. Only compared, never dereferenced.
#[inline(never)]
pub(crate) fn marker() -> usize {
    let m = 0u8;
    std::hint::black_box(&m) as *const u8 as usize
}

/// Remembers where a recursive operation started on the stack.
#[derive(Clone, Copy, Debug)]
pub(crate) struct StackGuard {
    base: usize,
    limit: usize,
}

impl StackGuard {
    pub(crate) fn new() -> Self {
        Self { base: marker(), limit: stack_budget() }
    }

    /// `true` once this operation has used more stack than its budget.
    #[inline]
    pub(crate) fn exceeded(&self) -> bool {
        // Stacks grow down on every target Rust supports; abs_diff keeps it direction-safe.
        marker().abs_diff(self.base) > self.limit
    }
}

impl Default for StackGuard {
    fn default() -> Self {
        Self::new()
    }
}

/// The message every engine phase uses when it runs out of stack budget.
pub const STACK_EXCEEDED: &str = "Maximum call stack size exceeded";
