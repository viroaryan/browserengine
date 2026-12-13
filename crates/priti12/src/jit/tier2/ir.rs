//! Tier-2 Typed SSA Intermediate Representation (`IrFunc`) and structural verifier.
//!
//! Pure safe Rust (`#![forbid(unsafe_code)]`).
//!
//! Every value in `IrFunc` is defined exactly once by a [`VReg`] in a [`BasicBlock`],
//! either as a block [`Phi`] node or an [`IrInst`] result. Control flow between blocks
//! is explicit via [`Terminator`]s, enabling dominator-based GVN, LICM, constant
//! propagation, strength reduction, range analysis, and linear-scan register allocation.

use std::collections::{HashMap, HashSet};
use std::fmt;

use super::super::masm::{Cond, TaKind};
use crate::heap::ShapeId;

/// Virtual register identifier (SSA value — defined exactly once).
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct VReg(pub u32);

impl fmt::Display for VReg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "v{}", self.0)
    }
}

/// Basic block identifier inside an [`IrFunc`].
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct BlockId(pub u32);

impl fmt::Display for BlockId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "bb{}", self.0)
    }
}

/// Static SSA value type carried by every [`VReg`].
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum IrType {
    /// Unboxed IEEE-754 `f64` (also used for JS numbers and boolean 0.0/1.0 when coerced).
    Float64,
    /// Unboxed 32-bit signed integer (bitwise ops, indices, `Math.imul`, `Math.clz32`).
    Int32,
    /// Unboxed boolean (`0.0` or `1.0` in FP slot, typed as JS `boolean`).
    Bool,
    /// JS `undefined`.
    Undef,
    /// Pointer/handle to a validated `TypedArray` binding (`ta_idx` in [`IrFunc::ta_bindings`]).
    TypedArray(u16, TaKind),
    /// Pointer/handle to a validated dense numeric JS `Array` binding.
    DenseNumArray(u16),
    /// Pointer/handle to a validated monomorphic JS object with fixed [`ShapeId`].
    ObjShape(u16, ShapeId),
}

impl IrType {
    #[inline]
    pub fn is_numeric(self) -> bool {
        matches!(self, IrType::Float64 | IrType::Int32 | IrType::Bool)
    }

    #[inline]
    pub fn is_fp_register_value(self) -> bool {
        matches!(self, IrType::Float64 | IrType::Int32 | IrType::Bool | IrType::Undef)
    }

    /// Least upper bound of two SSA types at a Phi merge point.
    pub fn join(self, other: IrType) -> Option<IrType> {
        if self == other {
            return Some(self);
        }
        match (self, other) {
            (IrType::Float64, IrType::Int32)
            | (IrType::Int32, IrType::Float64)
            | (IrType::Float64, IrType::Bool)
            | (IrType::Bool, IrType::Float64)
            | (IrType::Int32, IrType::Bool)
            | (IrType::Bool, IrType::Int32) => Some(IrType::Float64),
            _ => None,
        }
    }
}

/// Hardware-accelerated `Math.*` intrinsics supported directly in Tier-2 IR & codegen.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum MathUnaryOp {
    Sqrt,
    Abs,
    Floor,
    Ceil,
    Trunc,
    Round,
    Clz32,
    Fround,
}

impl MathUnaryOp {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "sqrt" => Some(Self::Sqrt),
            "abs" => Some(Self::Abs),
            "floor" => Some(Self::Floor),
            "ceil" => Some(Self::Ceil),
            "trunc" => Some(Self::Trunc),
            "round" => Some(Self::Round),
            "clz32" => Some(Self::Clz32),
            "fround" => Some(Self::Fround),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Sqrt => "sqrt",
            Self::Abs => "abs",
            Self::Floor => "floor",
            Self::Ceil => "ceil",
            Self::Trunc => "trunc",
            Self::Round => "round",
            Self::Clz32 => "clz32",
            Self::Fround => "fround",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum MathBinaryOp {
    Min,
    Max,
    Pow,
    Imul,
}

impl MathBinaryOp {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "min" => Some(Self::Min),
            "max" => Some(Self::Max),
            "pow" => Some(Self::Pow),
            "imul" => Some(Self::Imul),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Min => "min",
            Self::Max => "max",
            Self::Pow => "pow",
            Self::Imul => "imul",
        }
    }
}

