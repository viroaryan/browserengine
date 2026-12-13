//! Linear-Scan Register Allocator & Cycle-Safe SSA Phi Edge Resolver.
//!
//! Pure safe Rust (`#![forbid(unsafe_code)]`).
//!
//! Allocates virtual registers ([`VReg`]) across 8 hardware floating-point registers
//! (`FReg(0..8)` → `xmm4..xmm11` on x86-64, `d8..d15` on ARM64), keeping hot loop
//! variables pinned in registers without memory round-trips. Values that exceed the
//! 8-register budget spill cleanly into reused frame slots.
//!
//! SSA `Phi` nodes are lowered to parallel moves on incoming CFG edges and resolved
//! into a sequential move schedule using a dedicated scratch register (`SCRATCH`) to
//! break register swap cycles (`a <-> b`) without corrupting live values.

use std::collections::{HashMap, HashSet};

use super::ir::{BlockId, IrFunc, VReg};

/// Number of allocatable floating-point hardware registers (`xmm4..xmm11` / `d8..d15`).
pub const NUM_FP_REGS: u8 = 8;

/// Physical FP register index `0..NUM_FP_REGS`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct FReg(pub u8);

/// Allocated storage location for a [`VReg`].
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Loc {
    /// Held directly in a pinned hardware FP register (`FReg(0..8)`).
    Reg(FReg),
    /// Held in a spill slot in the JIT frame (`spill_base + slot`).
    Spill(u32),
}

/// Live interval `[start, end]` in linearized program positions.
#[derive(Clone, Copy, Debug)]
pub struct LiveInterval {
    pub vreg: VReg,
    pub start: u32,
    pub end: u32,
    /// Highest loop nesting depth in which this vreg is used (weights spill decisions).
    pub weight: u32,
}

/// A single sequential move emitted on a CFG edge `(pred -> succ)` to implement SSA `Phi`s.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MoveOp {
    /// Copy `src` location into `dst` location (`dst = src`).
    Move { dst: Loc, src: Loc },
    /// Save `src` into the dedicated scratch FP register (`SCRATCH = src`).
    SaveToScratch { src: Loc },
    /// Restore from the dedicated scratch FP register (`dst = SCRATCH`).
    LoadFromScratch { dst: Loc },
}

/// Output of the Tier-2 register allocator consumed directly by `lower_x64` / `lower_a64`.
#[derive(Clone, Debug)]
pub struct RegAllocResult {
    /// Linearized block order (RPO with loop bodies grouped).
    pub block_order: Vec<BlockId>,
    /// Assigned location (`Reg` or `Spill`) for every live [`VReg`].
    pub locs: HashMap<VReg, Loc>,
    /// Number of spill slots needed.
    pub num_spills: u32,
    /// Sequential move schedule for every CFG edge `(pred, succ)` that feeds a `Phi`.
    pub edge_moves: HashMap<(BlockId, BlockId), Vec<MoveOp>>,
    /// Highest `FReg` index actually used (for minimal callee-save / budget save).
    pub regs_used_mask: u8,
}

impl RegAllocResult {
    #[inline]
    pub fn loc(&self, v: VReg) -> Loc {
        self.locs.get(&v).copied().unwrap_or(Loc::Spill(0))
    }

    pub fn edge_schedule(&self, pred: BlockId, succ: BlockId) -> &[MoveOp] {
        self.edge_moves.get(&(pred, succ)).map_or(&[], Vec::as_slice)
    }
}

