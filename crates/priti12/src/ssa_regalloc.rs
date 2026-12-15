#![forbid(unsafe_code)]
//! Tier-3 SSA Optimizing Compiler, Dominance-Frontier Builder, LICM/GVN/DCE/BCE Passes,
//! and Linear-Scan / Graph-Coloring Register Allocator for `priti12`.
//!
//! Architecture overview:
//! 1. **Core SSA IR**: Typed three-address SSA form (`SsaFunction`, `BasicBlock`, `SsaInst`,
//!    `SsaOp`, `SsaValue`, `Terminator`) with first-class TypedArray bounds-checked memory ops.
//! 2. **CFG & Dominance**: `CfgBuilder`, Cooper-Harvey-Kennedy iterative `DominatorTree`,
//!    `PostDominatorTree`, `DominanceFrontiers`, and `LoopForest` / `NaturalLoop` analysis.
//! 3. **SSA Construction & Verification**: Cytron et al. iterated dominance frontier phi
//!    insertion and dominator-tree DFS renaming (`SsaBuilder`), plus strict dominance and
//!    type-safety verification (`SsaVerifier`).
//! 4. **Optimization Pipeline**: `CfgSimplifyPass`, `CopyPropPass`, `ConstFoldPass`, `GvnPass`,
//!    `InductionVarAnalysis`, `LicmPass`, `BoundsCheckElimPass`, `StrengthReducePass`,
//!    `DcePass`, orchestrated by `SsaOptimizer`.
//! 5. **Register Allocation**: Exact loop-aware `LiveIntervalBuilder`, `ParallelMoveResolver`,
//!    `LinearScanAllocator` (with splitting & spill-slot coalescing), and
//!    `GraphColoringAllocator` (Chaitin-Briggs with move coalescing).
//! 6. **Verification & Differential Fuzzing**: `SsaInterpreter`, `AllocatedMachine`, and
//!    `DifferentialFuzzRunner` proving bit-exact equivalence across pre-opt, post-opt,
//!    linear-scan, and graph-coloring executions.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt::{self, Write as FmtWrite};

// ============================================================================
// Section 1: Core Identifiers, Types, Runtime Values, and SSA IR
// ============================================================================

/// Unique identifier for a basic block within an `SsaFunction`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BlockId(pub u32);

impl BlockId {
    /// Returns the zero-based array index of this block.
    #[inline]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

impl fmt::Display for BlockId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "bb{}", self.0)
    }
}

/// Unique identifier for an instruction within an `SsaFunction`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct InstId(pub u32);

impl InstId {
    /// Returns the zero-based index of this instruction.
    #[inline]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

impl fmt::Display for InstId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "i{}", self.0)
    }
}

/// Unique SSA value identifier (single static assignment definition).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SsaValue(pub u32);

impl SsaValue {
    /// Returns the zero-based index of this SSA value.
    #[inline]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

impl fmt::Display for SsaValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "v{}", self.0)
    }
}

/// Mutable source-level variable identifier used prior to SSA construction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct VarId(pub u32);

impl fmt::Display for VarId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "var{}", self.0)
    }
}

/// Identifier for a natural loop in a `LoopForest`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LoopId(pub u32);

impl LoopId {
    /// Returns the zero-based index of this loop.
    #[inline]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

impl fmt::Display for LoopId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "loop{}", self.0)
    }
}

/// Register bank classification for register allocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RegClass {
    /// General-purpose integer / boolean / pointer register bank.
    Gp,
    /// Floating-point (IEEE-754 f64) register bank.
    Fp,
}

/// Physical machine register.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PhysReg {
    /// Register bank (general-purpose or floating-point).
    pub class: RegClass,
    /// Zero-based register index within the bank.
    pub index: u16,
}

impl PhysReg {
    /// Constructs a general-purpose physical register.
    #[inline]
    pub const fn gp(index: u16) -> Self {
        Self {
            class: RegClass::Gp,
            index,
        }
    }

    /// Constructs a floating-point physical register.
    #[inline]
    pub const fn fp(index: u16) -> Self {
        Self {
            class: RegClass::Fp,
            index,
        }
    }
}

impl fmt::Display for PhysReg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.class {
            RegClass::Gp => write!(f, "r{}", self.index),
            RegClass::Fp => write!(f, "f{}", self.index),
        }
    }
}

/// Stack spill slot assigned when a live interval cannot reside in a register.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SpillSlot {
    /// Register bank that owns this spill slot.
    pub class: RegClass,
    /// Zero-based slot index within the bank.
    pub index: u32,
}

impl SpillSlot {
    /// Constructs a new spill slot.
    #[inline]
    pub const fn new(class: RegClass, index: u32) -> Self {
        Self { class, index }
    }
}

impl fmt::Display for SpillSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.class {
            RegClass::Gp => write!(f, "sp_g{}", self.index),
            RegClass::Fp => write!(f, "sp_f{}", self.index),
        }
    }
}

/// Linearized program point used by liveness and register allocation.
///
/// Each instruction occupies two program points:
/// - `2 * idx` (even): early/use point (operands are read here).
/// - `2 * idx + 1` (odd): late/def point (results are written here).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ProgramPoint(pub u32);

impl ProgramPoint {
    /// Returns the early (use) point for an instruction index.
    #[inline]
    pub const fn early(inst_order: u32) -> Self {
        Self(inst_order * 2)
    }

    /// Returns the late (def) point for an instruction index.
    #[inline]
    pub const fn late(inst_order: u32) -> Self {
        Self(inst_order * 2 + 1)
    }

    /// Returns the next program point.
    #[inline]
    pub const fn next(self) -> Self {
        Self(self.0 + 1)
    }
}

impl fmt::Display for ProgramPoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "@{}", self.0)
    }
}

/// Static SSA value type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SsaType {
    /// 32-bit two's-complement integer (JavaScript ToInt32 / SMI).
    I32,
    /// 64-bit two's-complement integer.
    I64,
    /// IEEE-754 double-precision floating-point number.
    F64,
    /// Boolean value.
    Bool,
    /// Void (instructions that produce no value, such as stores and bounds checks).
    Void,
}

impl SsaType {
    /// Returns the register class for value-producing types, or `None` for `Void`.
    #[inline]
    pub const fn reg_class(self) -> Option<RegClass> {
        match self {
            SsaType::I32 | SsaType::I64 | SsaType::Bool => Some(RegClass::Gp),
            SsaType::F64 => Some(RegClass::Fp),
            SsaType::Void => None,
        }
    }

    /// Returns true if this type produces a runtime value.
    #[inline]
    pub const fn is_value_type(self) -> bool {
        !matches!(self, SsaType::Void)
    }
}

impl fmt::Display for SsaType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SsaType::I32 => f.write_str("i32"),
            SsaType::I64 => f.write_str("i64"),
            SsaType::F64 => f.write_str("f64"),
            SsaType::Bool => f.write_str("bool"),
            SsaType::Void => f.write_str("void"),
        }
    }
}

/// Concrete runtime value used by the reference SSA interpreter and allocated machine.
#[derive(Debug, Clone, Copy)]
pub enum RuntimeVal {
    /// 32-bit signed integer.
    I32(i32),
    /// 64-bit signed integer.
    I64(i64),
    /// 64-bit IEEE-754 float stored as raw bits for bit-exact comparison.
    F64(f64),
    /// Boolean value.
    Bool(bool),
    /// Uninitialized/void placeholder.
    Void,
}

impl RuntimeVal {
    /// Returns the `SsaType` corresponding to this runtime value.
    #[inline]
    pub const fn ssa_type(self) -> SsaType {
        match self {
            RuntimeVal::I32(_) => SsaType::I32,
            RuntimeVal::I64(_) => SsaType::I64,
            RuntimeVal::F64(_) => SsaType::F64,
            RuntimeVal::Bool(_) => SsaType::Bool,
            RuntimeVal::Void => SsaType::Void,
        }
    }

    /// Bit-exact equality comparison (handles NaN canonicalization and `-0.0` vs `+0.0`).
    #[inline]
    pub fn bit_eq(self, other: Self) -> bool {
        match (self, other) {
            (RuntimeVal::I32(a), RuntimeVal::I32(b)) => a == b,
            (RuntimeVal::I64(a), RuntimeVal::I64(b)) => a == b,
            (RuntimeVal::F64(a), RuntimeVal::F64(b)) => {
                if a.is_nan() && b.is_nan() {
                    true
                } else {
                    a.to_bits() == b.to_bits()
                }
            }
            (RuntimeVal::Bool(a), RuntimeVal::Bool(b)) => a == b,
            (RuntimeVal::Void, RuntimeVal::Void) => true,
            _ => false,
        }
    }

    /// Default zero value for a given `SsaType`.
    #[inline]
    pub const fn zero_for(ty: SsaType) -> Self {
        match ty {
            SsaType::I32 => RuntimeVal::I32(0),
            SsaType::I64 => RuntimeVal::I64(0),
            SsaType::F64 => RuntimeVal::F64(0.0),
            SsaType::Bool => RuntimeVal::Bool(false),
            SsaType::Void => RuntimeVal::Void,
        }
    }
}

impl PartialEq for RuntimeVal {
    fn eq(&self, other: &Self) -> bool {
        self.bit_eq(*other)
    }
}

impl Eq for RuntimeVal {}

impl fmt::Display for RuntimeVal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RuntimeVal::I32(v) => write!(f, "{v}_i32"),
            RuntimeVal::I64(v) => write!(f, "{v}_i64"),
            RuntimeVal::F64(v) => write!(f, "{v}_f64"),
            RuntimeVal::Bool(v) => write!(f, "{v}"),
            RuntimeVal::Void => f.write_str("void"),
        }
    }
}

/// Reason a program trapped during execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TrapReason {
    /// TypedArray index out of bounds (`index < 0 || index >= length`).
    OutOfBounds,
    /// Integer division or remainder by zero.
    DivByZero,
    /// Integer division overflow (`MIN / -1`).
    IntOverflow,
    /// Explicit unreachable/trap instruction reached.
    ExplicitTrap,
    /// Unknown TypedArray identifier referenced.
    InvalidArray,
}

impl fmt::Display for TrapReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TrapReason::OutOfBounds => f.write_str("out_of_bounds"),
            TrapReason::DivByZero => f.write_str("div_by_zero"),
            TrapReason::IntOverflow => f.write_str("int_overflow"),
            TrapReason::ExplicitTrap => f.write_str("explicit_trap"),
            TrapReason::InvalidArray => f.write_str("invalid_array"),
        }
    }
}

/// All operations representable in Tier-3 SSA IR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SsaOp {
    // -- Constants & Parameters --
    ConstI32(i32),
    ConstI64(i64),
    /// Stored as IEEE-754 `u64` bits so `SsaOp` implements `Eq` cleanly.
    ConstF64(u64),
    ConstBool(bool),
    /// Function parameter by zero-based index.
    Param {
        index: u32,
        ty: SsaType,
    },

    // -- SSA Plumbing --
    /// Phi node merging values from predecessor blocks.
    Phi(Vec<(BlockId, SsaValue)>),
    /// Explicit register/value copy (useful for coalescing & splitting tests).
    Copy(SsaValue),

    // -- 32-bit Integer Arithmetic (wrapping two's complement) --
    AddI32(SsaValue, SsaValue),
    SubI32(SsaValue, SsaValue),
    MulI32(SsaValue, SsaValue),
    DivI32(SsaValue, SsaValue),
    RemI32(SsaValue, SsaValue),
    NegI32(SsaValue),

    // -- 32-bit Bitwise & Shifts --
    AndI32(SsaValue, SsaValue),
    OrI32(SsaValue, SsaValue),
    XorI32(SsaValue, SsaValue),
    ShlI32(SsaValue, SsaValue),
    ShrI32(SsaValue, SsaValue),
    UshrI32(SsaValue, SsaValue),
    NotI32(SsaValue),

    // -- 64-bit Integer Arithmetic & Bitwise --
    AddI64(SsaValue, SsaValue),
    SubI64(SsaValue, SsaValue),
    MulI64(SsaValue, SsaValue),
    DivI64(SsaValue, SsaValue),
    RemI64(SsaValue, SsaValue),
    NegI64(SsaValue),
    AndI64(SsaValue, SsaValue),
    OrI64(SsaValue, SsaValue),
    XorI64(SsaValue, SsaValue),
    ShlI64(SsaValue, SsaValue),
    ShrI64(SsaValue, SsaValue),

    // -- IEEE-754 F64 Arithmetic --
    AddF64(SsaValue, SsaValue),
    SubF64(SsaValue, SsaValue),
    MulF64(SsaValue, SsaValue),
    DivF64(SsaValue, SsaValue),
    NegF64(SsaValue),
    AbsF64(SsaValue),
    SqrtF64(SsaValue),

    // -- Conversions --
    I32ToI64(SsaValue),
    I64ToI32(SsaValue),
    I32ToF64(SsaValue),
    F64ToI32(SsaValue),
    I64ToF64(SsaValue),
    BoolToI32(SsaValue),

    // -- Comparisons & Logic --
    EqI32(SsaValue, SsaValue),
    NeI32(SsaValue, SsaValue),
    LtI32(SsaValue, SsaValue),
    LeI32(SsaValue, SsaValue),
    GtI32(SsaValue, SsaValue),
    GeI32(SsaValue, SsaValue),
    UltI32(SsaValue, SsaValue),
    UleI32(SsaValue, SsaValue),

    EqI64(SsaValue, SsaValue),
    NeI64(SsaValue, SsaValue),
    LtI64(SsaValue, SsaValue),
    LeI64(SsaValue, SsaValue),

    EqF64(SsaValue, SsaValue),
    NeF64(SsaValue, SsaValue),
    LtF64(SsaValue, SsaValue),
    LeF64(SsaValue, SsaValue),
    GtF64(SsaValue, SsaValue),
    GeF64(SsaValue, SsaValue),

    NotBool(SsaValue),
    AndBool(SsaValue, SsaValue),
    OrBool(SsaValue, SsaValue),

    /// Conditional selection: `if cond { then_val } else { else_val }`.
    Select {
        cond: SsaValue,
        then_val: SsaValue,
        else_val: SsaValue,
    },

    // -- TypedArray Memory & Bounds Checking --
    /// Returns the immutable length of TypedArray `array` as `I32`.
    ArrayLen {
        array: u32,
    },
    /// Guards that `0 <= index < length` for `array`. Traps with `OutOfBounds` otherwise.
    /// Produces `Void`.
    BoundsCheck {
        array: u32,
        index: SsaValue,
        length: SsaValue,
    },
    /// Loads an `I32` element from an `Int32Array` at `index`.
    LoadElemI32 {
        array: u32,
        index: SsaValue,
    },
    /// Stores an `I32` element into an `Int32Array` at `index`. Produces `Void`.
    StoreElemI32 {
        array: u32,
        index: SsaValue,
        value: SsaValue,
    },
    /// Loads an `F64` element from a `Float64Array` at `index`.
    LoadElemF64 {
        array: u32,
        index: SsaValue,
    },
    /// Stores an `F64` element into a `Float64Array` at `index`. Produces `Void`.
    StoreElemF64 {
        array: u32,
        index: SsaValue,
        value: SsaValue,
    },

    /// External or helper call.
    Call {
        callee: u32,
        args: Vec<SsaValue>,
        ret_ty: SsaType,
        pure: bool,
    },
}

impl SsaOp {
    /// Returns true if this operation is a `Phi`.
    #[inline]
    pub fn is_phi(&self) -> bool {
        matches!(self, SsaOp::Phi(_))
    }

    /// Returns true if this operation is a `Param`.
    #[inline]
    pub fn is_param(&self) -> bool {
        matches!(self, SsaOp::Param { .. })
    }

    /// Returns true if this operation is commutative on its two operands.
    #[inline]
    pub fn is_commutative(&self) -> bool {
        matches!(
            self,
            SsaOp::AddI32(_, _)
                | SsaOp::MulI32(_, _)
                | SsaOp::AndI32(_, _)
                | SsaOp::OrI32(_, _)
                | SsaOp::XorI32(_, _)
                | SsaOp::AddI64(_, _)
                | SsaOp::MulI64(_, _)
                | SsaOp::AndI64(_, _)
                | SsaOp::OrI64(_, _)
                | SsaOp::XorI64(_, _)
                | SsaOp::AddF64(_, _)
                | SsaOp::MulF64(_, _)
                | SsaOp::EqI32(_, _)
                | SsaOp::NeI32(_, _)
                | SsaOp::EqI64(_, _)
                | SsaOp::NeI64(_, _)
                | SsaOp::EqF64(_, _)
                | SsaOp::NeF64(_, _)
                | SsaOp::AndBool(_, _)
                | SsaOp::OrBool(_, _)
        )
    }

    /// Returns true if this operation may write to memory or have observable side effects
    /// (excluding pure traps, see `may_trap`).
    #[inline]
    pub fn has_side_effects(&self) -> bool {
        match self {
            SsaOp::StoreElemI32 { .. }
            | SsaOp::StoreElemF64 { .. }
            | SsaOp::BoundsCheck { .. } => true,
            SsaOp::Call { pure, .. } => !pure,
            _ => false,
        }
    }

    /// Returns true if executing this operation can trap (e.g., divide by zero, OOB).
    #[inline]
    pub fn may_trap(&self) -> bool {
        matches!(
            self,
            SsaOp::DivI32(_, _)
                | SsaOp::RemI32(_, _)
                | SsaOp::DivI64(_, _)
                | SsaOp::RemI64(_, _)
                | SsaOp::BoundsCheck { .. }
                | SsaOp::LoadElemI32 { .. }
                | SsaOp::StoreElemI32 { .. }
                | SsaOp::LoadElemF64 { .. }
                | SsaOp::StoreElemF64 { .. }
                | SsaOp::Call { pure: false, .. }
        )
    }

    /// Returns true if this operation reads mutable memory (TypedArray elements).
    #[inline]
    pub fn reads_memory(&self) -> bool {
        matches!(
            self,
            SsaOp::LoadElemI32 { .. }
                | SsaOp::LoadElemF64 { .. }
                | SsaOp::Call { pure: false, .. }
        )
    }

    /// Returns true if this operation is pure, deterministic, and cannot trap,
    /// making it unconditionally safe to speculate (e.g. hoist in LICM) or deduplicate in GVN.
    #[inline]
    pub fn is_pure_and_safe(&self) -> bool {
        !self.has_side_effects()
            && !self.may_trap()
            && !self.reads_memory()
            && !self.is_phi()
            && !self.is_param()
    }

    /// Collects all SSA values read by this operation.
    pub fn operands(&self) -> Vec<SsaValue> {
        let mut out = Vec::new();
        self.visit_operands(|v| out.push(v));
        out
    }

    /// Visits every SSA value read by this operation.
    pub fn visit_operands(&self, mut f: impl FnMut(SsaValue)) {
        match self {
            SsaOp::ConstI32(_)
            | SsaOp::ConstI64(_)
            | SsaOp::ConstF64(_)
            | SsaOp::ConstBool(_)
            | SsaOp::Param { .. }
            | SsaOp::ArrayLen { .. } => {}
            SsaOp::Phi(entries) => {
                for &(_, v) in entries {
                    f(v);
                }
            }
            SsaOp::Copy(a)
            | SsaOp::NegI32(a)
            | SsaOp::NotI32(a)
            | SsaOp::NegI64(a)
            | SsaOp::NegF64(a)
            | SsaOp::AbsF64(a)
            | SsaOp::SqrtF64(a)
            | SsaOp::I32ToI64(a)
            | SsaOp::I64ToI32(a)
            | SsaOp::I32ToF64(a)
            | SsaOp::F64ToI32(a)
            | SsaOp::I64ToF64(a)
            | SsaOp::BoolToI32(a)
            | SsaOp::NotBool(a) => f(*a),
            SsaOp::AddI32(a, b)
            | SsaOp::SubI32(a, b)
            | SsaOp::MulI32(a, b)
            | SsaOp::DivI32(a, b)
            | SsaOp::RemI32(a, b)
            | SsaOp::AndI32(a, b)
            | SsaOp::OrI32(a, b)
            | SsaOp::XorI32(a, b)
            | SsaOp::ShlI32(a, b)
            | SsaOp::ShrI32(a, b)
            | SsaOp::UshrI32(a, b)
            | SsaOp::AddI64(a, b)
            | SsaOp::SubI64(a, b)
            | SsaOp::MulI64(a, b)
            | SsaOp::DivI64(a, b)
            | SsaOp::RemI64(a, b)
            | SsaOp::AndI64(a, b)
            | SsaOp::OrI64(a, b)
            | SsaOp::XorI64(a, b)
            | SsaOp::ShlI64(a, b)
            | SsaOp::ShrI64(a, b)
            | SsaOp::AddF64(a, b)
            | SsaOp::SubF64(a, b)
            | SsaOp::MulF64(a, b)
            | SsaOp::DivF64(a, b)
            | SsaOp::EqI32(a, b)
            | SsaOp::NeI32(a, b)
            | SsaOp::LtI32(a, b)
            | SsaOp::LeI32(a, b)
            | SsaOp::GtI32(a, b)
            | SsaOp::GeI32(a, b)
            | SsaOp::UltI32(a, b)
            | SsaOp::UleI32(a, b)
            | SsaOp::EqI64(a, b)
            | SsaOp::NeI64(a, b)
            | SsaOp::LtI64(a, b)
            | SsaOp::LeI64(a, b)
            | SsaOp::EqF64(a, b)
            | SsaOp::NeF64(a, b)
            | SsaOp::LtF64(a, b)
            | SsaOp::LeF64(a, b)
            | SsaOp::GtF64(a, b)
            | SsaOp::GeF64(a, b)
            | SsaOp::AndBool(a, b)
            | SsaOp::OrBool(a, b) => {
                f(*a);
                f(*b);
            }
            SsaOp::Select {
                cond,
                then_val,
                else_val,
            } => {
                f(*cond);
                f(*then_val);
                f(*else_val);
            }
            SsaOp::BoundsCheck { index, length, .. } => {
                f(*index);
                f(*length);
            }
            SsaOp::LoadElemI32 { index, .. } | SsaOp::LoadElemF64 { index, .. } => {
                f(*index);
            }
            SsaOp::StoreElemI32 { index, value, .. }
            | SsaOp::StoreElemF64 { index, value, .. } => {
                f(*index);
                f(*value);
            }
            SsaOp::Call { args, .. } => {
                for &arg in args {
                    f(arg);
                }
            }
        }
    }

    /// Rewrites every SSA operand in place using `f`. Returns the number of operands changed.
    pub fn rewrite_operands(&mut self, mut f: impl FnMut(SsaValue) -> SsaValue) -> usize {
        let mut changed = 0;
        let mut apply = |slot: &mut SsaValue| {
            let new_val = f(*slot);
            if new_val != *slot {
                *slot = new_val;
                changed += 1;
            }
        };
        match self {
            SsaOp::ConstI32(_)
            | SsaOp::ConstI64(_)
            | SsaOp::ConstF64(_)
            | SsaOp::ConstBool(_)
            | SsaOp::Param { .. }
            | SsaOp::ArrayLen { .. } => {}
            SsaOp::Phi(entries) => {
                for (_, v) in entries.iter_mut() {
                    apply(v);
                }
            }
            SsaOp::Copy(a)
            | SsaOp::NegI32(a)
            | SsaOp::NotI32(a)
            | SsaOp::NegI64(a)
            | SsaOp::NegF64(a)
            | SsaOp::AbsF64(a)
            | SsaOp::SqrtF64(a)
            | SsaOp::I32ToI64(a)
            | SsaOp::I64ToI32(a)
            | SsaOp::I32ToF64(a)
            | SsaOp::F64ToI32(a)
            | SsaOp::I64ToF64(a)
            | SsaOp::BoolToI32(a)
            | SsaOp::NotBool(a) => apply(a),
            SsaOp::AddI32(a, b)
            | SsaOp::SubI32(a, b)
            | SsaOp::MulI32(a, b)
            | SsaOp::DivI32(a, b)
            | SsaOp::RemI32(a, b)
            | SsaOp::AndI32(a, b)
            | SsaOp::OrI32(a, b)
            | SsaOp::XorI32(a, b)
            | SsaOp::ShlI32(a, b)
            | SsaOp::ShrI32(a, b)
            | SsaOp::UshrI32(a, b)
            | SsaOp::AddI64(a, b)
            | SsaOp::SubI64(a, b)
            | SsaOp::MulI64(a, b)
            | SsaOp::DivI64(a, b)
            | SsaOp::RemI64(a, b)
            | SsaOp::AndI64(a, b)
            | SsaOp::OrI64(a, b)
            | SsaOp::XorI64(a, b)
            | SsaOp::ShlI64(a, b)
            | SsaOp::ShrI64(a, b)
            | SsaOp::AddF64(a, b)
            | SsaOp::SubF64(a, b)
            | SsaOp::MulF64(a, b)
            | SsaOp::DivF64(a, b)
            | SsaOp::EqI32(a, b)
            | SsaOp::NeI32(a, b)
            | SsaOp::LtI32(a, b)
            | SsaOp::LeI32(a, b)
            | SsaOp::GtI32(a, b)
            | SsaOp::GeI32(a, b)
            | SsaOp::UltI32(a, b)
            | SsaOp::UleI32(a, b)
            | SsaOp::EqI64(a, b)
            | SsaOp::NeI64(a, b)
            | SsaOp::LtI64(a, b)
            | SsaOp::LeI64(a, b)
            | SsaOp::EqF64(a, b)
            | SsaOp::NeF64(a, b)
            | SsaOp::LtF64(a, b)
            | SsaOp::LeF64(a, b)
            | SsaOp::GtF64(a, b)
            | SsaOp::GeF64(a, b)
            | SsaOp::AndBool(a, b)
            | SsaOp::OrBool(a, b) => {
                apply(a);
                apply(b);
            }
            SsaOp::Select {
                cond,
                then_val,
                else_val,
            } => {
                apply(cond);
                apply(then_val);
                apply(else_val);
            }
            SsaOp::BoundsCheck { index, length, .. } => {
                apply(index);
                apply(length);
            }
            SsaOp::LoadElemI32 { index, .. } | SsaOp::LoadElemF64 { index, .. } => {
                apply(index);
            }
            SsaOp::StoreElemI32 { index, value, .. }
            | SsaOp::StoreElemF64 { index, value, .. } => {
                apply(index);
                apply(value);
            }
            SsaOp::Call { args, .. } => {
                for arg in args.iter_mut() {
                    apply(arg);
                }
            }
        }
        changed
    }

    /// Infers the fixed result type for operations whose result type is independent of operands.
    /// Returns `None` for polymorphic operations (`Phi`, `Copy`, `Select`) whose type comes from
    /// their operands or explicit `SsaInst::ty`.
    pub fn fixed_result_type(&self) -> Option<SsaType> {
        match self {
            SsaOp::ConstI32(_)
            | SsaOp::AddI32(_, _)
            | SsaOp::SubI32(_, _)
            | SsaOp::MulI32(_, _)
            | SsaOp::DivI32(_, _)
            | SsaOp::RemI32(_, _)
            | SsaOp::NegI32(_)
            | SsaOp::AndI32(_, _)
            | SsaOp::OrI32(_, _)
            | SsaOp::XorI32(_, _)
            | SsaOp::ShlI32(_, _)
            | SsaOp::ShrI32(_, _)
            | SsaOp::UshrI32(_, _)
            | SsaOp::NotI32(_)
            | SsaOp::I64ToI32(_)
            | SsaOp::F64ToI32(_)
            | SsaOp::BoolToI32(_)
            | SsaOp::ArrayLen { .. }
            | SsaOp::LoadElemI32 { .. } => Some(SsaType::I32),

            SsaOp::ConstI64(_)
            | SsaOp::AddI64(_, _)
            | SsaOp::SubI64(_, _)
            | SsaOp::MulI64(_, _)
            | SsaOp::DivI64(_, _)
            | SsaOp::RemI64(_, _)
            | SsaOp::NegI64(_)
            | SsaOp::AndI64(_, _)
            | SsaOp::OrI64(_, _)
            | SsaOp::XorI64(_, _)
            | SsaOp::ShlI64(_, _)
            | SsaOp::ShrI64(_, _)
            | SsaOp::I32ToI64(_) => Some(SsaType::I64),

            SsaOp::ConstF64(_)
            | SsaOp::AddF64(_, _)
            | SsaOp::SubF64(_, _)
            | SsaOp::MulF64(_, _)
            | SsaOp::DivF64(_, _)
            | SsaOp::NegF64(_)
            | SsaOp::AbsF64(_)
            | SsaOp::SqrtF64(_)
            | SsaOp::I32ToF64(_)
            | SsaOp::I64ToF64(_)
            | SsaOp::LoadElemF64 { .. } => Some(SsaType::F64),

            SsaOp::ConstBool(_)
            | SsaOp::EqI32(_, _)
            | SsaOp::NeI32(_, _)
            | SsaOp::LtI32(_, _)
            | SsaOp::LeI32(_, _)
            | SsaOp::GtI32(_, _)
            | SsaOp::GeI32(_, _)
            | SsaOp::UltI32(_, _)
            | SsaOp::UleI32(_, _)
            | SsaOp::EqI64(_, _)
            | SsaOp::NeI64(_, _)
            | SsaOp::LtI64(_, _)
            | SsaOp::LeI64(_, _)
            | SsaOp::EqF64(_, _)
            | SsaOp::NeF64(_, _)
            | SsaOp::LtF64(_, _)
            | SsaOp::LeF64(_, _)
            | SsaOp::GtF64(_, _)
            | SsaOp::GeF64(_, _)
            | SsaOp::NotBool(_)
            | SsaOp::AndBool(_, _)
            | SsaOp::OrBool(_, _) => Some(SsaType::Bool),

            SsaOp::BoundsCheck { .. }
            | SsaOp::StoreElemI32 { .. }
            | SsaOp::StoreElemF64 { .. } => Some(SsaType::Void),

            SsaOp::Param { ty, .. } => Some(*ty),
            SsaOp::Call { ret_ty, .. } => Some(*ret_ty),

            SsaOp::Phi(_) | SsaOp::Copy(_) | SsaOp::Select { .. } => None,
        }
    }
}

/// A single SSA instruction inside a `BasicBlock`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SsaInst {
    /// Unique instruction identifier.
    pub id: InstId,
    /// Optional defined SSA value (`None` iff `ty == SsaType::Void`).
    pub result: Option<SsaValue>,
    /// Static result type of this instruction.
    pub ty: SsaType,
    /// Operation performed.
    pub op: SsaOp,
}

impl SsaInst {
    /// Creates a new value-producing SSA instruction.
    pub fn with_result(id: InstId, result: SsaValue, ty: SsaType, op: SsaOp) -> Self {
        Self {
            id,
            result: Some(result),
            ty,
            op,
        }
    }

    /// Creates a new void SSA instruction (store, bounds check, void call).
    pub fn void_inst(id: InstId, op: SsaOp) -> Self {
        Self {
            id,
            result: None,
            ty: SsaType::Void,
            op,
        }
    }
}

/// Control-flow terminator at the end of a `BasicBlock`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Terminator {
    /// Unconditional branch to `target`.
    Jump(BlockId),
    /// Conditional branch on boolean `cond`.
    Branch {
        cond: SsaValue,
        then_bb: BlockId,
        else_bb: BlockId,
    },
    /// Multi-way integer switch.
    Switch {
        value: SsaValue,
        cases: Vec<(i32, BlockId)>,
        default_bb: BlockId,
    },
    /// Function return with optional value.
    Return(Option<SsaValue>),
    /// Unconditional trap.
    Trap(TrapReason),
}

impl Terminator {
    /// Returns all unique or ordered successor block IDs referenced by this terminator.
    pub fn successors(&self) -> Vec<BlockId> {
        match self {
            Terminator::Jump(bb) => vec![*bb],
            Terminator::Branch {
                then_bb, else_bb, ..
            } => {
                if then_bb == else_bb {
                    vec![*then_bb]
                } else {
                    vec![*then_bb, *else_bb]
                }
            }
            Terminator::Switch {
                cases, default_bb, ..
            } => {
                let mut succs = Vec::with_capacity(cases.len() + 1);
                for &(_, bb) in cases {
                    if !succs.contains(&bb) {
                        succs.push(bb);
                    }
                }
                if !succs.contains(default_bb) {
                    succs.push(*default_bb);
                }
                succs
            }
            Terminator::Return(_) | Terminator::Trap(_) => Vec::new(),
        }
    }

    /// Visits every SSA value read by this terminator.
    pub fn visit_operands(&self, mut f: impl FnMut(SsaValue)) {
        match self {
            Terminator::Jump(_) | Terminator::Trap(_) => {}
            Terminator::Branch { cond, .. } => f(*cond),
            Terminator::Switch { value, .. } => f(*value),
            Terminator::Return(Some(v)) => f(*v),
            Terminator::Return(None) => {}
        }
    }

    /// Rewrites SSA operands in this terminator.
    pub fn rewrite_operands(&mut self, mut f: impl FnMut(SsaValue) -> SsaValue) -> usize {
        let mut changed = 0;
        let mut apply = |slot: &mut SsaValue| {
            let nv = f(*slot);
            if nv != *slot {
                *slot = nv;
                changed += 1;
            }
        };
        match self {
            Terminator::Jump(_) | Terminator::Trap(_) | Terminator::Return(None) => {}
            Terminator::Branch { cond, .. } => apply(cond),
            Terminator::Switch { value, .. } => apply(value),
            Terminator::Return(Some(v)) => apply(v),
        }
        changed
    }

    /// Replaces all target occurrences of `old_bb` with `new_bb`.
    pub fn replace_target(&mut self, old_bb: BlockId, new_bb: BlockId) -> usize {
        let mut replaced = 0;
        match self {
            Terminator::Jump(bb) => {
                if *bb == old_bb {
                    *bb = new_bb;
                    replaced += 1;
                }
            }
            Terminator::Branch {
                then_bb, else_bb, ..
            } => {
                if *then_bb == old_bb {
                    *then_bb = new_bb;
                    replaced += 1;
                }
                if *else_bb == old_bb {
                    *else_bb = new_bb;
                    replaced += 1;
                }
            }
            Terminator::Switch {
                cases, default_bb, ..
            } => {
                for (_, bb) in cases.iter_mut() {
                    if *bb == old_bb {
                        *bb = new_bb;
                        replaced += 1;
                    }
                }
                if *default_bb == old_bb {
                    *default_bb = new_bb;
                    replaced += 1;
                }
            }
            Terminator::Return(_) | Terminator::Trap(_) => {}
        }
        replaced
    }
}

/// A basic block in an `SsaFunction`.
#[derive(Debug, Clone)]
pub struct BasicBlock {
    /// Block identifier.
    pub id: BlockId,
    /// Optional human-readable label (e.g., `"entry"`, `"loop.header"`).
    pub label: String,
    /// Ordered instructions. All `SsaOp::Phi` instructions must appear at the beginning.
    pub insts: Vec<SsaInst>,
    /// Block terminator.
    pub terminator: Terminator,
    /// Predecessor blocks (maintained in sync with CFG edges).
    pub preds: Vec<BlockId>,
    /// Successor blocks (maintained in sync with `terminator`).
    pub succs: Vec<BlockId>,
}

impl BasicBlock {
    /// Creates a new basic block with an initial `Trap(ExplicitTrap)` placeholder terminator.
    pub fn new(id: BlockId, label: impl Into<String>) -> Self {
        Self {
            id,
            label: label.into(),
            insts: Vec::new(),
            terminator: Terminator::Trap(TrapReason::ExplicitTrap),
            preds: Vec::new(),
            succs: Vec::new(),
        }
    }

    /// Returns the index of the first non-phi instruction in `insts`.
    pub fn first_non_phi_index(&self) -> usize {
        self.insts
            .iter()
            .position(|inst| !inst.op.is_phi())
            .unwrap_or(self.insts.len())
    }

    /// Iterates over all phi instructions at the start of this block.
    pub fn phis(&self) -> impl Iterator<Item = &SsaInst> {
        self.insts.iter().take_while(|inst| inst.op.is_phi())
    }

    /// Iterates over all non-phi instructions in this block.
    pub fn non_phis(&self) -> impl Iterator<Item = &SsaInst> {
        let start = self.first_non_phi_index();
        self.insts[start..].iter()
    }
}

