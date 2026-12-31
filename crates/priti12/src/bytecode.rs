//! The bytecode: a compact stack-machine instruction set.
//!
//! Locals live in frame slots; variables captured by inner functions live in heap
//! contexts addressed by (depth, index). Stores leave their value on the stack.

use std::cell::Cell;
use std::rc::Rc;

use crate::value::Val;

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
    StorePopLocal(u16),
    /// `x++`, `--x` on an unchecked local: pushes the old (postfix) or new value.
    UpdateLocal { slot: u32, inc: bool, prefix: bool },
    /// Discarded `x++` / `++x` on an unchecked local (no stack push/pop).
    IncLocal(u32),
    /// Discarded `x--` / `--x` on an unchecked local (no stack push/pop).
    DecLocal(u32),
    /// Discarded `local[slot] += consts[k]`.
    AddLocalConst { slot: u16, k: u16 },
    /// Discarded `local[dst] += local[src]`.
    AddLocalLocal { dst: u16, src: u16 },
    /// Pops `rhs` and computes `local[slot] += rhs` (discarded).
    AddToLocalPop(u16),
    AddConst(u16),
    SubConst(u16),
    MulConst(u16),
    ModConst(u16),
    BitAndConst(u16),
    AddLocal(u16),
    SubLocal(u16),
    MulLocal(u16),
    GetElemLocal { arr: u16, idx: u16 },
    SetElemLocalConst { arr: u16, idx: u16, k: u16 },
    SetElemLocalLocal { arr: u16, idx: u16, val: u16 },
    SetElemPop,
    /// Push `local[slot].prop(name)`.
    LoadLocalGetProp { slot: u16, name: u32 },
    /// Push `this.prop(name)` (`This` + `GetProp`).
    ThisGetProp(u32),
    /// `obj -> obj.prop(name) obj`: a method call's callee and receiver (`Dup` + `GetProp` + `Swap`).
    GetMethod(u32),
    /// `-> this.prop(name) this` (`This` + `GetMethod`).
    ThisGetMethod(u32),
    /// `apply_fn func this_arg -> result`: `func.apply(this_arg, arguments)` in a function whose
    /// only uses of `arguments` are such calls. When `apply_fn` is the intrinsic
    /// `Function.prototype.apply`, `func` is called with the frame's own arguments and no
    /// arguments object is made; otherwise one is made and `apply_fn` is called as written.
    CallApplyArgs,
    /// `return undefined` (`Undefined` + `Return`): explicit `return;` and a body's implicit end.
    ReturnUndefined,
    /// `this.prop(name) = local[slot]` as a statement (`This` + `LoadLocal` + `SetPropPop`).
    ThisSetPropLocal { slot: u16, name: u32 },
    /// `local[slot] = arguments[arg]` (or `undefined`): a plain parameter's prologue copy.
    ArgToLocal { arg: u16, slot: u16 },
    /// Pops `x`; jumps when `x` is not `null` or `undefined` (`if (x == null)`'s false branch).
    JumpIfNotNullishPop(u32),
    /// Pops `x`; jumps when `x` is `null` or `undefined` (`if (x != null)`'s false branch).
    JumpIfNullishPop(u32),
    /// `x -> (x === null)`.
    StrictEqNull,
    /// `x -> (x !== null)`.
    StrictNotEqNull,
    /// `x -> (x == null)`.
    EqNull,
    /// `x -> (x != null)`.
    NotEqNull,
    /// Load, throwing ReferenceError (name = const index) in the temporal dead zone.
    LoadLocalChecked(u32, u32),
    StoreLocalChecked(u32, u32),
    LoadCtx(u16, u32),
    StoreCtx(u16, u32),
    /// `StoreCtx` then `Pop`.
    StorePopCtx(u16, u32),
    /// `context(0).slots[i] = undefined` (a `var` binding that lives in a fresh context).
    InitCtxUndefined(u32),
    /// `context(0).slots[slot] = arguments[arg]` (or `undefined`): a captured parameter.
    ArgToCtx { arg: u16, slot: u16 },
    /// Push `context(depth).slots[slot].prop(name)`.
    LoadCtxGetProp { depth: u16, slot: u16, name: u32 },
    LoadCtxChecked(u16, u16, u32),
    StoreCtxChecked(u16, u16, u32),
    PushContext(u32),
    PopContext,
    /// Fresh copy of the innermost context (per-iteration `let` bindings).
    CloneContext,
    /// Pops object, converts via ToObject, pushes `with` scope context.
    PushWith,
    /// Walks up at most `limit` context links checking `with` objects for `consts[name]` (pushes `Object` or `Empty`).
    FindWith { name: u32, limit: u16 },
    LoadGlobal(u32),
    StoreGlobal(u32),
    TypeofGlobal(u32),
    DeleteGlobal(u32),
    DeclareVar(u32),
    /// GlobalDeclarationInstantiation step 3 for a lexical name: a SyntaxError when the
    /// global environment already has a lexical binding or a non-configurable property of it.
    CheckGlobalLex(u32),
    /// The var/function checks of Global/EvalDeclarationInstantiation, all run before any
    /// binding is made: kind 0 = a SyntaxError on a global lexical of that name, kind 1 =
    /// CanDeclareGlobalFunction, kind 2 = CanDeclareGlobalVar (a TypeError when false).
    CheckGlobalVar(u32, u8),
    /// CreateGlobalFunctionBinding (bool: deletable, for eval code). The value is stored
    /// by the hoisting code right after.
    DeclareGlobalFunc(u32, bool),
    /// Declares a top-level `let`/`const` (bool: const) in the uninitialised state.
    DeclareLex(u32, bool),
    InitGlobalLex(u32),
    ThrowConstAssign(u32),
    /// Storing through a `with` object (SetMutableBinding steps 1-2): asks the object on top
    /// of the stack whether it still has `consts[name]`; strict code (bool) throws a
    /// ReferenceError when it does not. Leaves the stack as it is.
    CheckWithBinding(u32, bool),
    /// Reading through a `with` object (GetBindingValue): pops the object and pushes its
    /// `consts[name]`, or, if the object no longer has it, `undefined` (sloppy) or a
    /// ReferenceError (strict, the bool).
    GetWithBinding(u32, bool),
    /// Throws ReferenceError for a function call used as an assignment target.
    ThrowInvalidAssignTarget,

    // Function environment
    LoadArg(u32),
    RestArgs(u32),
    CreateArguments,
    /// `args -> args`: argument `index` of a mapped arguments object aliases the
    /// parameter in context slot `slot` of the current context.
    MapArgParam(u16, u32),
    /// A parameter that a mapped arguments object may alias: `(depth, slot | args_slot << 16)`,
    /// where `args_slot` holds the arguments object in the same context.
    LoadMappedParam(u16, u32),
    /// Like `LoadMappedParam`, storing the top of the stack (left in place).
    StoreMappedParam(u16, u32),
    Callee,
    This,
    NewTarget,

    // Properties
    GetProp(u32),
    SetProp(u32),
    SetPropPop(u32),
    GetElem,
    SetElem,
    DeleteProp(u32),
    DeleteElem,
    RequireObjectCoercible,
    GetSuperProp(u32),
    SetSuperProp(u32),
    /// `super[expr]` reference (MakeSuperPropertyReference): `[key]` -> `[base, key]`.
    /// The base is the home object's prototype (`null` allowed) and is read before
    /// ToPropertyKey; a `null` base leaves the key unconverted (GetValue/PutValue throw
    /// first). The caller checks `this` before evaluating the key expression. With
    /// `false` the key stays unconverted: a plain `super[k] = v` runs ToPropertyKey in
    /// PutValue, after the right-hand side.
    SuperElemRef(bool),
    /// GetValue of a super reference: `[base, key]` -> `[value]`, with `this` as receiver.
    GetSuperRef,
    /// PutValue of a super reference: `[base, key, value]` -> `[value]`.
    SetSuperRef,
    /// `delete super.x` / `delete super[x]`: throws a ReferenceError (§13.5.1.2 step 5.a).
    ThrowSuperDelete,

    // Classes and private members
    /// `[super?]` -> `[Class, Class.prototype]`
    DefineClass { has_super: bool, ctor: u32 },
    /// `[Class, proto, init_fn]` -> `[Class, proto]`
    SetClassFieldInit,
    /// `[obj, fn]` -> `[obj]` (sets `home = obj`, defines non-enumerable method)
    DefineMethod(u32),
    /// `[obj, key, fn]` -> `[obj]`
    DefineMethodComputed,
    /// `[obj, fn]` -> `[obj]` (sets `home = obj`, defines non-enumerable getter/setter)
    DefineClassAccessor { name: u32, is_get: bool },
    /// `[obj, key, fn]` -> `[obj]`
    DefineClassAccessorComputed(bool),
    /// `[home, fn]` -> `[home, fn]` (sets `fn.home = Some(home)`)
    SetHomeObject,
    /// Like `SetHomeObject`, with the home object one slot lower: `[home, key, fn]`.
    SetHomeObjectUnder,
    /// SetFunctionName (§10.2.9) with stack `[key, fn]`: names an anonymous function
    /// from a computed key; the operand is the prefix (0 none, 1 `get`, 2 `set`).
    SetFnName(u8),
    /// `a0..an-1` -> constructed super instance
    SuperCall(u32),
    /// `argsArray` -> constructed super instance
    SuperCallSpread,
    /// `inst` -> `inst` (initializes derived `this` and runs instance field initializer)
    BindThis,
    /// Pushes a fresh unique class brand id (`Number`).
    NewPrivateBrand,
    /// `[obj, brand, val]` -> `[obj]`
    DefinePrivateField(u32),
    /// `obj brand fn -> obj`: adds a private method (read-only) to `obj`.
    DefinePrivateMethod(u32),
    /// `[obj, brand, fn]` -> `[obj]`
    DefinePrivateAccessor { name: u32, is_get: bool },
    /// `[obj, brand]` -> `val`
    GetPrivate(u32),
    /// `[obj, brand, val]` -> `val`
    SetPrivate(u32),
    /// `[obj, brand]` -> `bool`
    HasPrivate(u32),

    // Literals
    NewObject,
    /// Pops `n` stack values (for template `obj_templates[idx]`) and builds an Ordinary
    /// object in a single step using its cached final `ShapeId`.
    NewObjectShape(u32),
    NewArray,
    ArrayPush,
    ArrayPushSpread,
    ArrayPushHole,
    /// cooked raw -> strings: a tagged template's strings array (with hidden `.raw`) is frozen and
    /// cached by its call-site id, so every evaluation of that site gets the same object
    /// (ECMA-262 GetTemplateObject). Lit and other template libraries key on that identity.
    TemplateObject(u32),
    /// obj val -> obj
    DefineField(u32),
    /// obj key val -> obj
    DefineComputed,
    /// obj val -> obj. A class field: CreateDataPropertyOrThrow, so `__proto__` is an
    /// ordinary name and a non-extensible or locked `this` throws a TypeError.
    DefineClassField(u32),
    /// obj key val -> obj. Class field with a computed key (already a property key).
    DefineClassFieldComputed,
    DefineGetter(u32),
    DefineSetter(u32),
    DefineGetterComputed,
    DefineSetterComputed,
    /// obj src -> obj (object spread)
    CopyDataProps,
    /// src k1..kn -> rest object without those keys
    ObjectRest(u32),
    Closure(u32),
    /// Creates a RegExp object from `(pattern_const, flags_const)`.
    NewRegExp(u32, u32),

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
    /// Superinstructions for hot loop conditions: jump when `!(lhs < rhs)` or `!(lhs <= rhs)`.
    JumpIfLocalNotLtConst { slot: u16, k: u16, target: u32 },
    JumpIfLocalNotLtLocal { a: u16, b: u16, target: u32 },
    JumpIfLocalNotLtEqConst { slot: u16, k: u16, target: u32 },
    JumpIfLocalNotLtEqLocal { a: u16, b: u16, target: u32 },
    /// Inverse superinstructions for bottom-tested loop back-edges: jump when `lhs < rhs` or `lhs <= rhs`.
    JumpIfLocalLtConst { slot: u16, k: u16, target: u32 },
    JumpIfLocalLtLocal { a: u16, b: u16, target: u32 },
    JumpIfLocalLtEqConst { slot: u16, k: u16, target: u32 },
    JumpIfLocalLtEqLocal { a: u16, b: u16, target: u32 },
    /// Jump keeping the value if falsy, otherwise pop it.
    JumpIfFalseKeep(u32),
    JumpIfTrueKeep(u32),
    /// `??`: jump keeping the value if it is not null/undefined, otherwise pop it.
    JumpIfNotNullishKeep(u32),
    /// Optional chaining: jump if the top is not null/undefined (never pops).
    JumpIfNotNullish(u32),
    /// Defaults: jump keeping the value if it is not undefined, otherwise pop it.
    JumpIfNotUndefinedKeep(u32),
    /// Jumps if the top of stack is `Val::Empty` (without popping; used by `FindWith`).
    JumpIfEmpty(u32),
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
    /// iter -> iter (value | undefined); stores `true` into `locals[slot]` when exhausted.
    IterStepTracked(u32),
    /// iter -> iter array-of-the-rest
    IterRest,
    /// If `!locals[slot]`, calls `iter.return()` on top-of-stack iterator (leaves stack unchanged).
    IterCloseIfNotDone(u32),

    // Generators and async/await
    /// Suspends a newly entered generator/async-generator frame right after parameter init.
    GenInit,
    /// Pops value to yield, suspends the current generator frame.
    Yield,
    /// Pops value to await, suspends the current async frame onto its promise.
    Await,
    /// Pops iterable -> pushes async iterator (or async-from-sync adapter).
    GetAsyncIterator,
    /// Pops async iterator -> pushes Promise<{ value, done }>.
    AsyncIterNext,

    // Direct eval support
    /// Attaches `code.ctx_metas[idx]` onto the active `frame.ctx`.
    SetCtxMeta(u32),
    /// Pops `argc` args, `this`, `callee`; performs direct `eval` if `callee === %eval%`.
    /// `field` marks an eval inside a class field initializer, where the eval code may not
    /// mention `arguments` (§19.2.1.1).
    DirectEval { argc: u32, field: bool },
    /// Pops spread array, `this`, `callee`; performs direct `eval` if `callee === %eval%`.
    DirectEvalSpread { field: bool },
    /// Declares configurable `var` `consts[n]` on target var context `depth` (`u16::MAX` = global).
    DeclareEvalVar(u32, u16),
    /// Loads dynamic binding `consts[n]` walking `with_obj`/`dyn_obj` before global.
    LoadEvalDyn(u32),
    /// Stores dynamic binding `consts[n]` walking `with_obj`/`dyn_obj` before global.
    StoreEvalDyn(u32),
    /// Computes `typeof` for dynamic binding `consts[n]`.
    TypeofEvalDyn(u32),
    /// Deletes dynamic binding `consts[n]`.
    DeleteEvalDyn(u32),
    /// Pushes `[fn, this]` for dynamic call identifier `consts[n]`.
    CalleeEvalDyn(u32),

    // ES Modules
    /// Pops specifier -> pushes Promise resolving to module namespace object.
    DynamicImport,
    /// `import.source()`: operands as [`Op::DynamicImport`].
    DynamicImportSource,
    /// `import.defer()`: operands as [`Op::DynamicImport`]; resolves to the module's
    /// deferred namespace once its asynchronous dependencies have evaluated.
    DynamicImportDefer,
    /// Pushes `import.meta` for the current module.
    ImportMeta,

    Debugger,
    /// Calls engine intrinsic `.0` (see `disposal::intrinsic_id`) with the top `.1` stack
    /// values as arguments and pushes its result.
    Intrinsic(u16, u8),
    /// Right after a `Yield` inside a try statement: falls through when the generator was
    /// resumed by `return(value)` (so the return runs the enclosing finally blocks), else
    /// jumps to `.0`.
    GenReturnCheck(u32),
    /// IteratorStepValue for a sync for-of loop: like IterNext, but when `next()` fails it
    /// first leaves the loop's own handler, whose job is closing the iterator.
    IterNextGuarded(u32),
    /// IteratorClose(normal) on the popped iterator.
    IterClose,
    /// [iterator, exception] -> IteratorClose(throw): call `return`, ignore what it does,
    /// rethrow the exception.
    IterCloseThrow,
    /// [iterator, exception] -> like IterCloseThrow, but only closes if local `slot`
    /// (`[[Done]]`) is false.
    IterCloseThrowIfNotDone(u32),
    /// Pops an async iterator and calls its `return` method, pushing the result; jumps to
    /// the target without pushing when there is no such method.
    AsyncIterReturnCall(u32),
    /// Pops a value; TypeError unless it is an object (an iterator `return` result).
    CheckIterResultObject,
    /// Like `Yield`, but a sync generator returns the popped object to its caller as the
    /// iterator result itself, unwrapped (`yield*` re-yields the inner result object).
    YieldRaw,
    /// `[iterable]` -> `[iterator, next]`: GetIterator (sync or async by the function's
    /// kind) for `yield*`, with `next` read once. `next` is undefined when the engine
    /// steps the iterator itself (built-in iterators, async-from-sync wrappers).
    YieldStarInit,
    /// `[iterator, next, received, kind]` -> forwards the received completion (0 normal,
    /// 1 throw, 2 return) to the inner iterator and pushes the call's result. Jumps to
    /// `ret` with the value when a return has no inner `return` method, and to `close`
    /// with `return()`'s result when an async inner iterator lacks `throw`.
    YieldStarCall { ret: u32, close: u32 },
    /// `[innerResult, kind]` -> TypeError unless an object; when done, pushes its value
    /// and jumps to `done` (or to `ret` for a forwarded return); else pushes what to
    /// yield (the result itself for sync, its value for async).
    YieldStarCheck { done: u32, ret: u32 },
    /// After a `yield*`'s yield: stores the resumption value and kind in the locals.
    YieldStarResume { val: u32, kind: u32 },
    /// `[returnResult]` -> TypeError: the inner async iterator has no `throw` method
    /// (after it was closed and `return()`'s awaited result checked).
    YieldStarNoThrow,
    /// IteratorClose(normal) of the iterator in local `iter` unless local `done` is true
    /// (leaving an array destructuring early, as a generator's `return()` does).
    IterCloseLocalIfNotDone { iter: u32, done: u32 },
    /// ToPropertyKey on the top of the stack (only objects can change).
    ToPropertyKey,
    /// `base key -> base key'`: ToPropertyKey on an object key of an element access that
    /// is read and then written, after a TypeError for a null or undefined base.
    ToElemKey,
}