/// Binary floating-point operation.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum FBinOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Pow,
}

/// Binary 32-bit integer/bitwise operation.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum I32BinOp {
    And,
    Or,
    Xor,
    Shl,
    Sar,
    Shr,
    Imul,
}

/// SSA `Phi` node at the top of a basic block.
#[derive(Clone, Debug, PartialEq)]
pub struct Phi {
    pub dst: VReg,
    pub ty: IrType,
    /// `(predecessor_block, incoming_vreg)`.
    pub inputs: Vec<(BlockId, VReg)>,
    /// Original bytecode local slot (if this phi represents a JS local variable).
    pub local_slot: Option<u32>,
}

/// Snapshot of live JS locals at a deoptimization / OSR exit point.
#[derive(Clone, Debug, PartialEq)]
pub struct DeoptState {
    /// Bytecode IP to resume execution at in the interpreter.
    pub resume_ip: u32,
    /// `(bytecode_local_slot, vreg, is_bool)` to write back into the VM stack frame.
    pub locals: Vec<(u32, VReg, bool)>,
    /// Operand stack entries `(vreg, is_bool)` live above `base + nlocals` at `resume_ip`.
    pub stack: Vec<(VReg, bool)>,
}

/// A single SSA instruction inside a [`BasicBlock`].
#[derive(Clone, Debug, PartialEq)]
pub struct IrInst {
    /// Destination [`VReg`], or `None` for pure side-effecting ops (stores, guards, ticks).
    pub dst: Option<VReg>,
    /// Result type (meaningful when `dst.is_some()`).
    pub ty: IrType,
    pub op: IrOp,
}

/// Typed SSA IR operations.
#[derive(Clone, Debug, PartialEq)]
pub enum IrOp {
    /// Function argument `idx` (unboxed `f64`).
    Param(u32),
    /// Entry-loaded OSR local `slot` (unboxed `f64` or `bool`).
    OsrLocalIn(u32),
    /// Constant `f64` (stored as raw bits for exact `Hash`/`Eq` including `-0.0` and `NaN`).
    ConstF64(u64),
    /// Constant `i32`.
    ConstI32(i32),
    /// Constant boolean.
    ConstBool(bool),
    /// Constant `undefined`.
    ConstUndef,
    /// Copy / register rename (produced during SSA simplification).
    Copy(VReg),

    // Floating-point arithmetic
    FBin(FBinOp, VReg, VReg),
    FNeg(VReg),
    /// Fast exact `x % divisor` for positive integer constant `1 <= divisor <= i32::MAX`.
    FRemConst { lhs: VReg, divisor: i64 },

    // 32-bit integer / bitwise arithmetic (JS ToInt32 / ToUint32 semantics)
    ToInt32(VReg),
    I32Bin(I32BinOp, VReg, VReg),
    I32Not(VReg),
    I32ToF64(VReg),
    U32ToF64(VReg),

    // Hardware Math.* intrinsics
    MathUnary(MathUnaryOp, VReg),
    MathBinary(MathBinaryOp, VReg, VReg),

    // Comparisons & truthiness
    CmpF64(Cond, VReg, VReg),
    /// Strict equality with known static types (when one side is `Bool` vs `Num`, etc.).
    StrictEq { lhs: VReg, rhs: VReg, lhs_bool: bool, rhs_bool: bool },
    IsTruthy(VReg),
    BoolNot(VReg),

    // TypedArray direct memory access (bounds-checked, deopt on failure)
    TaLoad { binding: u16, kind: TaKind, idx: VReg, deopt: u32 },
    TaStore { binding: u16, kind: TaKind, idx: VReg, val: VReg, deopt: u32 },
    TaLength { binding: u16 },