/// Complete Tier-3 SSA function representation.
#[derive(Debug, Clone)]
pub struct SsaFunction {
    /// Function name.
    pub name: String,
    /// Parameter types (indexed `0..params.len()`).
    pub param_types: Vec<SsaType>,
    /// Return type (`SsaType::Void` if returning `None`).
    pub return_type: SsaType,
    /// Entry block ID.
    pub entry: BlockId,
    /// Blocks indexed by `BlockId::index()`.
    pub blocks: Vec<BasicBlock>,
    /// Next available `SsaValue` id.
    pub next_value_id: u32,
    /// Next available `InstId` id.
    pub next_inst_id: u32,
}

impl SsaFunction {
    /// Creates an empty `SsaFunction` with a single entry block (`bb0`).
    pub fn new(name: impl Into<String>, param_types: Vec<SsaType>, return_type: SsaType) -> Self {
        let entry_bb = BasicBlock::new(BlockId(0), "entry");
        Self {
            name: name.into(),
            param_types,
            return_type,
            entry: BlockId(0),
            blocks: vec![entry_bb],
            next_value_id: 0,
            next_inst_id: 0,
        }
    }

    /// Allocates a fresh `SsaValue`.
    pub fn fresh_value(&mut self) -> SsaValue {
        let v = SsaValue(self.next_value_id);
        self.next_value_id += 1;
        v
    }

    /// Allocates a fresh `InstId`.
    pub fn fresh_inst_id(&mut self) -> InstId {
        let id = InstId(self.next_inst_id);
        self.next_inst_id += 1;
        id
    }

    /// Creates and appends a new basic block, returning its `BlockId`.
    pub fn add_block(&mut self, label: impl Into<String>) -> BlockId {
        let id = BlockId(self.blocks.len() as u32);
        self.blocks.push(BasicBlock::new(id, label));
        id
    }

    /// Returns a reference to block `id`.
    #[inline]
    pub fn block(&self, id: BlockId) -> &BasicBlock {
        &self.blocks[id.index()]
    }

    /// Returns a mutable reference to block `id`.
    #[inline]
    pub fn block_mut(&mut self, id: BlockId) -> &mut BasicBlock {
        &mut self.blocks[id.index()]
    }

    /// Appends a value-producing instruction to `bb`, returning its `SsaValue`.
    pub fn push_inst(&mut self, bb: BlockId, ty: SsaType, op: SsaOp) -> SsaValue {
        let id = self.fresh_inst_id();
        let val = self.fresh_value();
        self.blocks[bb.index()]
            .insts
            .push(SsaInst::with_result(id, val, ty, op));
        val
    }

    /// Appends a void instruction to `bb`, returning its `InstId`.
    pub fn push_void(&mut self, bb: BlockId, op: SsaOp) -> InstId {
        let id = self.fresh_inst_id();
        self.blocks[bb.index()]
            .insts
            .push(SsaInst::void_inst(id, op));
        id
    }

    /// Inserts a phi node at the top of `bb`, returning its `SsaValue`.
    pub fn push_phi(&mut self, bb: BlockId, ty: SsaType, entries: Vec<(BlockId, SsaValue)>) -> SsaValue {
        let id = self.fresh_inst_id();
        let val = self.fresh_value();
        let insert_idx = self.blocks[bb.index()].first_non_phi_index();
        self.blocks[bb.index()]
            .insts
            .insert(insert_idx, SsaInst::with_result(id, val, ty, SsaOp::Phi(entries)));
        val
    }

    /// Sets the terminator of `bb` and updates CFG predecessor/successor lists.
    pub fn set_terminator(&mut self, bb: BlockId, term: Terminator) {
        self.blocks[bb.index()].terminator = term;
        self.rebuild_cfg_edges();
    }

    /// Recomputes `preds` and `succs` on all basic blocks from their terminators.
    pub fn rebuild_cfg_edges(&mut self) {
        let n = self.blocks.len();
        for blk in &mut self.blocks {
            blk.preds.clear();
            blk.succs.clear();
        }
        let mut edges: Vec<(BlockId, BlockId)> = Vec::new();
        for i in 0..n {
            let from = BlockId(i as u32);
            let succs = self.blocks[i].terminator.successors();
            for &to in &succs {
                if to.index() < n {
                    edges.push((from, to));
                }
            }
            self.blocks[i].succs = succs;
        }
        for (from, to) in edges {
            let preds = &mut self.blocks[to.index()].preds;
            if !preds.contains(&from) {
                preds.push(from);
            }
        }
    }

    /// Returns total instruction count across all blocks.
    pub fn total_inst_count(&self) -> usize {
        self.blocks.iter().map(|b| b.insts.len()).sum()
    }

    /// Builds a map from every defined `SsaValue` to its static `SsaType`.
    pub fn value_types(&self) -> HashMap<SsaValue, SsaType> {
        let mut map = HashMap::with_capacity(self.next_value_id as usize);
        for blk in &self.blocks {
            for inst in &blk.insts {
                if let Some(v) = inst.result {
                    map.insert(v, inst.ty);
                }
            }
        }
        map
    }

    /// Replaces all uses of `old_val` with `new_val` across all instructions and terminators.
    pub fn replace_all_uses(&mut self, old_val: SsaValue, new_val: SsaValue) -> usize {
        if old_val == new_val {
            return 0;
        }
        let mut count = 0;
        for blk in &mut self.blocks {
            for inst in &mut blk.insts {
                count += inst.op.rewrite_operands(|v| if v == old_val { new_val } else { v });
            }
            count += blk
                .terminator
                .rewrite_operands(|v| if v == old_val { new_val } else { v });
        }
        count
    }

    /// Formats the SSA function in human-readable textual IR for debugging and diagnostics.
    pub fn fmt_ssa(&self) -> String {
        let mut out = String::new();
        let _ = write!(out, "fn @{}(", self.name);
        for (i, ty) in self.param_types.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            let _ = write!(out, "p{i}: {ty}");
        }
        let _ = writeln!(out, ") -> {} {{", self.return_type);
        for blk in &self.blocks {
            let _ = write!(out, "  {} ({}):", blk.id, blk.label);
            if !blk.preds.is_empty() {
                out.push_str(" ; preds = [");
                for (i, p) in blk.preds.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    let _ = write!(out, "{p}");
                }
                out.push(']');
            }
            out.push('\n');
            for inst in &blk.insts {
                if let Some(res) = inst.result {
                    let _ = writeln!(out, "    {res}: {} = {:?}", inst.ty, inst.op);
                } else {
                    let _ = writeln!(out, "    {:?}", inst.op);
                }
            }
            let _ = writeln!(out, "    {:?}", blk.terminator);
        }
        out.push_str("}\n");
        out
    }
}

// ============================================================================
// Section 2: CFG Builder, Dominator Tree, Dominance Frontiers & Loop Forest
// ============================================================================

/// Classification of a directed CFG edge `(from -> to)` from DFS discovery.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EdgeKind {
    /// DFS spanning-tree edge.
    Tree,
    /// Non-tree edge to a proper descendant in the DFS tree.
    Forward,
    /// Edge to an ancestor (or self) in the DFS tree.
    Back,
    /// Edge between unrelated subtrees.
    Cross,
}

/// Helper for constructing and analyzing control-flow graphs.
#[derive(Debug, Clone)]
pub struct CfgBuilder {
    /// Underlying SSA function being constructed.
    func: SsaFunction,
    /// Current insertion block.
    current_block: BlockId,
}

impl CfgBuilder {
    /// Starts building a new `SsaFunction` with an entry block (`bb0`).
    pub fn new(name: impl Into<String>, param_types: Vec<SsaType>, return_type: SsaType) -> Self {
        let mut func = SsaFunction::new(name, param_types.clone(), return_type);
        for (i, ty) in param_types.iter().enumerate() {
            func.push_inst(
                BlockId(0),
                *ty,
                SsaOp::Param {
                    index: i as u32,
                    ty: *ty,
                },
            );
        }
        Self {
            func,
            current_block: BlockId(0),
        }
    }

    /// Returns the entry block ID.
    #[inline]
    pub fn entry_block(&self) -> BlockId {
        self.func.entry
    }

    /// Returns the `SsaValue` of parameter `index`.
    pub fn param(&self, index: u32) -> SsaValue {
        for inst in &self.func.blocks[0].insts {
            if let SsaOp::Param { index: idx, .. } = inst.op
                && idx == index
                && let Some(v) = inst.result
            {
                return v;
            }
        }
        panic!("parameter index {index} out of bounds");
    }

    /// Creates a new basic block with the given label.
    pub fn create_block(&mut self, label: impl Into<String>) -> BlockId {
        self.func.add_block(label)
    }

    /// Switches the current insertion cursor to `bb`.
    #[inline]
    pub fn switch_to_block(&mut self, bb: BlockId) {
        self.current_block = bb;
    }

    /// Returns the currently active block.
    #[inline]
    pub fn current_block(&self) -> BlockId {
        self.current_block
    }

    /// Emits a value-producing instruction into the current block.
    pub fn emit(&mut self, ty: SsaType, op: SsaOp) -> SsaValue {
        self.func.push_inst(self.current_block, ty, op)
    }

    /// Emits a void instruction into the current block.
    pub fn emit_void(&mut self, op: SsaOp) -> InstId {
        self.func.push_void(self.current_block, op)
    }

    /// Emits a phi node at the top of `bb`.
    pub fn emit_phi(
        &mut self,
        bb: BlockId,
        ty: SsaType,
        entries: Vec<(BlockId, SsaValue)>,
    ) -> SsaValue {
        self.func.push_phi(bb, ty, entries)
    }

    /// Appends an incoming `(pred, val)` pair to an existing phi instruction.
    pub fn add_phi_incoming(&mut self, bb: BlockId, phi_val: SsaValue, pred: BlockId, val: SsaValue) {
        for inst in &mut self.func.blocks[bb.index()].insts {
            if inst.result == Some(phi_val)
                && let SsaOp::Phi(entries) = &mut inst.op
            {
                entries.push((pred, val));
                return;
            }
        }
        panic!("phi value {phi_val} not found in {bb}");
    }

    /// Sets the terminator of the current block.
    pub fn terminate(&mut self, term: Terminator) {
        self.func.blocks[self.current_block.index()].terminator = term;
    }

    /// Finalizes the CFG, rebuilds predecessor/successor edges, and returns the `SsaFunction`.
    pub fn build(mut self) -> SsaFunction {
        self.func.rebuild_cfg_edges();
        self.func
    }

    /// Computes post-order traversal of blocks reachable from `func.entry`.
    pub fn compute_postorder(func: &SsaFunction) -> Vec<BlockId> {
        let n = func.blocks.len();
        let mut visited = vec![false; n];
        let mut postorder = Vec::with_capacity(n);
        let mut stack: Vec<(BlockId, usize)> = Vec::with_capacity(n);

        if func.entry.index() < n {
            visited[func.entry.index()] = true;
            stack.push((func.entry, 0));
        }

        while let Some((bb, next_idx)) = stack.last_mut() {
            let succs = &func.blocks[bb.index()].succs;
            if *next_idx < succs.len() {
                let succ = succs[*next_idx];
                *next_idx += 1;
                if succ.index() < n && !visited[succ.index()] {
                    visited[succ.index()] = true;
                    stack.push((succ, 0));
                }
            } else {
                postorder.push(*bb);
                stack.pop();
            }
        }
        postorder
    }

    /// Computes reverse post-order (RPO) traversal of reachable blocks from `func.entry`.
    pub fn compute_rpo(func: &SsaFunction) -> Vec<BlockId> {
        let mut po = Self::compute_postorder(func);
        po.reverse();
        po
    }

    /// Classifies every reachable directed edge `(u, v)` using DFS discovery/finish times.
    pub fn classify_edges(func: &SsaFunction) -> HashMap<(BlockId, BlockId), EdgeKind> {
        let n = func.blocks.len();
        let mut color = vec![0u8; n]; // 0 = white, 1 = gray, 2 = black
        let mut tin = vec![0u32; n];
        let mut timer = 0u32;
        let mut result = HashMap::new();
        let mut stack: Vec<(BlockId, usize)> = Vec::new();

        if func.entry.index() < n {
            color[func.entry.index()] = 1;
            timer += 1;
            tin[func.entry.index()] = timer;
            stack.push((func.entry, 0));
        }

        while let Some((u, idx)) = stack.last_mut() {
            let u_id = *u;
            let succs = &func.blocks[u_id.index()].succs;
            if *idx < succs.len() {
                let v = succs[*idx];
                *idx += 1;
                if v.index() >= n {
                    continue;
                }
                match color[v.index()] {
                    0 => {
                        result.insert((u_id, v), EdgeKind::Tree);
                        color[v.index()] = 1;
                        timer += 1;
                        tin[v.index()] = timer;
                        stack.push((v, 0));
                    }
                    1 => {
                        result.insert((u_id, v), EdgeKind::Back);
                    }
                    _ => {
                        if tin[u_id.index()] < tin[v.index()] {
                            result.insert((u_id, v), EdgeKind::Forward);
                        } else {
                            result.insert((u_id, v), EdgeKind::Cross);
                        }
                    }
                }
            } else {
                color[u_id.index()] = 2;
                stack.pop();
            }
        }
        result
    }

    /// Identifies all critical edges `(u -> v)` where `succs(u).len() > 1 && preds(v).len() > 1`.
    pub fn find_critical_edges(func: &SsaFunction) -> Vec<(BlockId, BlockId)> {
        let mut critical = Vec::new();
        for blk in &func.blocks {
            if blk.succs.len() > 1 {
                for &succ in &blk.succs {
                    if func.blocks[succ.index()].preds.len() > 1 {
                        critical.push((blk.id, succ));
                    }
                }
            }
        }
        critical
    }

    /// Splits all critical edges in `func`, updating terminators and phi predecessor references.
    /// Returns the number of critical edges split.
    pub fn split_critical_edges(func: &mut SsaFunction) -> usize {
        func.rebuild_cfg_edges();
        let critical = Self::find_critical_edges(func);
        for &(from, to) in &critical {
            let split_bb = func.add_block(format!("crit_{}_{}", from.0, to.0));
            func.blocks[split_bb.index()].terminator = Terminator::Jump(to);
            func.blocks[from.index()].terminator.replace_target(to, split_bb);
            for inst in &mut func.blocks[to.index()].insts {
                if let SsaOp::Phi(entries) = &mut inst.op {
                    for (pred, _) in entries.iter_mut() {
                        if *pred == from {
                            *pred = split_bb;
                        }
                    }
                }
            }
        }
        if !critical.is_empty() {
            func.rebuild_cfg_edges();
        }
        critical.len()
    }
}

/// Dominator tree computed via the Cooper-Harvey-Kennedy iterative algorithm.
///
/// Supports O(1) dominance queries via Euler-tour DFS timestamps (`dfs_in`, `dfs_out`),
/// immediate dominator lookup, lowest common dominator (`lca`), and dominator-tree preorder.
#[derive(Debug, Clone)]
pub struct DominatorTree {
    /// Entry block of the CFG.
    pub entry: BlockId,
    /// Number of blocks in the function.
    pub num_blocks: usize,
    /// Reachable blocks in reverse post-order.
    pub rpo: Vec<BlockId>,
    /// RPO index for each `BlockId` (`usize::MAX` if unreachable).
    pub rpo_index: Vec<usize>,
    /// Immediate dominator of each reachable block (`None` for entry and unreachable blocks).
    pub idom: Vec<Option<BlockId>>,
    /// Children of each block in the dominator tree.
    pub children: Vec<Vec<BlockId>>,
    /// Depth of each block in the dominator tree (`0` for entry).
    pub depth: Vec<u32>,
    /// DFS entry timestamp in the dominator tree (for O(1) dominance checks).
    dfs_in: Vec<u32>,
    /// DFS exit timestamp in the dominator tree.
    dfs_out: Vec<u32>,
    /// Preorder traversal of the dominator tree.
    preorder: Vec<BlockId>,
}

impl DominatorTree {
    /// Computes the dominator tree for `func` using the Cooper-Harvey-Kennedy algorithm.
    pub fn compute(func: &SsaFunction) -> Self {
        let n = func.blocks.len();
        let rpo = CfgBuilder::compute_rpo(func);
        let mut rpo_index = vec![usize::MAX; n];
        for (idx, &bb) in rpo.iter().enumerate() {
            rpo_index[bb.index()] = idx;
        }

        // `doms[rpo_pos]` stores the RPO position of the immediate dominator.
        let rpo_len = rpo.len();
        let mut doms = vec![usize::MAX; rpo_len];
        if rpo_len > 0 {
            doms[0] = 0; // entry dominates itself during iteration
        }

        let intersect = |mut b1: usize, mut b2: usize, doms: &[usize]| -> usize {
            while b1 != b2 {
                while b1 > b2 {
                    b1 = doms[b1];
                }
                while b2 > b1 {
                    b2 = doms[b2];
                }
            }
            b1
        };

        let mut changed = true;
        while changed {
            changed = false;
            for i in 1..rpo_len {
                let bb = rpo[i];
                let mut new_idom = usize::MAX;
                for &pred in &func.blocks[bb.index()].preds {
                    let pred_rpo = rpo_index[pred.index()];
                    if pred_rpo == usize::MAX || doms[pred_rpo] == usize::MAX {
                        continue;
                    }
                    if new_idom == usize::MAX {
                        new_idom = pred_rpo;
                    } else {
                        new_idom = intersect(pred_rpo, new_idom, &doms);
                    }
                }
                if new_idom != usize::MAX && doms[i] != new_idom {
                    doms[i] = new_idom;
                    changed = true;
                }
            }
        }

        let mut idom = vec![None; n];
        let mut children = vec![Vec::new(); n];
        for i in 1..rpo_len {
            let bb = rpo[i];
            if doms[i] != usize::MAX {
                let parent = rpo[doms[i]];
                idom[bb.index()] = Some(parent);
                children[parent.index()].push(bb);
            }
        }

        // Compute DFS timestamps, depths, and preorder traversal of the dominator tree.
        let mut dfs_in = vec![0u32; n];
        let mut dfs_out = vec![0u32; n];
        let mut depth = vec![0u32; n];
        let mut preorder = Vec::with_capacity(rpo_len);
        let mut timer = 0u32;

        if rpo_len > 0 {
            let mut stack: Vec<(BlockId, usize)> = vec![(func.entry, 0)];
            timer += 1;
            dfs_in[func.entry.index()] = timer;
            preorder.push(func.entry);

            while let Some((node, child_idx)) = stack.last_mut() {
                let node_id = *node;
                if *child_idx < children[node_id.index()].len() {
                    let ch = children[node_id.index()][*child_idx];
                    *child_idx += 1;
                    depth[ch.index()] = depth[node_id.index()] + 1;
                    timer += 1;
                    dfs_in[ch.index()] = timer;
                    preorder.push(ch);
                    stack.push((ch, 0));
                } else {
                    timer += 1;
                    dfs_out[node_id.index()] = timer;
                    stack.pop();
                }
            }
        }

        Self {
            entry: func.entry,
            num_blocks: n,
            rpo,
            rpo_index,
            idom,
            children,
            depth,
            dfs_in,
            dfs_out,
            preorder,
        }
    }

    /// Returns true if `bb` is reachable from `entry`.
    #[inline]
    pub fn is_reachable(&self, bb: BlockId) -> bool {
        bb.index() < self.num_blocks && self.rpo_index[bb.index()] != usize::MAX
    }

    /// Returns the immediate dominator of `bb`, or `None` for the entry / unreachable blocks.
    #[inline]
    pub fn idom(&self, bb: BlockId) -> Option<BlockId> {
        self.idom.get(bb.index()).copied().flatten()
    }

    /// Returns true if `a` dominates `b` (`a dom b`, reflexive). O(1).
    #[inline]
    pub fn dominates(&self, a: BlockId, b: BlockId) -> bool {
        if !self.is_reachable(a) || !self.is_reachable(b) {
            return false;
        }
        self.dfs_in[a.index()] <= self.dfs_in[b.index()]
            && self.dfs_out[b.index()] <= self.dfs_out[a.index()]
    }

    /// Returns true if `a` strictly dominates `b` (`a sdom b`, `a != b`). O(1).
    #[inline]
    pub fn strictly_dominates(&self, a: BlockId, b: BlockId) -> bool {
        a != b && self.dominates(a, b)
    }

    /// Returns the immediate children of `bb` in the dominator tree.
    #[inline]
    pub fn dom_children(&self, bb: BlockId) -> &[BlockId] {
        &self.children[bb.index()]
    }

    /// Returns the dominator-tree preorder of all reachable blocks.
    #[inline]
    pub fn preorder(&self) -> &[BlockId] {
        &self.preorder
    }

    /// Computes the lowest common dominator of `a` and `b`.
    pub fn lca(&self, mut a: BlockId, mut b: BlockId) -> Option<BlockId> {
        if !self.is_reachable(a) || !self.is_reachable(b) {
            return None;
        }
        while self.depth[a.index()] > self.depth[b.index()] {
            a = self.idom(a)?;
        }
        while self.depth[b.index()] > self.depth[a.index()] {
            b = self.idom(b)?;
        }
        while a != b {
            a = self.idom(a)?;
            b = self.idom(b)?;
        }
        Some(a)
    }
}

/// Post-dominator tree computed on the reverse CFG with a virtual exit node.
#[derive(Debug, Clone)]
pub struct PostDominatorTree {
    /// Immediate post-dominator (`None` means post-dominated only by the virtual exit).
    pub ipdom: Vec<Option<BlockId>>,
    /// Number of real blocks.
    pub num_blocks: usize,
}

impl PostDominatorTree {
    /// Computes the post-dominator tree of `func`.
    pub fn compute(func: &SsaFunction) -> Self {
        let n = func.blocks.len();
        let virtual_exit = n;
        let total = n + 1;

        // Build reverse adjacency: rev_succs[u] = preds in forward CFG;
        // virtual_exit has reverse edges to every block with no forward successors.
        let mut rev_succs = vec![Vec::new(); total];
        let mut rev_preds = vec![Vec::new(); total];
        for blk in &func.blocks {
            if blk.succs.is_empty() {
                rev_succs[virtual_exit].push(blk.id.index());
                rev_preds[blk.id.index()].push(virtual_exit);
            } else {
                for &s in &blk.succs {
                    rev_succs[s.index()].push(blk.id.index());
                    rev_preds[blk.id.index()].push(s.index());
                }
            }
        }

        // Compute RPO from virtual_exit on reverse CFG.
        let mut visited = vec![false; total];
        let mut po = Vec::with_capacity(total);
        let mut stack = vec![(virtual_exit, 0usize)];
        visited[virtual_exit] = true;
        while let Some((u, idx)) = stack.last_mut() {
            let u_val = *u;
            if *idx < rev_succs[u_val].len() {
                let v = rev_succs[u_val][*idx];
                *idx += 1;
                if !visited[v] {
                    visited[v] = true;
                    stack.push((v, 0));
                }
            } else {
                po.push(u_val);
                stack.pop();
            }
        }
        po.reverse();
        let rpo = po;
        let mut rpo_idx = vec![usize::MAX; total];
        for (i, &node) in rpo.iter().enumerate() {
            rpo_idx[node] = i;
        }

        let mut doms = vec![usize::MAX; rpo.len()];
        if !rpo.is_empty() {
            doms[0] = 0;
        }
        let intersect = |mut b1: usize, mut b2: usize, doms: &[usize]| -> usize {
            while b1 != b2 {
                while b1 > b2 {
                    b1 = doms[b1];
                }
                while b2 > b1 {
                    b2 = doms[b2];
                }
            }
            b1
        };

        let mut changed = true;
        while changed {
            changed = false;
            for i in 1..rpo.len() {
                let node = rpo[i];
                let mut new_idom = usize::MAX;
                for &p in &rev_preds[node] {
                    let pr = rpo_idx[p];
                    if pr == usize::MAX || doms[pr] == usize::MAX {
                        continue;
                    }
                    if new_idom == usize::MAX {
                        new_idom = pr;
                    } else {
                        new_idom = intersect(pr, new_idom, &doms);
                    }
                }
                if new_idom != usize::MAX && doms[i] != new_idom {
                    doms[i] = new_idom;
                    changed = true;
                }
            }
        }

        let mut ipdom = vec![None; n];
        for i in 1..rpo.len() {
            let node = rpo[i];
            if node < n && doms[i] != usize::MAX {
                let p = rpo[doms[i]];
                if p < n {
                    ipdom[node] = Some(BlockId(p as u32));
                }
            }
        }
        Self {
            ipdom,
            num_blocks: n,
        }
    }

    /// Returns true if `a` post-dominates `b`.
    pub fn post_dominates(&self, a: BlockId, b: BlockId) -> bool {
        if a == b {
            return true;
        }
        let mut cur = b;
        let mut guard = 0;
        while let Some(next) = self.ipdom.get(cur.index()).copied().flatten() {
            if next == a {
                return true;
            }
            cur = next;
            guard += 1;
            if guard > self.num_blocks {
                break;
            }
        }
        false
    }
}

/// Dominance frontier sets for every basic block, plus iterated dominance frontier (`idf`).
#[derive(Debug, Clone)]
pub struct DominanceFrontiers {
    /// `frontiers[bb.index()]` is the sorted set of blocks in `DF(bb)`.
    pub frontiers: Vec<BTreeSet<BlockId>>,
}

impl DominanceFrontiers {
    /// Computes dominance frontiers from `func` and its `DominatorTree`.
    pub fn compute(func: &SsaFunction, dom_tree: &DominatorTree) -> Self {
        let n = func.blocks.len();
        let mut frontiers = vec![BTreeSet::new(); n];

        for &bb in &dom_tree.rpo {
            let reachable_preds: Vec<BlockId> = func.blocks[bb.index()]
                .preds
                .iter()
                .copied()
                .filter(|&p| dom_tree.is_reachable(p))
                .collect();

            if reachable_preds.len() < 2 {
                continue;
            }
            let Some(bb_idom) = dom_tree.idom(bb) else {
                continue;
            };
            for pred in reachable_preds {
                let mut runner = pred;
                while runner != bb_idom {
                    frontiers[runner.index()].insert(bb);
                    match dom_tree.idom(runner) {
                        Some(parent) => runner = parent,
                        None => break,
                    }
                }
            }
        }

        Self { frontiers }
    }

    /// Returns the dominance frontier of `bb`.
    #[inline]
    pub fn frontier(&self, bb: BlockId) -> &BTreeSet<BlockId> {
        &self.frontiers[bb.index()]
    }

    /// Computes the iterated dominance frontier `DF+(seed_blocks)` used for Cytron phi placement.
    pub fn iterated_dominance_frontier(
        &self,
        seed_blocks: impl IntoIterator<Item = BlockId>,
    ) -> BTreeSet<BlockId> {
        let mut result = BTreeSet::new();
        let mut worklist = VecDeque::new();
        let mut in_worklist = HashSet::new();

        for bb in seed_blocks {
            if in_worklist.insert(bb) {
                worklist.push_back(bb);
            }
        }

        while let Some(bb) = worklist.pop_front() {
            if bb.index() >= self.frontiers.len() {
                continue;
            }
            for &df_bb in &self.frontiers[bb.index()] {
                if result.insert(df_bb) && in_worklist.insert(df_bb) {
                    worklist.push_back(df_bb);
                }
            }
        }
        result
    }
}

/// Representation of a natural loop discovered via backedge analysis.
#[derive(Debug, Clone)]
pub struct NaturalLoop {
    /// Loop identifier.
    pub id: LoopId,
    /// Loop header (dominates all blocks in `body`).
    pub header: BlockId,
    /// Latch blocks (blocks inside the loop with a backedge to `header`).
    pub latches: Vec<BlockId>,
    /// All blocks belonging to this loop (including nested child loops).
    pub body: BTreeSet<BlockId>,
    /// Blocks inside the loop that have an edge leaving the loop.
    pub exiting_blocks: Vec<BlockId>,
    /// Blocks outside the loop targeted by exiting edges.
    pub exit_blocks: Vec<BlockId>,
    /// Existing dedicated preheader if present.
    pub preheader: Option<BlockId>,
    /// Parent loop in the nesting forest (`None` for top-level loops).
    pub parent: Option<LoopId>,
    /// Direct child loops nested inside this loop.
    pub children: Vec<LoopId>,
    /// Nesting depth (`1` for outermost loops, `2` for directly nested, etc.).
    pub depth: u32,
}

impl NaturalLoop {
    /// Returns true if `bb` is part of this loop's body.
    #[inline]
    pub fn contains(&self, bb: BlockId) -> bool {
        self.body.contains(&bb)
    }
}

/// Forest of all natural loops in an `SsaFunction`.
#[derive(Debug, Clone)]
pub struct LoopForest {
    /// All discovered natural loops.
    pub loops: Vec<NaturalLoop>,
    /// Innermost loop containing each block (`None` if not in any loop).
    pub block_loop: Vec<Option<LoopId>>,
    /// Loop nesting depth for each block (`0` outside loops).
    pub block_depth: Vec<u32>,
    /// Map from loop header `BlockId` to its `LoopId`.
    pub header_to_loop: HashMap<BlockId, LoopId>,
}

impl LoopForest {
    /// Discovers all natural loops and constructs the loop nesting forest.
    pub fn compute(func: &SsaFunction, dom_tree: &DominatorTree) -> Self {
        let n = func.blocks.len();
        // Group backedges by header block.
        let mut header_latches: BTreeMap<BlockId, Vec<BlockId>> = BTreeMap::new();
        for &bb in &dom_tree.rpo {
            for &succ in &func.blocks[bb.index()].succs {
                if dom_tree.dominates(succ, bb) {
                    header_latches.entry(succ).or_default().push(bb);
                }
            }
        }

        let mut loops = Vec::with_capacity(header_latches.len());
        let mut header_to_loop = HashMap::new();

        for (header, latches) in header_latches {
            let mut body = BTreeSet::new();
            body.insert(header);
            let mut worklist = VecDeque::new();
            for &latch in &latches {
                if body.insert(latch) {
                    worklist.push_back(latch);
                }
            }
            while let Some(curr) = worklist.pop_front() {
                for &pred in &func.blocks[curr.index()].preds {
                    if dom_tree.is_reachable(pred) && body.insert(pred) {
                        worklist.push_back(pred);
                    }
                }
            }

            let mut exiting_blocks = Vec::new();
            let mut exit_set = BTreeSet::new();
            for &b in &body {
                let mut is_exiting = false;
                for &succ in &func.blocks[b.index()].succs {
                    if !body.contains(&succ) {
                        is_exiting = true;
                        exit_set.insert(succ);
                    }
                }
                if is_exiting {
                    exiting_blocks.push(b);
                }
            }
            let exit_blocks: Vec<BlockId> = exit_set.into_iter().collect();

            // Check if a clean preheader already exists:
            // exactly one outside predecessor that unconditionally jumps to `header`.
            let outside_preds: Vec<BlockId> = func.blocks[header.index()]
                .preds
                .iter()
                .copied()
                .filter(|p| dom_tree.is_reachable(*p) && !body.contains(p))
                .collect();
            let preheader = if outside_preds.len() == 1 {
                let cand = outside_preds[0];
                if func.blocks[cand.index()].succs.len() == 1
                    && func.blocks[cand.index()].succs[0] == header
                    && matches!(func.blocks[cand.index()].terminator, Terminator::Jump(t) if t == header)
                {
                    Some(cand)
                } else {
                    None
                }
            } else {
                None
            };

            let id = LoopId(loops.len() as u32);
            header_to_loop.insert(header, id);
            loops.push(NaturalLoop {
                id,
                header,
                latches,
                body,
                exiting_blocks,
                exit_blocks,
                preheader,
                parent: None,
                children: Vec::new(),
                depth: 1,
            });
        }

        // Establish loop nesting: loop A is nested inside loop B iff A.header in B.body and A != B.
        // The immediate parent is the smallest-body enclosing loop.
        let num_loops = loops.len();
        for i in 0..num_loops {
            let header_i = loops[i].header;
            let mut best_parent: Option<(LoopId, usize)> = None;
            for (j, cand_lp) in loops.iter().enumerate() {
                if i == j {
                    continue;
                }
                if cand_lp.body.contains(&header_i) {
                    let sz = cand_lp.body.len();
                    if best_parent.is_none_or(|(_, best_sz)| sz < best_sz) {
                        best_parent = Some((LoopId(j as u32), sz));
                    }
                }
            }
            if let Some((parent_id, _)) = best_parent {
                loops[i].parent = Some(parent_id);
            }
        }
        for i in 0..num_loops {
            if let Some(p) = loops[i].parent {
                loops[p.index()].children.push(LoopId(i as u32));
            }
        }

        // Compute depths via parent chain.
        for i in 0..num_loops {
            let mut d = 1u32;
            let mut cur = loops[i].parent;
            while let Some(p) = cur {
                d += 1;
                cur = loops[p.index()].parent;
            }
            loops[i].depth = d;
        }

        // Map each block to its innermost containing loop and depth.
        let mut block_loop: Vec<Option<LoopId>> = vec![None; n];
        let mut block_depth = vec![0u32; n];
        for lp in &loops {
            for &b in &lp.body {
                if lp.depth > block_depth[b.index()] {
                    block_depth[b.index()] = lp.depth;
                    block_loop[b.index()] = Some(lp.id);
                }
            }
        }

        Self {
            loops,
            block_loop,
            block_depth,
            header_to_loop,
        }
    }

    /// Returns the loop depth of `bb` (`0` if outside all loops).
    #[inline]
    pub fn depth(&self, bb: BlockId) -> u32 {
        self.block_depth.get(bb.index()).copied().unwrap_or(0)
    }

    /// Returns the innermost loop containing `bb`, if any.
    #[inline]
    pub fn innermost_loop(&self, bb: BlockId) -> Option<&NaturalLoop> {
        self.block_loop
            .get(bb.index())
            .copied()
            .flatten()
            .map(|id| &self.loops[id.index()])
    }

    /// Returns loop IDs sorted from innermost to outermost (post-order on nesting tree).
    pub fn loops_innermost_first(&self) -> Vec<LoopId> {
        let mut ids: Vec<LoopId> = self.loops.iter().map(|l| l.id).collect();
        ids.sort_by(|a, b| {
            self.loops[b.index()]
                .depth
                .cmp(&self.loops[a.index()].depth)
                .then_with(|| a.0.cmp(&b.0))
        });
        ids
    }

    /// Ensures the given loop has a dedicated preheader block in `func`, inserting one if needed.
    ///
    /// Returns the `BlockId` of the preheader, or `None` if the header is the function entry
    /// block (which has no predecessors to redirect).
    pub fn ensure_preheader(func: &mut SsaFunction, lp: &NaturalLoop) -> Option<BlockId> {
        if let Some(ph) = lp.preheader {
            return Some(ph);
        }
        let header = lp.header;
        if header == func.entry {
            return None;
        }
        let outside_preds: Vec<BlockId> = func.blocks[header.index()]
            .preds
            .iter()
            .copied()
            .filter(|p| !lp.body.contains(p))
            .collect();
        if outside_preds.is_empty() {
            return None;
        }

        let preheader = func.add_block(format!("preheader_{}", header.0));
        func.blocks[preheader.index()].terminator = Terminator::Jump(header);

        // Redirect all outside predecessors to jump to `preheader` instead of `header`.
        for &pred in &outside_preds {
            func.blocks[pred.index()]
                .terminator
                .replace_target(header, preheader);
        }

        // Update phi nodes in `header`:
        // - If there is 1 outside pred, simply rewrite its predecessor tag to `preheader`.
        // - If there are >1 outside preds, create a merging phi in `preheader` for those
        //   outside entries and replace them in `header`'s phi with `(preheader, merged_val)`.
        let phi_count = func.blocks[header.index()].first_non_phi_index();
        let outside_set: HashSet<BlockId> = outside_preds.iter().copied().collect();

        for phi_idx in 0..phi_count {
            let ty = func.blocks[header.index()].insts[phi_idx].ty;
            let entries = match &func.blocks[header.index()].insts[phi_idx].op {
                SsaOp::Phi(e) => e.clone(),
                _ => continue,
            };
            let mut outside_entries = Vec::new();
            let mut inside_entries = Vec::new();
            for (pred, val) in entries {
                if outside_set.contains(&pred) {
                    outside_entries.push((pred, val));
                } else {
                    inside_entries.push((pred, val));
                }
            }

            if outside_entries.len() == 1 {
                let (_, val) = outside_entries[0];
                inside_entries.push((preheader, val));
            } else if outside_entries.len() > 1 {
                let merged = func.push_phi(preheader, ty, outside_entries);
                inside_entries.push((preheader, merged));
            }

            func.blocks[header.index()].insts[phi_idx].op = SsaOp::Phi(inside_entries);
        }

        func.rebuild_cfg_edges();
        Some(preheader)
    }
}