/// One entry in a 4-way polymorphic inline cache for property access.
#[derive(Clone, Copy, Debug, Default)]
pub struct PropIcEntry {
    /// Expected receiver `proto` (`ObjRef.0`, or `u32::MAX` for `None`).
    pub proto: u32,
    /// For `PROP_IC_PROTO`: holder `ObjRef.0`. For `PROP_IC_TRANSITION`: target `ShapeId.0`.
    pub aux: u32,
    /// For `PROP_IC_PROTO` / `PROP_IC_TRANSITION` / `PROP_IC_ABSENT`: expected `heap.proto_epoch`.
    pub epoch: u32,
    /// Slot offset in `obj.slots` or `holder.slots`.
    pub slot: u16,
    /// 0 = empty, 1 = own data (writable), 2 = own data (read-only), 3 = proto data hit, 4 = shape transition add,
    /// 5 = absent everywhere on the chain, 6 = proto data hit on a dictionary-mode holder.
    pub kind: u8,
}

pub const PROP_IC_CAP: usize = 4;

/// 4-entry polymorphic inline cache for property access (`GetProp`, `LoadLocalGetProp`, `SetProp`, `DefineField`).
#[derive(Clone, Debug, Default)]
pub struct PropIc {
    pub shapes: [Cell<u32>; PROP_IC_CAP],
    pub entries: [Cell<PropIcEntry>; PROP_IC_CAP],
    pub next: Cell<u8>,
}