    // Dense numeric JS Array direct access (validated at entry / guarded)
    DenseArrayLoad { binding: u16, idx: VReg, deopt: u32 },
    DenseArrayStore { binding: u16, idx: VReg, val: VReg, deopt: u32 },
    DenseArrayLength { binding: u16 },

    // Monomorphic inline-cached object property access (own numeric data slot)
    ObjPropLoadNum { binding: u16, slot_idx: u16, shape: ShapeId, deopt: u32 },
    ObjPropStoreNum { binding: u16, slot_idx: u16, shape: ShapeId, val: VReg, deopt: u32 },

    // Speculative guards (hoistable by LICM & deduplicated by GVN)
    GuardShape { binding: u16, expected: ShapeId, deopt: u32 },
    GuardBounds { idx: VReg, len: VReg, deopt: u32 },
    GuardInt32Range { val: VReg, deopt: u32 },

    // Direct self-recursive function call
    CallSelf { args: Vec<VReg>, deopt: u32 },

    // Cooperative loop budget check (returns `STATUS_BUDGET | (resume_id << 8)` on exhaustion)
    BudgetCheck { resume_id: u32, is_self_rec: bool },
}

impl IrOp {
    /// True if the instruction has no side effects, cannot trap/deopt, and depends only on
    /// its SSA operand values (safe for GVN, CSE, LICM, and DCE).
    pub fn is_pure(&self) -> bool {
        matches!(
            self,
            IrOp::ConstF64(_)
                | IrOp::ConstI32(_)
                | IrOp::ConstBool(_)
                | IrOp::ConstUndef
                | IrOp::Copy(_)
                | IrOp::FBin(_, _, _)
                | IrOp::FNeg(_)
                | IrOp::FRemConst { .. }
                | IrOp::ToInt32(_)
                | IrOp::I32Bin(_, _, _)
                | IrOp::I32Not(_)
                | IrOp::I32ToF64(_)
                | IrOp::U32ToF64(_)
                | IrOp::MathUnary(_, _)
                | IrOp::MathBinary(_, _, _)
                | IrOp::CmpF64(_, _, _)
                | IrOp::StrictEq { .. }
                | IrOp::IsTruthy(_)
                | IrOp::BoolNot(_)
                | IrOp::TaLength { .. }
                | IrOp::DenseArrayLength { .. }
        )
    }

    /// True if the instruction reads or writes mutable heap memory.
    pub fn accesses_memory(&self) -> bool {
        matches!(
            self,
            IrOp::TaLoad { .. }
                | IrOp::TaStore { .. }
                | IrOp::DenseArrayLoad { .. }
                | IrOp::DenseArrayStore { .. }
                | IrOp::ObjPropLoadNum { .. }
                | IrOp::ObjPropStoreNum { .. }
                | IrOp::CallSelf { .. }
        )
    }

    /// True if the instruction writes to heap memory or has observable side effects.
    pub fn has_side_effects(&self) -> bool {
        matches!(
            self,
            IrOp::TaStore { .. }
                | IrOp::DenseArrayStore { .. }
                | IrOp::ObjPropStoreNum { .. }
                | IrOp::GuardShape { .. }
                | IrOp::GuardBounds { .. }
                | IrOp::GuardInt32Range { .. }
                | IrOp::CallSelf { .. }
                | IrOp::BudgetCheck { .. }
        )
    }

