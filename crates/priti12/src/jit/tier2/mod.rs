//! `priti12` Tier-2 Optimizing SSA JIT Compiler.
//!
//! Pure safe Rust (`#![forbid(unsafe_code)]`) across the entire compiler pipeline:
//! - [`ir`]        : Typed SSA Intermediate Representation, CFG, Phi nodes, IR verifier
//! - [`builder`]   : Bytecode-to-SSA CFG Builder (whole-function + OSR + `Math.*` intrinsics)
//! - [`opt`]       : Dominator tree, natural loops, constant folding, strength reduction, GVN, LICM, DCE
//! - [`regalloc`]  : Liveness analysis, Linear-Scan Register Allocator (`xmm4..xmm11` / `d8..d15`), cycle-safe parallel-move Phi resolver
//! - [`lower_x64`] : Register-allocated x86-64 (System V ABI) native codegen
//! - [`lower_a64`] : Register-allocated ARM64 (AAPCS64) native codegen
//! - [`runtime`]   : Tier-2 execution trampoline, OSR cache, and exact deoptimization.

pub mod builder;
pub mod ic;
pub mod inline;
pub mod ir;
pub mod loop_opt;
pub mod lower_a64;
pub mod lower_x64;
pub mod opt;
pub mod regalloc;
pub mod runtime;

pub use ic::{
    CallFeedback, ElemFeedback, ElemReceiverKind, FeedbackCell, FeedbackVector, IcState,
    PropFeedback, UnboxedDenseArray, UnboxedObjSlots, ValueTag,
};
pub use inline::{InlinePolicy, InlineStats, can_inline, inline_at_site};
pub use ir::{IrFunc, verify_ir};
pub use loop_opt::{IntRange, LoopOptStats, RangeAnalysis, eliminate_redundant_guards};
pub use opt::{OptStats, optimize};
pub use regalloc::{RegAllocResult, allocate_registers};
pub use runtime::{
    Tier2Artifact, Tier2Compiled, Tier2OsrCache, Tier2OsrCompiled, Tier2Slot, compile_pipeline,
    set_tier2_enabled, tier2_compiled_fn_count, tier2_compiled_osr_count, tier2_enabled,
};

#[cfg(test)]
mod tests;