// ============================================================================
// Section 3: Cytron et al. SSA Construction (`SsaBuilder`) & `SsaVerifier`
// ============================================================================

/// High-level expression referencing mutable variables (`VarId`) prior to SSA construction.
#[derive(Debug, Clone)]
pub enum VarExpr {
    ConstI32(i32),
    ConstI64(i64),
    ConstF64(f64),
    ConstBool(bool),
    Param(u32),
    Var(VarId),
    AddI32(VarId, VarId),
    SubI32(VarId, VarId),
    MulI32(VarId, VarId),
    DivI32(VarId, VarId),
    RemI32(VarId, VarId),
    AndI32(VarId, VarId),
    OrI32(VarId, VarId),
    XorI32(VarId, VarId),
    ShlI32(VarId, VarId),
    ShrI32(VarId, VarId),
    NegI32(VarId),
    AddF64(VarId, VarId),
    SubF64(VarId, VarId),
    MulF64(VarId, VarId),
    DivF64(VarId, VarId),
    EqI32(VarId, VarId),
    NeI32(VarId, VarId),
    LtI32(VarId, VarId),
    LeI32(VarId, VarId),
    GtI32(VarId, VarId),
    GeI32(VarId, VarId),
    NotBool(VarId),
    Select {
        cond: VarId,
        then_var: VarId,
        else_var: VarId,
    },
    ArrayLen {
        array: u32,
    },
    LoadElemI32 {
        array: u32,
        index: VarId,
    },
    LoadElemF64 {
        array: u32,
        index: VarId,
    },
}

/// Imperative statement inside a non-SSA basic block.
#[derive(Debug, Clone)]
pub enum VarStmt {
    /// Assigns `expr` to mutable variable `dst`.
    Assign { dst: VarId, expr: VarExpr },
    /// Bounds check on `array` with `index` and `length` variables.
    BoundsCheck {
        array: u32,
        index: VarId,
        length: VarId,
    },
    /// Stores `value` into `Int32Array` `array` at `index`.
    StoreElemI32 {
        array: u32,
        index: VarId,
        value: VarId,
    },
    /// Stores `value` into `Float64Array` `array` at `index`.
    StoreElemF64 {
        array: u32,
        index: VarId,
        value: VarId,
    },
}

/// Imperative terminator referencing mutable variables (`VarId`).
#[derive(Debug, Clone)]
pub enum VarTerminator {
    Jump(BlockId),
    Branch {
        cond: VarId,
        then_bb: BlockId,
        else_bb: BlockId,
    },
    Return(Option<VarId>),
    Trap(TrapReason),
}

/// Non-SSA basic block managed by `SsaBuilder`.
#[derive(Debug, Clone)]
struct VarBlock {
    id: BlockId,
    label: String,
    stmts: Vec<VarStmt>,
    terminator: VarTerminator,
}

/// Imperative-to-SSA compiler implementing Cytron et al. (1991) iterated dominance frontier
/// phi-node insertion and dominator-tree DFS variable renaming.
#[derive(Debug, Clone)]
pub struct SsaBuilder {
    name: String,
    param_types: Vec<SsaType>,
    return_type: SsaType,
    var_types: Vec<SsaType>,
    blocks: Vec<VarBlock>,
    current_block: BlockId,
}

impl SsaBuilder {
    /// Creates a new imperative builder with an entry block (`bb0`).
    pub fn new(name: impl Into<String>, param_types: Vec<SsaType>, return_type: SsaType) -> Self {
        let entry = VarBlock {
            id: BlockId(0),
            label: "entry".to_string(),
            stmts: Vec::new(),
            terminator: VarTerminator::Trap(TrapReason::ExplicitTrap),
        };
        Self {
            name: name.into(),
            param_types,
            return_type,
            var_types: Vec::new(),
            blocks: vec![entry],
            current_block: BlockId(0),
        }
    }

    /// Declares a new mutable local variable with static type `ty`.
    pub fn declare_var(&mut self, ty: SsaType) -> VarId {
        let id = VarId(self.var_types.len() as u32);
        self.var_types.push(ty);
        id
    }

    /// Creates a new basic block and returns its `BlockId`.
    pub fn create_block(&mut self, label: impl Into<String>) -> BlockId {
        let id = BlockId(self.blocks.len() as u32);
        self.blocks.push(VarBlock {
            id,
            label: label.into(),
            stmts: Vec::new(),
            terminator: VarTerminator::Trap(TrapReason::ExplicitTrap),
        });
        id
    }

    /// Returns the entry block ID.
    #[inline]
    pub fn entry_block(&self) -> BlockId {
        BlockId(0)
    }

    /// Switches insertion cursor to `bb`.
    #[inline]
    pub fn switch_to_block(&mut self, bb: BlockId) {
        self.current_block = bb;
    }

    /// Appends a variable assignment `dst = expr` to the current block.
    pub fn assign(&mut self, dst: VarId, expr: VarExpr) {
        self.blocks[self.current_block.index()]
            .stmts
            .push(VarStmt::Assign { dst, expr });
    }

    /// Appends a TypedArray bounds check to the current block.
    pub fn bounds_check(&mut self, array: u32, index: VarId, length: VarId) {
        self.blocks[self.current_block.index()]
            .stmts
            .push(VarStmt::BoundsCheck {
                array,
                index,
                length,
            });
    }

    /// Appends a TypedArray i32 store to the current block.
    pub fn store_i32(&mut self, array: u32, index: VarId, value: VarId) {
        self.blocks[self.current_block.index()]
            .stmts
            .push(VarStmt::StoreElemI32 {
                array,
                index,
                value,
            });
    }

    /// Appends a TypedArray f64 store to the current block.
    pub fn store_f64(&mut self, array: u32, index: VarId, value: VarId) {
        self.blocks[self.current_block.index()]
            .stmts
            .push(VarStmt::StoreElemF64 {
                array,
                index,
                value,
            });
    }

    /// Sets the terminator of the current block.
    pub fn terminate(&mut self, term: VarTerminator) {
        self.blocks[self.current_block.index()].terminator = term;
    }

    /// Constructs minimal pruned SSA form using Cytron et al.'s algorithm:
    /// 1. Build skeleton CFG and compute `DominatorTree` + `DominanceFrontiers`.
    /// 2. Compute `DF+(Defs(v))` for every variable `v` and place phi stubs.
    /// 3. Walk the dominator tree in DFS preorder, maintaining a definition stack per variable
    ///    to rename all uses and fill phi incoming edges on outgoing CFG edges.
    /// 4. Eliminate trivial phis and return the resulting `SsaFunction`.
    pub fn build_ssa(self) -> SsaFunction {
        let num_blocks = self.blocks.len();
        let num_vars = self.var_types.len();

        // Step 1: Build skeleton SsaFunction with CFG topology.
        let mut func = SsaFunction::new(self.name, self.param_types.clone(), self.return_type);
        func.blocks[0].label = self.blocks[0].label.clone();
        for blk in self.blocks.iter().skip(1) {
            func.add_block(blk.label.clone());
        }
        for blk in &self.blocks {
            func.blocks[blk.id.index()].terminator = match &blk.terminator {
                VarTerminator::Jump(t) => Terminator::Jump(*t),
                VarTerminator::Branch {
                    then_bb, else_bb, ..
                } => Terminator::Branch {
                    cond: SsaValue(0),
                    then_bb: *then_bb,
                    else_bb: *else_bb,
                },
                VarTerminator::Return(None) => Terminator::Return(None),
                VarTerminator::Return(Some(_)) => Terminator::Return(Some(SsaValue(0))),
                VarTerminator::Trap(r) => Terminator::Trap(*r),
            };
        }
        func.rebuild_cfg_edges();

        // Emit parameter instructions and default zero values in entry block for uninitialized vars.
        let mut param_vals = Vec::with_capacity(self.param_types.len());
        for (i, &ty) in self.param_types.iter().enumerate() {
            let v = func.push_inst(
                BlockId(0),
                ty,
                SsaOp::Param {
                    index: i as u32,
                    ty,
                },
            );
            param_vals.push(v);
        }

        let dom_tree = DominatorTree::compute(&func);
        let dom_frontiers = DominanceFrontiers::compute(&func, &dom_tree);

        // Step 2: Collect defining blocks for each variable and compute IDF phi sites.
        let mut var_defs: Vec<BTreeSet<BlockId>> = vec![BTreeSet::new(); num_vars];
        for blk in &self.blocks {
            if !dom_tree.is_reachable(blk.id) {
                continue;
            }
            for stmt in &blk.stmts {
                if let VarStmt::Assign { dst, .. } = stmt {
                    var_defs[dst.0 as usize].insert(blk.id);
                }
            }
        }

        // Map `(block_id, var_id)` -> phi `SsaValue`.
        let mut phi_map: HashMap<(BlockId, VarId), SsaValue> = HashMap::new();
        // Per block list of `(VarId, phi_val)` to push onto stacks during renaming.
        let mut block_phis: Vec<Vec<(VarId, SsaValue)>> = vec![Vec::new(); num_blocks];

        for (v_idx, defs) in var_defs.iter().enumerate() {
            let var_id = VarId(v_idx as u32);
            let ty = self.var_types[v_idx];
            let idf = dom_frontiers.iterated_dominance_frontier(defs.iter().copied());
            for phi_bb in idf {
                if !dom_tree.is_reachable(phi_bb) {
                    continue;
                }
                let phi_val = func.push_phi(phi_bb, ty, Vec::new());
                phi_map.insert((phi_bb, var_id), phi_val);
                block_phis[phi_bb.index()].push((var_id, phi_val));
            }
        }

        // Step 3: Dominator-tree DFS variable renaming.
        let mut stacks: Vec<Vec<SsaValue>> = vec![Vec::new(); num_vars];
        let mut default_zeros: Vec<Option<SsaValue>> = vec![None; num_vars];

        // Recursive helper via explicit state struct to avoid borrow conflicts.
        struct RenameCtx<'a> {
            func: &'a mut SsaFunction,
            var_blocks: &'a [VarBlock],
            var_types: &'a [SsaType],
            param_vals: &'a [SsaValue],
            dom_tree: &'a DominatorTree,
            block_phis: &'a [Vec<(VarId, SsaValue)>],
            stacks: &'a mut [Vec<SsaValue>],
            default_zeros: &'a mut [Option<SsaValue>],
        }

        impl<'a> RenameCtx<'a> {
            fn current_val(&mut self, var: VarId) -> SsaValue {
                let idx = var.0 as usize;
                if let Some(&v) = self.stacks[idx].last() {
                    return v;
                }
                if let Some(z) = self.default_zeros[idx] {
                    return z;
                }
                let ty = self.var_types[idx];
                let op = match ty {
                    SsaType::I32 => SsaOp::ConstI32(0),
                    SsaType::I64 => SsaOp::ConstI64(0),
                    SsaType::F64 => SsaOp::ConstF64(0.0f64.to_bits()),
                    SsaType::Bool => SsaOp::ConstBool(false),
                    SsaType::Void => SsaOp::ConstI32(0),
                };
                // Insert default zero at the top of the entry block (after params/phis).
                let id = self.func.fresh_inst_id();
                let v = self.func.fresh_value();
                let insert_pos = self.func.blocks[0]
                    .insts
                    .iter()
                    .take_while(|i| i.op.is_phi() || i.op.is_param())
                    .count();
                self.func.blocks[0]
                    .insts
                    .insert(insert_pos, SsaInst::with_result(id, v, ty, op));
                self.default_zeros[idx] = Some(v);
                v
            }

            fn rename_block(&mut self, bb: BlockId) {
                let mut pushed: Vec<VarId> = Vec::new();

                // Push phi definitions for this block.
                for &(var, phi_val) in &self.block_phis[bb.index()] {
                    self.stacks[var.0 as usize].push(phi_val);
                    pushed.push(var);
                }

                // Translate imperative statements into SSA instructions.
                let stmts = self.var_blocks[bb.index()].stmts.clone();
                for stmt in stmts {
                    match stmt {
                        VarStmt::Assign { dst, expr } => {
                            let ty = self.var_types[dst.0 as usize];
                            let ssa_val = match expr {
                                VarExpr::ConstI32(c) => {
                                    self.func.push_inst(bb, SsaType::I32, SsaOp::ConstI32(c))
                                }
                                VarExpr::ConstI64(c) => {
                                    self.func.push_inst(bb, SsaType::I64, SsaOp::ConstI64(c))
                                }
                                VarExpr::ConstF64(c) => self.func.push_inst(
                                    bb,
                                    SsaType::F64,
                                    SsaOp::ConstF64(c.to_bits()),
                                ),
                                VarExpr::ConstBool(c) => {
                                    self.func.push_inst(bb, SsaType::Bool, SsaOp::ConstBool(c))
                                }
                                VarExpr::Param(idx) => {
                                    let pv = self.param_vals[idx as usize];
                                    self.func.push_inst(bb, ty, SsaOp::Copy(pv))
                                }
                                VarExpr::Var(src) => {
                                    let sv = self.current_val(src);
                                    self.func.push_inst(bb, ty, SsaOp::Copy(sv))
                                }
                                VarExpr::AddI32(a, b) => {
                                    let (va, vb) = (self.current_val(a), self.current_val(b));
                                    self.func.push_inst(bb, SsaType::I32, SsaOp::AddI32(va, vb))
                                }
                                VarExpr::SubI32(a, b) => {
                                    let (va, vb) = (self.current_val(a), self.current_val(b));
                                    self.func.push_inst(bb, SsaType::I32, SsaOp::SubI32(va, vb))
                                }
                                VarExpr::MulI32(a, b) => {
                                    let (va, vb) = (self.current_val(a), self.current_val(b));
                                    self.func.push_inst(bb, SsaType::I32, SsaOp::MulI32(va, vb))
                                }
                                VarExpr::DivI32(a, b) => {
                                    let (va, vb) = (self.current_val(a), self.current_val(b));
                                    self.func.push_inst(bb, SsaType::I32, SsaOp::DivI32(va, vb))
                                }
                                VarExpr::RemI32(a, b) => {
                                    let (va, vb) = (self.current_val(a), self.current_val(b));
                                    self.func.push_inst(bb, SsaType::I32, SsaOp::RemI32(va, vb))
                                }
                                VarExpr::AndI32(a, b) => {
                                    let (va, vb) = (self.current_val(a), self.current_val(b));
                                    self.func.push_inst(bb, SsaType::I32, SsaOp::AndI32(va, vb))
                                }
                                VarExpr::OrI32(a, b) => {
                                    let (va, vb) = (self.current_val(a), self.current_val(b));
                                    self.func.push_inst(bb, SsaType::I32, SsaOp::OrI32(va, vb))
                                }
                                VarExpr::XorI32(a, b) => {
                                    let (va, vb) = (self.current_val(a), self.current_val(b));
                                    self.func.push_inst(bb, SsaType::I32, SsaOp::XorI32(va, vb))
                                }
                                VarExpr::ShlI32(a, b) => {
                                    let (va, vb) = (self.current_val(a), self.current_val(b));
                                    self.func.push_inst(bb, SsaType::I32, SsaOp::ShlI32(va, vb))
                                }
                                VarExpr::ShrI32(a, b) => {
                                    let (va, vb) = (self.current_val(a), self.current_val(b));
                                    self.func.push_inst(bb, SsaType::I32, SsaOp::ShrI32(va, vb))
                                }
                                VarExpr::NegI32(a) => {
                                    let va = self.current_val(a);
                                    self.func.push_inst(bb, SsaType::I32, SsaOp::NegI32(va))
                                }
                                VarExpr::AddF64(a, b) => {
                                    let (va, vb) = (self.current_val(a), self.current_val(b));
                                    self.func.push_inst(bb, SsaType::F64, SsaOp::AddF64(va, vb))
                                }
                                VarExpr::SubF64(a, b) => {
                                    let (va, vb) = (self.current_val(a), self.current_val(b));
                                    self.func.push_inst(bb, SsaType::F64, SsaOp::SubF64(va, vb))
                                }
                                VarExpr::MulF64(a, b) => {
                                    let (va, vb) = (self.current_val(a), self.current_val(b));
                                    self.func.push_inst(bb, SsaType::F64, SsaOp::MulF64(va, vb))
                                }
                                VarExpr::DivF64(a, b) => {
                                    let (va, vb) = (self.current_val(a), self.current_val(b));
                                    self.func.push_inst(bb, SsaType::F64, SsaOp::DivF64(va, vb))
                                }
                                VarExpr::EqI32(a, b) => {
                                    let (va, vb) = (self.current_val(a), self.current_val(b));
                                    self.func.push_inst(bb, SsaType::Bool, SsaOp::EqI32(va, vb))
                                }
                                VarExpr::NeI32(a, b) => {
                                    let (va, vb) = (self.current_val(a), self.current_val(b));
                                    self.func.push_inst(bb, SsaType::Bool, SsaOp::NeI32(va, vb))
                                }
                                VarExpr::LtI32(a, b) => {
                                    let (va, vb) = (self.current_val(a), self.current_val(b));
                                    self.func.push_inst(bb, SsaType::Bool, SsaOp::LtI32(va, vb))
                                }
                                VarExpr::LeI32(a, b) => {
                                    let (va, vb) = (self.current_val(a), self.current_val(b));
                                    self.func.push_inst(bb, SsaType::Bool, SsaOp::LeI32(va, vb))
                                }
                                VarExpr::GtI32(a, b) => {
                                    let (va, vb) = (self.current_val(a), self.current_val(b));
                                    self.func.push_inst(bb, SsaType::Bool, SsaOp::GtI32(va, vb))
                                }
                                VarExpr::GeI32(a, b) => {
                                    let (va, vb) = (self.current_val(a), self.current_val(b));
                                    self.func.push_inst(bb, SsaType::Bool, SsaOp::GeI32(va, vb))
                                }
                                VarExpr::NotBool(a) => {
                                    let va = self.current_val(a);
                                    self.func.push_inst(bb, SsaType::Bool, SsaOp::NotBool(va))
                                }
                                VarExpr::Select {
                                    cond,
                                    then_var,
                                    else_var,
                                } => {
                                    let vc = self.current_val(cond);
                                    let vt = self.current_val(then_var);
                                    let ve = self.current_val(else_var);
                                    self.func.push_inst(
                                        bb,
                                        ty,
                                        SsaOp::Select {
                                            cond: vc,
                                            then_val: vt,
                                            else_val: ve,
                                        },
                                    )
                                }
                                VarExpr::ArrayLen { array } => {
                                    self.func.push_inst(bb, SsaType::I32, SsaOp::ArrayLen { array })
                                }
                                VarExpr::LoadElemI32 { array, index } => {
                                    let vi = self.current_val(index);
                                    self.func.push_inst(
                                        bb,
                                        SsaType::I32,
                                        SsaOp::LoadElemI32 { array, index: vi },
                                    )
                                }
                                VarExpr::LoadElemF64 { array, index } => {
                                    let vi = self.current_val(index);
                                    self.func.push_inst(
                                        bb,
                                        SsaType::F64,
                                        SsaOp::LoadElemF64 { array, index: vi },
                                    )
                                }
                            };
                            self.stacks[dst.0 as usize].push(ssa_val);
                            pushed.push(dst);
                        }
                        VarStmt::BoundsCheck {
                            array,
                            index,
                            length,
                        } => {
                            let vi = self.current_val(index);
                            let vl = self.current_val(length);
                            self.func.push_void(
                                bb,
                                SsaOp::BoundsCheck {
                                    array,
                                    index: vi,
                                    length: vl,
                                },
                            );
                        }
                        VarStmt::StoreElemI32 {
                            array,
                            index,
                            value,
                        } => {
                            let vi = self.current_val(index);
                            let vv = self.current_val(value);
                            self.func.push_void(
                                bb,
                                SsaOp::StoreElemI32 {
                                    array,
                                    index: vi,
                                    value: vv,
                                },
                            );
                        }
                        VarStmt::StoreElemF64 {
                            array,
                            index,
                            value,
                        } => {
                            let vi = self.current_val(index);
                            let vv = self.current_val(value);
                            self.func.push_void(
                                bb,
                                SsaOp::StoreElemF64 {
                                    array,
                                    index: vi,
                                    value: vv,
                                },
                            );
                        }
                    }
                }

                // Rewrite terminator operands with current variable bindings.
                let term = match &self.var_blocks[bb.index()].terminator {
                    VarTerminator::Jump(t) => Terminator::Jump(*t),
                    VarTerminator::Branch {
                        cond,
                        then_bb,
                        else_bb,
                    } => Terminator::Branch {
                        cond: self.current_val(*cond),
                        then_bb: *then_bb,
                        else_bb: *else_bb,
                    },
                    VarTerminator::Return(None) => Terminator::Return(None),
                    VarTerminator::Return(Some(v)) => Terminator::Return(Some(self.current_val(*v))),
                    VarTerminator::Trap(r) => Terminator::Trap(*r),
                };
                self.func.blocks[bb.index()].terminator = term;

                // Populate phi incoming entries in all CFG successors.
                let succs = self.func.blocks[bb.index()].succs.clone();
                for succ in succs {
                    let phis_in_succ = self.block_phis[succ.index()].clone();
                    for (var, phi_val) in phis_in_succ {
                        let incoming = self.current_val(var);
                        for inst in &mut self.func.blocks[succ.index()].insts {
                            if inst.result == Some(phi_val)
                                && let SsaOp::Phi(entries) = &mut inst.op
                                && !entries.iter().any(|&(p, _)| p == bb)
                            {
                                entries.push((bb, incoming));
                            }
                        }
                    }
                }

                // Recurse into dominator-tree children.
                let dom_children = self.dom_tree.dom_children(bb).to_vec();
                for child in dom_children {
                    self.rename_block(child);
                }

                // Pop definitions made in this block.
                for var in pushed.into_iter().rev() {
                    self.stacks[var.0 as usize].pop();
                }
            }
        }

        let mut ctx = RenameCtx {
            func: &mut func,
            var_blocks: &self.blocks,
            var_types: &self.var_types,
            param_vals: &param_vals,
            dom_tree: &dom_tree,
            block_phis: &block_phis,
            stacks: &mut stacks,
            default_zeros: &mut default_zeros,
        };
        if dom_tree.is_reachable(BlockId(0)) {
            ctx.rename_block(BlockId(0));
        }

        // Remove unreachable blocks' empty phis & run copy/trivial-phi cleanup.
        let _ = phi_map;
        func.rebuild_cfg_edges();
        CopyPropPass::run(&mut func);
        func
    }
}

/// Detailed verification error reported by `SsaVerifier`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SsaVerifyError {
    /// Entry block ID is out of bounds.
    InvalidEntryBlock(BlockId),
    /// A block's terminator targets a non-existent block.
    InvalidSuccessor { from: BlockId, to: BlockId },
    /// Predecessor/successor adjacency lists are out of sync with terminators.
    CfgEdgeMismatch { block: BlockId, detail: String },
    /// A phi instruction appeared after a non-phi instruction.
    PhiNotAtBlockStart { block: BlockId, inst: InstId },
    /// A phi instruction's incoming predecessors do not match the block's reachable predecessors.
    PhiPredecessorMismatch {
        block: BlockId,
        inst: InstId,
        detail: String,
    },
    /// An `SsaValue` was defined more than once.
    DuplicateDefinition { value: SsaValue, block: BlockId },
    /// A value-producing op had `result: None` or a void op had `result: Some(_)`.
    ResultVoidMismatch { block: BlockId, inst: InstId },
    /// An operand references an undefined `SsaValue`.
    UndefinedValue { block: BlockId, value: SsaValue },
    /// A definition does not strictly dominate its use.
    DominanceViolation {
        use_block: BlockId,
        def_block: BlockId,
        value: SsaValue,
    },
    /// Static type mismatch on an instruction or terminator.
    TypeMismatch { block: BlockId, detail: String },
}

impl fmt::Display for SsaVerifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SsaVerifyError::InvalidEntryBlock(b) => write!(f, "invalid entry block {b}"),
            SsaVerifyError::InvalidSuccessor { from, to } => {
                write!(f, "block {from} targets invalid successor {to}")
            }
            SsaVerifyError::CfgEdgeMismatch { block, detail } => {
                write!(f, "CFG edge mismatch at {block}: {detail}")
            }
            SsaVerifyError::PhiNotAtBlockStart { block, inst } => {
                write!(f, "phi {inst} not at start of {block}")
            }
            SsaVerifyError::PhiPredecessorMismatch {
                block,
                inst,
                detail,
            } => write!(f, "phi {inst} in {block} predecessor mismatch: {detail}"),
            SsaVerifyError::DuplicateDefinition { value, block } => {
                write!(f, "duplicate definition of {value} in {block}")
            }
            SsaVerifyError::ResultVoidMismatch { block, inst } => {
                write!(f, "result/void mismatch at {block} {inst}")
            }
            SsaVerifyError::UndefinedValue { block, value } => {
                write!(f, "use of undefined value {value} in {block}")
            }
            SsaVerifyError::DominanceViolation {
                use_block,
                def_block,
                value,
            } => write!(
                f,
                "dominance violation: {value} defined in {def_block} does not dominate use in {use_block}"
            ),
            SsaVerifyError::TypeMismatch { block, detail } => {
                write!(f, "type mismatch in {block}: {detail}")
            }
        }
    }
}

/// Complete structural, dominance, and type-safety verifier for `SsaFunction`.
pub struct SsaVerifier;

impl SsaVerifier {
    /// Verifies `func`, returning `Ok(())` if valid or `Err(errors)` listing all violations.
    pub fn verify(func: &SsaFunction) -> Result<(), Vec<SsaVerifyError>> {
        let mut errors = Vec::new();
        let n = func.blocks.len();

        if func.entry.index() >= n {
            errors.push(SsaVerifyError::InvalidEntryBlock(func.entry));
            return Err(errors);
        }

        // 1. Verify terminator targets & CFG edge symmetry.
        let mut expected_preds: Vec<HashSet<BlockId>> = vec![HashSet::new(); n];
        for blk in &func.blocks {
            let term_succs = blk.terminator.successors();
            for &s in &term_succs {
                if s.index() >= n {
                    errors.push(SsaVerifyError::InvalidSuccessor {
                        from: blk.id,
                        to: s,
                    });
                } else {
                    expected_preds[s.index()].insert(blk.id);
                }
            }
            let succ_set: HashSet<BlockId> = blk.succs.iter().copied().collect();
            let term_set: HashSet<BlockId> = term_succs.iter().copied().collect();
            if succ_set != term_set {
                errors.push(SsaVerifyError::CfgEdgeMismatch {
                    block: blk.id,
                    detail: format!("succs {:?} != terminator succs {:?}", blk.succs, term_succs),
                });
            }
        }
        for (i, blk) in func.blocks.iter().enumerate() {
            let pred_set: HashSet<BlockId> = blk.preds.iter().copied().collect();
            if pred_set != expected_preds[i] {
                errors.push(SsaVerifyError::CfgEdgeMismatch {
                    block: blk.id,
                    detail: format!(
                        "preds {:?} != expected {:?}",
                        blk.preds, expected_preds[i]
                    ),
                });
            }
        }

        if !errors.is_empty() {
            return Err(errors);
        }

        let dom_tree = DominatorTree::compute(func);

        // 2. Single-definition, phi placement, and def-location recording.
        // `def_loc[val] = (block_id, inst_index, ty)`.
        let mut def_loc: HashMap<SsaValue, (BlockId, usize, SsaType)> = HashMap::new();
        for &bb in &dom_tree.rpo {
            let blk = &func.blocks[bb.index()];
            let mut seen_non_phi = false;
            for (idx, inst) in blk.insts.iter().enumerate() {
                if inst.op.is_phi() {
                    if seen_non_phi {
                        errors.push(SsaVerifyError::PhiNotAtBlockStart {
                            block: bb,
                            inst: inst.id,
                        });
                    }
                } else {
                    seen_non_phi = true;
                }

                let expects_val = inst.ty.is_value_type();
                if expects_val != inst.result.is_some() {
                    errors.push(SsaVerifyError::ResultVoidMismatch {
                        block: bb,
                        inst: inst.id,
                    });
                }

                if let Some(val) = inst.result
                    && def_loc.insert(val, (bb, idx, inst.ty)).is_some()
                {
                    errors.push(SsaVerifyError::DuplicateDefinition {
                        value: val,
                        block: bb,
                    });
                }
            }
        }

        // 3. Strict dominance & type checking on every reachable block.
        for &bb in &dom_tree.rpo {
            let blk = &func.blocks[bb.index()];
            let reachable_preds: HashSet<BlockId> = blk
                .preds
                .iter()
                .copied()
                .filter(|&p| dom_tree.is_reachable(p))
                .collect();

            for (idx, inst) in blk.insts.iter().enumerate() {
                if let SsaOp::Phi(entries) = &inst.op {
                    let mut seen_preds = HashSet::new();
                    for &(pred, val) in entries {
                        if !seen_preds.insert(pred) {
                            errors.push(SsaVerifyError::PhiPredecessorMismatch {
                                block: bb,
                                inst: inst.id,
                                detail: format!("duplicate phi entry for pred {pred}"),
                            });
                        }
                        if !dom_tree.is_reachable(pred) {
                            continue;
                        }
                        match def_loc.get(&val) {
                            None => errors.push(SsaVerifyError::UndefinedValue {
                                block: bb,
                                value: val,
                            }),
                            Some(&(def_bb, _, def_ty)) => {
                                if !dom_tree.dominates(def_bb, pred) {
                                    errors.push(SsaVerifyError::DominanceViolation {
                                        use_block: pred,
                                        def_block: def_bb,
                                        value: val,
                                    });
                                }
                                if def_ty != inst.ty {
                                    errors.push(SsaVerifyError::TypeMismatch {
                                        block: bb,
                                        detail: format!(
                                            "phi {} expects {}, got {} from {val}",
                                            inst.id, inst.ty, def_ty
                                        ),
                                    });
                                }
                            }
                        }
                    }
                    let seen_reachable: HashSet<BlockId> = seen_preds
                        .into_iter()
                        .filter(|p| dom_tree.is_reachable(*p))
                        .collect();
                    if seen_reachable != reachable_preds {
                        errors.push(SsaVerifyError::PhiPredecessorMismatch {
                            block: bb,
                            inst: inst.id,
                            detail: format!(
                                "phi preds {:?} != reachable preds {:?}",
                                seen_reachable, reachable_preds
                            ),
                        });
                    }
                    continue;
                }

                // Non-phi instruction: check dominance of every operand.
                inst.op.visit_operands(|op_val| match def_loc.get(&op_val) {
                    None => errors.push(SsaVerifyError::UndefinedValue {
                        block: bb,
                        value: op_val,
                    }),
                    Some(&(def_bb, def_idx, _)) => {
                        let dominates = if def_bb == bb {
                            def_idx < idx
                        } else {
                            dom_tree.strictly_dominates(def_bb, bb)
                        };
                        if !dominates {
                            errors.push(SsaVerifyError::DominanceViolation {
                                use_block: bb,
                                def_block: def_bb,
                                value: op_val,
                            });
                        }
                    }
                });

                // Check result type against fixed_result_type and operand types.
                Self::verify_inst_types(bb, inst, &def_loc, func, &mut errors);
            }

            // Check terminator operand dominance and types.
            blk.terminator.visit_operands(|op_val| match def_loc.get(&op_val) {
                None => errors.push(SsaVerifyError::UndefinedValue {
                    block: bb,
                    value: op_val,
                }),
                Some(&(def_bb, _, _)) => {
                    if !dom_tree.dominates(def_bb, bb) {
                        errors.push(SsaVerifyError::DominanceViolation {
                            use_block: bb,
                            def_block: def_bb,
                            value: op_val,
                        });
                    }
                }
            });

            match &blk.terminator {
                Terminator::Branch { cond, .. } => {
                    if let Some(&(_, _, ty)) = def_loc.get(cond)
                        && ty != SsaType::Bool
                    {
                        errors.push(SsaVerifyError::TypeMismatch {
                            block: bb,
                            detail: format!("branch cond {cond} has type {ty}, expected bool"),
                        });
                    }
                }
                Terminator::Switch { value, .. } => {
                    if let Some(&(_, _, ty)) = def_loc.get(value)
                        && ty != SsaType::I32
                    {
                        errors.push(SsaVerifyError::TypeMismatch {
                            block: bb,
                            detail: format!("switch value {value} has type {ty}, expected i32"),
                        });
                    }
                }
                Terminator::Return(Some(v)) => {
                    if let Some(&(_, _, ty)) = def_loc.get(v)
                        && ty != func.return_type
                    {
                        errors.push(SsaVerifyError::TypeMismatch {
                            block: bb,
                            detail: format!(
                                "return value {v} has type {ty}, expected {}",
                                func.return_type
                            ),
                        });
                    }
                }
                Terminator::Return(None) => {
                    if func.return_type != SsaType::Void {
                        errors.push(SsaVerifyError::TypeMismatch {
                            block: bb,
                            detail: format!(
                                "void return in function returning {}",
                                func.return_type
                            ),
                        });
                    }
                }
                Terminator::Jump(_) | Terminator::Trap(_) => {}
            }
        }

        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }

    fn verify_inst_types(
        bb: BlockId,
        inst: &SsaInst,
        def_loc: &HashMap<SsaValue, (BlockId, usize, SsaType)>,
        func: &SsaFunction,
        errors: &mut Vec<SsaVerifyError>,
    ) {
        if let Some(expected_res) = inst.op.fixed_result_type()
            && inst.ty != expected_res
        {
            errors.push(SsaVerifyError::TypeMismatch {
                block: bb,
                detail: format!(
                    "inst {} has result type {}, expected {}",
                    inst.id, inst.ty, expected_res
                ),
            });
        }

        let check = |val: SsaValue, expected: SsaType, errs: &mut Vec<SsaVerifyError>| {
            if let Some(&(_, _, actual)) = def_loc.get(&val)
                && actual != expected
            {
                errs.push(SsaVerifyError::TypeMismatch {
                    block: bb,
                    detail: format!(
                        "inst {} operand {val} has type {actual}, expected {expected}",
                        inst.id
                    ),
                });
            }
        };

        match &inst.op {
            SsaOp::Param { index, ty } => {
                if let Some(&param_ty) = func.param_types.get(*index as usize) {
                    if param_ty != *ty {
                        errors.push(SsaVerifyError::TypeMismatch {
                            block: bb,
                            detail: format!(
                                "param {index} has type {ty}, function signature has {param_ty}"
                            ),
                        });
                    }
                } else {
                    errors.push(SsaVerifyError::TypeMismatch {
                        block: bb,
                        detail: format!("param index {index} out of bounds"),
                    });
                }
            }
            SsaOp::Copy(a) => check(*a, inst.ty, errors),
            SsaOp::AddI32(a, b)
            | SsaOp::SubI32(a, b)
            | SsaOp::MulI32(a, b)
            | SsaOp::DivI32(a, b)
            | SsaOp::RemI32(a, b)
            | SsaOp::AndI32(a, b)
            | SsaOp::OrI32(a, b)
            | SsaOp::XorI32(a, b)
            | SsaOp::ShlI32(a, b)
            | SsaOp::ShrI32(a, b)
            | SsaOp::UshrI32(a, b)
            | SsaOp::EqI32(a, b)
            | SsaOp::NeI32(a, b)
            | SsaOp::LtI32(a, b)
            | SsaOp::LeI32(a, b)
            | SsaOp::GtI32(a, b)
            | SsaOp::GeI32(a, b)
            | SsaOp::UltI32(a, b)
            | SsaOp::UleI32(a, b) => {
                check(*a, SsaType::I32, errors);
                check(*b, SsaType::I32, errors);
            }
            SsaOp::NegI32(a) | SsaOp::NotI32(a) | SsaOp::I32ToI64(a) | SsaOp::I32ToF64(a) => {
                check(*a, SsaType::I32, errors);
            }
            SsaOp::AddI64(a, b)
            | SsaOp::SubI64(a, b)
            | SsaOp::MulI64(a, b)
            | SsaOp::DivI64(a, b)
            | SsaOp::RemI64(a, b)
            | SsaOp::AndI64(a, b)
            | SsaOp::OrI64(a, b)
            | SsaOp::XorI64(a, b)
            | SsaOp::ShlI64(a, b)
            | SsaOp::ShrI64(a, b)
            | SsaOp::EqI64(a, b)
            | SsaOp::NeI64(a, b)
            | SsaOp::LtI64(a, b)
            | SsaOp::LeI64(a, b) => {
                check(*a, SsaType::I64, errors);
                check(*b, SsaType::I64, errors);
            }
            SsaOp::NegI64(a) | SsaOp::I64ToI32(a) | SsaOp::I64ToF64(a) => {
                check(*a, SsaType::I64, errors);
            }
            SsaOp::AddF64(a, b)
            | SsaOp::SubF64(a, b)
            | SsaOp::MulF64(a, b)
            | SsaOp::DivF64(a, b)
            | SsaOp::EqF64(a, b)
            | SsaOp::NeF64(a, b)
            | SsaOp::LtF64(a, b)
            | SsaOp::LeF64(a, b)
            | SsaOp::GtF64(a, b)
            | SsaOp::GeF64(a, b) => {
                check(*a, SsaType::F64, errors);
                check(*b, SsaType::F64, errors);
            }
            SsaOp::NegF64(a) | SsaOp::AbsF64(a) | SsaOp::SqrtF64(a) | SsaOp::F64ToI32(a) => {
                check(*a, SsaType::F64, errors);
            }
            SsaOp::NotBool(a) | SsaOp::BoolToI32(a) => check(*a, SsaType::Bool, errors),
            SsaOp::AndBool(a, b) | SsaOp::OrBool(a, b) => {
                check(*a, SsaType::Bool, errors);
                check(*b, SsaType::Bool, errors);
            }
            SsaOp::Select {
                cond,
                then_val,
                else_val,
            } => {
                check(*cond, SsaType::Bool, errors);
                check(*then_val, inst.ty, errors);
                check(*else_val, inst.ty, errors);
            }
            SsaOp::BoundsCheck { index, length, .. } => {
                check(*index, SsaType::I32, errors);
                check(*length, SsaType::I32, errors);
            }
            SsaOp::LoadElemI32 { index, .. } | SsaOp::LoadElemF64 { index, .. } => {
                check(*index, SsaType::I32, errors);
            }
            SsaOp::StoreElemI32 { index, value, .. } => {
                check(*index, SsaType::I32, errors);
                check(*value, SsaType::I32, errors);
            }
            SsaOp::StoreElemF64 { index, value, .. } => {
                check(*index, SsaType::I32, errors);
                check(*value, SsaType::F64, errors);
            }
            SsaOp::ConstI32(_)
            | SsaOp::ConstI64(_)
            | SsaOp::ConstF64(_)
            | SsaOp::ConstBool(_)
            | SsaOp::ArrayLen { .. }
            | SsaOp::Call { .. }
            | SsaOp::Phi(_) => {}
        }
    }
}