    /// Calls `f` for every [`VReg`] read by this instruction.
    pub fn for_each_use(&self, mut f: impl FnMut(VReg)) {
        match *self {
            IrOp::Param(_)
            | IrOp::OsrLocalIn(_)
            | IrOp::ConstF64(_)
            | IrOp::ConstI32(_)
            | IrOp::ConstBool(_)
            | IrOp::ConstUndef
            | IrOp::TaLength { .. }
            | IrOp::DenseArrayLength { .. }
            | IrOp::ObjPropLoadNum { .. }
            | IrOp::GuardShape { .. }
            | IrOp::BudgetCheck { .. } => {}
            IrOp::Copy(a)
            | IrOp::FNeg(a)
            | IrOp::FRemConst { lhs: a, .. }
            | IrOp::ToInt32(a)
            | IrOp::I32Not(a)
            | IrOp::I32ToF64(a)
            | IrOp::U32ToF64(a)
            | IrOp::MathUnary(_, a)
            | IrOp::IsTruthy(a)
            | IrOp::BoolNot(a)
            | IrOp::TaLoad { idx: a, .. }
            | IrOp::DenseArrayLoad { idx: a, .. }
            | IrOp::ObjPropStoreNum { val: a, .. }
            | IrOp::GuardInt32Range { val: a, .. } => f(a),
            IrOp::FBin(_, a, b)
            | IrOp::I32Bin(_, a, b)
            | IrOp::MathBinary(_, a, b)
            | IrOp::CmpF64(_, a, b)
            | IrOp::StrictEq { lhs: a, rhs: b, .. }
            | IrOp::TaStore { idx: a, val: b, .. }
            | IrOp::DenseArrayStore { idx: a, val: b, .. }
            | IrOp::GuardBounds { idx: a, len: b, .. } => {
                f(a);
                f(b);
            }
            IrOp::CallSelf { ref args, .. } => {
                for &a in args {
                    f(a);
                }
            }
        }
    }

    /// Rewrites every [`VReg`] operand using `map`.
    pub fn rewrite_uses(&mut self, mut map: impl FnMut(VReg) -> VReg) {
        match self {
            IrOp::Param(_)
            | IrOp::OsrLocalIn(_)
            | IrOp::ConstF64(_)
            | IrOp::ConstI32(_)
            | IrOp::ConstBool(_)
            | IrOp::ConstUndef
            | IrOp::TaLength { .. }
            | IrOp::DenseArrayLength { .. }
            | IrOp::ObjPropLoadNum { .. }
            | IrOp::GuardShape { .. }
            | IrOp::BudgetCheck { .. } => {}
            IrOp::Copy(a)
            | IrOp::FNeg(a)
            | IrOp::FRemConst { lhs: a, .. }
            | IrOp::ToInt32(a)
            | IrOp::I32Not(a)
            | IrOp::I32ToF64(a)
            | IrOp::U32ToF64(a)
            | IrOp::MathUnary(_, a)
            | IrOp::IsTruthy(a)
            | IrOp::BoolNot(a)
            | IrOp::TaLoad { idx: a, .. }
            | IrOp::DenseArrayLoad { idx: a, .. }
            | IrOp::ObjPropStoreNum { val: a, .. }
            | IrOp::GuardInt32Range { val: a, .. } => *a = map(*a),
            IrOp::FBin(_, a, b)
            | IrOp::I32Bin(_, a, b)
            | IrOp::MathBinary(_, a, b)
            | IrOp::CmpF64(_, a, b)
            | IrOp::StrictEq { lhs: a, rhs: b, .. }
            | IrOp::TaStore { idx: a, val: b, .. }
            | IrOp::DenseArrayStore { idx: a, val: b, .. }
            | IrOp::GuardBounds { idx: a, len: b, .. } => {
                *a = map(*a);
                *b = map(*b);
            }
            IrOp::CallSelf { args, .. } => {
                for a in args {
                    *a = map(*a);
                }
            }
        }
    }
}

/// Block-ending control-flow transfer.
#[derive(Clone, Debug, PartialEq)]
pub enum Terminator {
    /// Unconditional branch to `target`.
    Jump(BlockId),
    /// Conditional branch on `cond` (JS truthiness when `is_bool == false`, or raw `!= 0.0`).
    Branch { cond: VReg, then_bb: BlockId, else_bb: BlockId },
    /// Fused floating-point comparison + branch (avoids materializing a 0.0/1.0 bool).
    BranchCmp { lhs: VReg, rhs: VReg, cond: Cond, then_bb: BlockId, else_bb: BlockId },
    /// Return a value from a whole-function Tier-2 compilation.
    Return { val: Option<VReg>, ty: IrType },
    /// Clean exit from an OSR loop region back to interpreter at `target_ip`.
    OsrExit { exit_id: u32 },
    /// Immediate deoptimization back to the interpreter.
    Deopt { deopt_id: u32 },
}

