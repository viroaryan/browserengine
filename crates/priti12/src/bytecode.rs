//! The bytecode: a compact stack-machine instruction set.
//!
//! Locals live in frame slots; variables captured by inner functions live in heap
//! contexts addressed by (depth, index). Stores leave their value on the stack.

use std::cell::Cell;
use std::rc::Rc;

use crate::value::Value;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Op {
    // Constants and stack shuffling
    Const(u32),
    Undefined,
    Null,
    True,
    False,
    Empty,
    Pop,
    Dup,
    /// a b -> a b a b
    Dup2,
    Swap,
    /// a b c -> c a b
    Rot3,
    /// a b c d -> d a b c
    Rot4,

    // Variables
    LoadLocal(u32),
    StoreLocal(u32),
    /// `x++`, `--x` on an unchecked local: pushes the old (postfix) or new value.
    UpdateLocal { slot: u32, inc: bool, prefix: bool },
    /// Load, throwing ReferenceError (name = const index) in the temporal dead zone.
    LoadLocalChecked(u32, u32),
    StoreLocalChecked(u32, u32),
    LoadCtx(u16, u32),
    StoreCtx(u16, u32),
    LoadCtxChecked(u16, u32, u32),
    StoreCtxChecked(u16, u32, u32),
    PushContext(u32),
    PopContext,
    /// Fresh copy of the innermost context (per-iteration `let` bindings).
    CloneContext,
    LoadGlobal(u32),
    StoreGlobal(u32),
    TypeofGlobal(u32),
    DeleteGlobal(u32),
    DeclareVar(u32),
    /// Declares a top-level `let`/`const` (bool: const) in the uninitialised state.
    DeclareLex(u32, bool),
    InitGlobalLex(u32),
    ThrowConstAssign(u32),

    // Function environment
    LoadArg(u32),
    RestArgs(u32),
    CreateArguments,
    Callee,
    This,

    // Properties
    GetProp(u32),
    SetProp(u32),
    GetElem,
    SetElem,
    DeleteProp(u32),
    DeleteElem,
    RequireObjectCoercible,

    // Literals
    NewObject,
    NewArray,
    ArrayPush,
    ArrayPushSpread,
    ArrayPushHole,
    /// obj val -> obj
    DefineField(u32),
    /// obj key val -> obj
    DefineComputed,
    DefineGetter(u32),
    DefineSetter(u32),
    DefineGetterComputed,
    DefineSetterComputed,
    /// obj src -> obj (object spread)
    CopyDataProps,
    /// src k1..kn -> rest object without those keys
    ObjectRest(u32),
    Closure(u32),

    // Calls
    /// callee this a0..an-1 -> result
    Call(u32),
    /// callee this argsArray -> result
    CallSpread,
    /// callee a0..an-1 -> result
    New(u32),
    NewSpread,
    Return,

    // Operators
    Neg,
    Plus,
    Not,
    BitNot,
    TypeOf,
    ToNumeric,
    Inc,
    Dec,
    /// Pops n values, converts each with ToString and concatenates them.
    ConcatN(u32),
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Exp,
    Shl,
    Shr,
    UShr,
    BitAnd,
    BitOr,
    BitXor,
    Eq,
    NotEq,
    StrictEq,
    StrictNotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    In,
    InstanceOf,

    // Control flow (targets are instruction indices)
    Jump(u32),
    JumpIfFalse(u32),
    JumpIfTrue(u32),
    /// Jump keeping the value if falsy, otherwise pop it.
    JumpIfFalseKeep(u32),
    JumpIfTrueKeep(u32),
    /// `??`: jump keeping the value if it is not null/undefined, otherwise pop it.
    JumpIfNotNullishKeep(u32),
    /// Optional chaining: jump if the top is not null/undefined (never pops).
    JumpIfNotNullish(u32),
    /// Defaults: jump keeping the value if it is not undefined, otherwise pop it.
    JumpIfNotUndefinedKeep(u32),
    Throw,
    EnterTry(u32),
    ExitTry,

    // Iteration
    GetIterator,
    ForInPrepare,
    /// iter -> iter value, or jump (keeping iter) when done.
    IterNext(u32),
    /// iter -> iter (value | undefined)
    IterStep,
    /// iter -> iter array-of-the-rest
    IterRest,

    Debugger,
}

/// A compiled function (or script).
#[derive(Debug)]
pub struct FunctionCode {
    pub name: Rc<str>,
    pub code: Vec<Op>,
    pub consts: Vec<Value>,
    pub functions: Vec<Rc<FunctionCode>>,
    /// Declared parameter count before the first default or rest (the `length` property).
    pub length: u32,
    pub nlocals: u32,
    pub strict: bool,
    pub is_arrow: bool,
    /// Ordinary functions get a `prototype` object and can be called with `new`.
    pub is_constructor: bool,
    /// Source line of each instruction, for error messages.
    pub lines: Vec<u32>,
    /// Inline caches for global-name instructions, indexed by the name's constant index.
    pub global_ic: Vec<Cell<u64>>,
}