impl PropIc {
    /// Inserts or updates a polymorphic inline cache entry for `shape`.
    pub fn insert(&self, shape: u32, entry: PropIcEntry) {
        if shape == 0 {
            return;
        }
        let check_proto = matches!(entry.kind, PROP_IC_PROTO | PROP_IC_TRANSITION | PROP_IC_ABSENT | PROP_IC_PROTO_DICT);
        for i in 0..PROP_IC_CAP {
            let s = self.shapes[i].get();
            if s == 0 {
                self.shapes[i].set(shape);
                self.entries[i].set(entry);
                return;
            }
            if s == shape && (!check_proto || self.entries[i].get().proto == entry.proto) {
                self.entries[i].set(entry);
                return;
            }
        }
        let idx = (self.next.get() as usize) & (PROP_IC_CAP - 1);
        self.shapes[idx].set(shape);
        self.entries[idx].set(entry);
        self.next.set(((idx + 1) & (PROP_IC_CAP - 1)) as u8);
    }
}

pub const PROP_IC_OWN_WRITABLE: u8 = 1;
pub const PROP_IC_OWN_READONLY: u8 = 2;
pub const PROP_IC_PROTO: u8 = 3;
/// A data property found on a dictionary-mode prototype (one with more properties than a
/// shape holds, like a big class prototype): `aux` is the holder, `slot` the entry's index
/// in its property map. Valid while `proto_epoch` holds, as for `PROP_IC_PROTO`.
pub const PROP_IC_PROTO_DICT: u8 = 6;
pub const PROP_IC_TRANSITION: u8 = 4;
/// A read that finds nothing: the receiver's shape lacks the key and so does every object on
/// its prototype chain, as of `epoch`. Only plain objects, arrays and functions qualify.
pub const PROP_IC_ABSENT: u8 = 5;
/// Sentinel in `FunctionCode::prop_ic_map` for instructions without a property inline cache.
pub const NO_PROP_IC: u32 = u32::MAX;