// ============================================================================
// Section 4: SSA Optimization Pipeline (GVN, LICM, DCE, BCE, StrengthReduce)
// ============================================================================

/// Def-use and use-def index over an `SsaFunction`.
#[derive(Debug, Clone)]
pub struct UseDefChains {
    /// Maps each defined `SsaValue` to `(BlockId, instruction index within block)`.
    pub def_map: HashMap<SsaValue, (BlockId, usize)>,
    /// Number of uses of each `SsaValue` across instructions and terminators.
    pub use_counts: HashMap<SsaValue, usize>,
}

impl UseDefChains {
    /// Builds def-use / use-def tables for `func`.
    pub fn build(func: &SsaFunction) -> Self {
        let mut def_map = HashMap::with_capacity(func.next_value_id as usize);
        let mut use_counts = HashMap::with_capacity(func.next_value_id as usize);

        for blk in &func.blocks {
            for (idx, inst) in blk.insts.iter().enumerate() {
                if let Some(res) = inst.result {
                    def_map.insert(res, (blk.id, idx));
                }
                inst.op.visit_operands(|v| {
                    *use_counts.entry(v).or_insert(0) += 1;
                });
            }
            blk.terminator.visit_operands(|v| {
                *use_counts.entry(v).or_insert(0) += 1;
            });
        }

        Self {
            def_map,
            use_counts,
        }
    }

    /// Returns the defining `(BlockId, inst_idx)` for `val`, if present.
    #[inline]
    pub fn def_of(&self, val: SsaValue) -> Option<(BlockId, usize)> {
        self.def_map.get(&val).copied()
    }

    /// Returns a reference to the defining `SsaInst` for `val`.
    #[inline]
    pub fn def_inst<'a>(&self, func: &'a SsaFunction, val: SsaValue) -> Option<&'a SsaInst> {
        let (bb, idx) = self.def_of(val)?;
        func.blocks.get(bb.index())?.insts.get(idx)
    }

    /// Returns the number of uses of `val`.
    #[inline]
    pub fn uses(&self, val: SsaValue) -> usize {
        self.use_counts.get(&val).copied().unwrap_or(0)
    }
}

/// Cumulative statistics emitted by an optimization pipeline run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PassStats {
    pub cfg_simplified: usize,
    pub copies_propagated: usize,
    pub trivial_phis_removed: usize,
    pub constants_folded: usize,
    pub gvn_eliminated: usize,
    pub licm_hoisted: usize,
    pub preheaders_inserted: usize,
    pub bce_eliminated: usize,
    pub strength_reduced: usize,
    pub dce_removed: usize,
    pub rounds_run: usize,
}

impl PassStats {
    /// Returns total transformations performed across all passes.
    pub fn total_changes(&self) -> usize {
        self.cfg_simplified
            + self.copies_propagated
            + self.trivial_phis_removed
            + self.constants_folded
            + self.gvn_eliminated
            + self.licm_hoisted
            + self.bce_eliminated
            + self.strength_reduced
            + self.dce_removed
    }
}

/// Configuration flags for `SsaOptimizer`.
#[derive(Debug, Clone)]
pub struct OptPipelineConfig {
    pub enable_cfg_simplify: bool,
    pub enable_copy_prop: bool,
    pub enable_const_fold: bool,
    pub enable_gvn: bool,
    pub enable_licm: bool,
    pub enable_bce: bool,
    pub enable_strength_reduce: bool,
    pub enable_dce: bool,
    pub max_rounds: usize,
    /// When true, runs `SsaVerifier::verify` after each round and returns an error on failure.
    pub verify_each_round: bool,
}

impl Default for OptPipelineConfig {
    fn default() -> Self {
        Self {
            enable_cfg_simplify: true,
            enable_copy_prop: true,
            enable_const_fold: true,
            enable_gvn: true,
            enable_licm: true,
            enable_bce: true,
            enable_strength_reduce: true,
            enable_dce: true,
            max_rounds: 6,
            verify_each_round: true,
        }
    }
}

/// Pass 1: CFG simplification (constant branch/switch folding & dead phi predecessor pruning).
pub struct CfgSimplifyPass;

impl CfgSimplifyPass {
    /// Runs CFG simplification on `func`, returning the number of simplifications made.
    pub fn run(func: &mut SsaFunction) -> usize {
        let mut changes = 0;
        let chains = UseDefChains::build(func);

        // Fold constant branches and switches.
        for blk_idx in 0..func.blocks.len() {
            let new_term = match &func.blocks[blk_idx].terminator {
                Terminator::Branch {
                    cond,
                    then_bb,
                    else_bb,
                } => {
                    if then_bb == else_bb {
                        Some(Terminator::Jump(*then_bb))
                    } else if let Some(def) = chains.def_inst(func, *cond) {
                        if let SsaOp::ConstBool(b) = def.op {
                            Some(Terminator::Jump(if b { *then_bb } else { *else_bb }))
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                }
                Terminator::Switch {
                    value,
                    cases,
                    default_bb,
                } => {
                    if let Some(def) = chains.def_inst(func, *value) {
                        if let SsaOp::ConstI32(c) = def.op {
                            let target = cases
                                .iter()
                                .find(|&&(k, _)| k == c)
                                .map(|&(_, bb)| bb)
                                .unwrap_or(*default_bb);
                            Some(Terminator::Jump(target))
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                }
                _ => None,
            };
            if let Some(term) = new_term {
                func.blocks[blk_idx].terminator = term;
                changes += 1;
            }
        }

        func.rebuild_cfg_edges();

        // Prune unreachable predecessors from phi nodes.
        let dom_tree = DominatorTree::compute(func);
        for blk in &mut func.blocks {
            if !dom_tree.is_reachable(blk.id) {
                if !blk.insts.is_empty() {
                    blk.insts.clear();
                    changes += 1;
                }
                continue;
            }
            let live_preds: HashSet<BlockId> = blk
                .preds
                .iter()
                .copied()
                .filter(|&p| dom_tree.is_reachable(p))
                .collect();
            for inst in &mut blk.insts {
                if let SsaOp::Phi(entries) = &mut inst.op {
                    let before = entries.len();
                    entries.retain(|(p, _)| live_preds.contains(p));
                    if entries.len() != before {
                        changes += 1;
                    }
                }
            }
        }

        changes
    }
}

/// Pass 2: Copy propagation and trivial phi elimination.
pub struct CopyPropPass;

impl CopyPropPass {
    /// Eliminates `Copy(x)` and trivial phis (`phi(v, v, self) -> v`), returning
    /// `(copies_propagated, trivial_phis_removed)`.
    pub fn run(func: &mut SsaFunction) -> (usize, usize) {
        let mut copies = 0usize;
        let mut trivial_phis = 0usize;

        loop {
            let mut replacements: HashMap<SsaValue, SsaValue> = HashMap::new();
            let mut copy_vals: HashSet<SsaValue> = HashSet::new();
            let mut phi_vals: HashSet<SsaValue> = HashSet::new();

            for blk in &func.blocks {
                for inst in &blk.insts {
                    let Some(res) = inst.result else {
                        continue;
                    };
                    match &inst.op {
                        SsaOp::Copy(src) if *src != res => {
                            replacements.insert(res, *src);
                            copy_vals.insert(res);
                        }
                        SsaOp::Phi(entries) => {
                            if let Some(unique) = Self::trivial_phi_target(res, entries) {
                                replacements.insert(res, unique);
                                phi_vals.insert(res);
                            }
                        }
                        _ => {}
                    }
                }
            }

            if replacements.is_empty() {
                break;
            }

            // Chase transitive replacement chains with cycle protection.
            let resolve = |mut v: SsaValue| -> SsaValue {
                let mut steps = 0;
                while let Some(&next) = replacements.get(&v) {
                    if next == v || steps > replacements.len() {
                        break;
                    }
                    v = next;
                    steps += 1;
                }
                v
            };

            for blk in &mut func.blocks {
                for inst in &mut blk.insts {
                    inst.op.rewrite_operands(&resolve);
                }
                blk.terminator.rewrite_operands(&resolve);
                blk.insts.retain(|inst| {
                    if let Some(res) = inst.result
                        && replacements.contains_key(&res)
                    {
                        if copy_vals.contains(&res) {
                            copies += 1;
                        } else if phi_vals.contains(&res) {
                            trivial_phis += 1;
                        }
                        return false;
                    }
                    true
                });
            }
        }

        (copies, trivial_phis)
    }

    fn trivial_phi_target(phi_res: SsaValue, entries: &[(BlockId, SsaValue)]) -> Option<SsaValue> {
        let mut unique: Option<SsaValue> = None;
        for &(_, val) in entries {
            if val == phi_res {
                continue;
            }
            match unique {
                None => unique = Some(val),
                Some(u) if u == val => {}
                Some(_) => return None,
            }
        }
        unique
    }
}

/// Pass 3: Constant folding and semantics-preserving algebraic simplification.
pub struct ConstFoldPass;

impl ConstFoldPass {
    /// Folds constant expressions and safe algebraic identities, returning the number of
    /// instructions folded or simplified.
    pub fn run(func: &mut SsaFunction) -> usize {
        let mut folded = 0usize;
        let dom_tree = DominatorTree::compute(func);

        // Known constant table populated in dominator-tree preorder.
        let mut const_i32: HashMap<SsaValue, i32> = HashMap::new();
        let mut const_i64: HashMap<SsaValue, i64> = HashMap::new();
        let mut const_f64: HashMap<SsaValue, u64> = HashMap::new();
        let mut const_bool: HashMap<SsaValue, bool> = HashMap::new();

        for &bb in dom_tree.preorder() {
            let inst_count = func.blocks[bb.index()].insts.len();
            for idx in 0..inst_count {
                let inst = &func.blocks[bb.index()].insts[idx];
                let Some(res) = inst.result else {
                    continue;
                };

                // Record already-constant instructions.
                match inst.op {
                    SsaOp::ConstI32(c) => {
                        const_i32.insert(res, c);
                        continue;
                    }
                    SsaOp::ConstI64(c) => {
                        const_i64.insert(res, c);
                        continue;
                    }
                    SsaOp::ConstF64(bits) => {
                        const_f64.insert(res, bits);
                        continue;
                    }
                    SsaOp::ConstBool(b) => {
                        const_bool.insert(res, b);
                        continue;
                    }
                    _ => {}
                }

                let simplified = Self::try_fold_op(
                    &inst.op,
                    &const_i32,
                    &const_i64,
                    &const_f64,
                    &const_bool,
                );

                if let Some(new_op) = simplified {
                    match new_op {
                        SsaOp::ConstI32(c) => {
                            const_i32.insert(res, c);
                        }
                        SsaOp::ConstI64(c) => {
                            const_i64.insert(res, c);
                        }
                        SsaOp::ConstF64(bits) => {
                            const_f64.insert(res, bits);
                        }
                        SsaOp::ConstBool(b) => {
                            const_bool.insert(res, b);
                        }
                        _ => {}
                    }
                    func.blocks[bb.index()].insts[idx].op = new_op;
                    folded += 1;
                }
            }
        }

        folded
    }

    fn try_fold_op(
        op: &SsaOp,
        ci32: &HashMap<SsaValue, i32>,
        ci64: &HashMap<SsaValue, i64>,
        cf64: &HashMap<SsaValue, u64>,
        cbool: &HashMap<SsaValue, bool>,
    ) -> Option<SsaOp> {
        match *op {
            // -- I32 arithmetic --
            SsaOp::AddI32(a, b) => {
                if let (Some(&va), Some(&vb)) = (ci32.get(&a), ci32.get(&b)) {
                    return Some(SsaOp::ConstI32(va.wrapping_add(vb)));
                }
                if ci32.get(&b) == Some(&0) {
                    return Some(SsaOp::Copy(a));
                }
                if ci32.get(&a) == Some(&0) {
                    return Some(SsaOp::Copy(b));
                }
                None
            }
            SsaOp::SubI32(a, b) => {
                if let (Some(&va), Some(&vb)) = (ci32.get(&a), ci32.get(&b)) {
                    return Some(SsaOp::ConstI32(va.wrapping_sub(vb)));
                }
                if ci32.get(&b) == Some(&0) {
                    return Some(SsaOp::Copy(a));
                }
                if a == b {
                    return Some(SsaOp::ConstI32(0));
                }
                None
            }
            SsaOp::MulI32(a, b) => {
                if let (Some(&va), Some(&vb)) = (ci32.get(&a), ci32.get(&b)) {
                    return Some(SsaOp::ConstI32(va.wrapping_mul(vb)));
                }
                if ci32.get(&b) == Some(&0) || ci32.get(&a) == Some(&0) {
                    return Some(SsaOp::ConstI32(0));
                }
                if ci32.get(&b) == Some(&1) {
                    return Some(SsaOp::Copy(a));
                }
                if ci32.get(&a) == Some(&1) {
                    return Some(SsaOp::Copy(b));
                }
                if ci32.get(&b) == Some(&-1) {
                    return Some(SsaOp::NegI32(a));
                }
                if ci32.get(&a) == Some(&-1) {
                    return Some(SsaOp::NegI32(b));
                }
                None
            }
            SsaOp::DivI32(a, b) => {
                if let (Some(&va), Some(&vb)) = (ci32.get(&a), ci32.get(&b))
                    && vb != 0
                    && !(va == i32::MIN && vb == -1)
                {
                    return Some(SsaOp::ConstI32(va.wrapping_div(vb)));
                }
                if ci32.get(&b) == Some(&1) {
                    return Some(SsaOp::Copy(a));
                }
                None
            }
            SsaOp::RemI32(a, b) => {
                if let (Some(&va), Some(&vb)) = (ci32.get(&a), ci32.get(&b))
                    && vb != 0
                    && !(va == i32::MIN && vb == -1)
                {
                    return Some(SsaOp::ConstI32(va.wrapping_rem(vb)));
                }
                if ci32.get(&b) == Some(&1) {
                    return Some(SsaOp::ConstI32(0));
                }
                None
            }
            SsaOp::NegI32(a) => ci32.get(&a).map(|&va| SsaOp::ConstI32(va.wrapping_neg())),
            SsaOp::NotI32(a) => ci32.get(&a).map(|&va| SsaOp::ConstI32(!va)),
            SsaOp::AndI32(a, b) => {
                if let (Some(&va), Some(&vb)) = (ci32.get(&a), ci32.get(&b)) {
                    return Some(SsaOp::ConstI32(va & vb));
                }
                if ci32.get(&b) == Some(&0) || ci32.get(&a) == Some(&0) {
                    return Some(SsaOp::ConstI32(0));
                }
                if ci32.get(&b) == Some(&-1) || a == b {
                    return Some(SsaOp::Copy(a));
                }
                if ci32.get(&a) == Some(&-1) {
                    return Some(SsaOp::Copy(b));
                }
                None
            }
            SsaOp::OrI32(a, b) => {
                if let (Some(&va), Some(&vb)) = (ci32.get(&a), ci32.get(&b)) {
                    return Some(SsaOp::ConstI32(va | vb));
                }
                if ci32.get(&b) == Some(&-1) || ci32.get(&a) == Some(&-1) {
                    return Some(SsaOp::ConstI32(-1));
                }
                if ci32.get(&b) == Some(&0) || a == b {
                    return Some(SsaOp::Copy(a));
                }
                if ci32.get(&a) == Some(&0) {
                    return Some(SsaOp::Copy(b));
                }
                None
            }
            SsaOp::XorI32(a, b) => {
                if let (Some(&va), Some(&vb)) = (ci32.get(&a), ci32.get(&b)) {
                    return Some(SsaOp::ConstI32(va ^ vb));
                }
                if a == b {
                    return Some(SsaOp::ConstI32(0));
                }
                if ci32.get(&b) == Some(&0) {
                    return Some(SsaOp::Copy(a));
                }
                if ci32.get(&a) == Some(&0) {
                    return Some(SsaOp::Copy(b));
                }
                None
            }
            SsaOp::ShlI32(a, b) => {
                if let (Some(&va), Some(&vb)) = (ci32.get(&a), ci32.get(&b)) {
                    return Some(SsaOp::ConstI32(va.wrapping_shl(vb as u32)));
                }
                if ci32.get(&b).is_some_and(|&s| (s & 31) == 0) {
                    return Some(SsaOp::Copy(a));
                }
                None
            }
            SsaOp::ShrI32(a, b) => {
                if let (Some(&va), Some(&vb)) = (ci32.get(&a), ci32.get(&b)) {
                    return Some(SsaOp::ConstI32(va.wrapping_shr(vb as u32)));
                }
                if ci32.get(&b).is_some_and(|&s| (s & 31) == 0) {
                    return Some(SsaOp::Copy(a));
                }
                None
            }
            SsaOp::UshrI32(a, b) => {
                if let (Some(&va), Some(&vb)) = (ci32.get(&a), ci32.get(&b)) {
                    return Some(SsaOp::ConstI32(((va as u32).wrapping_shr(vb as u32)) as i32));
                }
                if ci32.get(&b).is_some_and(|&s| (s & 31) == 0) {
                    return Some(SsaOp::Copy(a));
                }
                None
            }

            // -- I64 arithmetic --
            SsaOp::AddI64(a, b) => {
                if let (Some(&va), Some(&vb)) = (ci64.get(&a), ci64.get(&b)) {
                    return Some(SsaOp::ConstI64(va.wrapping_add(vb)));
                }
                if ci64.get(&b) == Some(&0) {
                    return Some(SsaOp::Copy(a));
                }
                if ci64.get(&a) == Some(&0) {
                    return Some(SsaOp::Copy(b));
                }
                None
            }
            SsaOp::SubI64(a, b) => {
                if let (Some(&va), Some(&vb)) = (ci64.get(&a), ci64.get(&b)) {
                    return Some(SsaOp::ConstI64(va.wrapping_sub(vb)));
                }
                if ci64.get(&b) == Some(&0) {
                    return Some(SsaOp::Copy(a));
                }
                if a == b {
                    return Some(SsaOp::ConstI64(0));
                }
                None
            }
            SsaOp::MulI64(a, b) => {
                if let (Some(&va), Some(&vb)) = (ci64.get(&a), ci64.get(&b)) {
                    return Some(SsaOp::ConstI64(va.wrapping_mul(vb)));
                }
                if ci64.get(&b) == Some(&0) || ci64.get(&a) == Some(&0) {
                    return Some(SsaOp::ConstI64(0));
                }
                if ci64.get(&b) == Some(&1) {
                    return Some(SsaOp::Copy(a));
                }
                if ci64.get(&a) == Some(&1) {
                    return Some(SsaOp::Copy(b));
                }
                None
            }
            SsaOp::DivI64(a, b) => {
                if let (Some(&va), Some(&vb)) = (ci64.get(&a), ci64.get(&b))
                    && vb != 0
                    && !(va == i64::MIN && vb == -1)
                {
                    return Some(SsaOp::ConstI64(va.wrapping_div(vb)));
                }
                if ci64.get(&b) == Some(&1) {
                    return Some(SsaOp::Copy(a));
                }
                None
            }
            SsaOp::RemI64(a, b) => {
                if let (Some(&va), Some(&vb)) = (ci64.get(&a), ci64.get(&b))
                    && vb != 0
                    && !(va == i64::MIN && vb == -1)
                {
                    return Some(SsaOp::ConstI64(va.wrapping_rem(vb)));
                }
                None
            }
            SsaOp::NegI64(a) => ci64.get(&a).map(|&va| SsaOp::ConstI64(va.wrapping_neg())),
            SsaOp::AndI64(a, b) => {
                if let (Some(&va), Some(&vb)) = (ci64.get(&a), ci64.get(&b)) {
                    return Some(SsaOp::ConstI64(va & vb));
                }
                None
            }
            SsaOp::OrI64(a, b) => {
                if let (Some(&va), Some(&vb)) = (ci64.get(&a), ci64.get(&b)) {
                    return Some(SsaOp::ConstI64(va | vb));
                }
                None
            }
            SsaOp::XorI64(a, b) => {
                if let (Some(&va), Some(&vb)) = (ci64.get(&a), ci64.get(&b)) {
                    return Some(SsaOp::ConstI64(va ^ vb));
                }
                if a == b {
                    return Some(SsaOp::ConstI64(0));
                }
                None
            }
            SsaOp::ShlI64(a, b) => {
                if let (Some(&va), Some(&vb)) = (ci64.get(&a), ci64.get(&b)) {
                    return Some(SsaOp::ConstI64(va.wrapping_shl(vb as u32)));
                }
                None
            }
            SsaOp::ShrI64(a, b) => {
                if let (Some(&va), Some(&vb)) = (ci64.get(&a), ci64.get(&b)) {
                    return Some(SsaOp::ConstI64(va.wrapping_shr(vb as u32)));
                }
                None
            }

            // -- F64 constant folding (IEEE-754 exact) --
            SsaOp::AddF64(a, b) => {
                if let (Some(&ba), Some(&bb)) = (cf64.get(&a), cf64.get(&b)) {
                    return Some(SsaOp::ConstF64(
                        (f64::from_bits(ba) + f64::from_bits(bb)).to_bits(),
                    ));
                }
                None
            }
            SsaOp::SubF64(a, b) => {
                if let (Some(&ba), Some(&bb)) = (cf64.get(&a), cf64.get(&b)) {
                    return Some(SsaOp::ConstF64(
                        (f64::from_bits(ba) - f64::from_bits(bb)).to_bits(),
                    ));
                }
                None
            }
            SsaOp::MulF64(a, b) => {
                if let (Some(&ba), Some(&bb)) = (cf64.get(&a), cf64.get(&b)) {
                    return Some(SsaOp::ConstF64(
                        (f64::from_bits(ba) * f64::from_bits(bb)).to_bits(),
                    ));
                }
                None
            }
            SsaOp::DivF64(a, b) => {
                if let (Some(&ba), Some(&bb)) = (cf64.get(&a), cf64.get(&b)) {
                    return Some(SsaOp::ConstF64(
                        (f64::from_bits(ba) / f64::from_bits(bb)).to_bits(),
                    ));
                }
                None
            }
            SsaOp::NegF64(a) => cf64
                .get(&a)
                .map(|&ba| SsaOp::ConstF64((-f64::from_bits(ba)).to_bits())),
            SsaOp::AbsF64(a) => cf64
                .get(&a)
                .map(|&ba| SsaOp::ConstF64(f64::from_bits(ba).abs().to_bits())),
            SsaOp::SqrtF64(a) => cf64
                .get(&a)
                .map(|&ba| SsaOp::ConstF64(f64::from_bits(ba).sqrt().to_bits())),

            // -- Conversions --
            SsaOp::I32ToI64(a) => ci32.get(&a).map(|&v| SsaOp::ConstI64(v as i64)),
            SsaOp::I64ToI32(a) => ci64.get(&a).map(|&v| SsaOp::ConstI32(v as i32)),
            SsaOp::I32ToF64(a) => ci32
                .get(&a)
                .map(|&v| SsaOp::ConstF64((v as f64).to_bits())),
            SsaOp::F64ToI32(a) => cf64
                .get(&a)
                .map(|&b| SsaOp::ConstI32(f64::from_bits(b) as i32)),
            SsaOp::I64ToF64(a) => ci64
                .get(&a)
                .map(|&v| SsaOp::ConstF64((v as f64).to_bits())),
            SsaOp::BoolToI32(a) => cbool.get(&a).map(|&b| SsaOp::ConstI32(i32::from(b))),

            // -- Comparisons --
            SsaOp::EqI32(a, b) => {
                if a == b {
                    return Some(SsaOp::ConstBool(true));
                }
                ci32.get(&a)
                    .zip(ci32.get(&b))
                    .map(|(&va, &vb)| SsaOp::ConstBool(va == vb))
            }
            SsaOp::NeI32(a, b) => {
                if a == b {
                    return Some(SsaOp::ConstBool(false));
                }
                ci32.get(&a)
                    .zip(ci32.get(&b))
                    .map(|(&va, &vb)| SsaOp::ConstBool(va != vb))
            }
            SsaOp::LtI32(a, b) => {
                if a == b {
                    return Some(SsaOp::ConstBool(false));
                }
                ci32.get(&a)
                    .zip(ci32.get(&b))
                    .map(|(&va, &vb)| SsaOp::ConstBool(va < vb))
            }
            SsaOp::LeI32(a, b) => {
                if a == b {
                    return Some(SsaOp::ConstBool(true));
                }
                ci32.get(&a)
                    .zip(ci32.get(&b))
                    .map(|(&va, &vb)| SsaOp::ConstBool(va <= vb))
            }
            SsaOp::GtI32(a, b) => {
                if a == b {
                    return Some(SsaOp::ConstBool(false));
                }
                ci32.get(&a)
                    .zip(ci32.get(&b))
                    .map(|(&va, &vb)| SsaOp::ConstBool(va > vb))
            }
            SsaOp::GeI32(a, b) => {
                if a == b {
                    return Some(SsaOp::ConstBool(true));
                }
                ci32.get(&a)
                    .zip(ci32.get(&b))
                    .map(|(&va, &vb)| SsaOp::ConstBool(va >= vb))
            }
            SsaOp::UltI32(a, b) => {
                if a == b {
                    return Some(SsaOp::ConstBool(false));
                }
                ci32.get(&a)
                    .zip(ci32.get(&b))
                    .map(|(&va, &vb)| SsaOp::ConstBool((va as u32) < (vb as u32)))
            }
            SsaOp::UleI32(a, b) => {
                if a == b {
                    return Some(SsaOp::ConstBool(true));
                }
                ci32.get(&a)
                    .zip(ci32.get(&b))
                    .map(|(&va, &vb)| SsaOp::ConstBool((va as u32) <= (vb as u32)))
            }
            SsaOp::EqI64(a, b) => {
                if a == b {
                    return Some(SsaOp::ConstBool(true));
                }
                ci64.get(&a)
                    .zip(ci64.get(&b))
                    .map(|(&va, &vb)| SsaOp::ConstBool(va == vb))
            }
            SsaOp::NeI64(a, b) => {
                if a == b {
                    return Some(SsaOp::ConstBool(false));
                }
                ci64.get(&a)
                    .zip(ci64.get(&b))
                    .map(|(&va, &vb)| SsaOp::ConstBool(va != vb))
            }
            SsaOp::LtI64(a, b) => {
                if a == b {
                    return Some(SsaOp::ConstBool(false));
                }
                ci64.get(&a)
                    .zip(ci64.get(&b))
                    .map(|(&va, &vb)| SsaOp::ConstBool(va < vb))
            }
            SsaOp::LeI64(a, b) => {
                if a == b {
                    return Some(SsaOp::ConstBool(true));
                }
                ci64.get(&a)
                    .zip(ci64.get(&b))
                    .map(|(&va, &vb)| SsaOp::ConstBool(va <= vb))
            }
            SsaOp::EqF64(a, b) => cf64
                .get(&a)
                .zip(cf64.get(&b))
                .map(|(&ba, &bb)| SsaOp::ConstBool(f64::from_bits(ba) == f64::from_bits(bb))),
            SsaOp::NeF64(a, b) => cf64
                .get(&a)
                .zip(cf64.get(&b))
                .map(|(&ba, &bb)| SsaOp::ConstBool(f64::from_bits(ba) != f64::from_bits(bb))),
            SsaOp::LtF64(a, b) => cf64
                .get(&a)
                .zip(cf64.get(&b))
                .map(|(&ba, &bb)| SsaOp::ConstBool(f64::from_bits(ba) < f64::from_bits(bb))),
            SsaOp::LeF64(a, b) => cf64
                .get(&a)
                .zip(cf64.get(&b))
                .map(|(&ba, &bb)| SsaOp::ConstBool(f64::from_bits(ba) <= f64::from_bits(bb))),
            SsaOp::GtF64(a, b) => cf64
                .get(&a)
                .zip(cf64.get(&b))
                .map(|(&ba, &bb)| SsaOp::ConstBool(f64::from_bits(ba) > f64::from_bits(bb))),
            SsaOp::GeF64(a, b) => cf64
                .get(&a)
                .zip(cf64.get(&b))
                .map(|(&ba, &bb)| SsaOp::ConstBool(f64::from_bits(ba) >= f64::from_bits(bb))),

            // -- Boolean & Select --
            SsaOp::NotBool(a) => cbool.get(&a).map(|&b| SsaOp::ConstBool(!b)),
            SsaOp::AndBool(a, b) => {
                if let (Some(&va), Some(&vb)) = (cbool.get(&a), cbool.get(&b)) {
                    return Some(SsaOp::ConstBool(va && vb));
                }
                if cbool.get(&a) == Some(&false) || cbool.get(&b) == Some(&false) {
                    return Some(SsaOp::ConstBool(false));
                }
                if cbool.get(&a) == Some(&true) {
                    return Some(SsaOp::Copy(b));
                }
                if cbool.get(&b) == Some(&true) || a == b {
                    return Some(SsaOp::Copy(a));
                }
                None
            }
            SsaOp::OrBool(a, b) => {
                if let (Some(&va), Some(&vb)) = (cbool.get(&a), cbool.get(&b)) {
                    return Some(SsaOp::ConstBool(va || vb));
                }
                if cbool.get(&a) == Some(&true) || cbool.get(&b) == Some(&true) {
                    return Some(SsaOp::ConstBool(true));
                }
                if cbool.get(&a) == Some(&false) {
                    return Some(SsaOp::Copy(b));
                }
                if cbool.get(&b) == Some(&false) || a == b {
                    return Some(SsaOp::Copy(a));
                }
                None
            }
            SsaOp::Select {
                cond,
                then_val,
                else_val,
            } => {
                if then_val == else_val {
                    return Some(SsaOp::Copy(then_val));
                }
                match cbool.get(&cond) {
                    Some(&true) => Some(SsaOp::Copy(then_val)),
                    Some(&false) => Some(SsaOp::Copy(else_val)),
                    None => None,
                }
            }
            _ => None,
        }
    }
}

/// Canonical expression key for dominator-tree scoped Global Value Numbering (GVN).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum GvnKey {
    ConstI32(i32),
    ConstI64(i64),
    ConstF64(u64),
    ConstBool(bool),
    Param(u32, SsaType),
    ArrayLen(u32),
    Unary(u8, u32),
    Binary(u8, u32, u32),
    Select(u32, u32, u32),
    PureCall(u32, Vec<u32>, SsaType),
    Phi(BlockId, Vec<(BlockId, u32)>),
}

/// Pass 4: Global Value Numbering (GVN) with dominator-tree scoped hash tables.
///
/// Traverses the dominator tree in DFS preorder, maintaining a stack of scoped expression
/// hash tables so every congruence-class leader is guaranteed to strictly dominate any
/// instruction it replaces. Commutative operations are canonicalized by sorting operand
/// value numbers.
pub struct GvnPass;

impl GvnPass {
    /// Runs scoped GVN on `func`, returning the number of redundant instructions eliminated.
    pub fn run(func: &mut SsaFunction) -> usize {
        let dom_tree = DominatorTree::compute(func);
        if !dom_tree.is_reachable(func.entry) {
            return 0;
        }

        struct GvnState<'a> {
            func: &'a mut SsaFunction,
            dom_tree: &'a DominatorTree,
            /// Scoped stack of `GvnKey -> (value_number, leader_ssa_val)`.
            scopes: Vec<HashMap<GvnKey, (u32, SsaValue)>>,
            /// Maps `SsaValue` to its assigned value number.
            val_num: HashMap<SsaValue, u32>,
            /// Maps redundant `SsaValue` to its dominating leader `SsaValue`.
            replacements: HashMap<SsaValue, SsaValue>,
            next_vn: u32,
            eliminated: usize,
        }

        impl<'a> GvnState<'a> {
            fn lookup_key(&self, key: &GvnKey) -> Option<(u32, SsaValue)> {
                for scope in self.scopes.iter().rev() {
                    if let Some(&hit) = scope.get(key) {
                        return Some(hit);
                    }
                }
                None
            }

            fn vn_of(&mut self, v: SsaValue) -> u32 {
                let resolved = self.resolve_val(v);
                if let Some(&vn) = self.val_num.get(&resolved) {
                    return vn;
                }
                let vn = self.next_vn;
                self.next_vn += 1;
                self.val_num.insert(resolved, vn);
                vn
            }

            fn resolve_val(&self, mut v: SsaValue) -> SsaValue {
                let mut guard = 0;
                while let Some(&r) = self.replacements.get(&v) {
                    if r == v || guard > self.replacements.len() {
                        break;
                    }
                    v = r;
                    guard += 1;
                }
                v
            }

            fn make_key(&mut self, bb: BlockId, op: &SsaOp) -> Option<GvnKey> {
                let bin = |state: &mut Self, tag: u8, a: SsaValue, b: SsaValue, comm: bool| {
                    let va = state.vn_of(a);
                    let vb = state.vn_of(b);
                    if comm && va > vb {
                        GvnKey::Binary(tag, vb, va)
                    } else {
                        GvnKey::Binary(tag, va, vb)
                    }
                };
                match op {
                    SsaOp::ConstI32(c) => Some(GvnKey::ConstI32(*c)),
                    SsaOp::ConstI64(c) => Some(GvnKey::ConstI64(*c)),
                    SsaOp::ConstF64(b) => Some(GvnKey::ConstF64(*b)),
                    SsaOp::ConstBool(b) => Some(GvnKey::ConstBool(*b)),
                    SsaOp::Param { index, ty } => Some(GvnKey::Param(*index, *ty)),
                    SsaOp::ArrayLen { array } => Some(GvnKey::ArrayLen(*array)),
                    SsaOp::Phi(entries) => {
                        let mut norm: Vec<(BlockId, u32)> = entries
                            .iter()
                            .map(|&(p, v)| (p, self.vn_of(v)))
                            .collect();
                        norm.sort_by_key(|&(p, _)| p);
                        Some(GvnKey::Phi(bb, norm))
                    }
                    SsaOp::AddI32(a, b) => Some(bin(self, 1, *a, *b, true)),
                    SsaOp::SubI32(a, b) => Some(bin(self, 2, *a, *b, false)),
                    SsaOp::MulI32(a, b) => Some(bin(self, 3, *a, *b, true)),
                    SsaOp::AndI32(a, b) => Some(bin(self, 4, *a, *b, true)),
                    SsaOp::OrI32(a, b) => Some(bin(self, 5, *a, *b, true)),
                    SsaOp::XorI32(a, b) => Some(bin(self, 6, *a, *b, true)),
                    SsaOp::ShlI32(a, b) => Some(bin(self, 7, *a, *b, false)),
                    SsaOp::ShrI32(a, b) => Some(bin(self, 8, *a, *b, false)),
                    SsaOp::UshrI32(a, b) => Some(bin(self, 9, *a, *b, false)),
                    SsaOp::NegI32(a) => Some(GvnKey::Unary(10, self.vn_of(*a))),
                    SsaOp::NotI32(a) => Some(GvnKey::Unary(11, self.vn_of(*a))),
                    SsaOp::AddI64(a, b) => Some(bin(self, 12, *a, *b, true)),
                    SsaOp::SubI64(a, b) => Some(bin(self, 13, *a, *b, false)),
                    SsaOp::MulI64(a, b) => Some(bin(self, 14, *a, *b, true)),
                    SsaOp::AndI64(a, b) => Some(bin(self, 15, *a, *b, true)),
                    SsaOp::OrI64(a, b) => Some(bin(self, 16, *a, *b, true)),
                    SsaOp::XorI64(a, b) => Some(bin(self, 17, *a, *b, true)),
                    SsaOp::ShlI64(a, b) => Some(bin(self, 18, *a, *b, false)),
                    SsaOp::ShrI64(a, b) => Some(bin(self, 19, *a, *b, false)),
                    SsaOp::NegI64(a) => Some(GvnKey::Unary(20, self.vn_of(*a))),
                    SsaOp::AddF64(a, b) => Some(bin(self, 21, *a, *b, true)),
                    SsaOp::SubF64(a, b) => Some(bin(self, 22, *a, *b, false)),
                    SsaOp::MulF64(a, b) => Some(bin(self, 23, *a, *b, true)),
                    SsaOp::DivF64(a, b) => Some(bin(self, 24, *a, *b, false)),
                    SsaOp::NegF64(a) => Some(GvnKey::Unary(25, self.vn_of(*a))),
                    SsaOp::AbsF64(a) => Some(GvnKey::Unary(26, self.vn_of(*a))),
                    SsaOp::SqrtF64(a) => Some(GvnKey::Unary(27, self.vn_of(*a))),
                    SsaOp::I32ToI64(a) => Some(GvnKey::Unary(28, self.vn_of(*a))),
                    SsaOp::I64ToI32(a) => Some(GvnKey::Unary(29, self.vn_of(*a))),
                    SsaOp::I32ToF64(a) => Some(GvnKey::Unary(30, self.vn_of(*a))),
                    SsaOp::F64ToI32(a) => Some(GvnKey::Unary(31, self.vn_of(*a))),
                    SsaOp::I64ToF64(a) => Some(GvnKey::Unary(32, self.vn_of(*a))),
                    SsaOp::BoolToI32(a) => Some(GvnKey::Unary(33, self.vn_of(*a))),
                    SsaOp::EqI32(a, b) => Some(bin(self, 34, *a, *b, true)),
                    SsaOp::NeI32(a, b) => Some(bin(self, 35, *a, *b, true)),
                    SsaOp::LtI32(a, b) => Some(bin(self, 36, *a, *b, false)),
                    SsaOp::LeI32(a, b) => Some(bin(self, 37, *a, *b, false)),
                    SsaOp::GtI32(a, b) => Some(bin(self, 38, *a, *b, false)),
                    SsaOp::GeI32(a, b) => Some(bin(self, 39, *a, *b, false)),
                    SsaOp::UltI32(a, b) => Some(bin(self, 40, *a, *b, false)),
                    SsaOp::UleI32(a, b) => Some(bin(self, 41, *a, *b, false)),
                    SsaOp::EqI64(a, b) => Some(bin(self, 42, *a, *b, true)),
                    SsaOp::NeI64(a, b) => Some(bin(self, 43, *a, *b, true)),
                    SsaOp::LtI64(a, b) => Some(bin(self, 44, *a, *b, false)),
                    SsaOp::LeI64(a, b) => Some(bin(self, 45, *a, *b, false)),
                    SsaOp::EqF64(a, b) => Some(bin(self, 46, *a, *b, true)),
                    SsaOp::NeF64(a, b) => Some(bin(self, 47, *a, *b, true)),
                    SsaOp::LtF64(a, b) => Some(bin(self, 48, *a, *b, false)),
                    SsaOp::LeF64(a, b) => Some(bin(self, 49, *a, *b, false)),
                    SsaOp::GtF64(a, b) => Some(bin(self, 50, *a, *b, false)),
                    SsaOp::GeF64(a, b) => Some(bin(self, 51, *a, *b, false)),
                    SsaOp::NotBool(a) => Some(GvnKey::Unary(52, self.vn_of(*a))),
                    SsaOp::AndBool(a, b) => Some(bin(self, 53, *a, *b, true)),
                    SsaOp::OrBool(a, b) => Some(bin(self, 54, *a, *b, true)),
                    SsaOp::Select {
                        cond,
                        then_val,
                        else_val,
                    } => Some(GvnKey::Select(
                        self.vn_of(*cond),
                        self.vn_of(*then_val),
                        self.vn_of(*else_val),
                    )),
                    SsaOp::Call {
                        callee,
                        args,
                        ret_ty,
                        pure: true,
                    } => {
                        let arg_vns = args.iter().map(|&a| self.vn_of(a)).collect();
                        Some(GvnKey::PureCall(*callee, arg_vns, *ret_ty))
                    }
                    _ => None,
                }
            }

            fn visit_block(&mut self, bb: BlockId) {
                self.scopes.push(HashMap::new());
                let inst_len = self.func.blocks[bb.index()].insts.len();
                let mut remove_indices = Vec::new();

                for idx in 0..inst_len {
                    // First rewrite operands with any known replacements from dominating scopes.
                    let repl_snapshot = &self.replacements;
                    let resolve = |mut v: SsaValue| -> SsaValue {
                        let mut guard = 0;
                        while let Some(&r) = repl_snapshot.get(&v) {
                            if r == v || guard > repl_snapshot.len() {
                                break;
                            }
                            v = r;
                            guard += 1;
                        }
                        v
                    };
                    self.func.blocks[bb.index()].insts[idx]
                        .op
                        .rewrite_operands(resolve);

                    let inst = &self.func.blocks[bb.index()].insts[idx];
                    let Some(res) = inst.result else {
                        continue;
                    };

                    if let SsaOp::Copy(src) = inst.op {
                        let leader = self.resolve_val(src);
                        let vn = self.vn_of(leader);
                        self.val_num.insert(res, vn);
                        self.replacements.insert(res, leader);
                        remove_indices.push(idx);
                        self.eliminated += 1;
                        continue;
                    }

                    let op_clone = inst.op.clone();
                    if let Some(key) = self.make_key(bb, &op_clone) {
                        if let Some((vn, leader)) = self.lookup_key(&key) {
                            self.val_num.insert(res, vn);
                            self.replacements.insert(res, leader);
                            remove_indices.push(idx);
                            self.eliminated += 1;
                        } else {
                            let vn = self.next_vn;
                            self.next_vn += 1;
                            self.val_num.insert(res, vn);
                            if let Some(top) = self.scopes.last_mut() {
                                top.insert(key, (vn, res));
                            }
                        }
                    } else {
                        let vn = self.next_vn;
                        self.next_vn += 1;
                        self.val_num.insert(res, vn);
                    }
                }

                // Rewrite terminator operands.
                let repl_snapshot = &self.replacements;
                let resolve = |mut v: SsaValue| -> SsaValue {
                    let mut guard = 0;
                    while let Some(&r) = repl_snapshot.get(&v) {
                        if r == v || guard > repl_snapshot.len() {
                            break;
                        }
                        v = r;
                        guard += 1;
                    }
                    v
                };
                self.func.blocks[bb.index()]
                    .terminator
                    .rewrite_operands(resolve);

                // Remove eliminated instructions in reverse index order.
                for idx in remove_indices.into_iter().rev() {
                    self.func.blocks[bb.index()].insts.remove(idx);
                }

                let children = self.dom_tree.dom_children(bb).to_vec();
                for child in children {
                    self.visit_block(child);
                }

                self.scopes.pop();
            }
        }

        let mut state = GvnState {
            func,
            dom_tree: &dom_tree,
            scopes: Vec::new(),
            val_num: HashMap::new(),
            replacements: HashMap::new(),
            next_vn: 1,
            eliminated: 0,
        };
        state.visit_block(dom_tree.entry);

        // Final pass: rewrite any phi backedge operands that referenced replaced values.
        let replacements = state.replacements;
        let eliminated = state.eliminated;
        if !replacements.is_empty() {
            let resolve = |mut v: SsaValue| -> SsaValue {
                let mut guard = 0;
                while let Some(&r) = replacements.get(&v) {
                    if r == v || guard > replacements.len() {
                        break;
                    }
                    v = r;
                    guard += 1;
                }
                v
            };
            for blk in &mut func.blocks {
                for inst in &mut blk.insts {
                    inst.op.rewrite_operands(&resolve);
                }
                blk.terminator.rewrite_operands(&resolve);
            }
        }
        eliminated
    }
}

/// Basic induction variable `iv = {init, +, step}` discovered in a natural loop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BasicInductionVar {
    /// Loop owning this induction variable.
    pub loop_id: LoopId,
    /// Header phi `SsaValue`.
    pub phi_val: SsaValue,
    /// Initial value entering from outside the loop.
    pub init_val: SsaValue,
    /// Constant initial value if `init_val` is `ConstI32`.
    pub init_const: Option<i32>,
    /// Latch-updated `SsaValue` (`AddI32(phi, step)` or `SubI32(phi, step)`).
    pub next_val: SsaValue,
    /// Constant signed stride per iteration.
    pub step: i32,
}

/// Scalar-evolution style induction variable analyzer for natural loops.
pub struct InductionVarAnalysis;

impl InductionVarAnalysis {
    /// Finds all basic `I32` induction variables across all loops in `loop_forest`.
    pub fn analyze(func: &SsaFunction, loop_forest: &LoopForest) -> Vec<BasicInductionVar> {
        let chains = UseDefChains::build(func);
        let mut result = Vec::new();

        for lp in &loop_forest.loops {
            let header = &func.blocks[lp.header.index()];
            for inst in header.phis() {
                if inst.ty != SsaType::I32 {
                    continue;
                }
                let Some(phi_val) = inst.result else {
                    continue;
                };
                let SsaOp::Phi(entries) = &inst.op else {
                    continue;
                };

                // Partition incoming edges into outside-loop (init) and inside-loop (latch).
                let mut init_vals = Vec::new();
                let mut latch_vals = Vec::new();
                for &(pred, val) in entries {
                    if lp.body.contains(&pred) {
                        latch_vals.push(val);
                    } else {
                        init_vals.push(val);
                    }
                }
                if init_vals.len() != 1 || latch_vals.len() != 1 {
                    continue;
                }
                let init_val = init_vals[0];
                let next_val = latch_vals[0];

                let Some(step_inst) = chains.def_inst(func, next_val) else {
                    continue;
                };
                let step = match step_inst.op {
                    SsaOp::AddI32(a, b) if a == phi_val => {
                        Self::const_i32_of(func, &chains, b)
                    }
                    SsaOp::AddI32(a, b) if b == phi_val => {
                        Self::const_i32_of(func, &chains, a)
                    }
                    SsaOp::SubI32(a, b) if a == phi_val => {
                        Self::const_i32_of(func, &chains, b).and_then(i32::checked_neg)
                    }
                    _ => None,
                };

                if let Some(step) = step
                    && step != 0
                {
                    let init_const = Self::const_i32_of(func, &chains, init_val);
                    result.push(BasicInductionVar {
                        loop_id: lp.id,
                        phi_val,
                        init_val,
                        init_const,
                        next_val,
                        step,
                    });
                }
            }
        }

        result
    }