/// Runs liveness analysis, linear-scan register allocation, and phi edge move resolution.
pub fn allocate_registers(func: &IrFunc) -> RegAllocResult {
    let block_order = func.rpo();
    let n_blocks = block_order.len();

    // Assign each block `[start_pos, end_pos]` in linear instruction numbering (step 2 so
    // half-positions exist if needed).
    let mut bb_pos: HashMap<BlockId, (u32, u32)> = HashMap::with_capacity(n_blocks);
    let mut inst_pos: HashMap<(BlockId, usize), u32> = HashMap::new();
    let mut cursor = 0u32;
    for &bb in &block_order {
        let start = cursor;
        cursor += 2; // phi position at block entry
        let b = func.block(bb);
        for (idx, _) in b.insts.iter().enumerate() {
            inst_pos.insert((bb, idx), cursor);
            cursor += 2;
        }
        let end = cursor; // terminator position
        cursor += 2;
        bb_pos.insert(bb, (start, end));
    }

    // Standard backward dataflow liveness (computing `live_in` / `live_out` per block).
    let mut live_in: HashMap<BlockId, HashSet<VReg>> = HashMap::with_capacity(n_blocks);
    let mut live_out: HashMap<BlockId, HashSet<VReg>> = HashMap::with_capacity(n_blocks);
    for &bb in &block_order {
        live_in.insert(bb, HashSet::new());
        live_out.insert(bb, HashSet::new());
    }

    // Precompute per-block def/use sets (excluding Phis, which are handled on edges).
    let mut blk_use: HashMap<BlockId, HashSet<VReg>> = HashMap::with_capacity(n_blocks);
    let mut blk_def: HashMap<BlockId, HashSet<VReg>> = HashMap::with_capacity(n_blocks);
    for &bb in &block_order {
        let b = func.block(bb);
        let mut uses = HashSet::new();
        let mut defs = HashSet::new();
        for phi in &b.phis {
            defs.insert(phi.dst);
        }
        for inst in &b.insts {
            inst.op.for_each_use(|u| {
                if !defs.contains(&u) {
                    uses.insert(u);
                }
            });
            if let Some(d) = inst.dst {
                defs.insert(d);
            }
        }
        b.term.for_each_use(|u| {
            if !defs.contains(&u) {
                uses.insert(u);
            }
        });
        // Keep deopt/exit values live across the instructions that reference them.
        for inst in &b.insts {
            let deopt_id = match inst.op {
                super::ir::IrOp::TaLoad { deopt, .. }
                | super::ir::IrOp::TaStore { deopt, .. }
                | super::ir::IrOp::DenseArrayLoad { deopt, .. }
                | super::ir::IrOp::DenseArrayStore { deopt, .. }
                | super::ir::IrOp::ObjPropLoadNum { deopt, .. }
                | super::ir::IrOp::ObjPropStoreNum { deopt, .. }
                | super::ir::IrOp::GuardShape { deopt, .. }
                | super::ir::IrOp::GuardBounds { deopt, .. }
                | super::ir::IrOp::GuardInt32Range { deopt, .. }
                | super::ir::IrOp::CallSelf { deopt, .. } => Some(deopt),
                _ => None,
            };
            if let Some(did) = deopt_id
                && let Some(ds) = func.deopts.get(did as usize)
            {
                for &(_, v, _) in &ds.locals {
                    if !defs.contains(&v) {
                        uses.insert(v);
                    }
                }
                for &(v, _) in &ds.stack {
                    if !defs.contains(&v) {
                        uses.insert(v);
                    }
                }
            }
        }
        if let super::ir::Terminator::OsrExit { exit_id } = b.term
            && let Some(es) = func.osr_exits.get(exit_id as usize)
        {
            for &(_, v, _) in &es.locals {
                if !defs.contains(&v) {
                    uses.insert(v);
                }
            }
        }
        blk_use.insert(bb, uses);
        blk_def.insert(bb, defs);
    }

    // Iterate backward until liveness stabilizes.
    let mut changed = true;
    while changed {
        changed = false;
        for &bb in block_order.iter().rev() {
            let mut new_out = HashSet::new();
            for succ in func.block(bb).term.successors() {
                if let Some(sin) = live_in.get(&succ) {
                    // Add live_in[succ] minus succ's phi defs.
                    let succ_phi_defs: HashSet<VReg> =
                        func.block(succ).phis.iter().map(|p| p.dst).collect();
                    for &v in sin {
                        if !succ_phi_defs.contains(&v) {
                            new_out.insert(v);
                        }
                    }
                }
                // Add phi inputs coming specifically from `bb`.
                for phi in &func.block(succ).phis {
                    for &(pred, val) in &phi.inputs {
                        if pred == bb {
                            new_out.insert(val);
                        }
                    }
                }
            }
            let mut new_in = blk_use[&bb].clone();
            let defs = &blk_def[&bb];
            for &v in &new_out {
                if !defs.contains(&v) {
                    new_in.insert(v);
                }
            }
            if new_out != live_out[&bb] || new_in != live_in[&bb] {
                live_out.insert(bb, new_out);
                live_in.insert(bb, new_in);
                changed = true;
            }
        }
    }

    // Build coalesced live intervals `[start, end]` for every VReg.
    let mut intervals_map: HashMap<VReg, LiveInterval> = HashMap::new();
    let mut extend = |v: VReg, start: u32, end: u32, weight: u32| {
        intervals_map
            .entry(v)
            .and_modify(|iv| {
                iv.start = iv.start.min(start);
                iv.end = iv.end.max(end);
                iv.weight = iv.weight.max(weight);
            })
            .or_insert(LiveInterval { vreg: v, start, end, weight });
    };

    for &bb in &block_order {
        let (bstart, bend) = bb_pos[&bb];
        let b = func.block(bb);
        let weight = 1u32 << b.loop_depth.min(8);

        for &v in &live_out[&bb] {
            extend(v, bstart, bend, weight);
        }
        for &v in &live_in[&bb] {
            extend(v, bstart, bstart + 1, weight);
        }
        for phi in &b.phis {
            extend(phi.dst, bstart, bstart + 1, weight);
        }
        for (idx, inst) in b.insts.iter().enumerate() {
            let pos = inst_pos[&(bb, idx)];
            if let Some(d) = inst.dst {
                extend(d, pos, pos + 1, weight);
            }
            inst.op.for_each_use(|u| extend(u, bstart.min(pos), pos, weight));
            let deopt_id = match inst.op {
                super::ir::IrOp::TaLoad { deopt, .. }
                | super::ir::IrOp::TaStore { deopt, .. }
                | super::ir::IrOp::DenseArrayLoad { deopt, .. }
                | super::ir::IrOp::DenseArrayStore { deopt, .. }
                | super::ir::IrOp::ObjPropLoadNum { deopt, .. }
                | super::ir::IrOp::ObjPropStoreNum { deopt, .. }
                | super::ir::IrOp::GuardShape { deopt, .. }
                | super::ir::IrOp::GuardBounds { deopt, .. }
                | super::ir::IrOp::GuardInt32Range { deopt, .. }
                | super::ir::IrOp::CallSelf { deopt, .. } => Some(deopt),
                _ => None,
            };
            if let Some(did) = deopt_id
                && let Some(ds) = func.deopts.get(did as usize)
            {
                for &(_, v, _) in &ds.locals {
                    extend(v, pos, pos + 1, weight);
                }
                for &(v, _) in &ds.stack {
                    extend(v, pos, pos + 1, weight);
                }
            }
        }
        b.term.for_each_use(|u| extend(u, bend, bend, weight));
        if let super::ir::Terminator::OsrExit { exit_id } = b.term
            && let Some(es) = func.osr_exits.get(exit_id as usize)
        {
            for &(_, v, _) in &es.locals {
                extend(v, bend, bend, weight);
            }
        }
    }

    // Sort intervals by start position (break ties by highest loop weight).
    let mut intervals: Vec<LiveInterval> = intervals_map.into_values().collect();
    intervals.sort_by(|a, b| a.start.cmp(&b.start).then_with(|| b.weight.cmp(&a.weight)).then_with(|| a.vreg.cmp(&b.vreg)));

    // Poletto-Sarkar Linear-Scan Register Allocation over `FReg(0..NUM_FP_REGS)`.
    let mut active: Vec<(LiveInterval, FReg)> = Vec::new();
    let mut free_regs: Vec<FReg> = (0..NUM_FP_REGS).rev().map(FReg).collect();
    let mut locs: HashMap<VReg, Loc> = HashMap::with_capacity(intervals.len());
    // Exact interval list per spill slot so evicted intervals (whose `start` precedes
    // `iv.start`) never alias a previously spilled interval that overlaps `[victim.start, victim.end]`.
    let mut spill_slots: Vec<Vec<(u32, u32)>> = Vec::new();
    let mut regs_used_mask = 0u8;

    let mut alloc_spill = |need_start: u32, need_end: u32| -> u32 {
        for (slot_idx, ranges) in spill_slots.iter_mut().enumerate() {
            let overlaps = ranges.iter().any(|&(s, e)| !(e < need_start || need_end < s));
            if !overlaps {
                ranges.push((need_start, need_end));
                return slot_idx as u32;
            }
        }
        let slot_idx = spill_slots.len() as u32;
        spill_slots.push(vec![(need_start, need_end)]);
        slot_idx
    };

    for iv in intervals {
        // Expire finished intervals.
        active.retain(|&(aiv, reg)| {
            if aiv.end < iv.start {
                free_regs.push(reg);
                false
            } else {
                true
            }
        });

        if let Some(reg) = free_regs.pop() {
            locs.insert(iv.vreg, Loc::Reg(reg));
            regs_used_mask |= 1u8 << reg.0;
            active.push((iv, reg));
            active.sort_by_key(|&(aiv, _)| aiv.end);
        } else {
            // Spill heuristic: pick the lowest-weight (outermost loop), furthest-ending interval.
            let spill_idx = active
                .iter()
                .enumerate()
                .min_by(|(_, (a, _)), (_, (b, _))| a.weight.cmp(&b.weight).then_with(|| b.end.cmp(&a.end)))
                .map(|(i, _)| i);

            if let Some(idx) = spill_idx
                && (active[idx].0.weight < iv.weight
                    || (active[idx].0.weight == iv.weight && active[idx].0.end > iv.end))
            {
                let (victim, reg) = active.remove(idx);
                let slot = alloc_spill(victim.start, victim.end);
                locs.insert(victim.vreg, Loc::Spill(slot));
                locs.insert(iv.vreg, Loc::Reg(reg));
                regs_used_mask |= 1u8 << reg.0;
                active.push((iv, reg));
                active.sort_by_key(|&(aiv, _)| aiv.end);
            } else {
                let slot = alloc_spill(iv.start, iv.end);
                locs.insert(iv.vreg, Loc::Spill(slot));
            }
        }
    }
    let num_spills = spill_slots.len() as u32;

    // Resolve parallel Phi moves on every CFG edge `(pred -> succ)`.
    let mut edge_moves: HashMap<(BlockId, BlockId), Vec<MoveOp>> = HashMap::new();
    for &succ in &block_order {
        let sb = func.block(succ);
        if sb.phis.is_empty() {
            continue;
        }
        for &pred in &sb.preds {
            let mut parallel: Vec<(Loc, Loc)> = Vec::new();
            for phi in &sb.phis {
                let dst_loc = locs.get(&phi.dst).copied().unwrap_or(Loc::Spill(0));
                if let Some(&(_, src_vreg)) = phi.inputs.iter().find(|&&(p, _)| p == pred) {
                    let src_loc = locs.get(&src_vreg).copied().unwrap_or(Loc::Spill(0));
                    if dst_loc != src_loc {
                        parallel.push((dst_loc, src_loc));
                    }
                }
            }
            if !parallel.is_empty() {
                edge_moves.insert((pred, succ), resolve_parallel_moves(parallel));
            }
        }
    }

    RegAllocResult { block_order, locs, num_spills, edge_moves, regs_used_mask }
}