/// Builds a sparse mapping from instruction index `ip` to `prop_ic` slot (or `NO_PROP_IC`),
/// returning `(map, prop_ic_count)`. Only property-access opcodes allocate a `PropIc`.
pub fn build_prop_ic_map(code: &[Op]) -> (Rc<[u32]>, usize) {
    let mut map = Vec::with_capacity(code.len());
    let mut count = 0usize;
    for op in code {
        if matches!(
            op,
            Op::LoadLocalGetProp { .. }
                | Op::GetProp(_)
                | Op::SetProp(_)
                | Op::SetPropPop(_)
                | Op::DefineField(_)
                | Op::DefineClassField(_)
                | Op::ThisGetProp(_)
                | Op::GetMethod(_)
                | Op::ThisGetMethod(_)
                | Op::LoadCtxGetProp { .. }
                | Op::ThisSetPropLocal { .. }
        ) {
            if let Ok(slot) = u32::try_from(count) {
                map.push(slot);
                count += 1;
            } else {
                map.push(NO_PROP_IC);
            }
        } else {
            map.push(NO_PROP_IC);
        }
    }
    (Rc::from(map), count)
}

/// Compiled static-key object literal layout: caches the terminal `ShapeId` per heap.
#[derive(Clone, Debug)]
pub struct ObjectTemplate {
    pub keys: Vec<Rc<str>>,
    pub cached_heap_id: Cell<u64>,
    pub cached_shape: Cell<u32>,
}