    fn const_i32_of(func: &SsaFunction, chains: &UseDefChains, val: SsaValue) -> Option<i32> {
        match chains.def_inst(func, val)?.op {
            SsaOp::ConstI32(c) => Some(c),
            _ => None,
        }
    }
}

/// Pass 5: Loop-Invariant Code Motion (LICM) with dedicated preheader insertion.
pub struct LicmPass;

impl LicmPass {
    /// Hoists loop-invariant pure instructions out of natural loops into dedicated preheaders.
    /// Returns `(hoisted_count, preheaders_inserted)`.
    pub fn run(func: &mut SsaFunction) -> (usize, usize) {
        let mut total_hoisted = 0usize;
        let mut total_preheaders = 0usize;

        let dom_tree = DominatorTree::compute(func);
        let loop_forest = LoopForest::compute(func, &dom_tree);
        if loop_forest.loops.is_empty() {
            return (0, 0);
        }

        // Process innermost loops first so invariant expressions can bubble through nested loops.
        let ordered_headers: Vec<BlockId> = loop_forest
            .loops_innermost_first()
            .into_iter()
            .map(|id| loop_forest.loops[id.index()].header)
            .collect();

        for header in ordered_headers {
            let dom_tree = DominatorTree::compute(func);
            let forest = LoopForest::compute(func, &dom_tree);
            let Some(&loop_id) = forest.header_to_loop.get(&header) else {
                continue;
            };
            let lp = forest.loops[loop_id.index()].clone();
            let chains = UseDefChains::build(func);

            // Identify values defined inside the loop.
            let mut defined_in_loop: HashSet<SsaValue> = HashSet::new();
            for &bb in &lp.body {
                for inst in &func.blocks[bb.index()].insts {
                    if let Some(res) = inst.result {
                        defined_in_loop.insert(res);
                    }
                }
            }

            // Fixed-point invariance analysis over loop blocks in RPO order.
            let loop_rpo: Vec<BlockId> = dom_tree
                .rpo
                .iter()
                .copied()
                .filter(|b| lp.body.contains(b))
                .collect();

            let mut invariant_vals: HashSet<SsaValue> = HashSet::new();
            let mut hoist_list: Vec<(BlockId, InstId)> = Vec::new();
            let mut hoist_set: HashSet<InstId> = HashSet::new();

            loop {
                let mut progress = false;
                for &bb in &loop_rpo {
                    for inst in &func.blocks[bb.index()].insts {
                        if hoist_set.contains(&inst.id) {
                            continue;
                        }
                        if !Self::can_hoist(&inst.op) {
                            continue;
                        }
                        let Some(res) = inst.result else {
                            continue;
                        };
                        let all_ops_inv = inst.op.operands().into_iter().all(|op_val| {
                            !defined_in_loop.contains(&op_val) || invariant_vals.contains(&op_val)
                        });
                        if all_ops_inv {
                            // Verify every operand dominates the header (guaranteed for
                            // outside defs in valid SSA, and for hoisted defs placed before it).
                            let _ = &chains;
                            invariant_vals.insert(res);
                            hoist_set.insert(inst.id);
                            hoist_list.push((bb, inst.id));
                            progress = true;
                        }
                    }
                }
                if !progress {
                    break;
                }
            }

            if hoist_list.is_empty() {
                continue;
            }

            let had_preheader = lp.preheader.is_some();
            let Some(preheader) = LoopForest::ensure_preheader(func, &lp) else {
                continue;
            };
            if !had_preheader {
                total_preheaders += 1;
            }

            // Move hoisted instructions into the preheader in topological order (`hoist_list`).
            for (src_bb, inst_id) in hoist_list {
                if let Some(pos) = func.blocks[src_bb.index()]
                    .insts
                    .iter()
                    .position(|i| i.id == inst_id)
                {
                    let inst = func.blocks[src_bb.index()].insts.remove(pos);
                    func.blocks[preheader.index()].insts.push(inst);
                    total_hoisted += 1;
                }
            }
        }

        (total_hoisted, total_preheaders)
    }

    #[inline]
    fn can_hoist(op: &SsaOp) -> bool {
        // Pure non-trapping ops and immutable ArrayLen are unconditionally safe to hoist.
        // Constants are also hoistable if placed inside loops.
        op.is_pure_and_safe() || matches!(op, SsaOp::ArrayLen { .. })
    }
}

/// Pass 6: Induction-Variable & Range-Based Bounds-Check Elimination (BCE).
///
/// Eliminates provably redundant `BoundsCheck { array, index, length }` instructions for
/// TypedArray loops and straight-line code via:
/// 1. Constant bounds proofs (`0 <= c < len`).
/// 2. Dominator-tree scoped duplicate check elimination.
/// 3. Induction-variable range proofs (`iv = phi(init >= 0, iv + step > 0)` guarded by
///    `iv < len` or `iv < len - offset`).
/// 4. Branch-guard non-negative upper-bound proofs (`idx >= 0 && idx < len`).
pub struct BoundsCheckElimPass;

impl BoundsCheckElimPass {
    /// Runs bounds-check elimination on `func`, returning the number of checks eliminated.
    pub fn run(func: &mut SsaFunction) -> usize {
        let dom_tree = DominatorTree::compute(func);
        let loop_forest = LoopForest::compute(func, &dom_tree);
        let chains = UseDefChains::build(func);
        let ivs = InductionVarAnalysis::analyze(func, &loop_forest);

        // Precompute non-negative values (`val >= 0`):
        // - ConstI32(c >= 0)
        // - ArrayLen
        // - AndI32(x, ConstI32(m >= 0))
        // - Basic IV with init_const >= 0 and step > 0 (when guarded against overflow)
        let mut non_negative: HashSet<SsaValue> = HashSet::new();
        for blk in &func.blocks {
            for inst in &blk.insts {
                let Some(res) = inst.result else {
                    continue;
                };
                match inst.op {
                    SsaOp::ConstI32(c) if c >= 0 => {
                        non_negative.insert(res);
                    }
                    SsaOp::ArrayLen { .. } => {
                        non_negative.insert(res);
                    }
                    SsaOp::AndI32(a, b) => {
                        let a_nn = matches!(
                            chains.def_inst(func, a).map(|i| &i.op),
                            Some(SsaOp::ConstI32(c)) if *c >= 0
                        );
                        let b_nn = matches!(
                            chains.def_inst(func, b).map(|i| &i.op),
                            Some(SsaOp::ConstI32(c)) if *c >= 0
                        );
                        if a_nn || b_nn {
                            non_negative.insert(res);
                        }
                    }
                    _ => {}
                }
            }
        }

        // Collect IV-based safe bounds facts: `(loop_id, iv_phi, max_len_val)` where
        // inside the loop body guarded by `iv < max_len_val` (with `init >= 0, step == 1` or
        // non-overflowing positive step), `0 <= iv < max_len_val` holds!
        // We map `guarded_block -> Vec<(index_val, length_val)>` of facts valid in blocks
        // dominated by `guarded_block`.
        let mut block_proven_lt: HashMap<BlockId, Vec<(SsaValue, SsaValue)>> = HashMap::new();
        let mut block_proven_nn: HashMap<BlockId, Vec<SsaValue>> = HashMap::new();

        for blk in &func.blocks {
            if let Terminator::Branch {
                cond,
                then_bb,
                else_bb,
            } = blk.terminator
            {
                let Some(cond_inst) = chains.def_inst(func, cond) else {
                    continue;
                };
                // Only attach facts to `then_bb` / `else_bb` if `blk` is their sole predecessor
                // (or dominates them strictly via that single edge).
                let then_exclusive = func.blocks[then_bb.index()].preds.len() == 1;
                let else_exclusive = func.blocks[else_bb.index()].preds.len() == 1;

                match cond_inst.op {
                    SsaOp::LtI32(lhs, rhs) => {
                        if then_exclusive {
                            block_proven_lt.entry(then_bb).or_default().push((lhs, rhs));
                        }
                    }
                    SsaOp::GtI32(lhs, rhs) => {
                        if then_exclusive {
                            block_proven_lt.entry(then_bb).or_default().push((rhs, lhs));
                        }
                    }
                    SsaOp::UltI32(lhs, rhs) => {
                        if then_exclusive {
                            block_proven_lt.entry(then_bb).or_default().push((lhs, rhs));
                            block_proven_nn.entry(then_bb).or_default().push(lhs);
                        }
                    }
                    SsaOp::GeI32(lhs, rhs) => {
                        if then_exclusive
                            && matches!(
                                chains.def_inst(func, rhs).map(|i| &i.op),
                                Some(SsaOp::ConstI32(c)) if *c >= 0
                            )
                        {
                            block_proven_nn.entry(then_bb).or_default().push(lhs);
                        }
                        if else_exclusive {
                            block_proven_lt.entry(else_bb).or_default().push((lhs, rhs));
                        }
                    }
                    _ => {}
                }
            }
        }

        // For basic induction variables with `init_const >= 0` and `step > 0`:
        // if a loop exit guard checks `iv < length` (where `length` is an `ArrayLen` or
        // non-negative value), then because `iv` starts at `init_const >= 0` and increments by
        // `step == 1` (or `step > 0` while `iv < length <= i32::MAX`), `iv` can never become
        // negative before exiting the loop when `step == 1`!
        let iv_by_phi: HashMap<SsaValue, &BasicInductionVar> =
            ivs.iter().map(|iv| (iv.phi_val, iv)).collect();
        for iv in &ivs {
            if iv.init_const.is_some_and(|c| c >= 0) && iv.step == 1 {
                // If the header checks `iv < limit` and exits when false, then `iv` never
                // wraps past `i32::MAX` (since `i32::MAX < limit` is always false for any `i32`).
                let lp = &loop_forest.loops[iv.loop_id.index()];
                let header = &func.blocks[lp.header.index()];
                if let Terminator::Branch { cond, then_bb, .. } = header.terminator
                    && lp.body.contains(&then_bb)
                    && let Some(ci) = chains.def_inst(func, cond)
                    && matches!(ci.op, SsaOp::LtI32(a, _) if a == iv.phi_val)
                {
                    non_negative.insert(iv.phi_val);
                }
            }
        }

        // Walk dominator tree with scoped proven checks and range facts.
        struct BceState<'a> {
            func: &'a mut SsaFunction,
            dom_tree: &'a DominatorTree,
            chains: &'a UseDefChains,
            non_negative: &'a HashSet<SsaValue>,
            iv_by_phi: &'a HashMap<SsaValue, &'a BasicInductionVar>,
            block_proven_lt: &'a HashMap<BlockId, Vec<(SsaValue, SsaValue)>>,
            block_proven_nn: &'a HashMap<BlockId, Vec<SsaValue>>,
            /// Scoped set of already-executed `BoundsCheck(index, length)` pairs.
            checked_scopes: Vec<HashSet<(SsaValue, SsaValue)>>,
            /// Scoped set of proven `lhs < rhs` facts.
            lt_scopes: Vec<HashSet<(SsaValue, SsaValue)>>,
            /// Scoped set of proven `val >= 0` facts.
            nn_scopes: Vec<HashSet<SsaValue>>,
            eliminated: usize,
        }

        impl<'a> BceState<'a> {
            fn is_checked(&self, idx: SsaValue, len: SsaValue) -> bool {
                self.checked_scopes
                    .iter()
                    .rev()
                    .any(|s| s.contains(&(idx, len)))
            }

            fn is_lt(&self, a: SsaValue, b: SsaValue) -> bool {
                self.lt_scopes.iter().rev().any(|s| s.contains(&(a, b)))
            }

            fn is_nn(&self, v: SsaValue) -> bool {
                self.non_negative.contains(&v)
                    || self.nn_scopes.iter().rev().any(|s| s.contains(&v))
            }

            fn same_length(&self, a: SsaValue, b: SsaValue) -> bool {
                if a == b {
                    return true;
                }
                matches!(
                    (
                        self.chains.def_inst(self.func, a).map(|i| &i.op),
                        self.chains.def_inst(self.func, b).map(|i| &i.op),
                    ),
                    (
                        Some(SsaOp::ArrayLen { array: x }),
                        Some(SsaOp::ArrayLen { array: y })
                    ) if x == y
                )
            }

            fn can_eliminate(&self, index: SsaValue, length: SsaValue) -> bool {
                // 1. Dominated duplicate bounds check.
                if self.is_checked(index, length) {
                    return true;
                }

                // 2. Constant index and constant length.
                if let (
                    Some(SsaOp::ConstI32(c_idx)),
                    Some(SsaOp::ConstI32(c_len)),
                ) = (
                    self.chains.def_inst(self.func, index).map(|i| &i.op),
                    self.chains.def_inst(self.func, length).map(|i| &i.op),
                ) && *c_idx >= 0
                    && *c_idx < *c_len
                {
                    return true;
                }

                // 3. Direct proven `index >= 0` and `index < length` (or equivalent `ArrayLen`).
                if self.is_nn(index) {
                    if self.is_lt(index, length) {
                        return true;
                    }
                    for scope in self.lt_scopes.iter().rev() {
                        for &(lhs, rhs) in scope {
                            if lhs == index && self.same_length(rhs, length) {
                                return true;
                            }
                        }
                    }
                }

                // 4. Offset induction variable `index = iv + k` where `k >= 0` and
                //    `iv < limit` with `limit = length - m` and `m >= k` and `iv >= 0`.
                if let Some(SsaOp::AddI32(a, b)) =
                    self.chains.def_inst(self.func, index).map(|i| &i.op)
                {
                    let (base, offset) = match (
                        self.chains.def_inst(self.func, *a).map(|i| &i.op),
                        self.chains.def_inst(self.func, *b).map(|i| &i.op),
                    ) {
                        (_, Some(SsaOp::ConstI32(k))) => (*a, *k),
                        (Some(SsaOp::ConstI32(k)), _) => (*b, *k),
                        _ => return false,
                    };
                    if offset >= 0 && self.is_nn(base) && self.iv_by_phi.contains_key(&base) {
                        for scope in self.lt_scopes.iter().rev() {
                            for &(lhs, rhs) in scope {
                                if lhs == base
                                    && let Some(SsaOp::SubI32(sub_l, sub_r)) =
                                        self.chains.def_inst(self.func, rhs).map(|i| &i.op)
                                    && self.same_length(*sub_l, length)
                                    && let Some(SsaOp::ConstI32(margin)) =
                                        self.chains.def_inst(self.func, *sub_r).map(|i| &i.op)
                                    && *margin >= offset
                                {
                                    return true;
                                }
                            }
                        }
                    }
                }

                false
            }

            fn visit(&mut self, bb: BlockId) {
                let checked = HashSet::new();
                let mut lt = HashSet::new();
                let mut nn = HashSet::new();

                if let Some(facts) = self.block_proven_lt.get(&bb) {
                    for &pair in facts {
                        lt.insert(pair);
                    }
                }
                if let Some(facts) = self.block_proven_nn.get(&bb) {
                    for &v in facts {
                        nn.insert(v);
                    }
                }

                self.lt_scopes.push(lt);
                self.nn_scopes.push(nn);
                self.checked_scopes.push(checked);

                let inst_len = self.func.blocks[bb.index()].insts.len();
                let mut to_remove = Vec::new();
                for idx in 0..inst_len {
                    if let SsaOp::BoundsCheck { index, length, .. } =
                        self.func.blocks[bb.index()].insts[idx].op
                    {
                        if self.can_eliminate(index, length) {
                            to_remove.push(idx);
                            self.eliminated += 1;
                        } else if let Some(top) = self.checked_scopes.last_mut() {
                            top.insert((index, length));
                        }
                    }
                }
                for idx in to_remove.into_iter().rev() {
                    self.func.blocks[bb.index()].insts.remove(idx);
                }

                let children = self.dom_tree.dom_children(bb).to_vec();
                for child in children {
                    self.visit(child);
                }

                self.checked_scopes.pop();
                self.nn_scopes.pop();
                self.lt_scopes.pop();
            }
        }

        let mut state = BceState {
            func,
            dom_tree: &dom_tree,
            chains: &chains,
            non_negative: &non_negative,
            iv_by_phi: &iv_by_phi,
            block_proven_lt: &block_proven_lt,
            block_proven_nn: &block_proven_nn,
            checked_scopes: Vec::new(),
            lt_scopes: Vec::new(),
            nn_scopes: Vec::new(),
            eliminated: 0,
        };
        if dom_tree.is_reachable(dom_tree.entry) {
            state.visit(dom_tree.entry);
        }
        state.eliminated
    }
}

/// Pass 7: Algebraic & Induction-Variable Strength Reduction.
pub struct StrengthReducePass;

impl StrengthReducePass {
    /// Applies algebraic strength reduction (power-of-2 shifts, small-constant shift-add,
    /// `f64 * 2.0 -> x + x`) and loop IV multiplication strength reduction.
    pub fn run(func: &mut SsaFunction) -> usize {
        let mut reduced = 0usize;
        let chains = UseDefChains::build(func);

        let mut const_i32: HashMap<SsaValue, i32> = HashMap::new();
        let mut const_i64: HashMap<SsaValue, i64> = HashMap::new();
        let mut const_f64: HashMap<SsaValue, u64> = HashMap::new();

        for blk in &func.blocks {
            for inst in &blk.insts {
                if let Some(res) = inst.result {
                    match inst.op {
                        SsaOp::ConstI32(c) => {
                            const_i32.insert(res, c);
                        }
                        SsaOp::ConstI64(c) => {
                            const_i64.insert(res, c);
                        }
                        SsaOp::ConstF64(b) => {
                            const_f64.insert(res, b);
                        }
                        _ => {}
                    }
                }
            }
        }

        let two_f64_bits = 2.0_f64.to_bits();

        // Phase A: Local algebraic strength reduction.
        for blk_idx in 0..func.blocks.len() {
            let mut idx = 0;
            while idx < func.blocks[blk_idx].insts.len() {
                let op = func.blocks[blk_idx].insts[idx].op.clone();
                match op {
                    SsaOp::MulI32(a, b) => {
                        let pair = if let Some(&k) = const_i32.get(&b) {
                            Some((a, k))
                        } else {
                            const_i32.get(&a).map(|&k| (b, k))
                        };
                        if let Some((x, k)) = pair {
                            if k > 1 && (k as u32).is_power_of_two() {
                                let shift_amt = (k as u32).trailing_zeros() as i32;
                                let shift_id = func.fresh_inst_id();
                                let shift_val = func.fresh_value();
                                func.blocks[blk_idx].insts.insert(
                                    idx,
                                    SsaInst::with_result(
                                        shift_id,
                                        shift_val,
                                        SsaType::I32,
                                        SsaOp::ConstI32(shift_amt),
                                    ),
                                );
                                idx += 1;
                                func.blocks[blk_idx].insts[idx].op = SsaOp::ShlI32(x, shift_val);
                                reduced += 1;
                            } else if matches!(k, 3 | 5 | 7 | 9) {
                                let (shift_amt, is_sub) = match k {
                                    3 => (1, false),
                                    5 => (2, false),
                                    7 => (3, true),
                                    9 => (3, false),
                                    _ => unreachable!(),
                                };
                                let c_id = func.fresh_inst_id();
                                let c_val = func.fresh_value();
                                let shl_id = func.fresh_inst_id();
                                let shl_val = func.fresh_value();
                                func.blocks[blk_idx].insts.insert(
                                    idx,
                                    SsaInst::with_result(
                                        c_id,
                                        c_val,
                                        SsaType::I32,
                                        SsaOp::ConstI32(shift_amt),
                                    ),
                                );
                                idx += 1;
                                func.blocks[blk_idx].insts.insert(
                                    idx,
                                    SsaInst::with_result(
                                        shl_id,
                                        shl_val,
                                        SsaType::I32,
                                        SsaOp::ShlI32(x, c_val),
                                    ),
                                );
                                idx += 1;
                                func.blocks[blk_idx].insts[idx].op = if is_sub {
                                    SsaOp::SubI32(shl_val, x)
                                } else {
                                    SsaOp::AddI32(shl_val, x)
                                };
                                reduced += 1;
                            }
                        }
                    }
                    SsaOp::MulI64(a, b) => {
                        let pair = if let Some(&k) = const_i64.get(&b) {
                            Some((a, k))
                        } else {
                            const_i64.get(&a).map(|&k| (b, k))
                        };
                        if let Some((x, k)) = pair
                            && k > 1
                            && (k as u64).is_power_of_two()
                        {
                            let shift_amt = (k as u64).trailing_zeros() as i64;
                            let shift_id = func.fresh_inst_id();
                            let shift_val = func.fresh_value();
                            func.blocks[blk_idx].insts.insert(
                                idx,
                                SsaInst::with_result(
                                    shift_id,
                                    shift_val,
                                    SsaType::I64,
                                    SsaOp::ConstI64(shift_amt),
                                ),
                            );
                            idx += 1;
                            func.blocks[blk_idx].insts[idx].op = SsaOp::ShlI64(x, shift_val);
                            reduced += 1;
                        }
                    }
                    SsaOp::MulF64(a, b) => {
                        if const_f64.get(&b) == Some(&two_f64_bits) {
                            func.blocks[blk_idx].insts[idx].op = SsaOp::AddF64(a, a);
                            reduced += 1;
                        } else if const_f64.get(&a) == Some(&two_f64_bits) {
                            func.blocks[blk_idx].insts[idx].op = SsaOp::AddF64(b, b);
                            reduced += 1;
                        }
                    }
                    _ => {}
                }
                idx += 1;
            }
        }

        // Phase B: Loop induction variable multiplication strength reduction.
        // Replaces `MulI32(iv, stride)` inside a loop with a derived IV `sr = phi(init*stride, sr + step*stride)`.
        let _ = chains;
        let dom_tree = DominatorTree::compute(func);
        let loop_forest = LoopForest::compute(func, &dom_tree);
        let ivs = InductionVarAnalysis::analyze(func, &loop_forest);

        for iv in ivs {
            let lp = &loop_forest.loops[iv.loop_id.index()];
            let Some(preheader) = lp.preheader else {
                continue;
            };
            if lp.latches.len() != 1 {
                continue;
            }
            let latch = lp.latches[0];

            // Find a `MulI32(iv.phi_val, const_stride)` inside the loop body.
            let mut candidate: Option<(BlockId, usize, SsaValue, i32)> = None;
            for &bb in &lp.body {
                for (i, inst) in func.blocks[bb.index()].insts.iter().enumerate() {
                    if let (Some(res), SsaOp::MulI32(a, b)) = (inst.result, &inst.op) {
                        let stride = if *a == iv.phi_val {
                            const_i32.get(b).copied()
                        } else if *b == iv.phi_val {
                            const_i32.get(a).copied()
                        } else {
                            None
                        };
                        if let Some(s) = stride
                            && s != 0
                            && s != 1
                            && s != -1
                        {
                            candidate = Some((bb, i, res, s));
                            break;
                        }
                    }
                }
                if candidate.is_some() {
                    break;
                }
            }

            if let Some((mul_bb, mul_idx, mul_res, stride)) = candidate {
                // Emit `sr_init = init_val * stride` in preheader.
                let stride_c = func.push_inst(preheader, SsaType::I32, SsaOp::ConstI32(stride));
                let sr_init =
                    func.push_inst(preheader, SsaType::I32, SsaOp::MulI32(iv.init_val, stride_c));
                let delta = iv.step.wrapping_mul(stride);
                let delta_c = func.push_inst(preheader, SsaType::I32, SsaOp::ConstI32(delta));

                // Create header phi `sr_phi = phi((preheader, sr_init), (latch, sr_next))`.
                let sr_phi = func.push_phi(lp.header, SsaType::I32, vec![(preheader, sr_init)]);
                let sr_next =
                    func.push_inst(latch, SsaType::I32, SsaOp::AddI32(sr_phi, delta_c));

                // Wire latch edge into `sr_phi`.
                for inst in &mut func.blocks[lp.header.index()].insts {
                    if inst.result == Some(sr_phi)
                        && let SsaOp::Phi(entries) = &mut inst.op
                    {
                        entries.push((latch, sr_next));
                        break;
                    }
                }

                // Replace the multiply with `Copy(sr_phi)` (later cleaned by CopyProp).
                func.blocks[mul_bb.index()].insts[mul_idx].op = SsaOp::Copy(sr_phi);
                let _ = mul_res;
                reduced += 1;
            }
        }

        reduced
    }
}

/// Pass 8: Sparse Dead Code Elimination (DCE).
///
/// Uses a backward worklist from live roots (terminators, side-effecting ops, and
/// potentially-trapping ops) to mark all live SSA instructions and phis, then sweeps
/// every unmarked instruction in a single linear pass.
pub struct DcePass;