/// Converts a set of simultaneous `(dst, src)` assignments into a sequential list of
/// [`MoveOp`]s, breaking cycles (`a <-> b`) with the dedicated scratch FP register.
pub fn resolve_parallel_moves(mut pending: Vec<(Loc, Loc)>) -> Vec<MoveOp> {
    // Drop self-moves.
    pending.retain(|(d, s)| d != s);
    let mut out = Vec::with_capacity(pending.len() + 2);

    while !pending.is_empty() {
        // Find a move whose `dst` is not read as `src` by any other pending move.
        let ready = pending.iter().position(|&(dst, _)| !pending.iter().any(|&(_, s)| s == dst));
        if let Some(idx) = ready {
            let (dst, src) = pending.remove(idx);
            out.push(MoveOp::Move { dst, src });
        } else {
            // Cycle detected (e.g., `r0 <- r1, r1 <- r0`): break cycle by saving `pending[0].dst`
            // into `SCRATCH`, then rewriting every pending read of `pending[0].dst` after emitting
            // the chain!
            let (cycle_dst, cycle_src) = pending.remove(0);
            out.push(MoveOp::SaveToScratch { src: cycle_dst });
            // Now `cycle_dst` is free to be overwritten by `cycle_src`!
            out.push(MoveOp::Move { dst: cycle_dst, src: cycle_src });
            // Replace any remaining move reading `cycle_dst` so it reads from `SCRATCH` at the end,
            // OR unwind the cycle cleanly:
            let mut cur_free = cycle_src;
            while let Some(pos) = pending.iter().position(|&(d, _)| d == cur_free) {
                let (d, s) = pending.remove(pos);
                if s == cycle_dst {
                    out.push(MoveOp::LoadFromScratch { dst: d });
                    break;
                } else {
                    out.push(MoveOp::Move { dst: d, src: s });
                    cur_free = s;
                }
            }
        }
    }
    out
}