impl ObjectTemplate {
    pub fn new(keys: Vec<Rc<str>>) -> Self {
        Self { keys, cached_heap_id: Cell::new(0), cached_shape: Cell::new(0) }
    }

    pub fn fresh(&self) -> Self {
        Self { keys: self.keys.clone(), cached_heap_id: Cell::new(0), cached_shape: Cell::new(0) }
    }
}

/// A compiled function (or script).
#[derive(Debug)]
pub struct FunctionCode {
    pub name: Rc<str>,
    pub code: Vec<Op>,
    pub(crate) consts: Vec<Val>,
    pub functions: Vec<Rc<FunctionCode>>,
    pub obj_templates: Vec<ObjectTemplate>,
    /// Declared parameter count before the first default or rest (the `length` property).
    pub length: u32,
    pub nlocals: u32,
    pub strict: bool,
    /// A sloppy function with a non-simple parameter list (defaults, destructuring or a
    /// rest parameter): its `arguments` object is unmapped, so `callee` is the
    /// %ThrowTypeError% accessor as in strict code (§10.4.4.6).
    pub unmapped_args: bool,
    pub is_arrow: bool,
    /// Ordinary functions get a `prototype` object and can be called with `new`.
    pub is_constructor: bool,
    /// Class constructors throw TypeError if called without `new`.
    pub is_class_constructor: bool,
    /// Derived class constructors start with uninitialised `this` until `super()`.
    pub is_derived_constructor: bool,
    pub is_generator: bool,
    pub is_async: bool,
    /// The code, or an arrow function nested in it, reads `new.target` or calls `super()`
    /// (directly or through a direct eval), so an arrow made from it needs the enclosing
    /// function's environment (its `new.target`, and in a derived constructor the shared
    /// `this` cell).
    pub uses_fn_env: bool,
    /// True when the function is small, acyclic, side-effect-free (no calls/ctx/props/try), and runs
    /// purely in stack locals (`<= 16` locals, `<= 24` pushes) for zero-frame HOF/comparator dispatch.
    pub pure_leaf: bool,
    /// Number of arguments read by a `pure_leaf` function (`0..=255`, 1 + highest `LoadArg(i)` index).
    pub leaf_max_arg: u8,
    /// Peak operand stack pushes for a `pure_leaf` function.
    pub leaf_max_stack: u8,
    /// True for tiny straight-line readers such as `get(r, c) { return this[r][c]; }`: only
    /// argument, local, `this` and constant loads plus element reads, then `Return`. Calls run
    /// them without a frame when every element read hits a dense array (see `Vm::try_elem_leaf`).
    pub elem_leaf: bool,
    /// Whether the code reads its `this` (0 = not computed yet, 1 = yes, 2 = no); see
    /// [`FunctionCode::reads_this`].
    pub reads_this: Cell<u8>,
    /// Resolved module URL when compiled inside an ES module (used by `import()`, `import.meta`).
    pub module_url: Option<Rc<str>>,
    /// Source line of each instruction, for error messages.
    pub lines: Vec<u32>,
    /// 1-based source column per instruction (0 = unknown), parallel to `lines`.
    pub cols: Vec<u32>,
    /// Inline caches for global-name instructions, indexed by the name's constant index.
    pub global_ic: Vec<Cell<u64>>,
    /// Sparse map from instruction index `ip` to index in `prop_ic` (or `NO_PROP_IC`).
    pub prop_ic_map: Rc<[u32]>,
    /// Inline caches for property instructions, allocated only for property ops.
    pub prop_ic: Vec<PropIc>,
    /// Source text of each call's callee (`obj.method`), by instruction offset, for
    /// "x is not a function" messages. Sorted by offset.
    pub call_names: Rc<[(u32, Rc<str>)]>,
    /// The function's source text for `Function.prototype.toString` (§20.2.3.5): the
    /// whole script it came from and the byte range of this function in it. `None` for
    /// the built-in prelude, whose functions read as native code.
    pub source_text: Option<(Rc<str>, u32, u32)>,
    /// Optional eval scope metadata referenced by `Op::SetCtxMeta`. Empty for non-eval functions.
    pub(crate) ctx_metas: Vec<Rc<crate::heap::EvalScopeMeta>>,
    /// Native code from the baseline JIT, made on the first call.
    pub jit: crate::jit::JitSlot,
    /// Set on a function compiled lazily: `code` is empty until the first call compiles
    /// the body (see `compiler::LazyFn`); the other fields already hold their values.
    pub lazy: Option<Rc<crate::compiler::LazyFn>>,
}