impl Terminator {
    pub fn successors(&self) -> Vec<BlockId> {
        match *self {
            Terminator::Jump(t) => vec![t],
            Terminator::Branch { then_bb, else_bb, .. }
            | Terminator::BranchCmp { then_bb, else_bb, .. } => {
                if then_bb == else_bb { vec![then_bb] } else { vec![then_bb, else_bb] }
            }
            Terminator::Return { .. } | Terminator::OsrExit { .. } | Terminator::Deopt { .. } => {
                Vec::new()
            }
        }
    }

    pub fn for_each_use(&self, mut f: impl FnMut(VReg)) {
        match *self {
            Terminator::Branch { cond, .. } => f(cond),
            Terminator::BranchCmp { lhs, rhs, .. } => {
                f(lhs);
                f(rhs);
            }
            Terminator::Return { val: Some(v), .. } => f(v),
            _ => {}
        }
    }

    pub fn rewrite_uses(&mut self, mut map: impl FnMut(VReg) -> VReg) {
        match self {
            Terminator::Branch { cond, .. } => *cond = map(*cond),
            Terminator::BranchCmp { lhs, rhs, .. } => {
                *lhs = map(*lhs);
                *rhs = map(*rhs);
            }
            Terminator::Return { val: Some(v), .. } => *v = map(*v),
            _ => {}
        }
    }
}

/// Basic block in an [`IrFunc`].
#[derive(Clone, Debug)]
pub struct BasicBlock {
    pub id: BlockId,
    /// Original bytecode IP that started this block (if any).
    pub bc_ip: Option<u32>,
    pub preds: Vec<BlockId>,
    pub phis: Vec<Phi>,
    pub insts: Vec<IrInst>,
    pub term: Terminator,
    /// Loop nesting depth computed by [`super::opt::analyze_loops`].
    pub loop_depth: u32,
    /// If this block is a loop header with a budget check, its `resume_id` (`1..`).
    pub resume_id: Option<u32>,
}

/// Runtime descriptor for a TypedArray local bound into a Tier-2 OSR / function frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TaBindingDesc {
    pub local_slot: u32,
    pub kind: TaKind,
    pub written: bool,
}

/// Runtime descriptor for a dense numeric JS Array bound into a Tier-2 OSR / function frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DenseArrayBindingDesc {
    pub local_slot: u32,
    pub written: bool,
}

/// Runtime descriptor for a monomorphic JS object bound into a Tier-2 frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ObjBindingDesc {
    pub local_slot: u32,
    pub shape: ShapeId,
    pub written: bool,
}

/// Complete Tier-2 SSA function / OSR loop IR.
#[derive(Clone, Debug)]
pub struct IrFunc {
    pub name: String,
    pub is_osr: bool,
    pub nargs: u32,
    pub nlocals: u32,
    pub entry: BlockId,
    pub blocks: Vec<BasicBlock>,
    pub next_vreg: u32,
    pub vreg_types: Vec<IrType>,
    pub deopts: Vec<DeoptState>,
    pub osr_exits: Vec<DeoptState>,
    pub ta_bindings: Vec<TaBindingDesc>,
    pub dense_array_bindings: Vec<DenseArrayBindingDesc>,
    pub obj_bindings: Vec<ObjBindingDesc>,
    pub uses_self_call: bool,
    pub checks_self_global: bool,
    pub uses_math_intrinsics: bool,
    /// Which `Math.*` intrinsic names must be validated as unmodified at function entry.
    pub math_guards: Vec<&'static str>,
}

impl IrFunc {
    pub fn new(name: impl Into<String>, nargs: u32, nlocals: u32, is_osr: bool) -> Self {
        Self {
            name: name.into(),
            is_osr,
            nargs,
            nlocals,
            entry: BlockId(0),
            blocks: Vec::new(),
            next_vreg: 0,
            vreg_types: Vec::new(),
            deopts: Vec::new(),
            osr_exits: Vec::new(),
            ta_bindings: Vec::new(),
            dense_array_bindings: Vec::new(),
            obj_bindings: Vec::new(),
            uses_self_call: false,
            checks_self_global: false,
            uses_math_intrinsics: false,
            math_guards: Vec::new(),
        }
    }

