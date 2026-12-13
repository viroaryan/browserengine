//! SSA Call-Site Inliner for Tier-2 Optimizing JIT.
//!
//! Pure safe Rust (`#![forbid(unsafe_code)]`).
//!
//! Clones small monomorphic numeric callees directly into a caller's [`IrFunc`] SSA CFG:
//! - Remaps all callee [`BlockId`]s and [`VReg`]s cleanly without collisions.
//! - Binds callee `IrOp::Param(i)` directly to the caller's argument [`VReg`]s.
//! - Splits the caller block at the call site into `pre_call_bb` and `cont_bb`.
//! - Redirects all callee `Terminator::Return` blocks to `cont_bb`, joining return values
//!   with a `Phi` node (eliminated automatically when there is a single return site!).
//! - Propagates `math_guards` from callee to caller so intrinsic monkey-patching stays sound.

use std::collections::HashMap;

use super::ir::{BasicBlock, BlockId, IrFunc, IrInst, IrOp, IrType, Phi, Terminator, VReg};

/// Cost heuristics controlling Tier-2 function inlining.
#[derive(Clone, Copy, Debug)]
pub struct InlinePolicy {
    /// Maximum SSA instructions in a callee eligible for inlining.
    pub max_callee_insts: usize,
    /// Maximum basic blocks in a callee eligible for inlining.
    pub max_callee_blocks: usize,
    /// Maximum total instructions allowed in the caller after inlining.
    pub max_caller_insts: usize,
    /// Maximum nested inline depth.
    pub max_depth: u32,
}

impl Default for InlinePolicy {
    fn default() -> Self {
        Self {
            max_callee_insts: 64,
            max_callee_blocks: 16,
            max_caller_insts: 1024,
            max_depth: 3,
        }
    }
}

/// Statistics produced by an inlining pass.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct InlineStats {
    pub sites_inlined: u32,
    pub blocks_added: u32,
    pub insts_added: u32,
    pub sites_rejected_size: u32,
    pub sites_rejected_recursive: u32,
}

/// Returns total instruction count across all reachable blocks of `func`.
pub fn count_insts(func: &IrFunc) -> usize {
    func.rpo().iter().map(|&bb| func.block(bb).insts.len()).sum()
}

/// Checks whether `callee` satisfies `policy` for safe inlining into `caller`.
pub fn can_inline(caller: &IrFunc, callee: &IrFunc, policy: &InlinePolicy) -> Result<(), &'static str> {
    if callee.is_osr {
        return Err("cannot inline OSR loop IR");
    }
    if callee.uses_self_call {
        return Err("recursive callee");
    }
    if callee.blocks.len() > policy.max_callee_blocks {
        return Err("callee exceeds max block budget");
    }
    let callee_insts = count_insts(callee);
    if callee_insts > policy.max_callee_insts {
        return Err("callee exceeds max instruction budget");
    }
    let caller_insts = count_insts(caller);
    if caller_insts + callee_insts > policy.max_caller_insts {
        return Err("caller exceeds total instruction budget");
    }
    Ok(())
}