impl FunctionCode {
    /// Recognises the idiomatic numeric comparators `(a, b) => a - b` (returns `Some(1)`) and
    /// `(a, b) => b - a` (returns `Some(-1)`), whatever parameter prologue the compiler emitted,
    /// so `Array.prototype.sort` can order plain numbers without calling back into the VM.
    pub fn numeric_comparator_sign(&self) -> Option<i8> {
        let ops = self.code.as_slice();
        let body = match ops {
            [Op::LoadArg(0), Op::StoreLocal(0), Op::Pop, Op::LoadArg(1), Op::StoreLocal(1), Op::Pop, rest @ ..]
            | [Op::LoadArg(0), Op::StorePopLocal(0), Op::LoadArg(1), Op::StorePopLocal(1), rest @ ..]
            | [Op::ArgToLocal { arg: 0, slot: 0 }, Op::ArgToLocal { arg: 1, slot: 1 }, rest @ ..] => rest,
            other => other,
        };
        match body {
            [Op::LoadLocal(0), Op::SubLocal(1), Op::Return, ..] | [Op::LoadLocal(0), Op::LoadLocal(1), Op::Sub, Op::Return, ..] => Some(1),
            [Op::LoadLocal(1), Op::SubLocal(0), Op::Return, ..] | [Op::LoadLocal(1), Op::LoadLocal(0), Op::Sub, Op::Return, ..] => Some(-1),
            _ => None,
        }
    }