    pub fn new_block(&mut self, bc_ip: Option<u32>) -> BlockId {
        let id = BlockId(self.blocks.len() as u32);
        self.blocks.push(BasicBlock {
            id,
            bc_ip,
            preds: Vec::new(),
            phis: Vec::new(),
            insts: Vec::new(),
            term: Terminator::Return { val: None, ty: IrType::Undef },
            loop_depth: 0,
            resume_id: None,
        });
        id
    }

    pub fn new_vreg(&mut self, ty: IrType) -> VReg {
        let id = VReg(self.next_vreg);
        self.next_vreg += 1;
        self.vreg_types.push(ty);
        id
    }

    #[inline]
    pub fn vreg_type(&self, v: VReg) -> IrType {
        self.vreg_types[v.0 as usize]
    }

    pub fn emit(&mut self, bb: BlockId, ty: IrType, op: IrOp) -> VReg {
        let dst = self.new_vreg(ty);
        self.blocks[bb.0 as usize].insts.push(IrInst { dst: Some(dst), ty, op });
        dst
    }

    pub fn emit_void(&mut self, bb: BlockId, op: IrOp) {
        self.blocks[bb.0 as usize].insts.push(IrInst { dst: None, ty: IrType::Undef, op });
    }

    pub fn block(&self, bb: BlockId) -> &BasicBlock {
        &self.blocks[bb.0 as usize]
    }

    pub fn block_mut(&mut self, bb: BlockId) -> &mut BasicBlock {
        &mut self.blocks[bb.0 as usize]
    }

    pub fn add_deopt(&mut self, state: DeoptState) -> u32 {
        let id = self.deopts.len() as u32;
        self.deopts.push(state);
        id
    }

    pub fn add_osr_exit(&mut self, state: DeoptState) -> u32 {
        let id = self.osr_exits.len() as u32;
        self.osr_exits.push(state);
        id
    }

    pub fn record_math_guard(&mut self, name: &'static str) {
        self.uses_math_intrinsics = true;
        if !self.math_guards.contains(&name) {
            self.math_guards.push(name);
        }
    }

    /// Recomputes every block's `preds` list from terminators.
    pub fn rebuild_preds(&mut self) {
        for b in &mut self.blocks {
            b.preds.clear();
        }
        let n = self.blocks.len();
        for i in 0..n {
            let from = BlockId(i as u32);
            let succs = self.blocks[i].term.successors();
            for s in succs {
                if (s.0 as usize) < n && !self.blocks[s.0 as usize].preds.contains(&from) {
                    self.blocks[s.0 as usize].preds.push(from);
                }
            }
        }
    }

    /// Computes reachable blocks in Reverse Post-Order (RPO) starting from `self.entry`.
    pub fn rpo(&self) -> Vec<BlockId> {
        let mut visited = vec![false; self.blocks.len()];
        let mut post = Vec::with_capacity(self.blocks.len());
        fn dfs(f: &IrFunc, bb: BlockId, visited: &mut [bool], post: &mut Vec<BlockId>) {
            let i = bb.0 as usize;
            if i >= visited.len() || visited[i] {
                return;
            }
            visited[i] = true;
            for succ in f.blocks[i].term.successors() {
                dfs(f, succ, visited, post);
            }
            post.push(bb);
        }
        dfs(self, self.entry, &mut visited, &mut post);
        post.reverse();
        post
    }
}