impl DcePass {
    /// Removes all dead instructions from `func`, returning the number removed.
    pub fn run(func: &mut SsaFunction) -> usize {
        let chains = UseDefChains::build(func);
        let mut live_insts: HashSet<InstId> = HashSet::new();
        let mut worklist: VecDeque<SsaValue> = VecDeque::new();
        let mut queued_vals: HashSet<SsaValue> = HashSet::new();

        let enqueue = |v: SsaValue, wl: &mut VecDeque<SsaValue>, seen: &mut HashSet<SsaValue>| {
            if seen.insert(v) {
                wl.push_back(v);
            }
        };

        // Seed roots: side-effecting / trapping instructions and all terminator operands.
        for blk in &func.blocks {
            for inst in &blk.insts {
                if inst.op.has_side_effects() || inst.op.may_trap() || inst.op.is_param() {
                    live_insts.insert(inst.id);
                    inst.op.visit_operands(|v| enqueue(v, &mut worklist, &mut queued_vals));
                }
            }
            blk.terminator
                .visit_operands(|v| enqueue(v, &mut worklist, &mut queued_vals));
        }

        // Propagate liveness backward through def-use links.
        while let Some(val) = worklist.pop_front() {
            if let Some(def_inst) = chains.def_inst(func, val)
                && live_insts.insert(def_inst.id)
            {
                def_inst
                    .op
                    .visit_operands(|op_val| enqueue(op_val, &mut worklist, &mut queued_vals));
            }
        }

        // Sweep unmarked instructions.
        let mut removed = 0usize;
        for blk in &mut func.blocks {
            let before = blk.insts.len();
            blk.insts.retain(|inst| live_insts.contains(&inst.id));
            removed += before - blk.insts.len();
        }
        removed
    }
}

/// Top-level Tier-3 SSA Optimization Pipeline Driver.
#[derive(Debug, Clone)]
pub struct SsaOptimizer {
    pub config: OptPipelineConfig,
}

impl Default for SsaOptimizer {
    fn default() -> Self {
        Self::new(OptPipelineConfig::default())
    }
}

impl SsaOptimizer {
    /// Creates a new optimizer with the given pipeline configuration.
    pub fn new(config: OptPipelineConfig) -> Self {
        Self { config }
    }

    /// Runs the configured optimization passes to fixed point (or `max_rounds`).
    pub fn optimize(&self, func: &mut SsaFunction) -> Result<PassStats, Vec<SsaVerifyError>> {
        let mut stats = PassStats::default();
        func.rebuild_cfg_edges();

        for _ in 0..self.config.max_rounds {
            let before = stats.total_changes();
            stats.rounds_run += 1;

            if self.config.enable_cfg_simplify {
                stats.cfg_simplified += CfgSimplifyPass::run(func);
            }
            if self.config.enable_copy_prop {
                let (c, p) = CopyPropPass::run(func);
                stats.copies_propagated += c;
                stats.trivial_phis_removed += p;
            }
            if self.config.enable_const_fold {
                stats.constants_folded += ConstFoldPass::run(func);
            }
            if self.config.enable_copy_prop {
                let (c, p) = CopyPropPass::run(func);
                stats.copies_propagated += c;
                stats.trivial_phis_removed += p;
            }
            if self.config.enable_gvn {
                stats.gvn_eliminated += GvnPass::run(func);
            }
            if self.config.enable_licm {
                let (h, ph) = LicmPass::run(func);
                stats.licm_hoisted += h;
                stats.preheaders_inserted += ph;
            }
            if self.config.enable_bce {
                stats.bce_eliminated += BoundsCheckElimPass::run(func);
            }
            if self.config.enable_strength_reduce {
                stats.strength_reduced += StrengthReducePass::run(func);
            }
            if self.config.enable_copy_prop {
                let (c, p) = CopyPropPass::run(func);
                stats.copies_propagated += c;
                stats.trivial_phis_removed += p;
            }
            if self.config.enable_dce {
                stats.dce_removed += DcePass::run(func);
            }

            if self.config.verify_each_round {
                SsaVerifier::verify(func)?;
            }

            if stats.total_changes() == before {
                break;
            }
        }

        Ok(stats)
    }
}

// ============================================================================
// Section 5: Liveness, Parallel Move Resolver, Linear-Scan & Graph-Coloring RA
// ============================================================================

/// Configuration for the register allocators.
#[derive(Debug, Clone)]
pub struct RegAllocConfig {
    /// Number of general-purpose physical registers (`r0..r{N-1}`).
    pub num_gp_regs: u16,
    /// Number of floating-point physical registers (`f0..f{M-1}`).
    pub num_fp_regs: u16,
    /// Whether to enable move coalescing (Graph-Coloring) and spill-slot coalescing.
    pub enable_coalescing: bool,
    /// Whether to enable live-interval splitting in `LinearScanAllocator`.
    pub enable_splitting: bool,
}

impl Default for RegAllocConfig {
    fn default() -> Self {
        Self {
            num_gp_regs: 12,
            num_fp_regs: 12,
            enable_coalescing: true,
            enable_splitting: true,
        }
    }
}

impl RegAllocConfig {
    /// Returns the number of registers available for `class`.
    #[inline]
    pub const fn num_regs(&self, class: RegClass) -> u16 {
        match class {
            RegClass::Gp => self.num_gp_regs,
            RegClass::Fp => self.num_fp_regs,
        }
    }
}

/// Storage location assigned to an SSA value (or live-interval segment).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Location {
    /// Resides in a physical machine register.
    Reg(PhysReg),
    /// Resides in a stack spill slot.
    Spill(SpillSlot),
    /// Temporary scratch location used solely during parallel-move cycle breaking.
    Scratch(RegClass),
}

impl Location {
    /// Returns the register class of this location.
    #[inline]
    pub const fn reg_class(self) -> RegClass {
        match self {
            Location::Reg(r) => r.class,
            Location::Spill(s) => s.class,
            Location::Scratch(c) => c,
        }
    }

    /// Returns true if this location is a physical register.
    #[inline]
    pub const fn is_reg(self) -> bool {
        matches!(self, Location::Reg(_))
    }

    /// Returns true if this location is a spill slot.
    #[inline]
    pub const fn is_spill(self) -> bool {
        matches!(self, Location::Spill(_))
    }
}

impl fmt::Display for Location {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Location::Reg(r) => write!(f, "{r}"),
            Location::Spill(s) => write!(f, "{s}"),
            Location::Scratch(RegClass::Gp) => f.write_str("scratch_g"),
            Location::Scratch(RegClass::Fp) => f.write_str("scratch_f"),
        }
    }
}

/// Half-open program-point interval `[start, end)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LiveRange {
    pub start: ProgramPoint,
    pub end: ProgramPoint,
}

impl LiveRange {
    /// Creates a new half-open live range `[start, end)`.
    #[inline]
    pub const fn new(start: ProgramPoint, end: ProgramPoint) -> Self {
        Self { start, end }
    }

    /// Returns true if `pt` lies inside `[start, end)`.
    #[inline]
    pub const fn contains(self, pt: ProgramPoint) -> bool {
        self.start.0 <= pt.0 && pt.0 < self.end.0
    }

    /// Returns true if two half-open ranges overlap.
    #[inline]
    pub const fn overlaps(self, other: Self) -> bool {
        self.start.0 < other.end.0 && other.start.0 < self.end.0
    }

    /// Returns the earliest intersection point of two ranges, if any.
    #[inline]
    pub const fn first_intersection(self, other: Self) -> Option<ProgramPoint> {
        if self.overlaps(other) {
            let s = if self.start.0 >= other.start.0 {
                self.start
            } else {
                other.start
            };
            Some(s)
        } else {
            None
        }
    }
}

/// A recorded use or definition point inside a `LiveInterval`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct UsePosition {
    pub pos: ProgramPoint,
    /// True if this use is in a loop body (higher weight for register preference).
    pub in_loop: bool,
}

/// Exact live interval of an `SsaValue`, consisting of sorted disjoint `LiveRange` segments.
#[derive(Debug, Clone)]
pub struct LiveInterval {
    /// SSA value represented by this interval.
    pub value: SsaValue,
    /// Register bank required by this value's static type.
    pub class: RegClass,
    /// Sorted, non-overlapping, merged half-open live ranges.
    pub ranges: Vec<LiveRange>,
    /// Sorted use positions of this value.
    pub uses: Vec<UsePosition>,
    /// Loop-depth weighted spill cost (higher = more expensive to spill).
    pub spill_weight: u64,
}

impl LiveInterval {
    /// Creates an empty live interval for `value`.
    pub fn new(value: SsaValue, class: RegClass) -> Self {
        Self {
            value,
            class,
            ranges: Vec::new(),
            uses: Vec::new(),
            spill_weight: 1,
        }
    }

    /// Adds `[start, end)` and coalesces overlapping or adjacent segments.
    pub fn add_range(&mut self, start: ProgramPoint, end: ProgramPoint) {
        if start.0 >= end.0 {
            return;
        }
        self.ranges.push(LiveRange::new(start, end));
        self.normalize_ranges();
    }

    /// Shortens the first range's start to `new_start` (used when encountering the def point).
    pub fn set_from(&mut self, new_start: ProgramPoint) {
        if let Some(first) = self.ranges.first_mut() {
            if new_start.0 < first.end.0 {
                first.start = new_start;
            } else {
                first.start = new_start;
                first.end = new_start.next();
            }
            self.normalize_ranges();
        } else {
            self.ranges.push(LiveRange::new(new_start, new_start.next()));
        }
    }

    /// Sorts and merges overlapping or adjacent `LiveRange`s.
    pub fn normalize_ranges(&mut self) {
        if self.ranges.len() <= 1 {
            return;
        }
        self.ranges.sort_by_key(|r| (r.start, r.end));
        let mut merged: Vec<LiveRange> = Vec::with_capacity(self.ranges.len());
        for r in self.ranges.drain(..) {
            if let Some(last) = merged.last_mut()
                && r.start.0 <= last.end.0
            {
                if r.end.0 > last.end.0 {
                    last.end = r.end;
                }
                continue;
            }
            merged.push(r);
        }
        self.ranges = merged;
    }

    /// Returns the overall start program point of this interval.
    #[inline]
    pub fn start(&self) -> ProgramPoint {
        self.ranges
            .first()
            .map_or(ProgramPoint(0), |r| r.start)
    }

    /// Returns the overall exclusive end program point of this interval.
    #[inline]
    pub fn end(&self) -> ProgramPoint {
        self.ranges.last().map_or(ProgramPoint(0), |r| r.end)
    }

    /// Returns true if `pt` is covered by any range in this interval.
    pub fn covers(&self, pt: ProgramPoint) -> bool {
        self.ranges.iter().any(|r| r.contains(pt))
    }

    /// Returns the earliest program point where `self` and `other` overlap, if any.
    pub fn first_intersection(&self, other: &Self) -> Option<ProgramPoint> {
        let mut i = 0;
        let mut j = 0;
        while i < self.ranges.len() && j < other.ranges.len() {
            let a = self.ranges[i];
            let b = other.ranges[j];
            if let Some(pt) = a.first_intersection(b) {
                return Some(pt);
            }
            if a.end.0 <= b.start.0 {
                i += 1;
            } else {
                j += 1;
            }
        }
        None
    }

    /// Returns true if `self` and `other` overlap at any program point.
    #[inline]
    pub fn interferes_with(&self, other: &Self) -> bool {
        self.first_intersection(other).is_some()
    }

    /// Returns the earliest use position at or after `after`, if any.
    pub fn next_use_after(&self, after: ProgramPoint) -> Option<ProgramPoint> {
        self.uses
            .iter()
            .find(|u| u.pos.0 >= after.0)
            .map(|u| u.pos)
    }
}

/// Linearized block order and exact program-point numbering for an `SsaFunction`.
#[derive(Debug, Clone)]
pub struct ProgramOrder {
    /// Reachable blocks in loop-contiguous linearized order.
    pub blocks: Vec<BlockId>,
    /// Start and exclusive end program points `(start, end)` for each `BlockId`.
    pub block_bounds: HashMap<BlockId, (ProgramPoint, ProgramPoint)>,
    /// Early (use) program point for each non-phi instruction `(BlockId, inst_idx)`.
    pub inst_points: HashMap<(BlockId, usize), ProgramPoint>,
    /// Terminator program point for each reachable `BlockId`.
    pub term_points: HashMap<BlockId, ProgramPoint>,
    /// Total number of program points allocated.
    pub max_point: ProgramPoint,
}

impl ProgramOrder {
    /// Computes a loop-contiguous block order and assigns two program points per instruction.
    pub fn compute(func: &SsaFunction, dom_tree: &DominatorTree, loop_forest: &LoopForest) -> Self {
        // Place loop bodies contiguously by ordering RPO blocks with a DFS that finishes
        // inner loops before moving to exit blocks.
        let n = func.blocks.len();
        let mut visited = vec![false; n];
        let mut order = Vec::with_capacity(dom_tree.rpo.len());

        // Use RPO index as tie-breaker so dominance order is respected as closely as possible.
        let mut ready: Vec<BlockId> = Vec::new();
        if dom_tree.is_reachable(func.entry) {
            ready.push(func.entry);
            visited[func.entry.index()] = true;
        }
        while let Some(bb) = ready.pop() {
            order.push(bb);
            let mut succs: Vec<BlockId> = func.blocks[bb.index()]
                .succs
                .iter()
                .copied()
                .filter(|&s| dom_tree.is_reachable(s) && !visited[s.index()])
                .collect();
            // Sort so higher-loop-depth successors are popped first (push lower depth first).
            succs.sort_by(|a, b| {
                loop_forest
                    .depth(*a)
                    .cmp(&loop_forest.depth(*b))
                    .then_with(|| dom_tree.rpo_index[b.index()].cmp(&dom_tree.rpo_index[a.index()]))
            });
            for s in succs {
                if !visited[s.index()] {
                    visited[s.index()] = true;
                    ready.push(s);
                }
            }
        }
        // Append any remaining reachable blocks (defensive).
        for &bb in &dom_tree.rpo {
            if !visited[bb.index()] {
                order.push(bb);
            }
        }

        let mut block_bounds = HashMap::with_capacity(order.len());
        let mut inst_points = HashMap::new();
        let mut term_points = HashMap::with_capacity(order.len());
        let mut cur = 0u32;

        for &bb in &order {
            let start = ProgramPoint(cur);
            // Reserve 2 points for block entry / phi definitions.
            cur += 2;
            let blk = &func.blocks[bb.index()];
            for (idx, inst) in blk.insts.iter().enumerate() {
                if inst.op.is_phi() {
                    inst_points.insert((bb, idx), start);
                } else {
                    let pt = ProgramPoint(cur);
                    inst_points.insert((bb, idx), pt);
                    cur += 2;
                }
            }
            let term_pt = ProgramPoint(cur);
            term_points.insert(bb, term_pt);
            cur += 2;
            let end = ProgramPoint(cur);
            block_bounds.insert(bb, (start, end));
        }

        Self {
            blocks: order,
            block_bounds,
            inst_points,
            term_points,
            max_point: ProgramPoint(cur),
        }
    }
}

/// Complete liveness and live-interval analysis output produced by `LiveIntervalBuilder`.
#[derive(Debug, Clone)]
pub struct LiveAnalysis {
    pub order: ProgramOrder,
    /// `live_in[bb]` = values live at the start of `bb` (including `bb`'s phi definitions).
    pub live_in: HashMap<BlockId, BTreeSet<SsaValue>>,
    /// `live_in_no_phi[bb]` = values live entering `bb` from predecessors (excluding `bb`'s phi defs).
    pub live_in_no_phi: HashMap<BlockId, BTreeSet<SsaValue>>,
    /// `live_out[bb]` = values live at the end of `bb` (including phi inputs for successors).
    pub live_out: HashMap<BlockId, BTreeSet<SsaValue>>,
    /// Computed `LiveInterval` for every defined value-producing `SsaValue`.
    pub intervals: HashMap<SsaValue, LiveInterval>,
    /// Move affinity pairs `(dst, src)` from `Copy` and `Phi` instructions for coalescing.
    pub move_affinities: Vec<(SsaValue, SsaValue, u64)>,
}

/// Builds exact multi-segment `LiveInterval`s across CFGs and loops via backward dataflow.
pub struct LiveIntervalBuilder;

impl LiveIntervalBuilder {
    /// Computes exact liveness sets and `LiveInterval`s for `func`.
    pub fn build(func: &SsaFunction) -> LiveAnalysis {
        let dom_tree = DominatorTree::compute(func);
        let loop_forest = LoopForest::compute(func, &dom_tree);
        let order = ProgramOrder::compute(func, &dom_tree, &loop_forest);
        let val_types = func.value_types();

        // Precompute per-block `use_before_def` and `non_phi_defs` and `phi_defs`.
        let mut use_before_def: HashMap<BlockId, BTreeSet<SsaValue>> = HashMap::new();
        let mut non_phi_defs: HashMap<BlockId, BTreeSet<SsaValue>> = HashMap::new();
        let mut phi_defs: HashMap<BlockId, BTreeSet<SsaValue>> = HashMap::new();

        for &bb in &order.blocks {
            let blk = &func.blocks[bb.index()];
            let mut ubd = BTreeSet::new();
            let mut npd = BTreeSet::new();
            let mut pd = BTreeSet::new();

            for inst in &blk.insts {
                if inst.op.is_phi() {
                    if let Some(res) = inst.result {
                        pd.insert(res);
                    }
                } else {
                    inst.op.visit_operands(|v| {
                        if !npd.contains(&v) && !pd.contains(&v) {
                            ubd.insert(v);
                        }
                    });
                    if let Some(res) = inst.result {
                        npd.insert(res);
                    }
                }
            }
            blk.terminator.visit_operands(|v| {
                if !npd.contains(&v) && !pd.contains(&v) {
                    ubd.insert(v);
                }
            });

            use_before_def.insert(bb, ubd);
            non_phi_defs.insert(bb, npd);
            phi_defs.insert(bb, pd);
        }

        // Backward iterative dataflow for `live_in_no_phi`, `live_in`, `live_out`.
        let mut live_in: HashMap<BlockId, BTreeSet<SsaValue>> = order
            .blocks
            .iter()
            .map(|&b| (b, BTreeSet::new()))
            .collect();
        let mut live_in_no_phi: HashMap<BlockId, BTreeSet<SsaValue>> = order
            .blocks
            .iter()
            .map(|&b| (b, BTreeSet::new()))
            .collect();
        let mut live_out: HashMap<BlockId, BTreeSet<SsaValue>> = order
            .blocks
            .iter()
            .map(|&b| (b, BTreeSet::new()))
            .collect();

        let mut changed = true;
        while changed {
            changed = false;
            for &bb in order.blocks.iter().rev() {
                let mut new_out = BTreeSet::new();
                for &succ in &func.blocks[bb.index()].succs {
                    if !dom_tree.is_reachable(succ) {
                        continue;
                    }
                    if let Some(lin) = live_in_no_phi.get(&succ) {
                        new_out.extend(lin.iter().copied());
                    }
                    // Add phi incoming values corresponding to edge `bb -> succ`.
                    for inst in func.blocks[succ.index()].phis() {
                        if let SsaOp::Phi(entries) = &inst.op {
                            for &(pred, val) in entries {
                                if pred == bb {
                                    new_out.insert(val);
                                }
                            }
                        }
                    }
                }

                let mut new_in_no_phi = use_before_def[&bb].clone();
                let npd = &non_phi_defs[&bb];
                let pd = &phi_defs[&bb];
                for &v in &new_out {
                    if !npd.contains(&v) && !pd.contains(&v) {
                        new_in_no_phi.insert(v);
                    }
                }
                let mut new_in = new_in_no_phi.clone();
                new_in.extend(pd.iter().copied());

                if new_out != live_out[&bb]
                    || new_in_no_phi != live_in_no_phi[&bb]
                    || new_in != live_in[&bb]
                {
                    live_out.insert(bb, new_out);
                    live_in_no_phi.insert(bb, new_in_no_phi);
                    live_in.insert(bb, new_in);
                    changed = true;
                }
            }
        }

        // Initialize LiveIntervals for all value-producing SSA values.
        let mut intervals: HashMap<SsaValue, LiveInterval> = HashMap::new();
        for (&val, &ty) in &val_types {
            if let Some(class) = ty.reg_class() {
                intervals.insert(val, LiveInterval::new(val, class));
            }
        }

        let mut move_affinities: Vec<(SsaValue, SsaValue, u64)> = Vec::new();

        // Build exact live ranges walking blocks in reverse linearized order.
        for &bb in order.blocks.iter().rev() {
            let (b_start, b_end) = order.block_bounds[&bb];
            let depth = loop_forest.depth(bb);
            let weight = 10u64.saturating_pow(depth.min(6));
            let in_loop = depth > 0;
            let blk = &func.blocks[bb.index()];

            // Values live-out span the entire block `[b_start, b_end)`.
            for &v in &live_out[&bb] {
                if let Some(iv) = intervals.get_mut(&v) {
                    iv.add_range(b_start, b_end);
                }
            }

            // Terminator operands.
            let term_pt = order.term_points[&bb];
            blk.terminator.visit_operands(|v| {
                if let Some(iv) = intervals.get_mut(&v) {
                    iv.add_range(b_start, term_pt.next());
                    iv.uses.push(UsePosition {
                        pos: term_pt,
                        in_loop,
                    });
                    iv.spill_weight = iv.spill_weight.saturating_add(weight);
                }
            });

            // Non-phi instructions in reverse order.
            for (idx, inst) in blk.insts.iter().enumerate().rev() {
                if inst.op.is_phi() {
                    continue;
                }
                let early = order.inst_points[&(bb, idx)];
                let late = early.next();

                if let Some(res) = inst.result
                    && let Some(iv) = intervals.get_mut(&res)
                {
                    iv.set_from(late);
                    iv.spill_weight = iv.spill_weight.saturating_add(weight);
                }

                inst.op.visit_operands(|v| {
                    if let Some(iv) = intervals.get_mut(&v) {
                        // Extend range up to `late` (exclusive), so `[start, late)` does not
                        // conflict with a result defined at `late`.
                        iv.add_range(b_start, late);
                        iv.uses.push(UsePosition {
                            pos: early,
                            in_loop,
                        });
                        iv.spill_weight = iv.spill_weight.saturating_add(weight);
                    }
                });

                if let (Some(res), SsaOp::Copy(src)) = (inst.result, &inst.op) {
                    move_affinities.push((res, *src, weight));
                }
            }

            // Phi definitions live starting at `b_start`.
            for inst in blk.phis() {
                if let Some(res) = inst.result {
                    if let Some(iv) = intervals.get_mut(&res) {
                        iv.add_range(b_start, b_start.next());
                        iv.spill_weight = iv.spill_weight.saturating_add(weight);
                    }
                    if let SsaOp::Phi(entries) = &inst.op {
                        for &(_, src) in entries {
                            if src != res {
                                move_affinities.push((res, src, weight));
                            }
                        }
                    }
                }
            }
        }

        // Sort use positions on every interval.
        for iv in intervals.values_mut() {
            iv.uses.sort();
            iv.uses.dedup();
            iv.normalize_ranges();
        }

        LiveAnalysis {
            order,
            live_in,
            live_in_no_phi,
            live_out,
            intervals,
            move_affinities,
        }
    }
}

/// A single parallel copy `dst <- src` (all parallel moves read simultaneously before writing).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ParallelMove {
    pub dst: Location,
    pub src: Location,
}

/// A single sequential machine move emitted by `ParallelMoveResolver`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeqMove {
    /// Copies `src` into `dst`.
    Move { src: Location, dst: Location },
    /// Swaps the contents of `a` and `b` without requiring a scratch register.
    Swap { a: Location, b: Location },
}

/// Resolves arbitrary sets of parallel moves (`dst_i <- src_i`) into an ordered sequence
/// of `SeqMove`s without clobbering cycles.
///
/// Handles chains, fan-out trees (multiple destinations reading one source), self-moves,
/// 2-cycles (`Swap`), and arbitrary k-cycles (via `Location::Scratch(class)`).
pub struct ParallelMoveResolver;

impl ParallelMoveResolver {
    /// Resolves `moves` into a cycle-safe sequence of `SeqMove`s.
    ///
    /// Precondition: all `dst` locations in `moves` are distinct (a valid parallel assignment).
    pub fn resolve(moves: &[ParallelMove]) -> Vec<SeqMove> {
        let mut pending: Vec<ParallelMove> = moves
            .iter()
            .copied()
            .filter(|m| m.src != m.dst)
            .collect();
        let mut seq = Vec::with_capacity(pending.len() + 2);

        while !pending.is_empty() {
            // Find a move whose destination is not read as a source by any other pending move.
            let ready_idx = pending
                .iter()
                .position(|cand| !pending.iter().any(|other| other.src == cand.dst));

            if let Some(idx) = ready_idx {
                let m = pending.swap_remove(idx);
                seq.push(SeqMove::Move {
                    src: m.src,
                    dst: m.dst,
                });
            } else {
                // Every remaining pending move is part of a cycle!
                // Check for a clean 2-cycle `(a <- b, b <- a)` where neither is read elsewhere.
                let mut handled_swap = false;
                for i in 0..pending.len() {
                    let m1 = pending[i];
                    if let Some(j) = pending
                        .iter()
                        .position(|m2| m2.dst == m1.src && m2.src == m1.dst)
                    {
                        let a = m1.dst;
                        let b = m1.src;
                        let a_read_elsewhere = pending
                            .iter()
                            .enumerate()
                            .any(|(k, m)| k != i && k != j && m.src == a);
                        let b_read_elsewhere = pending
                            .iter()
                            .enumerate()
                            .any(|(k, m)| k != i && k != j && m.src == b);
                        if !a_read_elsewhere && !b_read_elsewhere {
                            seq.push(SeqMove::Swap { a, b });
                            let (hi, lo) = if i > j { (i, j) } else { (j, i) };
                            pending.remove(hi);
                            pending.remove(lo);
                            handled_swap = true;
                            break;
                        }
                    }
                }
                if handled_swap {
                    continue;
                }

                // General k-cycle breaker: save `pending[0].dst` into `Scratch(class)`,
                // rewrite all pending reads of `pending[0].dst` to read from `Scratch(class)`.
                let victim_dst = pending[0].dst;
                let scratch = Location::Scratch(victim_dst.reg_class());
                seq.push(SeqMove::Move {
                    src: victim_dst,
                    dst: scratch,
                });
                for m in &mut pending {
                    if m.src == victim_dst {
                        m.src = scratch;
                    }
                }
            }
        }

        seq
    }

    /// Semantically verifies that executing `seq` sequentially produces the exact same final
    /// state on all `dst` locations as executing `parallel` simultaneously.
    pub fn verify(parallel: &[ParallelMove], seq: &[SeqMove]) -> bool {
        let mut all_locs: BTreeSet<Location> = BTreeSet::new();
        for m in parallel {
            all_locs.insert(m.src);
            all_locs.insert(m.dst);
        }
        // Assign each distinct location a unique sentinel integer.
        let mut initial: HashMap<Location, u64> = HashMap::new();
        for (idx, loc) in all_locs.iter().enumerate() {
            initial.insert(*loc, (idx as u64) + 1000);
        }

        // Parallel semantics.
        let mut expected = initial.clone();
        for m in parallel {
            let val = initial[&m.src];
            expected.insert(m.dst, val);
        }

        // Sequential semantics.
        let mut actual = initial;
        for step in seq {
            match *step {
                SeqMove::Move { src, dst } => {
                    let Some(&val) = actual.get(&src) else {
                        return false;
                    };
                    actual.insert(dst, val);
                }
                SeqMove::Swap { a, b } => {
                    let Some(&va) = actual.get(&a) else {
                        return false;
                    };
                    let Some(&vb) = actual.get(&b) else {
                        return false;
                    };
                    actual.insert(a, vb);
                    actual.insert(b, va);
                }
            }
        }

        for m in parallel {
            if actual.get(&m.dst) != expected.get(&m.dst) {
                return false;
            }
        }
        true
    }
}

/// Greedy interval-graph spill-slot coalescer that reuses stack slots for non-overlapping spills.
#[derive(Debug, Default)]
struct SpillSlotCoalescer {
    /// For each `(RegClass, slot_index)`, the list of live ranges currently occupying that slot.
    gp_slots: Vec<Vec<LiveRange>>,
    fp_slots: Vec<Vec<LiveRange>>,
}

impl SpillSlotCoalescer {
    fn alloc_slot(&mut self, class: RegClass, ranges: &[LiveRange], enable_coalescing: bool) -> SpillSlot {
        let slots = match class {
            RegClass::Gp => &mut self.gp_slots,
            RegClass::Fp => &mut self.fp_slots,
        };
        if enable_coalescing {
            for (idx, existing) in slots.iter_mut().enumerate() {
                let conflict = existing
                    .iter()
                    .any(|er| ranges.iter().any(|nr| er.overlaps(*nr)));
                if !conflict {
                    existing.extend_from_slice(ranges);
                    return SpillSlot::new(class, idx as u32);
                }
            }
        }
        let idx = slots.len() as u32;
        slots.push(ranges.to_vec());
        SpillSlot::new(class, idx)
    }

    fn gp_count(&self) -> u32 {
        self.gp_slots.len() as u32
    }

    fn fp_count(&self) -> u32 {
        self.fp_slots.len() as u32
    }
}

/// One assigned storage segment `[start, end) -> location` for an `SsaValue`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AllocSegment {
    pub start: ProgramPoint,
    pub end: ProgramPoint,
    pub location: Location,
}

/// Statistics reported by a register allocator run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RegAllocStats {
    pub total_values: usize,
    pub gp_regs_used: usize,
    pub fp_regs_used: usize,
    pub gp_spill_slots: u32,
    pub fp_spill_slots: u32,
    pub spilled_values: usize,
    pub split_count: usize,
    pub coalesced_moves: usize,
    pub edge_moves_emitted: usize,
    pub point_moves_emitted: usize,
}

/// Interference / consistency error reported by `AllocationResult::verify_allocation`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AllocVerifyError {
    /// A live value has no allocation covering a program point in its interval.
    MissingAllocation { value: SsaValue, point: ProgramPoint },
    /// Two simultaneously live values were assigned the exact same physical register or spill slot.
    Interference {
        val_a: SsaValue,
        val_b: SsaValue,
        location: Location,
        point: ProgramPoint,
    },
    /// A register index exceeded `RegAllocConfig::num_regs`.
    RegisterOutOfBounds { value: SsaValue, reg: PhysReg },
    /// Location class does not match value's `RegClass`.
    ClassMismatch {
        value: SsaValue,
        expected: RegClass,
        actual: RegClass,
    },
}

/// Complete register allocation result usable by codegen or `AllocatedMachine`.
#[derive(Debug, Clone)]
pub struct AllocationResult {
    /// Linearized program order used during allocation.
    pub order: ProgramOrder,
    /// Per-value sorted non-overlapping location segments.
    pub segments: HashMap<SsaValue, Vec<AllocSegment>>,
    /// Sequential split moves to execute immediately before `ProgramPoint`.
    pub point_moves: BTreeMap<ProgramPoint, Vec<SeqMove>>,
    /// Sequential edge moves (phi + split reconciliation) to execute on CFG edge `(pred, succ)`.
    pub edge_moves: HashMap<(BlockId, BlockId), Vec<SeqMove>>,
    /// Allocation statistics.
    pub stats: RegAllocStats,
}

impl AllocationResult {
    /// Looks up the assigned `Location` of `val` at `point`.
    pub fn location_at(&self, val: SsaValue, point: ProgramPoint) -> Option<Location> {
        let segs = self.segments.get(&val)?;
        for seg in segs {
            if seg.start.0 <= point.0 && point.0 < seg.end.0 {
                return Some(seg.location);
            }
        }
        // Fallback: if querying at exact end boundary, return the last covering segment.
        segs.last().map(|s| s.location)
    }

    /// Returns the primary (initial) `Location` of `val`, if allocated.
    pub fn primary_location(&self, val: SsaValue) -> Option<Location> {
        self.segments
            .get(&val)
            .and_then(|s| s.first())
            .map(|seg| seg.location)
    }

    /// Verifies that no two simultaneously live values share a physical register or spill slot,
    /// every register is within `config` bounds, and every live range is covered.
    pub fn verify_allocation(
        &self,
        analysis: &LiveAnalysis,
        config: &RegAllocConfig,
    ) -> Result<(), Vec<AllocVerifyError>> {
        let mut errors = Vec::new();
        // Flatten `(location, range, value)` for overlap checking.
        let mut by_loc: HashMap<Location, Vec<(LiveRange, SsaValue)>> = HashMap::new();

        for (&val, iv) in &analysis.intervals {
            if iv.ranges.is_empty() {
                continue;
            }
            let Some(segs) = self.segments.get(&val) else {
                errors.push(AllocVerifyError::MissingAllocation {
                    value: val,
                    point: iv.start(),
                });
                continue;
            };

            for seg in segs {
                if seg.location.reg_class() != iv.class {
                    errors.push(AllocVerifyError::ClassMismatch {
                        value: val,
                        expected: iv.class,
                        actual: seg.location.reg_class(),
                    });
                }
                if let Location::Reg(r) = seg.location
                    && r.index >= config.num_regs(r.class)
                {
                    errors.push(AllocVerifyError::RegisterOutOfBounds {
                        value: val,
                        reg: r,
                    });
                }
            }

            // Intersect each live range of `iv` with `segs` to get exact occupied sub-ranges.
            for &lr in &iv.ranges {
                let mut covered_until = lr.start.0;
                for seg in segs {
                    let s = lr.start.0.max(seg.start.0);
                    let e = lr.end.0.min(seg.end.0);
                    if s < e {
                        if s == covered_until {
                            covered_until = e;
                        }
                        by_loc
                            .entry(seg.location)
                            .or_default()
                            .push((LiveRange::new(ProgramPoint(s), ProgramPoint(e)), val));
                    }
                }
                if covered_until < lr.end.0 {
                    errors.push(AllocVerifyError::MissingAllocation {
                        value: val,
                        point: ProgramPoint(covered_until),
                    });
                }
            }
        }

        // Sort intervals per location and check adjacent overlaps in O(N log N).
        for (loc, mut list) in by_loc {
            list.sort_by_key(|(r, v)| (r.start, r.end, *v));
            for i in 0..list.len() {
                let (r_a, val_a) = list[i];
                for &(r_b, val_b) in list.iter().skip(i + 1) {
                    if r_b.start.0 >= r_a.end.0 {
                        break;
                    }
                    if val_a != val_b
                        && let Some(pt) = r_a.first_intersection(r_b)
                    {
                        errors.push(AllocVerifyError::Interference {
                            val_a,
                            val_b,
                            location: loc,
                            point: pt,
                        });
                    }
                }
            }
        }

        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }
}

/// Shared helper to resolve CFG edge moves (phi deconstruction + split reconciliation)
/// using `ParallelMoveResolver`.
fn build_edge_moves(
    func: &SsaFunction,
    analysis: &LiveAnalysis,
    segments: &HashMap<SsaValue, Vec<AllocSegment>>,
) -> (HashMap<(BlockId, BlockId), Vec<SeqMove>>, usize) {
    let loc_at = |val: SsaValue, pt: ProgramPoint| -> Option<Location> {
        let segs = segments.get(&val)?;
        for s in segs {
            if s.start.0 <= pt.0 && pt.0 < s.end.0 {
                return Some(s.location);
            }
        }
        segs.last().map(|s| s.location)
    };

    let mut edge_moves: HashMap<(BlockId, BlockId), Vec<SeqMove>> = HashMap::new();
    let mut total_emitted = 0usize;

    for &pred in &analysis.order.blocks {
        let (_, pred_end) = analysis.order.block_bounds[&pred];
        let pred_exit_pt = ProgramPoint(pred_end.0.saturating_sub(1));

        for &succ in &func.blocks[pred.index()].succs {
            let Some(&(succ_start, _)) = analysis.order.block_bounds.get(&succ) else {
                continue;
            };

            let mut par_moves: Vec<ParallelMove> = Vec::new();
            let mut seen_dsts: HashSet<Location> = HashSet::new();

            // 1. Phi copies on edge `pred -> succ`.
            for inst in func.blocks[succ.index()].phis() {
                let Some(phi_res) = inst.result else {
                    continue;
                };
                let SsaOp::Phi(entries) = &inst.op else {
                    continue;
                };
                if let Some(&(_, in_val)) = entries.iter().find(|&&(p, _)| p == pred)
                    && let (Some(src_loc), Some(dst_loc)) =
                        (loc_at(in_val, pred_exit_pt), loc_at(phi_res, succ_start))
                    && src_loc != dst_loc
                    && seen_dsts.insert(dst_loc)
                {
                    par_moves.push(ParallelMove {
                        dst: dst_loc,
                        src: src_loc,
                    });
                }
            }

            // 2. Split-interval reconciliation for non-phi values live across `pred -> succ`.
            if let Some(live_in_np) = analysis.live_in_no_phi.get(&succ) {
                for &val in live_in_np {
                    if let (Some(src_loc), Some(dst_loc)) =
                        (loc_at(val, pred_exit_pt), loc_at(val, succ_start))
                        && src_loc != dst_loc
                        && seen_dsts.insert(dst_loc)
                    {
                        par_moves.push(ParallelMove {
                            dst: dst_loc,
                            src: src_loc,
                        });
                    }
                }
            }

            if !par_moves.is_empty() {
                let seq = ParallelMoveResolver::resolve(&par_moves);
                total_emitted += seq.len();
                edge_moves.insert((pred, succ), seq);
            }
        }
    }

    (edge_moves, total_emitted)
}