/// Inlines `callee` directly into `caller` at `(call_bb, call_inst_idx)` replacing the
/// instruction at `call_inst_idx` (which produces `call_dst`) with the cloned callee CFG.
///
/// `call_args` are the caller [`VReg`]s passed to `callee`'s `Param(0..nargs)`.
/// Returns the [`BlockId`] of the continuation block following the inlined call.
pub fn inline_at_site(
    caller: &mut IrFunc,
    call_bb: BlockId,
    call_inst_idx: usize,
    call_args: &[VReg],
    callee: &IrFunc,
    policy: &InlinePolicy,
    stats: &mut InlineStats,
) -> Result<BlockId, &'static str> {
    if let Err(reason) = can_inline(caller, callee, policy) {
        if reason.contains("recursive") {
            stats.sites_rejected_recursive += 1;
        } else {
            stats.sites_rejected_size += 1;
        }
        return Err(reason);
    }

    // 1. Split `call_bb` into `[0..call_inst_idx]` (stays in `call_bb`) and
    //    `[call_inst_idx+1..]` (moves to `cont_bb`, along with the original terminator).
    let call_inst = caller.block(call_bb).insts[call_inst_idx].clone();
    let tail_insts: Vec<IrInst> = caller.block_mut(call_bb).insts.split_off(call_inst_idx + 1);
    let _removed_call = caller.block_mut(call_bb).insts.pop();
    let orig_term = std::mem::replace(
        &mut caller.block_mut(call_bb).term,
        Terminator::Return { val: None, ty: IrType::Undef },
    );

    let cont_bb = caller.new_block(None);
    caller.block_mut(cont_bb).insts = tail_insts;
    caller.block_mut(cont_bb).term = orig_term;

    // Update any existing Phis in successors of `call_bb` to point from `cont_bb` instead of `call_bb`!
    let orig_succs = caller.block(cont_bb).term.successors();
    for succ in orig_succs {
        for phi in &mut caller.block_mut(succ).phis {
            for (pred, _) in &mut phi.inputs {
                if *pred == call_bb {
                    *pred = cont_bb;
                }
            }
        }
    }

    // 2. Allocate fresh `BlockId`s and `VReg`s for every reachable block & def in `callee`.
    let callee_rpo = callee.rpo();
    let mut bb_map: HashMap<BlockId, BlockId> = HashMap::with_capacity(callee_rpo.len());
    for &cbb in &callee_rpo {
        let fresh = caller.new_block(None);
        bb_map.insert(cbb, fresh);
    }

    // Ensure an `undef` VReg is available if callee reads an omitted argument or returns void.
    let mut undef_vreg: Option<VReg> = None;
    let get_undef = |caller: &mut IrFunc, slot: &mut Option<VReg>, bb: BlockId| -> VReg {
        if let Some(v) = *slot {
            v
        } else {
            let v = caller.emit(bb, IrType::Undef, IrOp::ConstUndef);
            *slot = Some(v);
            v
        }
    };

    let mut vreg_map: HashMap<VReg, VReg> = HashMap::new();
    for &cbb in &callee_rpo {
        let cb = callee.block(cbb);
        for phi in &cb.phis {
            let fresh_v = caller.new_vreg(phi.ty);
            vreg_map.insert(phi.dst, fresh_v);
        }
        for inst in &cb.insts {
            if let Some(dst) = inst.dst {
                if let IrOp::Param(pi) = inst.op {
                    // Bind `Param(pi)` directly to the caller's argument VReg!
                    let arg_v = call_args
                        .get(pi as usize)
                        .copied()
                        .unwrap_or_else(|| get_undef(caller, &mut undef_vreg, call_bb));
                    vreg_map.insert(dst, arg_v);
                } else {
                    let fresh_v = caller.new_vreg(inst.ty);
                    vreg_map.insert(dst, fresh_v);
                }
            }
        }
    }

    let remap_v = |v: VReg| -> VReg { vreg_map.get(&v).copied().unwrap_or(v) };
    let remap_bb = |b: BlockId| -> BlockId { bb_map.get(&b).copied().unwrap_or(b) };

    // 3. Clone callee blocks into `caller`, turning `Terminator::Return` into `Jump(cont_bb)`.
    let mut return_inputs: Vec<(BlockId, VReg)> = Vec::new();
    let mut insts_added = 0u32;

    for &cbb in &callee_rpo {
        let cb = callee.block(cbb);
        let target_bb = remap_bb(cbb);

        let mut new_phis = Vec::with_capacity(cb.phis.len());
        for phi in &cb.phis {
            new_phis.push(Phi {
                dst: remap_v(phi.dst),
                ty: phi.ty,
                inputs: phi.inputs.iter().map(|&(p, v)| (remap_bb(p), remap_v(v))).collect(),
                local_slot: None,
            });
        }

        let mut new_insts = Vec::with_capacity(cb.insts.len());
        for inst in &cb.insts {
            if matches!(inst.op, IrOp::Param(_)) {
                continue; // already mapped directly to caller arg VReg
            }
            let mut op = inst.op.clone();
            op.rewrite_uses(remap_v);
            // Adjust resume IDs on budget checks if callee had loops.
            if let IrOp::BudgetCheck { ref mut is_self_rec, .. } = op {
                *is_self_rec = caller.uses_self_call;
            }
            new_insts.push(IrInst { dst: inst.dst.map(remap_v), ty: inst.ty, op });
            insts_added += 1;
        }

        let new_term = match &cb.term {
            Terminator::Jump(t) => Terminator::Jump(remap_bb(*t)),
            Terminator::Branch { cond, then_bb, else_bb } => Terminator::Branch {
                cond: remap_v(*cond),
                then_bb: remap_bb(*then_bb),
                else_bb: remap_bb(*else_bb),
            },
            Terminator::BranchCmp { lhs, rhs, cond, then_bb, else_bb } => Terminator::BranchCmp {
                lhs: remap_v(*lhs),
                rhs: remap_v(*rhs),
                cond: *cond,
                then_bb: remap_bb(*then_bb),
                else_bb: remap_bb(*else_bb),
            },
            Terminator::Return { val, .. } => {
                let rv = match val {
                    Some(v) => remap_v(*v),
                    None => get_undef(caller, &mut undef_vreg, target_bb),
                };
                return_inputs.push((target_bb, rv));
                Terminator::Jump(cont_bb)
            }
            Terminator::OsrExit { exit_id } => Terminator::OsrExit { exit_id: *exit_id },
            Terminator::Deopt { deopt_id } => Terminator::Deopt { deopt_id: *deopt_id },
        };

        let blk: &mut BasicBlock = caller.block_mut(target_bb);
        blk.phis = new_phis;
        blk.insts = new_insts;
        blk.term = new_term;
    }

    // 4. Jump from `call_bb` into cloned callee entry block.
    let callee_entry = remap_bb(callee.entry);
    caller.block_mut(call_bb).term = Terminator::Jump(callee_entry);

    // 5. Connect callee return value(s) to `call_inst.dst` in `cont_bb` via a Phi!
    if let Some(call_dst) = call_inst.dst {
        if return_inputs.is_empty() {
            let u = get_undef(caller, &mut undef_vreg, cont_bb);
            caller.block_mut(cont_bb).insts.insert(
                0,
                IrInst { dst: Some(call_dst), ty: call_inst.ty, op: IrOp::Copy(u) },
            );
        } else {
            caller.block_mut(cont_bb).phis.push(Phi {
                dst: call_dst,
                ty: call_inst.ty,
                inputs: return_inputs,
                local_slot: None,
            });
        }
    }

    // 6. Propagate Math intrinsic guards & rebuild predecessor lists.
    for &g in &callee.math_guards {
        caller.record_math_guard(g);
    }
    caller.rebuild_preds();

    stats.sites_inlined += 1;
    stats.blocks_added += callee_rpo.len() as u32 + 1;
    stats.insts_added += insts_added;
    Ok(cont_bb)
}
