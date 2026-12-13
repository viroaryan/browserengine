//! Pre-computed structured control-flow metadata for O(1) runtime branching.

use std::collections::HashMap;

use crate::types::{FuncBody, Instruction, RawModule, Val};

/// Pre-computed jump target info for one structured control instruction (`block`/`loop`/`if`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockMeta {
    /// PC of matching `Else` if this is an `If` with an `Else` branch.
    pub else_pc: Option<usize>,
    /// PC of matching `End`.
    pub end_pc: usize,
    /// Number of parameters popped on block entry (and kept when branching to a `Loop`).
    pub param_arity: usize,
    /// Number of results kept when exiting or branching out of a `Block`/`If`.
    pub result_arity: usize,
    /// True for `Loop` (branch jumps back to `start_pc + 1`, keeping `param_arity`).
    pub is_loop: bool,
}

/// A validated, control-flow-indexed WebAssembly function ready for fast execution.
#[derive(Debug, Clone)]
pub struct CompiledFunc {
    pub type_idx: u32,
    pub param_count: usize,
    pub result_count: usize,
    /// Zero-initialized default values for non-parameter locals.
    pub local_defaults: Vec<Val>,
    pub ops: Vec<Instruction>,
    /// Maps PC of `Block`/`Loop`/`If` to its [`BlockMeta`].
    pub blocks: HashMap<usize, BlockMeta>,
    /// Maps PC of `Else` to its matching `End` PC.
    pub else_to_end: HashMap<usize, usize>,
}

/// Compiles every locally defined function in a validated [`RawModule`].
pub fn compile_module_funcs(m: &RawModule) -> Vec<CompiledFunc> {
    m.func_types
        .iter()
        .zip(&m.codes)
        .map(|(&type_idx, body)| compile_func(m, type_idx, body))
        .collect()
}

fn compile_func(m: &RawModule, type_idx: u32, body: &FuncBody) -> CompiledFunc {
    let ft = &m.types[type_idx as usize];
    let mut local_defaults = Vec::new();
    for &(n, vt) in &body.locals {
        let def = Val::default_for(vt);
        local_defaults.resize(local_defaults.len() + n as usize, def);
    }

    let mut blocks = HashMap::new();
    let mut else_to_end = HashMap::new();
    // Stack of open control frames: `(start_pc, is_loop, else_pc, param_arity, result_arity)`.
    let mut stack: Vec<(usize, bool, Option<usize>, usize, usize)> = Vec::new();

    for (pc, inst) in body.body.iter().enumerate() {
        match *inst {
            Instruction::Block(bt) => {
                let (p, r) = m.block_sig(bt).unwrap_or_default();
                stack.push((pc, false, None, p.len(), r.len()));
            }
            Instruction::Loop(bt) => {
                let (p, r) = m.block_sig(bt).unwrap_or_default();
                stack.push((pc, true, None, p.len(), r.len()));
            }
            Instruction::If(bt) => {
                let (p, r) = m.block_sig(bt).unwrap_or_default();
                stack.push((pc, false, None, p.len(), r.len()));
            }
            Instruction::Else => {
                if let Some(top) = stack.last_mut() {
                    top.2 = Some(pc);
                }
            }
            Instruction::End => {
                if let Some((start_pc, is_loop, else_pc, param_arity, result_arity)) = stack.pop() {
                    blocks.insert(
                        start_pc,
                        BlockMeta { else_pc, end_pc: pc, param_arity, result_arity, is_loop },
                    );
                    if let Some(ep) = else_pc {
                        else_to_end.insert(ep, pc);
                    }
                }
            }
            _ => {}
        }
    }

    CompiledFunc {
        type_idx,
        param_count: ft.params.len(),
        result_count: ft.results.len(),
        local_defaults,
        ops: body.body.clone(),
        blocks,
        else_to_end,
    }
}