/// Linear-Scan Register Allocator with holes, interval splitting, and spill-slot coalescing
/// (Poletto-Sarkar / Wimmer-Mössenböck SSA linear scan).
pub struct LinearScanAllocator {
    pub config: RegAllocConfig,
}

impl LinearScanAllocator {
    /// Creates a new `LinearScanAllocator` with `config`.
    pub fn new(config: RegAllocConfig) -> Self {
        Self { config }
    }

    /// Runs linear-scan register allocation on `func`.
    pub fn allocate(&self, func: &SsaFunction) -> AllocationResult {
        let analysis = LiveIntervalBuilder::build(func);
        self.allocate_with_analysis(func, &analysis)
    }

    /// Runs linear-scan register allocation given precomputed `LiveAnalysis`.
    pub fn allocate_with_analysis(
        &self,
        func: &SsaFunction,
        analysis: &LiveAnalysis,
    ) -> AllocationResult {
        let mut segments: HashMap<SsaValue, Vec<AllocSegment>> = HashMap::new();
        let mut raw_point_moves: BTreeMap<ProgramPoint, Vec<ParallelMove>> = BTreeMap::new();
        let mut spill_coalescer = SpillSlotCoalescer::default();
        let mut stats = RegAllocStats {
            total_values: analysis.intervals.len(),
            ..RegAllocStats::default()
        };

        // Precompute block-start points so we only emit in-block split moves strictly inside blocks.
        let block_starts: HashSet<ProgramPoint> = analysis
            .order
            .block_bounds
            .values()
            .map(|&(s, _)| s)
            .collect();

        // Allocate GP and FP register classes independently.
        for class in [RegClass::Gp, RegClass::Fp] {
            let num_regs = self.config.num_regs(class) as usize;
            let mut unhandled: Vec<&LiveInterval> = analysis
                .intervals
                .values()
                .filter(|iv| iv.class == class && !iv.ranges.is_empty())
                .collect();
            unhandled.sort_by_key(|iv| (iv.start(), iv.end(), iv.value));

            // Track active and inactive register-allocated intervals: `(value, phys_reg, interval_ref)`.
            struct ActiveEntry<'a> {
                val: SsaValue,
                reg: PhysReg,
                iv: &'a LiveInterval,
            }

            let mut active: Vec<ActiveEntry<'_>> = Vec::new();
            let mut inactive: Vec<ActiveEntry<'_>> = Vec::new();
            let mut used_regs: HashSet<u16> = HashSet::new();

            for cur in unhandled {
                let pos = cur.start();

                // 1. Expire or move active intervals to inactive.
                let mut still_active = Vec::with_capacity(active.len());
                for entry in active.drain(..) {
                    if entry.iv.end().0 <= pos.0 {
                        // Handled (expired).
                    } else if !entry.iv.covers(pos) {
                        inactive.push(entry);
                    } else {
                        still_active.push(entry);
                    }
                }
                active = still_active;

                // 2. Expire or reactivate inactive intervals.
                let mut still_inactive = Vec::with_capacity(inactive.len());
                for entry in inactive.drain(..) {
                    if entry.iv.end().0 <= pos.0 {
                        // Handled (expired).
                    } else if entry.iv.covers(pos) {
                        active.push(entry);
                    } else {
                        still_inactive.push(entry);
                    }
                }
                inactive = still_inactive;

                if num_regs == 0 {
                    let slot = spill_coalescer.alloc_slot(
                        class,
                        &cur.ranges,
                        self.config.enable_coalescing,
                    );
                    segments.insert(
                        cur.value,
                        vec![AllocSegment {
                            start: cur.start(),
                            end: cur.end(),
                            location: Location::Spill(slot),
                        }],
                    );
                    stats.spilled_values += 1;
                    continue;
                }

                // 3. Try to find a free register (compute `free_until_pos[r]`).
                let mut free_until = vec![u32::MAX; num_regs];
                for entry in &active {
                    free_until[entry.reg.index as usize] = 0;
                }
                for entry in &inactive {
                    if let Some(inter) = cur.first_intersection(entry.iv) {
                        let slot = &mut free_until[entry.reg.index as usize];
                        if inter.0 < *slot {
                            *slot = inter.0;
                        }
                    }
                }

                let (best_reg_idx, best_free_until) = free_until
                    .iter()
                    .enumerate()
                    .max_by_key(|&(_, &fu)| fu)
                    .map(|(i, &fu)| (i, fu))
                    .unwrap_or((0, 0));

                if best_free_until >= cur.end().0 {
                    // Register is completely free for `cur`!
                    let reg = PhysReg {
                        class,
                        index: best_reg_idx as u16,
                    };
                    used_regs.insert(reg.index);
                    segments.insert(
                        cur.value,
                        vec![AllocSegment {
                            start: cur.start(),
                            end: cur.end(),
                            location: Location::Reg(reg),
                        }],
                    );
                    active.push(ActiveEntry {
                        val: cur.value,
                        reg,
                        iv: cur,
                    });
                    continue;
                }

                // 4. All registers blocked: try evicting/splitting an active interval whose
                //    next use is further than `cur`'s first use, otherwise spill `cur`.
                let mut next_use_pos = vec![u32::MAX; num_regs];
                let mut active_owner: Vec<Option<usize>> = vec![None; num_regs];
                for (a_idx, entry) in active.iter().enumerate() {
                    let nu = entry
                        .iv
                        .next_use_after(pos)
                        .map_or(u32::MAX - 1, |p| p.0);
                    let r = entry.reg.index as usize;
                    if nu < next_use_pos[r] {
                        next_use_pos[r] = nu;
                    }
                    active_owner[r] = Some(a_idx);
                }
                // Inactive intervals that intersect `cur` cannot be evicted mid-hole cleanly
                // without multi-split, so mark their registers as blocked if they intersect.
                for entry in &inactive {
                    if cur.first_intersection(entry.iv).is_some() {
                        next_use_pos[entry.reg.index as usize] = 0;
                        active_owner[entry.reg.index as usize] = None;
                    }
                }

                let cur_first_use = cur.next_use_after(pos).map_or(u32::MAX, |p| p.0);
                let mut best_evict: Option<(usize, usize, u32)> = None; // (reg_idx, active_idx, next_use)
                if self.config.enable_splitting {
                    for r in 0..num_regs {
                        if let Some(a_idx) = active_owner[r]
                            && next_use_pos[r] > cur_first_use
                            && best_evict.is_none_or(|(_, _, prev_nu)| next_use_pos[r] > prev_nu)
                        {
                            best_evict = Some((r, a_idx, next_use_pos[r]));
                        }
                    }
                }

                if let Some((reg_idx, a_idx, _)) = best_evict {
                    let victim = active.swap_remove(a_idx);
                    // Split `victim` at `pos`: `[victim.start, pos)` stays in `victim.reg`,
                    // `[pos, victim.end)` moves to a coalesced spill slot.
                    let tail_ranges: Vec<LiveRange> = victim
                        .iv
                        .ranges
                        .iter()
                        .filter_map(|r| {
                            if r.end.0 <= pos.0 {
                                None
                            } else {
                                Some(LiveRange::new(ProgramPoint(r.start.0.max(pos.0)), r.end))
                            }
                        })
                        .collect();
                    let spill_slot = spill_coalescer.alloc_slot(
                        class,
                        &tail_ranges,
                        self.config.enable_coalescing,
                    );
                    let spill_loc = Location::Spill(spill_slot);

                    if let Some(v_segs) = segments.get_mut(&victim.val)
                        && let Some(last) = v_segs.last_mut()
                        && last.start.0 < pos.0
                        && pos.0 < last.end.0
                    {
                        let old_end = last.end;
                        last.end = pos;
                        v_segs.push(AllocSegment {
                            start: pos,
                            end: old_end,
                            location: spill_loc,
                        });
                    }

                    // If `pos` is strictly inside a basic block and `victim` was live at `pos - 1`,
                    // emit a split move right before `pos`.
                    if !block_starts.contains(&pos)
                        && pos.0 > 0
                        && victim.iv.covers(ProgramPoint(pos.0 - 1))
                    {
                        raw_point_moves
                            .entry(pos)
                            .or_default()
                            .push(ParallelMove {
                                dst: spill_loc,
                                src: Location::Reg(victim.reg),
                            });
                    }

                    stats.split_count += 1;
                    stats.spilled_values += 1;

                    // Give `victim.reg` to `cur`.
                    let reg = PhysReg {
                        class,
                        index: reg_idx as u16,
                    };
                    used_regs.insert(reg.index);
                    segments.insert(
                        cur.value,
                        vec![AllocSegment {
                            start: cur.start(),
                            end: cur.end(),
                            location: Location::Reg(reg),
                        }],
                    );
                    active.push(ActiveEntry {
                        val: cur.value,
                        reg,
                        iv: cur,
                    });
                } else {
                    // Spill `cur` directly to a coalesced stack spill slot.
                    let slot = spill_coalescer.alloc_slot(
                        class,
                        &cur.ranges,
                        self.config.enable_coalescing,
                    );
                    segments.insert(
                        cur.value,
                        vec![AllocSegment {
                            start: cur.start(),
                            end: cur.end(),
                            location: Location::Spill(slot),
                        }],
                    );
                    stats.spilled_values += 1;
                }
            }

            match class {
                RegClass::Gp => stats.gp_regs_used = used_regs.len(),
                RegClass::Fp => stats.fp_regs_used = used_regs.len(),
            }
        }

        // Resolve in-block split point moves with ParallelMoveResolver.
        let mut point_moves: BTreeMap<ProgramPoint, Vec<SeqMove>> = BTreeMap::new();
        for (pt, par) in raw_point_moves {
            let seq = ParallelMoveResolver::resolve(&par);
            stats.point_moves_emitted += seq.len();
            point_moves.insert(pt, seq);
        }

        // Resolve CFG edge moves (phi + split reconciliation).
        let (edge_moves, edge_count) = build_edge_moves(func, analysis, &segments);
        stats.edge_moves_emitted = edge_count;
        stats.gp_spill_slots = spill_coalescer.gp_count();
        stats.fp_spill_slots = spill_coalescer.fp_count();

        AllocationResult {
            order: analysis.order.clone(),
            segments,
            point_moves,
            edge_moves,
            stats,
        }
    }
}

/// Interference graph for Chaitin-Briggs graph-coloring register allocation.
#[derive(Debug, Clone)]
pub struct InterferenceGraph {
    /// Nodes (SSA values in this register class).
    pub nodes: Vec<SsaValue>,
    /// Map from `SsaValue` to dense node index `0..nodes.len()`.
    pub node_index: HashMap<SsaValue, usize>,
    /// Symmetric adjacency sets.
    pub adj: Vec<HashSet<usize>>,
    /// Loop-weighted spill cost per node.
    pub spill_weight: Vec<u64>,
}

impl InterferenceGraph {
    /// Builds the exact interference graph for all intervals in `class`.
    pub fn build(analysis: &LiveAnalysis, class: RegClass) -> Self {
        let mut ivs: Vec<&LiveInterval> = analysis
            .intervals
            .values()
            .filter(|iv| iv.class == class && !iv.ranges.is_empty())
            .collect();
        ivs.sort_by_key(|iv| (iv.start(), iv.value));

        let n = ivs.len();
        let mut nodes = Vec::with_capacity(n);
        let mut node_index = HashMap::with_capacity(n);
        let mut spill_weight = Vec::with_capacity(n);
        for (i, iv) in ivs.iter().enumerate() {
            nodes.push(iv.value);
            node_index.insert(iv.value, i);
            spill_weight.push(iv.spill_weight.max(1));
        }

        let mut adj = vec![HashSet::new(); n];
        for i in 0..n {
            let end_i = ivs[i].end().0;
            for j in (i + 1)..n {
                if ivs[j].start().0 >= end_i {
                    break;
                }
                if ivs[i].interferes_with(ivs[j]) {
                    adj[i].insert(j);
                    adj[j].insert(i);
                }
            }
        }

        Self {
            nodes,
            node_index,
            adj,
            spill_weight,
        }
    }
}

/// Chaitin-Briggs / Iterated Register Coalescing Graph-Coloring Register Allocator.
///
/// Phases per register bank (`Gp`, `Fp`):
/// 1. Build exact `InterferenceGraph` from `LiveAnalysis`.
/// 2. Conservative Briggs move coalescing on `Copy` and `Phi` affinities (merging non-interfering
///    nodes whose combined neighborhood has `< K` high-degree neighbors).
/// 3. Simplify worklist (remove nodes with `degree < K`) & Potential-Spill selection
///    (choose node minimizing `spill_weight / degree`).
/// 4. Select phase (pop stack, assign lowest available color `0..K`, or spill to a coalesced
///    `SpillSlot` if all `K` colors are taken by colored neighbors).
/// 5. Resolve phi-edge parallel moves via `ParallelMoveResolver`.
pub struct GraphColoringAllocator {
    pub config: RegAllocConfig,
}

impl GraphColoringAllocator {
    /// Creates a new `GraphColoringAllocator` with `config`.
    pub fn new(config: RegAllocConfig) -> Self {
        Self { config }
    }

    /// Runs graph-coloring register allocation on `func`.
    pub fn allocate(&self, func: &SsaFunction) -> AllocationResult {
        let analysis = LiveIntervalBuilder::build(func);
        self.allocate_with_analysis(func, &analysis)
    }

    /// Runs graph-coloring register allocation given precomputed `LiveAnalysis`.
    pub fn allocate_with_analysis(
        &self,
        func: &SsaFunction,
        analysis: &LiveAnalysis,
    ) -> AllocationResult {
        let mut segments: HashMap<SsaValue, Vec<AllocSegment>> = HashMap::new();
        let mut spill_coalescer = SpillSlotCoalescer::default();
        let mut stats = RegAllocStats {
            total_values: analysis.intervals.len(),
            ..RegAllocStats::default()
        };

        for class in [RegClass::Gp, RegClass::Fp] {
            let k = self.config.num_regs(class) as usize;
            let mut graph = InterferenceGraph::build(analysis, class);
            let n = graph.nodes.len();
            if n == 0 {
                continue;
            }

            // Disjoint-set union for conservative Briggs move coalescing.
            let mut parent: Vec<usize> = (0..n).collect();
            let find = |parent: &mut [usize], mut x: usize| -> usize {
                while parent[x] != x {
                    parent[x] = parent[parent[x]];
                    x = parent[x];
                }
                x
            };

            let mut removed = vec![false; n];

            // Phase 1: Conservative Briggs move coalescing.
            if self.config.enable_coalescing && k > 0 {
                let mut moves: Vec<(usize, usize, u64)> = analysis
                    .move_affinities
                    .iter()
                    .filter_map(|&(a, b, w)| {
                        let &ia = graph.node_index.get(&a)?;
                        let &ib = graph.node_index.get(&b)?;
                        if ia != ib {
                            Some((ia, ib, w))
                        } else {
                            None
                        }
                    })
                    .collect();
                // Coalesce highest-weight (innermost loop) moves first.
                moves.sort_by_key(|a| std::cmp::Reverse(a.2));

                for (u_raw, v_raw, _) in moves {
                    let u = find(&mut parent, u_raw);
                    let v = find(&mut parent, v_raw);
                    if u == v || graph.adj[u].contains(&v) {
                        continue;
                    }
                    // Briggs criterion: combined neighbors with degree >= K must be < K.
                    let mut union_neighbors: HashSet<usize> =
                        HashSet::with_capacity(graph.adj[u].len() + graph.adj[v].len());
                    for &nb in &graph.adj[u] {
                        if !removed[nb] {
                            union_neighbors.insert(nb);
                        }
                    }
                    for &nb in &graph.adj[v] {
                        if !removed[nb] {
                            union_neighbors.insert(nb);
                        }
                    }
                    let high_deg = union_neighbors
                        .iter()
                        .filter(|&&nb| {
                            let d = graph.adj[nb].len();
                            let adj_both = graph.adj[nb].contains(&u) && graph.adj[nb].contains(&v);
                            let eff_d = if adj_both { d - 1 } else { d };
                            eff_d >= k
                        })
                        .count();

                    if high_deg < k {
                        // Merge `v` into `u`.
                        parent[v] = u;
                        removed[v] = true;
                        graph.spill_weight[u] =
                            graph.spill_weight[u].saturating_add(graph.spill_weight[v]);
                        let v_nbs: Vec<usize> = graph.adj[v].drain().collect();
                        for nb in v_nbs {
                            graph.adj[nb].remove(&v);
                            if nb != u && !removed[nb] {
                                graph.adj[nb].insert(u);
                                graph.adj[u].insert(nb);
                            }
                        }
                        stats.coalesced_moves += 1;
                    }
                }
            }

            // Phase 2: Simplify & Potential Spill onto the Chaitin-Briggs select stack.
            let active_nodes: Vec<usize> = (0..n).filter(|&i| !removed[i]).collect();
            let mut deg: Vec<usize> = (0..n).map(|i| graph.adj[i].len()).collect();
            let mut on_stack = vec![false; n];
            let mut select_stack: Vec<usize> = Vec::with_capacity(active_nodes.len());

            let remaining_total = active_nodes.len();
            while select_stack.len() < remaining_total {
                // Find a low-degree node (`deg < k`).
                let low = active_nodes
                    .iter()
                    .copied()
                    .find(|&u| !on_stack[u] && deg[u] < k);

                let chosen = if let Some(u) = low {
                    u
                } else {
                    // Spill candidate: minimize `spill_weight / max(deg, 1)`.
                    active_nodes
                        .iter()
                        .copied()
                        .filter(|&u| !on_stack[u])
                        .min_by(|&a, &b| {
                            let score_a =
                                (graph.spill_weight[a] as f64) / (deg[a].max(1) as f64);
                            let score_b =
                                (graph.spill_weight[b] as f64) / (deg[b].max(1) as f64);
                            score_a
                                .total_cmp(&score_b)
                                .then_with(|| deg[b].cmp(&deg[a]))
                                .then_with(|| a.cmp(&b))
                        })
                        .expect("non-empty active node set")
                };

                on_stack[chosen] = true;
                select_stack.push(chosen);
                for &nb in &graph.adj[chosen] {
                    if !on_stack[nb] && !removed[nb] {
                        deg[nb] = deg[nb].saturating_sub(1);
                    }
                }
            }

            // Phase 3: Select colors (or spill to coalesced stack slots).
            let mut rep_color: HashMap<usize, Location> = HashMap::with_capacity(remaining_total);
            let mut used_regs: HashSet<u16> = HashSet::new();

            // Pre-group coalesced members per representative so spilled reps reserve all member ranges.
            let mut rep_members: HashMap<usize, Vec<SsaValue>> = HashMap::new();
            for i in 0..n {
                let r = find(&mut parent, i);
                rep_members.entry(r).or_default().push(graph.nodes[i]);
            }

            while let Some(u) = select_stack.pop() {
                let mut forbidden = vec![false; k];
                for &nb in &graph.adj[u] {
                    let nb_rep = find(&mut parent, nb);
                    if let Some(&Location::Reg(r)) = rep_color.get(&nb_rep)
                        && (r.index as usize) < k
                    {
                        forbidden[r.index as usize] = true;
                    }
                }

                if let Some(free_idx) = forbidden.iter().position(|&used| !used) {
                    let reg = PhysReg {
                        class,
                        index: free_idx as u16,
                    };
                    used_regs.insert(reg.index);
                    rep_color.insert(u, Location::Reg(reg));
                } else {
                    // All K registers taken by neighbors -> spill this equivalence class.
                    let mut combined_ranges = Vec::new();
                    if let Some(members) = rep_members.get(&u) {
                        for &val in members {
                            if let Some(iv) = analysis.intervals.get(&val) {
                                combined_ranges.extend_from_slice(&iv.ranges);
                            }
                        }
                    }
                    let slot = spill_coalescer.alloc_slot(
                        class,
                        &combined_ranges,
                        self.config.enable_coalescing,
                    );
                    rep_color.insert(u, Location::Spill(slot));
                    stats.spilled_values += rep_members.get(&u).map_or(1, Vec::len);
                }
            }

            // Map every original node to its representative's assigned location.
            for i in 0..n {
                let val = graph.nodes[i];
                let rep = find(&mut parent, i);
                let loc = rep_color[&rep];
                if let Some(iv) = analysis.intervals.get(&val) {
                    segments.insert(
                        val,
                        vec![AllocSegment {
                            start: iv.start(),
                            end: iv.end(),
                            location: loc,
                        }],
                    );
                }
            }

            match class {
                RegClass::Gp => stats.gp_regs_used = used_regs.len(),
                RegClass::Fp => stats.fp_regs_used = used_regs.len(),
            }
        }

        let (edge_moves, edge_count) = build_edge_moves(func, analysis, &segments);
        stats.edge_moves_emitted = edge_count;
        stats.gp_spill_slots = spill_coalescer.gp_count();
        stats.fp_spill_slots = spill_coalescer.fp_count();

        AllocationResult {
            order: analysis.order.clone(),
            segments,
            point_moves: BTreeMap::new(),
            edge_moves,
            stats,
        }
    }
}

// ============================================================================
// Section 6: Reference SSA Interpreter, Allocated Machine & Differential Fuzzer
// ============================================================================

/// Mutable TypedArray memory state shared by `SsaInterpreter` and `AllocatedMachine`.
#[derive(Debug, Clone, Default)]
pub struct MemoryState {
    /// `Int32Array` buffers keyed by array ID.
    pub i32_arrays: BTreeMap<u32, Vec<i32>>,
    /// `Float64Array` buffers keyed by array ID.
    pub f64_arrays: BTreeMap<u32, Vec<f64>>,
}

impl MemoryState {
    /// Creates an empty memory state.
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts an `Int32Array` buffer under `id`.
    pub fn with_i32_array(mut self, id: u32, data: Vec<i32>) -> Self {
        self.i32_arrays.insert(id, data);
        self
    }

    /// Inserts a `Float64Array` buffer under `id`.
    pub fn with_f64_array(mut self, id: u32, data: Vec<f64>) -> Self {
        self.f64_arrays.insert(id, data);
        self
    }

    /// Returns the length of array `id` (checking i32 arrays then f64 arrays).
    pub fn array_len(&self, id: u32) -> Result<i32, TrapReason> {
        if let Some(a) = self.i32_arrays.get(&id) {
            return Ok(a.len() as i32);
        }
        if let Some(a) = self.f64_arrays.get(&id) {
            return Ok(a.len() as i32);
        }
        Err(TrapReason::InvalidArray)
    }

    /// Bit-exact equality comparison across all TypedArray buffers.
    pub fn bit_eq(&self, other: &Self) -> bool {
        if self.i32_arrays != other.i32_arrays {
            return false;
        }
        if self.f64_arrays.len() != other.f64_arrays.len() {
            return false;
        }
        for (k, a) in &self.f64_arrays {
            let Some(b) = other.f64_arrays.get(k) else {
                return false;
            };
            if a.len() != b.len() {
                return false;
            }
            for (&x, &y) in a.iter().zip(b.iter()) {
                if !(x.is_nan() && y.is_nan()) && x.to_bits() != y.to_bits() {
                    return false;
                }
            }
        }
        true
    }
}

/// Execution outcome of running an `SsaFunction` or allocated machine.
#[derive(Debug, Clone)]
pub enum ExecOutcome {
    /// Function returned normally with `value` and final `memory`.
    Returned {
        value: RuntimeVal,
        memory: MemoryState,
        steps: usize,
    },
    /// Function trapped with `reason`.
    Trapped {
        reason: TrapReason,
        steps: usize,
    },
    /// Execution exceeded the configured instruction step budget.
    StepLimitExceeded { steps: usize },
}

impl ExecOutcome {
    /// Bit-exact equivalence check between two execution outcomes.
    pub fn bit_eq(&self, other: &Self) -> bool {
        match (self, other) {
            (
                ExecOutcome::Returned {
                    value: va,
                    memory: ma,
                    ..
                },
                ExecOutcome::Returned {
                    value: vb,
                    memory: mb,
                    ..
                },
            ) => va.bit_eq(*vb) && ma.bit_eq(mb),
            (ExecOutcome::Trapped { reason: a, .. }, ExecOutcome::Trapped { reason: b, .. }) => {
                a == b
            }
            (ExecOutcome::StepLimitExceeded { .. }, ExecOutcome::StepLimitExceeded { .. }) => true,
            _ => false,
        }
    }
}

/// Evaluates a single non-phi `SsaOp` given a closure that fetches operand `RuntimeVal`s.
fn eval_ssa_op(
    op: &SsaOp,
    params: &[RuntimeVal],
    mem: &mut MemoryState,
    mut read: impl FnMut(SsaValue) -> RuntimeVal,
) -> Result<RuntimeVal, TrapReason> {
    let as_i32 = |v: RuntimeVal| match v {
        RuntimeVal::I32(x) => x,
        _ => panic!("type error in interpreter: expected i32, got {v:?}"),
    };
    let as_i64 = |v: RuntimeVal| match v {
        RuntimeVal::I64(x) => x,
        _ => panic!("type error in interpreter: expected i64, got {v:?}"),
    };
    let as_f64 = |v: RuntimeVal| match v {
        RuntimeVal::F64(x) => x,
        _ => panic!("type error in interpreter: expected f64, got {v:?}"),
    };
    let as_bool = |v: RuntimeVal| match v {
        RuntimeVal::Bool(x) => x,
        _ => panic!("type error in interpreter: expected bool, got {v:?}"),
    };

    let val = match op {
        SsaOp::ConstI32(c) => RuntimeVal::I32(*c),
        SsaOp::ConstI64(c) => RuntimeVal::I64(*c),
        SsaOp::ConstF64(bits) => RuntimeVal::F64(f64::from_bits(*bits)),
        SsaOp::ConstBool(b) => RuntimeVal::Bool(*b),
        SsaOp::Param { index, ty } => params
            .get(*index as usize)
            .copied()
            .unwrap_or_else(|| RuntimeVal::zero_for(*ty)),
        SsaOp::Phi(_) => unreachable!("phis are handled at block transitions"),
        SsaOp::Copy(a) => read(*a),

        // -- I32 arithmetic --
        SsaOp::AddI32(a, b) => RuntimeVal::I32(as_i32(read(*a)).wrapping_add(as_i32(read(*b)))),
        SsaOp::SubI32(a, b) => RuntimeVal::I32(as_i32(read(*a)).wrapping_sub(as_i32(read(*b)))),
        SsaOp::MulI32(a, b) => RuntimeVal::I32(as_i32(read(*a)).wrapping_mul(as_i32(read(*b)))),
        SsaOp::DivI32(a, b) => {
            let va = as_i32(read(*a));
            let vb = as_i32(read(*b));
            if vb == 0 {
                return Err(TrapReason::DivByZero);
            }
            if va == i32::MIN && vb == -1 {
                return Err(TrapReason::IntOverflow);
            }
            RuntimeVal::I32(va.wrapping_div(vb))
        }
        SsaOp::RemI32(a, b) => {
            let va = as_i32(read(*a));
            let vb = as_i32(read(*b));
            if vb == 0 {
                return Err(TrapReason::DivByZero);
            }
            if va == i32::MIN && vb == -1 {
                return Err(TrapReason::IntOverflow);
            }
            RuntimeVal::I32(va.wrapping_rem(vb))
        }
        SsaOp::NegI32(a) => RuntimeVal::I32(as_i32(read(*a)).wrapping_neg()),
        SsaOp::AndI32(a, b) => RuntimeVal::I32(as_i32(read(*a)) & as_i32(read(*b))),
        SsaOp::OrI32(a, b) => RuntimeVal::I32(as_i32(read(*a)) | as_i32(read(*b))),
        SsaOp::XorI32(a, b) => RuntimeVal::I32(as_i32(read(*a)) ^ as_i32(read(*b))),
        SsaOp::ShlI32(a, b) => RuntimeVal::I32(as_i32(read(*a)).wrapping_shl(as_i32(read(*b)) as u32)),
        SsaOp::ShrI32(a, b) => RuntimeVal::I32(as_i32(read(*a)).wrapping_shr(as_i32(read(*b)) as u32)),
        SsaOp::UshrI32(a, b) => RuntimeVal::I32(
            ((as_i32(read(*a)) as u32).wrapping_shr(as_i32(read(*b)) as u32)) as i32,
        ),
        SsaOp::NotI32(a) => RuntimeVal::I32(!as_i32(read(*a))),

        // -- I64 arithmetic --
        SsaOp::AddI64(a, b) => RuntimeVal::I64(as_i64(read(*a)).wrapping_add(as_i64(read(*b)))),
        SsaOp::SubI64(a, b) => RuntimeVal::I64(as_i64(read(*a)).wrapping_sub(as_i64(read(*b)))),
        SsaOp::MulI64(a, b) => RuntimeVal::I64(as_i64(read(*a)).wrapping_mul(as_i64(read(*b)))),
        SsaOp::DivI64(a, b) => {
            let va = as_i64(read(*a));
            let vb = as_i64(read(*b));
            if vb == 0 {
                return Err(TrapReason::DivByZero);
            }
            if va == i64::MIN && vb == -1 {
                return Err(TrapReason::IntOverflow);
            }
            RuntimeVal::I64(va.wrapping_div(vb))
        }
        SsaOp::RemI64(a, b) => {
            let va = as_i64(read(*a));
            let vb = as_i64(read(*b));
            if vb == 0 {
                return Err(TrapReason::DivByZero);
            }
            if va == i64::MIN && vb == -1 {
                return Err(TrapReason::IntOverflow);
            }
            RuntimeVal::I64(va.wrapping_rem(vb))
        }
        SsaOp::NegI64(a) => RuntimeVal::I64(as_i64(read(*a)).wrapping_neg()),
        SsaOp::AndI64(a, b) => RuntimeVal::I64(as_i64(read(*a)) & as_i64(read(*b))),
        SsaOp::OrI64(a, b) => RuntimeVal::I64(as_i64(read(*a)) | as_i64(read(*b))),
        SsaOp::XorI64(a, b) => RuntimeVal::I64(as_i64(read(*a)) ^ as_i64(read(*b))),
        SsaOp::ShlI64(a, b) => RuntimeVal::I64(as_i64(read(*a)).wrapping_shl(as_i64(read(*b)) as u32)),
        SsaOp::ShrI64(a, b) => RuntimeVal::I64(as_i64(read(*a)).wrapping_shr(as_i64(read(*b)) as u32)),

        // -- F64 arithmetic --
        SsaOp::AddF64(a, b) => RuntimeVal::F64(as_f64(read(*a)) + as_f64(read(*b))),
        SsaOp::SubF64(a, b) => RuntimeVal::F64(as_f64(read(*a)) - as_f64(read(*b))),
        SsaOp::MulF64(a, b) => RuntimeVal::F64(as_f64(read(*a)) * as_f64(read(*b))),
        SsaOp::DivF64(a, b) => RuntimeVal::F64(as_f64(read(*a)) / as_f64(read(*b))),
        SsaOp::NegF64(a) => RuntimeVal::F64(-as_f64(read(*a))),
        SsaOp::AbsF64(a) => RuntimeVal::F64(as_f64(read(*a)).abs()),
        SsaOp::SqrtF64(a) => RuntimeVal::F64(as_f64(read(*a)).sqrt()),

        // -- Conversions --
        SsaOp::I32ToI64(a) => RuntimeVal::I64(as_i32(read(*a)) as i64),
        SsaOp::I64ToI32(a) => RuntimeVal::I32(as_i64(read(*a)) as i32),
        SsaOp::I32ToF64(a) => RuntimeVal::F64(as_i32(read(*a)) as f64),
        SsaOp::F64ToI32(a) => RuntimeVal::I32(as_f64(read(*a)) as i32),
        SsaOp::I64ToF64(a) => RuntimeVal::F64(as_i64(read(*a)) as f64),
        SsaOp::BoolToI32(a) => RuntimeVal::I32(i32::from(as_bool(read(*a)))),

        // -- Comparisons --
        SsaOp::EqI32(a, b) => RuntimeVal::Bool(as_i32(read(*a)) == as_i32(read(*b))),
        SsaOp::NeI32(a, b) => RuntimeVal::Bool(as_i32(read(*a)) != as_i32(read(*b))),
        SsaOp::LtI32(a, b) => RuntimeVal::Bool(as_i32(read(*a)) < as_i32(read(*b))),
        SsaOp::LeI32(a, b) => RuntimeVal::Bool(as_i32(read(*a)) <= as_i32(read(*b))),
        SsaOp::GtI32(a, b) => RuntimeVal::Bool(as_i32(read(*a)) > as_i32(read(*b))),
        SsaOp::GeI32(a, b) => RuntimeVal::Bool(as_i32(read(*a)) >= as_i32(read(*b))),
        SsaOp::UltI32(a, b) => {
            RuntimeVal::Bool((as_i32(read(*a)) as u32) < (as_i32(read(*b)) as u32))
        }
        SsaOp::UleI32(a, b) => {
            RuntimeVal::Bool((as_i32(read(*a)) as u32) <= (as_i32(read(*b)) as u32))
        }
        SsaOp::EqI64(a, b) => RuntimeVal::Bool(as_i64(read(*a)) == as_i64(read(*b))),
        SsaOp::NeI64(a, b) => RuntimeVal::Bool(as_i64(read(*a)) != as_i64(read(*b))),
        SsaOp::LtI64(a, b) => RuntimeVal::Bool(as_i64(read(*a)) < as_i64(read(*b))),
        SsaOp::LeI64(a, b) => RuntimeVal::Bool(as_i64(read(*a)) <= as_i64(read(*b))),
        SsaOp::EqF64(a, b) => RuntimeVal::Bool(as_f64(read(*a)) == as_f64(read(*b))),
        SsaOp::NeF64(a, b) => RuntimeVal::Bool(as_f64(read(*a)) != as_f64(read(*b))),
        SsaOp::LtF64(a, b) => RuntimeVal::Bool(as_f64(read(*a)) < as_f64(read(*b))),
        SsaOp::LeF64(a, b) => RuntimeVal::Bool(as_f64(read(*a)) <= as_f64(read(*b))),
        SsaOp::GtF64(a, b) => RuntimeVal::Bool(as_f64(read(*a)) > as_f64(read(*b))),
        SsaOp::GeF64(a, b) => RuntimeVal::Bool(as_f64(read(*a)) >= as_f64(read(*b))),
        SsaOp::NotBool(a) => RuntimeVal::Bool(!as_bool(read(*a))),
        SsaOp::AndBool(a, b) => RuntimeVal::Bool(as_bool(read(*a)) && as_bool(read(*b))),
        SsaOp::OrBool(a, b) => RuntimeVal::Bool(as_bool(read(*a)) || as_bool(read(*b))),
        SsaOp::Select {
            cond,
            then_val,
            else_val,
        } => {
            let c = as_bool(read(*cond));
            let t = read(*then_val);
            let e = read(*else_val);
            if c { t } else { e }
        }

        // -- TypedArray ops --
        SsaOp::ArrayLen { array } => RuntimeVal::I32(mem.array_len(*array)?),
        SsaOp::BoundsCheck { index, length, .. } => {
            let idx = as_i32(read(*index));
            let len = as_i32(read(*length));
            if idx < 0 || idx >= len {
                return Err(TrapReason::OutOfBounds);
            }
            RuntimeVal::Void
        }
        SsaOp::LoadElemI32 { array, index } => {
            let idx = as_i32(read(*index));
            let arr = mem.i32_arrays.get(array).ok_or(TrapReason::InvalidArray)?;
            if idx < 0 || (idx as usize) >= arr.len() {
                return Err(TrapReason::OutOfBounds);
            }
            RuntimeVal::I32(arr[idx as usize])
        }
        SsaOp::StoreElemI32 {
            array,
            index,
            value,
        } => {
            let idx = as_i32(read(*index));
            let val = as_i32(read(*value));
            let arr = mem
                .i32_arrays
                .get_mut(array)
                .ok_or(TrapReason::InvalidArray)?;
            if idx < 0 || (idx as usize) >= arr.len() {
                return Err(TrapReason::OutOfBounds);
            }
            arr[idx as usize] = val;
            RuntimeVal::Void
        }
        SsaOp::LoadElemF64 { array, index } => {
            let idx = as_i32(read(*index));
            let arr = mem.f64_arrays.get(array).ok_or(TrapReason::InvalidArray)?;
            if idx < 0 || (idx as usize) >= arr.len() {
                return Err(TrapReason::OutOfBounds);
            }
            RuntimeVal::F64(arr[idx as usize])
        }
        SsaOp::StoreElemF64 {
            array,
            index,
            value,
        } => {
            let idx = as_i32(read(*index));
            let val = as_f64(read(*value));
            let arr = mem
                .f64_arrays
                .get_mut(array)
                .ok_or(TrapReason::InvalidArray)?;
            if idx < 0 || (idx as usize) >= arr.len() {
                return Err(TrapReason::OutOfBounds);
            }
            arr[idx as usize] = val;
            RuntimeVal::Void
        }
        SsaOp::Call {
            callee,
            args,
            ret_ty,
            ..
        } => {
            // Deterministic pure/impure synthetic builtin hash for differential testing.
            let mut acc = (*callee as i32).wrapping_mul(31);
            for &arg in args {
                match read(arg) {
                    RuntimeVal::I32(x) => acc = acc.wrapping_mul(17).wrapping_add(x),
                    RuntimeVal::I64(x) => acc = acc.wrapping_mul(17).wrapping_add(x as i32),
                    RuntimeVal::F64(x) => acc = acc.wrapping_mul(17).wrapping_add(x as i32),
                    RuntimeVal::Bool(b) => acc = acc.wrapping_mul(17).wrapping_add(i32::from(b)),
                    RuntimeVal::Void => {}
                }
            }
            match ret_ty {
                SsaType::I32 => RuntimeVal::I32(acc),
                SsaType::I64 => RuntimeVal::I64(acc as i64),
                SsaType::F64 => RuntimeVal::F64(acc as f64),
                SsaType::Bool => RuntimeVal::Bool((acc & 1) != 0),
                SsaType::Void => RuntimeVal::Void,
            }
        }
    };
    Ok(val)
}