    /// A copy of this code and every nested function with empty inline caches, so one
    /// compilation can be run in another realm (caches hold heap-specific shape ids).
    pub fn fresh_copy(&self) -> Rc<FunctionCode> {
        Rc::new(FunctionCode {
            name: self.name.clone(),
            code: self.code.clone(),
            consts: self.consts.clone(),
            functions: self.functions.iter().map(|f| f.fresh_copy()).collect(),
            obj_templates: self.obj_templates.iter().map(ObjectTemplate::fresh).collect(),
            length: self.length,
            nlocals: self.nlocals,
            strict: self.strict,
            unmapped_args: self.unmapped_args,
            is_arrow: self.is_arrow,
            is_constructor: self.is_constructor,
            is_class_constructor: self.is_class_constructor,
            is_derived_constructor: self.is_derived_constructor,
            is_generator: self.is_generator,
            is_async: self.is_async,
            uses_fn_env: self.uses_fn_env,
            pure_leaf: self.pure_leaf,
            leaf_max_arg: self.leaf_max_arg,
            leaf_max_stack: self.leaf_max_stack,
            elem_leaf: self.elem_leaf,
            reads_this: Cell::new(self.reads_this.get()),
            module_url: self.module_url.clone(),
            lines: self.lines.clone(),
            cols: self.cols.clone(),
            global_ic: (0..self.global_ic.len()).map(|_| Cell::new(0)).collect(),
            prop_ic_map: Rc::clone(&self.prop_ic_map),
            prop_ic: vec![PropIc::default(); self.prop_ic.len()],
            call_names: self.call_names.clone(),
            ctx_metas: self.ctx_metas.clone(),
            jit: crate::jit::JitSlot::default(),
            source_text: self.source_text.clone(),
            lazy: self.lazy.as_ref().map(|l| Rc::new(l.fresh_copy())),
        })
    }

    /// Whether running this code can observe its `this` value: a `this` or `super`
    /// expression, a direct `eval`, or an arrow function (which sees the enclosing `this`).
    /// A sloppy-mode call skips ToObject of `this` when nothing can read it.
    pub fn reads_this(&self) -> bool {
        match self.reads_this.get() {
            1 => true,
            2 => false,
            _ => {
                let r = self.code.iter().any(|op| match op {
                    Op::This
                    | Op::ThisGetProp(_)
                    | Op::ThisGetMethod(_)
                    | Op::ThisSetPropLocal { .. }
                    | Op::BindThis
                    | Op::GetSuperProp(_)
                    | Op::SetSuperProp(_)
                    | Op::SuperElemRef(_)
                    | Op::GetSuperRef
                    | Op::SetSuperRef
                    | Op::SuperCall(_)
                    | Op::SuperCallSpread
                    | Op::DirectEval { .. }
                    | Op::DirectEvalSpread { .. } => true,
                    Op::Closure(i) => self.functions.get(*i as usize).is_none_or(|f| f.is_arrow),
                    _ => false,
                });
                self.reads_this.set(if r { 1 } else { 2 });
                r
            }
        }
    }

    /// The source text of this function (`Function.prototype.toString`), if it has one.
    pub fn source_slice(&self) -> Option<&str> {
        let (text, start, end) = self.source_text.as_ref()?;
        text.get(*start as usize..*end as usize)
    }

    /// The callee text of the call instruction at `ip`, if it was a plain name or member.
    pub fn call_name(&self, ip: usize) -> Option<&str> {
        let i = self.call_names.binary_search_by_key(&(ip as u32), |e| e.0).ok()?;
        Some(&self.call_names[i].1)
    }
}