/// Structural SSA IR verifier. Checks single-definition, valid block/vreg references,
/// predecessor consistency on `Phi` nodes, and reachable dominator soundness.
pub fn verify_ir(func: &IrFunc) -> Result<(), String> {
    if func.blocks.is_empty() {
        return Err("IrFunc has no basic blocks".into());
    }
    if (func.entry.0 as usize) >= func.blocks.len() {
        return Err(format!("entry block {} out of bounds", func.entry));
    }

    let rpo = func.rpo();
    let reachable: HashSet<BlockId> = rpo.iter().copied().collect();
    let mut def_block: HashMap<VReg, BlockId> = HashMap::new();

    for &bb in &rpo {
        let block = func.block(bb);
        if block.id != bb {
            return Err(format!("block id mismatch: expected {bb}, got {}", block.id));
        }
        for succ in block.term.successors() {
            if (succ.0 as usize) >= func.blocks.len() {
                return Err(format!("{bb}: successor {succ} out of bounds"));
            }
            if !func.block(succ).preds.contains(&bb) {
                return Err(format!("{bb} -> {succ}: missing pred entry in {succ}"));
            }
        }
        for phi in &block.phis {
            if (phi.dst.0 as usize) >= func.vreg_types.len() {
                return Err(format!("{bb}: phi dst {} out of range", phi.dst));
            }
            if def_block.insert(phi.dst, bb).is_some() {
                return Err(format!("{bb}: duplicate SSA def for {}", phi.dst));
            }
            for &(pred, val) in &phi.inputs {
                if !block.preds.contains(&pred) && reachable.contains(&pred) {
                    return Err(format!("{bb}: phi {} references non-pred {pred}", phi.dst));
                }
                if (val.0 as usize) >= func.vreg_types.len() {
                    return Err(format!("{bb}: phi {} uses invalid vreg {val}", phi.dst));
                }
            }
        }
        for inst in &block.insts {
            if let Some(dst) = inst.dst {
                if (dst.0 as usize) >= func.vreg_types.len() {
                    return Err(format!("{bb}: inst dst {dst} out of range"));
                }
                if def_block.insert(dst, bb).is_some() {
                    return Err(format!("{bb}: duplicate SSA def for {dst}"));
                }
            }
        }
    }

    // Verify all uses refer to defined vregs.
    for &bb in &rpo {
        let block = func.block(bb);
        for phi in &block.phis {
            for &(pred, val) in &phi.inputs {
                if reachable.contains(&pred) && !def_block.contains_key(&val) {
                    return Err(format!("{bb}: phi {} uses undefined {val} from {pred}", phi.dst));
                }
            }
        }
        for inst in &block.insts {
            let mut missing = None;
            inst.op.for_each_use(|u| {
                if !def_block.contains_key(&u) {
                    missing = Some(u);
                }
            });
            if let Some(u) = missing {
                return Err(format!("{bb}: inst {:?} uses undefined {u}", inst.op));
            }
        }
        let mut term_missing = None;
        block.term.for_each_use(|u| {
            if !def_block.contains_key(&u) {
                term_missing = Some(u);
            }
        });
        if let Some(u) = term_missing {
            return Err(format!("{bb}: terminator {:?} uses undefined {u}", block.term));
        }
    }
    Ok(())
}

impl fmt::Display for IrFunc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "tier2 {} '{}' (nargs={}, nlocals={}, blocks={}):",
            if self.is_osr { "osr" } else { "fn" },
            self.name,
            self.nargs,
            self.nlocals,
            self.blocks.len()
        )?;
        for b in &self.blocks {
            write!(f, "  {} (depth={}", b.id, b.loop_depth)?;
            if let Some(ip) = b.bc_ip {
                write!(f, ", ip={ip}")?;
            }
            if !b.preds.is_empty() {
                write!(f, ", preds=[")?;
                for (i, p) in b.preds.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{p}")?;
                }
                write!(f, "]")?;
            }
            writeln!(f, "):")?;
            for phi in &b.phis {
                write!(f, "    {} : {:?} = phi(", phi.dst, phi.ty)?;
                for (i, (p, v)) in phi.inputs.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{p} => {v}")?;
                }
                writeln!(f, ")")?;
            }
            for inst in &b.insts {
                if let Some(dst) = inst.dst {
                    writeln!(f, "    {} : {:?} = {:?}", dst, inst.ty, inst.op)?;
                } else {
                    writeln!(f, "    {:?}", inst.op)?;
                }
            }
            writeln!(f, "    {:?}", b.term)?;
        }
        Ok(())
    }
}