/// Reference SSA interpreter executing an `SsaFunction` directly on an infinite virtual value file.
#[derive(Debug, Clone)]
pub struct SsaInterpreter {
    /// Maximum number of instructions executed before aborting with `StepLimitExceeded`.
    pub step_limit: usize,
}

impl Default for SsaInterpreter {
    fn default() -> Self {
        Self {
            step_limit: 500_000,
        }
    }
}

impl SsaInterpreter {
    /// Creates an interpreter with a custom step budget.
    pub fn with_step_limit(step_limit: usize) -> Self {
        Self { step_limit }
    }

    /// Executes `func` with `params` and initial TypedArray `memory`.
    pub fn execute(
        &self,
        func: &SsaFunction,
        params: &[RuntimeVal],
        mut memory: MemoryState,
    ) -> ExecOutcome {
        let mut values: HashMap<SsaValue, RuntimeVal> =
            HashMap::with_capacity(func.next_value_id as usize);
        let mut cur_bb = func.entry;
        let mut prev_bb: Option<BlockId> = None;
        let mut steps = 0usize;

        loop {
            let blk = &func.blocks[cur_bb.index()];

            // 1. Evaluate all phi nodes simultaneously using `prev_bb`.
            if let Some(pred) = prev_bb {
                let mut phi_updates: Vec<(SsaValue, RuntimeVal)> = Vec::new();
                for inst in blk.phis() {
                    if let (Some(res), SsaOp::Phi(entries)) = (inst.result, &inst.op) {
                        let &(_, in_val) = entries
                            .iter()
                            .find(|&&(p, _)| p == pred)
                            .expect("phi missing incoming edge for predecessor");
                        let val = values[&in_val];
                        phi_updates.push((res, val));
                    }
                }
                for (res, val) in phi_updates {
                    values.insert(res, val);
                }
            }

            // 2. Execute non-phi instructions sequentially.
            for inst in blk.non_phis() {
                steps += 1;
                if steps > self.step_limit {
                    return ExecOutcome::StepLimitExceeded { steps };
                }
                match eval_ssa_op(&inst.op, params, &mut memory, |v| values[&v]) {
                    Ok(val) => {
                        if let Some(res) = inst.result {
                            values.insert(res, val);
                        }
                    }
                    Err(reason) => return ExecOutcome::Trapped { reason, steps },
                }
            }

            // 3. Evaluate terminator.
            steps += 1;
            if steps > self.step_limit {
                return ExecOutcome::StepLimitExceeded { steps };
            }
            let next_bb = match &blk.terminator {
                Terminator::Jump(t) => *t,
                Terminator::Branch {
                    cond,
                    then_bb,
                    else_bb,
                } => match values[cond] {
                    RuntimeVal::Bool(true) => *then_bb,
                    RuntimeVal::Bool(false) => *else_bb,
                    other => panic!("branch cond not bool: {other:?}"),
                },
                Terminator::Switch {
                    value,
                    cases,
                    default_bb,
                } => {
                    let v = match values[value] {
                        RuntimeVal::I32(x) => x,
                        other => panic!("switch value not i32: {other:?}"),
                    };
                    cases
                        .iter()
                        .find(|&&(k, _)| k == v)
                        .map_or(*default_bb, |&(_, bb)| bb)
                }
                Terminator::Return(opt) => {
                    let ret_val = opt.map_or(RuntimeVal::Void, |v| values[&v]);
                    return ExecOutcome::Returned {
                        value: ret_val,
                        memory,
                        steps,
                    };
                }
                Terminator::Trap(reason) => {
                    return ExecOutcome::Trapped {
                        reason: *reason,
                        steps,
                    };
                }
            };

            prev_bb = Some(cur_bb);
            cur_bb = next_bb;
        }
    }
}

/// Physical-register + spill-stack machine simulator that executes an `SsaFunction` strictly
/// through the `AllocationResult`'s finite `PhysReg` bank, `SpillSlot` stack, in-block split
/// moves (`point_moves`), and resolved CFG edge moves (`edge_moves`).
#[derive(Debug, Clone)]
pub struct AllocatedMachine {
    pub step_limit: usize,
}

impl Default for AllocatedMachine {
    fn default() -> Self {
        Self {
            step_limit: 500_000,
        }
    }
}

impl AllocatedMachine {
    /// Executes `func` using the physical registers and spill slots assigned by `alloc`.
    pub fn execute(
        &self,
        func: &SsaFunction,
        alloc: &AllocationResult,
        config: &RegAllocConfig,
        params: &[RuntimeVal],
        mut memory: MemoryState,
    ) -> ExecOutcome {
        let mut gp_regs = vec![RuntimeVal::I32(0); config.num_gp_regs as usize];
        let mut fp_regs = vec![RuntimeVal::F64(0.0); config.num_fp_regs as usize];
        let mut gp_spills = vec![RuntimeVal::I32(0); alloc.stats.gp_spill_slots as usize];
        let mut fp_spills = vec![RuntimeVal::F64(0.0); alloc.stats.fp_spill_slots as usize];
        let mut scratch_gp = RuntimeVal::I32(0);
        let mut scratch_fp = RuntimeVal::F64(0.0);

        let read_loc = |loc: Location,
                        gp_r: &[RuntimeVal],
                        fp_r: &[RuntimeVal],
                        gp_s: &[RuntimeVal],
                        fp_s: &[RuntimeVal],
                        sg: RuntimeVal,
                        sf: RuntimeVal|
         -> RuntimeVal {
            match loc {
                Location::Reg(PhysReg {
                    class: RegClass::Gp,
                    index,
                }) => gp_r[index as usize],
                Location::Reg(PhysReg {
                    class: RegClass::Fp,
                    index,
                }) => fp_r[index as usize],
                Location::Spill(SpillSlot {
                    class: RegClass::Gp,
                    index,
                }) => gp_s[index as usize],
                Location::Spill(SpillSlot {
                    class: RegClass::Fp,
                    index,
                }) => fp_s[index as usize],
                Location::Scratch(RegClass::Gp) => sg,
                Location::Scratch(RegClass::Fp) => sf,
            }
        };

        let write_loc = |loc: Location,
                         val: RuntimeVal,
                         gp_r: &mut [RuntimeVal],
                         fp_r: &mut [RuntimeVal],
                         gp_s: &mut [RuntimeVal],
                         fp_s: &mut [RuntimeVal],
                         sg: &mut RuntimeVal,
                         sf: &mut RuntimeVal| {
            match loc {
                Location::Reg(PhysReg {
                    class: RegClass::Gp,
                    index,
                }) => gp_r[index as usize] = val,
                Location::Reg(PhysReg {
                    class: RegClass::Fp,
                    index,
                }) => fp_r[index as usize] = val,
                Location::Spill(SpillSlot {
                    class: RegClass::Gp,
                    index,
                }) => gp_s[index as usize] = val,
                Location::Spill(SpillSlot {
                    class: RegClass::Fp,
                    index,
                }) => fp_s[index as usize] = val,
                Location::Scratch(RegClass::Gp) => *sg = val,
                Location::Scratch(RegClass::Fp) => *sf = val,
            }
        };

        let run_seq_moves = |moves: &[SeqMove],
                             gp_r: &mut [RuntimeVal],
                             fp_r: &mut [RuntimeVal],
                             gp_s: &mut [RuntimeVal],
                             fp_s: &mut [RuntimeVal],
                             sg: &mut RuntimeVal,
                             sf: &mut RuntimeVal| {
            for &mv in moves {
                match mv {
                    SeqMove::Move { src, dst } => {
                        let v = read_loc(src, gp_r, fp_r, gp_s, fp_s, *sg, *sf);
                        write_loc(dst, v, gp_r, fp_r, gp_s, fp_s, sg, sf);
                    }
                    SeqMove::Swap { a, b } => {
                        let va = read_loc(a, gp_r, fp_r, gp_s, fp_s, *sg, *sf);
                        let vb = read_loc(b, gp_r, fp_r, gp_s, fp_s, *sg, *sf);
                        write_loc(a, vb, gp_r, fp_r, gp_s, fp_s, sg, sf);
                        write_loc(b, va, gp_r, fp_r, gp_s, fp_s, sg, sf);
                    }
                }
            }
        };

        let mut cur_bb = func.entry;
        let mut steps = 0usize;

        loop {
            let blk = &func.blocks[cur_bb.index()];

            for (idx, inst) in blk.insts.iter().enumerate() {
                if inst.op.is_phi() {
                    // Phis were already materialized by `edge_moves` on the incoming edge.
                    continue;
                }
                steps += 1;
                if steps > self.step_limit {
                    return ExecOutcome::StepLimitExceeded { steps };
                }

                let early = alloc.order.inst_points[&(cur_bb, idx)];
                let late = early.next();

                // Execute any split moves scheduled before `early`.
                if let Some(mvs) = alloc.point_moves.get(&early) {
                    run_seq_moves(
                        mvs,
                        &mut gp_regs,
                        &mut fp_regs,
                        &mut gp_spills,
                        &mut fp_spills,
                        &mut scratch_gp,
                        &mut scratch_fp,
                    );
                }

                // Evaluate op reading operands from their `early` physical/spill locations.
                let eval_res = eval_ssa_op(&inst.op, params, &mut memory, |v| {
                    let loc = alloc
                        .location_at(v, early)
                        .expect("missing allocation for operand");
                    read_loc(
                        loc,
                        &gp_regs,
                        &fp_regs,
                        &gp_spills,
                        &fp_spills,
                        scratch_gp,
                        scratch_fp,
                    )
                });

                // Execute any split moves scheduled before `late` (saving evicted registers before write).
                if let Some(mvs) = alloc.point_moves.get(&late) {
                    run_seq_moves(
                        mvs,
                        &mut gp_regs,
                        &mut fp_regs,
                        &mut gp_spills,
                        &mut fp_spills,
                        &mut scratch_gp,
                        &mut scratch_fp,
                    );
                }

                match eval_res {
                    Ok(val) => {
                        if let Some(res) = inst.result
                            && let Some(dst_loc) = alloc.location_at(res, late)
                        {
                            write_loc(
                                dst_loc,
                                val,
                                &mut gp_regs,
                                &mut fp_regs,
                                &mut gp_spills,
                                &mut fp_spills,
                                &mut scratch_gp,
                                &mut scratch_fp,
                            );
                        }
                    }
                    Err(reason) => return ExecOutcome::Trapped { reason, steps },
                }
            }

            // Execute terminator at `term_pt`.
            steps += 1;
            if steps > self.step_limit {
                return ExecOutcome::StepLimitExceeded { steps };
            }
            let term_pt = alloc.order.term_points[&cur_bb];
            if let Some(mvs) = alloc.point_moves.get(&term_pt) {
                run_seq_moves(
                    mvs,
                    &mut gp_regs,
                    &mut fp_regs,
                    &mut gp_spills,
                    &mut fp_spills,
                    &mut scratch_gp,
                    &mut scratch_fp,
                );
            }

            let read_term_val = |v: SsaValue| {
                let loc = alloc
                    .location_at(v, term_pt)
                    .expect("missing allocation for terminator operand");
                read_loc(
                    loc,
                    &gp_regs,
                    &fp_regs,
                    &gp_spills,
                    &fp_spills,
                    scratch_gp,
                    scratch_fp,
                )
            };

            let next_bb = match &blk.terminator {
                Terminator::Jump(t) => *t,
                Terminator::Branch {
                    cond,
                    then_bb,
                    else_bb,
                } => match read_term_val(*cond) {
                    RuntimeVal::Bool(true) => *then_bb,
                    RuntimeVal::Bool(false) => *else_bb,
                    other => panic!("allocated branch cond not bool: {other:?}"),
                },
                Terminator::Switch {
                    value,
                    cases,
                    default_bb,
                } => {
                    let v = match read_term_val(*value) {
                        RuntimeVal::I32(x) => x,
                        other => panic!("allocated switch val not i32: {other:?}"),
                    };
                    cases
                        .iter()
                        .find(|&&(k, _)| k == v)
                        .map_or(*default_bb, |&(_, bb)| bb)
                }
                Terminator::Return(opt) => {
                    let ret_val = opt.map_or(RuntimeVal::Void, read_term_val);
                    return ExecOutcome::Returned {
                        value: ret_val,
                        memory,
                        steps,
                    };
                }
                Terminator::Trap(reason) => {
                    return ExecOutcome::Trapped {
                        reason: *reason,
                        steps,
                    };
                }
            };

            // Execute resolved parallel edge moves for `(cur_bb -> next_bb)`.
            if let Some(mvs) = alloc.edge_moves.get(&(cur_bb, next_bb)) {
                run_seq_moves(
                    mvs,
                    &mut gp_regs,
                    &mut fp_regs,
                    &mut gp_spills,
                    &mut fp_spills,
                    &mut scratch_gp,
                    &mut scratch_fp,
                );
            }

            cur_bb = next_bb;
        }
    }
}

/// Deterministic Xorshift64* pseudo-random number generator for reproducible stress fuzzing.
#[derive(Debug, Clone)]
pub struct Xorshift64 {
    state: u64,
}

impl Xorshift64 {
    /// Seeds the PRNG (non-zero seed enforced).
    pub const fn new(seed: u64) -> Self {
        Self {
            state: if seed == 0 {
                0x9E37_79B9_7F4A_7C15
            } else {
                seed
            },
        }
    }

    /// Generates the next pseudo-random `u64`.
    #[inline]
    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.state = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Generates a uniform pseudo-random `usize` in `0..upper`.
    #[inline]
    pub fn range(&mut self, upper: usize) -> usize {
        if upper <= 1 {
            return 0;
        }
        (self.next_u64() as usize) % upper
    }

    /// Generates a signed `i32` in `[lo, hi]`.
    #[inline]
    pub fn range_i32(&mut self, lo: i32, hi: i32) -> i32 {
        let span = (hi as i64 - lo as i64 + 1).max(1) as u64;
        (lo as i64 + (self.next_u64() % span) as i64) as i32
    }
}

/// Configuration for `DifferentialFuzzRunner`.
#[derive(Debug, Clone)]
pub struct DifferentialFuzzConfig {
    /// Deterministic PRNG seed.
    pub seed: u64,
    /// Number of random programs to synthesize and differentially verify.
    pub num_programs: usize,
    /// Register allocator configuration tested on every optimized program.
    pub regalloc_config: RegAllocConfig,
    /// Optimizer configuration.
    pub opt_config: OptPipelineConfig,
}

impl Default for DifferentialFuzzConfig {
    fn default() -> Self {
        Self {
            seed: 0xDEAD_BEEF_CAFE_BABEu64,
            num_programs: 500,
            regalloc_config: RegAllocConfig {
                num_gp_regs: 6,
                num_fp_regs: 4,
                enable_coalescing: true,
                enable_splitting: true,
            },
            opt_config: OptPipelineConfig::default(),
        }
    }
}

/// Summary report returned by `DifferentialFuzzRunner::run`.
#[derive(Debug, Clone, Default)]
pub struct DifferentialFuzzReport {
    pub programs_tested: usize,
    pub total_gvn_eliminated: usize,
    pub total_licm_hoisted: usize,
    pub total_bce_eliminated: usize,
    pub total_dce_removed: usize,
    pub total_strength_reduced: usize,
    pub total_const_folded: usize,
    pub linear_scan_spills: usize,
    pub graph_color_spills: usize,
    pub linear_scan_splits: usize,
    pub graph_color_coalesced: usize,
}

/// Failure diagnostic returned if differential fuzzing detects any divergence.
#[derive(Debug, Clone)]
pub struct DifferentialMismatch {
    pub program_index: usize,
    pub kind: String,
    pub detail: String,
    pub pre_opt_ir: String,
    pub post_opt_ir: String,
}

/// Deterministic differential fuzzing engine that synthesizes diverse SSA programs
/// (diamonds, nested branches, counted loops, TypedArray loops with bounds checks,
/// high-pressure arithmetic DAGs, f64 & i64 ops) and proves bit-exact equivalence across:
/// 1. Pre-opt `SsaInterpreter`
/// 2. Post-opt `SsaVerifier` + `SsaInterpreter`
/// 3. `LinearScanAllocator` + `verify_allocation` + `AllocatedMachine`
/// 4. `GraphColoringAllocator` + `verify_allocation` + `AllocatedMachine`
pub struct DifferentialFuzzRunner {
    pub config: DifferentialFuzzConfig,
}

impl DifferentialFuzzRunner {
    /// Creates a new differential fuzz runner with `config`.
    pub fn new(config: DifferentialFuzzConfig) -> Self {
        Self { config }
    }

    /// Runs `config.num_programs` deterministic differential checks.
    pub fn run(&self) -> Result<DifferentialFuzzReport, DifferentialMismatch> {
        let mut rng = Xorshift64::new(self.config.seed);
        let optimizer = SsaOptimizer::new(self.config.opt_config.clone());
        let interp = SsaInterpreter::default();
        let machine = AllocatedMachine::default();
        let linear_scan = LinearScanAllocator::new(self.config.regalloc_config.clone());
        let graph_color = GraphColoringAllocator::new(self.config.regalloc_config.clone());

        let mut report = DifferentialFuzzReport::default();

        for idx in 0..self.config.num_programs {
            let (pre_func, params, init_mem) = Self::generate_program(&mut rng, idx);

            // Verify generated program is valid SSA.
            if let Err(errs) = SsaVerifier::verify(&pre_func) {
                return Err(DifferentialMismatch {
                    program_index: idx,
                    kind: "pre_opt_verify".to_string(),
                    detail: format!("{errs:?}"),
                    pre_opt_ir: pre_func.fmt_ssa(),
                    post_opt_ir: String::new(),
                });
            }

            let pre_outcome = interp.execute(&pre_func, &params, init_mem.clone());

            let mut post_func = pre_func.clone();
            let opt_stats = match optimizer.optimize(&mut post_func) {
                Ok(s) => s,
                Err(errs) => {
                    return Err(DifferentialMismatch {
                        program_index: idx,
                        kind: "post_opt_verify".to_string(),
                        detail: format!("{errs:?}"),
                        pre_opt_ir: pre_func.fmt_ssa(),
                        post_opt_ir: post_func.fmt_ssa(),
                    });
                }
            };

            let post_outcome = interp.execute(&post_func, &params, init_mem.clone());
            if !pre_outcome.bit_eq(&post_outcome) {
                return Err(DifferentialMismatch {
                    program_index: idx,
                    kind: "opt_semantic_mismatch".to_string(),
                    detail: format!("pre={pre_outcome:?} != post={post_outcome:?}"),
                    pre_opt_ir: pre_func.fmt_ssa(),
                    post_opt_ir: post_func.fmt_ssa(),
                });
            }

            // Linear-Scan Register Allocation + Verification + Execution.
            let analysis = LiveIntervalBuilder::build(&post_func);
            let ls_alloc = linear_scan.allocate_with_analysis(&post_func, &analysis);
            if let Err(errs) = ls_alloc.verify_allocation(&analysis, &self.config.regalloc_config) {
                return Err(DifferentialMismatch {
                    program_index: idx,
                    kind: "linear_scan_verify".to_string(),
                    detail: format!("{errs:?}"),
                    pre_opt_ir: pre_func.fmt_ssa(),
                    post_opt_ir: post_func.fmt_ssa(),
                });
            }
            let ls_outcome = machine.execute(
                &post_func,
                &ls_alloc,
                &self.config.regalloc_config,
                &params,
                init_mem.clone(),
            );
            if !post_outcome.bit_eq(&ls_outcome) {
                return Err(DifferentialMismatch {
                    program_index: idx,
                    kind: "linear_scan_exec_mismatch".to_string(),
                    detail: format!("post={post_outcome:?} != ls={ls_outcome:?}"),
                    pre_opt_ir: pre_func.fmt_ssa(),
                    post_opt_ir: post_func.fmt_ssa(),
                });
            }

            // Graph-Coloring Register Allocation + Verification + Execution.
            let gc_alloc = graph_color.allocate_with_analysis(&post_func, &analysis);
            if let Err(errs) = gc_alloc.verify_allocation(&analysis, &self.config.regalloc_config) {
                return Err(DifferentialMismatch {
                    program_index: idx,
                    kind: "graph_color_verify".to_string(),
                    detail: format!("{errs:?}"),
                    pre_opt_ir: pre_func.fmt_ssa(),
                    post_opt_ir: post_func.fmt_ssa(),
                });
            }
            let gc_outcome = machine.execute(
                &post_func,
                &gc_alloc,
                &self.config.regalloc_config,
                &params,
                init_mem,
            );
            if !post_outcome.bit_eq(&gc_outcome) {
                return Err(DifferentialMismatch {
                    program_index: idx,
                    kind: "graph_color_exec_mismatch".to_string(),
                    detail: format!("post={post_outcome:?} != gc={gc_outcome:?}"),
                    pre_opt_ir: pre_func.fmt_ssa(),
                    post_opt_ir: post_func.fmt_ssa(),
                });
            }

            report.programs_tested += 1;
            report.total_gvn_eliminated += opt_stats.gvn_eliminated;
            report.total_licm_hoisted += opt_stats.licm_hoisted;
            report.total_bce_eliminated += opt_stats.bce_eliminated;
            report.total_dce_removed += opt_stats.dce_removed;
            report.total_strength_reduced += opt_stats.strength_reduced;
            report.total_const_folded += opt_stats.constants_folded;
            report.linear_scan_spills += ls_alloc.stats.spilled_values;
            report.graph_color_spills += gc_alloc.stats.spilled_values;
            report.linear_scan_splits += ls_alloc.stats.split_count;
            report.graph_color_coalesced += gc_alloc.stats.coalesced_moves;
        }

        Ok(report)
    }

    /// Synthesizes one deterministic SSA test program across 5 structural templates.
    fn generate_program(rng: &mut Xorshift64, idx: usize) -> (SsaFunction, Vec<RuntimeVal>, MemoryState) {
        match idx % 5 {
            0 => Self::gen_diamond_cse_dag(rng, idx),
            1 => Self::gen_counted_loop_licm(rng, idx),
            2 => Self::gen_typed_array_bce_loop(rng, idx),
            3 => Self::gen_high_pressure_dag(rng, idx),
            _ => Self::gen_mixed_f64_i64_var_ssa(rng, idx),
        }
    }

    fn gen_diamond_cse_dag(
        rng: &mut Xorshift64,
        idx: usize,
    ) -> (SsaFunction, Vec<RuntimeVal>, MemoryState) {
        let mut b = CfgBuilder::new(
            format!("fuzz_diamond_{idx}"),
            vec![SsaType::I32, SsaType::I32, SsaType::I32],
            SsaType::I32,
        );
        let p0 = b.param(0);
        let p1 = b.param(1);
        let p2 = b.param(2);

        let c1 = b.emit(SsaType::I32, SsaOp::ConstI32(rng.range_i32(1, 16)));
        let c2 = b.emit(SsaType::I32, SsaOp::ConstI32(rng.range_i32(2, 9)));
        let cse1 = b.emit(SsaType::I32, SsaOp::AddI32(p0, p1));
        let cse2 = b.emit(SsaType::I32, SsaOp::AddI32(p1, p0)); // commutative GVN duplicate
        let dead = b.emit(SsaType::I32, SsaOp::MulI32(cse1, c2)); // dead unless used
        let _ = dead;
        let cond = b.emit(SsaType::Bool, SsaOp::LtI32(p2, c1));

        let then_bb = b.create_block("then");
        let else_bb = b.create_block("else");
        let merge_bb = b.create_block("merge");
        b.terminate(Terminator::Branch {
            cond,
            then_bb,
            else_bb,
        });

        b.switch_to_block(then_bb);
        let t1 = b.emit(SsaType::I32, SsaOp::MulI32(cse2, c2));
        let t2 = b.emit(SsaType::I32, SsaOp::XorI32(t1, p2));
        let t_copy = b.emit(SsaType::I32, SsaOp::Copy(t2));
        b.terminate(Terminator::Jump(merge_bb));

        b.switch_to_block(else_bb);
        let e1 = b.emit(SsaType::I32, SsaOp::AddI32(p0, p1)); // dominated by entry's cse1!
        let e2 = b.emit(SsaType::I32, SsaOp::SubI32(e1, p2));
        b.terminate(Terminator::Jump(merge_bb));

        b.switch_to_block(merge_bb);
        let m = b.emit_phi(merge_bb, SsaType::I32, vec![(then_bb, t_copy), (else_bb, e2)]);
        let k0 = b.emit(SsaType::I32, SsaOp::ConstI32(0));
        let m_plus_0 = b.emit(SsaType::I32, SsaOp::AddI32(m, k0));
        let res = b.emit(SsaType::I32, SsaOp::AddI32(m_plus_0, cse1));
        b.terminate(Terminator::Return(Some(res)));

        let params = vec![
            RuntimeVal::I32(rng.range_i32(-100, 100)),
            RuntimeVal::I32(rng.range_i32(-100, 100)),
            RuntimeVal::I32(rng.range_i32(-20, 20)),
        ];
        (b.build(), params, MemoryState::new())
    }

    fn gen_counted_loop_licm(
        rng: &mut Xorshift64,
        idx: usize,
    ) -> (SsaFunction, Vec<RuntimeVal>, MemoryState) {
        let mut b = CfgBuilder::new(
            format!("fuzz_loop_{idx}"),
            vec![SsaType::I32, SsaType::I32],
            SsaType::I32,
        );
        let p0 = b.param(0);
        let p1 = b.param(1);
        let limit_val = rng.range_i32(4, 24);
        let stride_val = rng.range_i32(2, 11);

        let entry = b.entry_block();
        let zero = b.emit(SsaType::I32, SsaOp::ConstI32(0));
        let one = b.emit(SsaType::I32, SsaOp::ConstI32(1));
        let limit = b.emit(SsaType::I32, SsaOp::ConstI32(limit_val));

        let header = b.create_block("header");
        let body = b.create_block("body");
        let exit = b.create_block("exit");
        b.terminate(Terminator::Jump(header));

        b.switch_to_block(header);
        let iv = b.emit_phi(header, SsaType::I32, vec![(entry, zero)]);
        let acc = b.emit_phi(header, SsaType::I32, vec![(entry, p0)]);
        let cond = b.emit(SsaType::Bool, SsaOp::LtI32(iv, limit));
        b.terminate(Terminator::Branch {
            cond,
            then_bb: body,
            else_bb: exit,
        });

        b.switch_to_block(body);
        // Loop-invariant computation inside body (should be hoisted by LICM).
        let inv_k = b.emit(SsaType::I32, SsaOp::ConstI32(stride_val));
        let inv1 = b.emit(SsaType::I32, SsaOp::MulI32(p1, inv_k));
        let inv2 = b.emit(SsaType::I32, SsaOp::XorI32(inv1, p0));
        // Strength-reducible multiply on IV.
        let iv_scaled = b.emit(SsaType::I32, SsaOp::MulI32(iv, inv_k));
        let step_sum = b.emit(SsaType::I32, SsaOp::AddI32(inv2, iv_scaled));
        let next_acc = b.emit(SsaType::I32, SsaOp::AddI32(acc, step_sum));
        let next_iv = b.emit(SsaType::I32, SsaOp::AddI32(iv, one));
        b.terminate(Terminator::Jump(header));

        b.add_phi_incoming(header, iv, body, next_iv);
        b.add_phi_incoming(header, acc, body, next_acc);

        b.switch_to_block(exit);
        b.terminate(Terminator::Return(Some(acc)));

        let params = vec![
            RuntimeVal::I32(rng.range_i32(-50, 50)),
            RuntimeVal::I32(rng.range_i32(-50, 50)),
        ];
        (b.build(), params, MemoryState::new())
    }

    fn gen_typed_array_bce_loop(
        rng: &mut Xorshift64,
        idx: usize,
    ) -> (SsaFunction, Vec<RuntimeVal>, MemoryState) {
        let len = rng.range(16) + 4;
        let data: Vec<i32> = (0..len).map(|_| rng.range_i32(-50, 50)).collect();
        let mem = MemoryState::new().with_i32_array(0, data);

        let mut b = CfgBuilder::new(
            format!("fuzz_bce_{idx}"),
            vec![SsaType::I32],
            SsaType::I32,
        );
        let p0 = b.param(0);
        let entry = b.entry_block();
        let zero = b.emit(SsaType::I32, SsaOp::ConstI32(0));
        let one = b.emit(SsaType::I32, SsaOp::ConstI32(1));
        let arr_len = b.emit(SsaType::I32, SsaOp::ArrayLen { array: 0 });

        let header = b.create_block("header");
        let body = b.create_block("body");
        let exit = b.create_block("exit");
        b.terminate(Terminator::Jump(header));

        b.switch_to_block(header);
        let iv = b.emit_phi(header, SsaType::I32, vec![(entry, zero)]);
        let sum = b.emit_phi(header, SsaType::I32, vec![(entry, zero)]);
        let cond = b.emit(SsaType::Bool, SsaOp::LtI32(iv, arr_len));
        b.terminate(Terminator::Branch {
            cond,
            then_bb: body,
            else_bb: exit,
        });

        b.switch_to_block(body);
        // Bounds check that BCE can prove safe (`0 <= iv < arr_len`).
        b.emit_void(SsaOp::BoundsCheck {
            array: 0,
            index: iv,
            length: arr_len,
        });
        let elem = b.emit(SsaType::I32, SsaOp::LoadElemI32 { array: 0, index: iv });
        let updated = b.emit(SsaType::I32, SsaOp::AddI32(elem, p0));
        b.emit_void(SsaOp::StoreElemI32 {
            array: 0,
            index: iv,
            value: updated,
        });
        let next_sum = b.emit(SsaType::I32, SsaOp::AddI32(sum, updated));
        let next_iv = b.emit(SsaType::I32, SsaOp::AddI32(iv, one));
        b.terminate(Terminator::Jump(header));

        b.add_phi_incoming(header, iv, body, next_iv);
        b.add_phi_incoming(header, sum, body, next_sum);

        b.switch_to_block(exit);
        b.terminate(Terminator::Return(Some(sum)));

        let params = vec![RuntimeVal::I32(rng.range_i32(-10, 10))];
        (b.build(), params, mem)
    }

    fn gen_high_pressure_dag(
        rng: &mut Xorshift64,
        idx: usize,
    ) -> (SsaFunction, Vec<RuntimeVal>, MemoryState) {
        let mut b = CfgBuilder::new(
            format!("fuzz_pressure_{idx}"),
            vec![SsaType::I32, SsaType::I32],
            SsaType::I32,
        );
        let p0 = b.param(0);
        let p1 = b.param(1);
        let count = 14 + rng.range(10); // 14..23 simultaneously live values > 6 GP regs!
        let mut live = Vec::with_capacity(count);
        for i in 0..count {
            let k = b.emit(SsaType::I32, SsaOp::ConstI32(rng.range_i32(1, 31)));
            let v = match i % 4 {
                0 => b.emit(SsaType::I32, SsaOp::AddI32(p0, k)),
                1 => b.emit(SsaType::I32, SsaOp::SubI32(p1, k)),
                2 => b.emit(SsaType::I32, SsaOp::XorI32(p0, k)),
                _ => b.emit(SsaType::I32, SsaOp::MulI32(p1, k)),
            };
            live.push(v);
        }
        let mut acc = live[0];
        for &v in &live[1..] {
            acc = match rng.range(3) {
                0 => b.emit(SsaType::I32, SsaOp::AddI32(acc, v)),
                1 => b.emit(SsaType::I32, SsaOp::XorI32(acc, v)),
                _ => b.emit(SsaType::I32, SsaOp::SubI32(acc, v)),
            };
        }
        b.terminate(Terminator::Return(Some(acc)));

        let params = vec![
            RuntimeVal::I32(rng.range_i32(-200, 200)),
            RuntimeVal::I32(rng.range_i32(-200, 200)),
        ];
        (b.build(), params, MemoryState::new())
    }

    fn gen_mixed_f64_i64_var_ssa(
        rng: &mut Xorshift64,
        idx: usize,
    ) -> (SsaFunction, Vec<RuntimeVal>, MemoryState) {
        let mut sb = SsaBuilder::new(
            format!("fuzz_varssa_{idx}"),
            vec![SsaType::I32, SsaType::F64],
            SsaType::F64,
        );
        let v_i = sb.declare_var(SsaType::I32);
        let v_n = sb.declare_var(SsaType::I32);
        let v_one = sb.declare_var(SsaType::I32);
        let v_cond = sb.declare_var(SsaType::Bool);
        let v_acc = sb.declare_var(SsaType::F64);
        let v_scale = sb.declare_var(SsaType::F64);

        let header = sb.create_block("header");
        let body = sb.create_block("body");
        let exit = sb.create_block("exit");

        sb.assign(v_i, VarExpr::ConstI32(0));
        sb.assign(v_n, VarExpr::ConstI32(rng.range_i32(3, 12)));
        sb.assign(v_one, VarExpr::ConstI32(1));
        sb.assign(v_acc, VarExpr::Param(1));
        sb.assign(v_scale, VarExpr::ConstF64(2.0));
        sb.terminate(VarTerminator::Jump(header));

        sb.switch_to_block(header);
        sb.assign(v_cond, VarExpr::LtI32(v_i, v_n));
        sb.terminate(VarTerminator::Branch {
            cond: v_cond,
            then_bb: body,
            else_bb: exit,
        });

        sb.switch_to_block(body);
        let v_step = sb.declare_var(SsaType::F64);
        sb.assign(v_step, VarExpr::MulF64(v_acc, v_scale));
        sb.assign(v_acc, VarExpr::AddF64(v_step, v_scale));
        sb.assign(v_i, VarExpr::AddI32(v_i, v_one));
        sb.terminate(VarTerminator::Jump(header));

        sb.switch_to_block(exit);
        sb.terminate(VarTerminator::Return(Some(v_acc)));

        let params = vec![
            RuntimeVal::I32(rng.range_i32(1, 10)),
            RuntimeVal::F64((rng.range_i32(-20, 20) as f64) * 0.5),
        ];
        (sb.build_ssa(), params, MemoryState::new())
    }
}