/// Returns `(pure_leaf, leaf_max_arg, leaf_max_stack)` where `pure_leaf` is true if `ops` is an
/// acyclic, call-free leaf body running safely on fixed stack arrays without pushing a VM frame.
pub fn compute_pure_leaf_meta(
    ops: &[Op],
    nlocals: u32,
    is_derived: bool,
    is_gen: bool,
    is_async: bool,
) -> (bool, u8, u8) {
    if is_derived || is_gen || is_async || nlocals > 16 || ops.is_empty() || ops.len() > 64 {
        return (false, u8::MAX, u8::MAX);
    }
    let mut pushes = 0usize;
    let mut max_arg = 0u32;
    for (ip, op) in ops.iter().enumerate() {
        let next_ip = ip + 1;
        match *op {
            Op::LoadArg(i) => {
                pushes += 1;
                max_arg = max_arg.max(i + 1);
            }
            Op::ArgToLocal { arg, slot } => {
                if u32::from(slot) >= nlocals {
                    return (false, u8::MAX, u8::MAX);
                }
                max_arg = max_arg.max(u32::from(arg) + 1);
            }
            Op::EqNull | Op::NotEqNull | Op::StrictEqNull | Op::StrictNotEqNull => {}
            Op::Const(_) | Op::Undefined | Op::Null | Op::True | Op::False | Op::Dup | Op::LoadLocal(_) => {
                pushes += 1;
            }
            Op::Pop | Op::Swap | Op::StoreLocal(_) | Op::StorePopLocal(_)
            | Op::Add | Op::Sub | Op::Mul | Op::Div | Op::Mod | Op::Exp
            | Op::Shl | Op::Shr | Op::UShr | Op::BitAnd | Op::BitOr | Op::BitXor
            | Op::Neg | Op::Plus | Op::ToNumeric | Op::Not | Op::BitNot | Op::Inc | Op::Dec
            | Op::AddConst(_) | Op::SubConst(_) | Op::MulConst(_) | Op::ModConst(_) | Op::BitAndConst(_)
            | Op::AddLocal(_) | Op::SubLocal(_) | Op::MulLocal(_) | Op::StrictEq
            | Op::StrictNotEq | Op::Eq | Op::NotEq | Op::Lt | Op::LtEq | Op::Gt | Op::GtEq
            | Op::Return | Op::ReturnUndefined => {}
            Op::Jump(t) | Op::JumpIfFalse(t) | Op::JumpIfTrue(t) | Op::JumpIfFalseKeep(t)
            | Op::JumpIfTrueKeep(t) | Op::JumpIfNotNullishKeep(t) | Op::JumpIfNotNullish(t)
            | Op::JumpIfNotNullishPop(t) | Op::JumpIfNullishPop(t)
            | Op::JumpIfNotUndefinedKeep(t) | Op::JumpIfLocalNotLtConst { target: t, .. }
            | Op::JumpIfLocalNotLtLocal { target: t, .. }
            | Op::JumpIfLocalNotLtEqConst { target: t, .. }
            | Op::JumpIfLocalNotLtEqLocal { target: t, .. } => {
                if (t as usize) < next_ip || (t as usize) > ops.len() {
                    return (false, u8::MAX, u8::MAX);
                }
            }
            _ => return (false, u8::MAX, u8::MAX),
        }
        if pushes > 24 {
            return (false, u8::MAX, u8::MAX);
        }
    }
    (true, max_arg.min(255) as u8, pushes as u8)
}

/// Whether `ops` is an "element reader" body that `Vm::try_elem_leaf` can run without a
/// frame: straight-line code over at most 4 locals and 8 stack slots, built only from
/// argument, local, `this` and constant loads, element reads, and one final `Return`. Every
/// local read must follow a write of that slot by `ArgToLocal`, so no read can see a
/// temporal-dead-zone hole. Element reads are the only ops that could have effects, and the
/// runner gives up before doing anything when one of them is not a plain dense-array read.
pub fn compute_elem_leaf(ops: &[Op], nlocals: u32, is_derived: bool, is_gen: bool, is_async: bool) -> bool {
    if is_derived || is_gen || is_async || nlocals > 4 || ops.len() > 24 {
        return false;
    }
    let mut written = [false; 4];
    let mut depth: i32 = 0;
    let mut reads = 0;
    for op in ops.iter() {
        match *op {
            Op::ArgToLocal { arg, slot } => {
                if slot >= 4 || arg >= 8 {
                    return false;
                }
                written[slot as usize] = true;
            }
            Op::LoadArg(i) => {
                if i >= 8 {
                    return false;
                }
                depth += 1;
            }
            Op::LoadLocal(s) => {
                if s >= 4 || !written[s as usize] {
                    return false;
                }
                depth += 1;
            }
            Op::This | Op::Const(_) => depth += 1,
            Op::GetElem => {
                if depth < 2 {
                    return false;
                }
                depth -= 1;
                reads += 1;
            }
            Op::GetElemLocal { arr, idx } => {
                if arr >= 4 || idx >= 4 || !written[arr as usize] || !written[idx as usize] {
                    return false;
                }
                depth += 1;
                reads += 1;
            }
            // Straight-line code: whatever follows the first `Return` (the compiler's
            // implicit `ReturnUndefined`) can never run.
            Op::Return => return depth >= 1 && reads > 0,
            _ => return false,
        }
        if depth > 8 {
            return false;
        }
    }
    false
}

pub fn compute_pure_leaf(
    ops: &[Op],
    nlocals: u32,
    is_derived: bool,
    is_gen: bool,
    is_async: bool,
) -> bool {
    compute_pure_leaf_meta(ops, nlocals, is_derived, is_gen, is_async).0
}

#[cfg(test)]
mod size_tests {
    /// The interpreter copies an `Op` per instruction and moves `Val`s on every stack
    /// operation; growing either slows every script down.
    #[test]
    fn hot_types_stay_small() {
        assert!(std::mem::size_of::<super::Op>() <= 12);
        assert!(std::mem::size_of::<crate::value::Val>() <= 24);
    }
}
