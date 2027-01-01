//! The compiler: AST to bytecode.
//!
//! Each function is compiled once. Variables go in frame-local slots unless an inner
//! function mentions their name, in which case they live in a heap context (the test
//! is by name, so it is conservative: shadowing only costs a context slot, never
//! correctness). Jumps out of `try`/`finally`, loops with iterators on the stack and
//! scopes with contexts emit the needed cleanup inline.

use std::collections::{HashMap, HashSet};
use std::cell::Cell;
use std::rc::Rc;

use crate::ast::*;
use crate::bytecode::{build_prop_ic_map, compute_elem_leaf, compute_pure_leaf_meta, FunctionCode, ObjectTemplate, Op, PropIc};
use crate::numconv::number_to_string;
use crate::value::Val;
use crate::module_graph::{ImportEntry, IndirectExport, ModuleInfo, ModuleType};

#[derive(Debug, Clone, PartialEq)]
pub struct CompileError {
    pub message: String,
    pub line: u32,
}

impl std::fmt::Display for CompileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} (line {})", self.message, self.line)
    }
}

type CResult<T> = Result<T, CompileError>;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum BindKind {
    Var,
    Let,
    Const,
    Function,
    Param,
    Class,
    Catch,
    Callee,
    Import,
}

impl BindKind {
    fn lexical(self) -> bool {
        matches!(self, BindKind::Let | BindKind::Const | BindKind::Class)
    }

    fn is_tdz(self) -> bool {
        self.lexical() || matches!(self, BindKind::Param)
    }

    fn tag(self) -> u8 {
        match self {
            BindKind::Var => 0,
            BindKind::Let => 1,
            BindKind::Const => 2,
            BindKind::Function => 3,
            BindKind::Param => 4,
            BindKind::Class => 5,
            BindKind::Catch => 6,
            BindKind::Callee => 7,
            BindKind::Import => 8,
        }
    }

    fn from_tag(tag: u8) -> Self {
        match tag {
            1 => BindKind::Let,
            2 => BindKind::Const,
            3 => BindKind::Function,
            4 => BindKind::Param,
            5 => BindKind::Class,
            6 => BindKind::Catch,
            7 => BindKind::Callee,
            8 => BindKind::Import,
            _ => BindKind::Var,
        }
    }
}

#[derive(Clone, Debug)]
enum Loc {
    Local(u32),
    Ctx(u32),
    Global,
    Import { ns_var: String, prop: String },
}

#[derive(Clone, Debug)]
struct Binding {
    name: String,
    kind: BindKind,
    loc: Loc,
    /// A lexical local whose declaration has been compiled: later references in the
    /// same function cannot see it uninitialised, so they skip the TDZ check.
    ready: bool,
    /// A parameter a mapped arguments object may alias: the context slot holding that
    /// arguments object.
    mapped: Option<u32>,
}

use crate::heap::FxBuildHasher;

/// A set of names hashed with the fast non-keyed hasher: compile-time name sets are
/// looked up for nearly every identifier in a script.
type FxSet = HashSet<Name, FxBuildHasher>;

#[derive(Clone, Debug, Default)]
struct Scope {
    bindings: Vec<Binding>,
    has_ctx: bool,
    is_with: bool,
    is_var_env: bool,
    /// `switch` bodies: a case can be entered past a declaration, so keep every check.
    keep_tdz_checks: bool,
    /// Name to position in `bindings` (the last binding of that name), kept once the
    /// scope is big enough that scanning it for every identifier would cost more. A
    /// bundle's top-level scope can hold thousands of names.
    index: Option<HashMap<String, u32, FxBuildHasher>>,
    /// Changes whenever the scope does (0: not stamped yet); see `next_scope_stamp`.
    stamp: u64,
    /// The scope as a lazily compiled function sees it (`Compiler::lazy_env`), with the
    /// stamp it was taken at.
    snap: Option<(u64, Rc<Scope>)>,
}

/// The scopes around a lazily compiled function, outermost first (`Compiler::lazy_env`).
type LazyEnv = Rc<[Rc<Scope>]>;

/// A fresh, never reused stamp for `Scope::stamp`.
fn next_scope_stamp() -> u64 {
    thread_local! {
        static NEXT: Cell<u64> = const { Cell::new(1) };
    }
    NEXT.with(|n| {
        let v = n.get();
        n.set(v + 1);
        v
    })
}

/// Scopes with at least this many bindings look names up through `Scope::index`.
const SCOPE_INDEX_MIN: usize = 16;

impl Scope {
    fn new(bindings: Vec<Binding>, has_ctx: bool, is_with: bool, is_var_env: bool) -> Scope {
        let mut s = Scope { bindings, has_ctx, is_with, is_var_env, keep_tdz_checks: false, index: None, stamp: 0, snap: None };
        s.reindex();
        s
    }

    /// Records that the scope changed, so a lazily compiled function snapshots it again.
    fn touch(&mut self) {
        self.stamp = 0;
    }

    /// The scope as a function compiled later sees it: only bindings in contexts, the
    /// global scope or a module's imports (a nested function cannot reach the enclosing
    /// function's plain locals; the capture analysis puts every name it uses elsewhere).
    fn snapshot(&mut self) -> Rc<Scope> {
        if self.stamp == 0 {
            self.stamp = next_scope_stamp();
        }
        if let Some((st, s)) = &self.snap
            && *st == self.stamp
        {
            return Rc::clone(s);
        }
        let bindings: Vec<Binding> = self.bindings.iter().filter(|b| !matches!(b.loc, Loc::Local(_))).cloned().collect();
        let s = Rc::new(Scope::new(bindings, self.has_ctx, false, self.is_var_env));
        self.snap = Some((self.stamp, Rc::clone(&s)));
        s
    }

    /// Rebuilds `index` after `bindings` changed other than by `push`.
    fn reindex(&mut self) {
        self.touch();
        self.index = (self.bindings.len() >= SCOPE_INDEX_MIN).then(|| {
            let mut m = HashMap::with_capacity_and_hasher(self.bindings.len(), FxBuildHasher);
            for (i, b) in self.bindings.iter().enumerate() {
                m.insert(b.name.clone(), i as u32);
            }
            m
        });
    }

    fn push(&mut self, b: Binding) {
        self.touch();
        let i = self.bindings.len();
        if let Some(m) = &mut self.index {
            m.insert(b.name.clone(), i as u32);
        }
        self.bindings.push(b);
        if self.index.is_none() && self.bindings.len() >= SCOPE_INDEX_MIN {
            self.reindex();
        }
    }

    /// The last binding named `name`.
    fn find(&self, name: &str) -> Option<&Binding> {
        match &self.index {
            Some(m) => m.get(name).map(|&i| &self.bindings[i as usize]),
            None => self.bindings.iter().rev().find(|b| b.name == name),
        }
    }

    fn find_mut(&mut self, name: &str) -> Option<&mut Binding> {
        self.touch();
        match &self.index {
            Some(m) => match m.get(name) {
                Some(&i) => Some(&mut self.bindings[i as usize]),
                None => None,
            },
            None => self.bindings.iter_mut().rev().find(|b| b.name == name),
        }
    }
}

#[derive(Clone, Debug)]
enum ControlKind {
    Loop,
    Switch,
    Label,
    Try,
    Finally(Vec<Stmt>),
}

#[derive(Clone, Debug)]
struct Control {
    kind: ControlKind,
    labels: Vec<String>,
    breaks: Vec<usize>,
    continues: Vec<usize>,
    /// Number of scopes active where a jump to this construct lands.
    scope_len: usize,
    /// Values this construct keeps on the stack (popped when a jump crosses it).
    stack_items: u32,
    /// An iterator to close when a jump leaves this construct: 0 none, 1 a sync for-of
    /// loop (its handler is installed for the whole loop), 2 an async for-of loop, 3 an
    /// array destructuring (closed only while its [[Done]] local is false).
    iter_close: u8,
    /// The local holding that iterator, so it can be closed whatever else is on the
    /// stack (a `yield` inside an expression leaves temporaries above it).
    iter_slot: u32,
    /// The [[Done]] local of an array destructuring.
    done_slot: u32,
}

/// A destructuring target's evaluated property reference: object local plus a constant
/// name, a key local, or a private name's brand local and name constant.
#[derive(Clone, Copy)]
enum TargetRef {
    Named(u32, u32),
    Keyed(u32, u32),
    Private(u32, u32, u32),
}

/// A key an object rest pattern must leave out.
enum RestKey {
    Static(String),
    /// A computed key, saved in a temporary local.
    Temp(u32),
}

enum Resolved {
    /// Slot, kind, and whether the binding is known to be initialised here.
    Local(u32, BindKind, bool),
    Ctx(u16, u32, BindKind, bool),
    /// A mapped parameter: depth, its slot, and the slot of the arguments object.
    Mapped(u16, u32, u32),
    Global(Option<BindKind>),
    Import(String, String),
}

struct FnState {
    /// See `FunctionCode::unmapped_args`.
    unmapped_args: bool,
    code: Vec<Op>,
    lines: Vec<u32>,
    cols: Vec<u32>,
    call_names: Vec<(u32, Rc<str>)>,
    consts: Vec<Val>,
    str_consts: HashMap<Rc<str>, u32, FxBuildHasher>,
    functions: Vec<Rc<FunctionCode>>,
    obj_templates: Vec<ObjectTemplate>,
    scopes: Vec<Scope>,
    nlocals: u32,
    captured: FxSet,
    strict: bool,
    is_script: bool,
    is_async: bool,
    is_generator: bool,
    has_eval: bool,
    /// Every `arguments` in this function is the last argument of an `f.apply(x, arguments)`
    /// call (see `Op::CallApplyArgs`).
    apply_arguments_only: bool,
    /// A class field initializer, or an arrow function inside one: a direct eval here
    /// may not mention `arguments`.
    in_class_field: bool,
    in_eval: bool,
    /// In eval code, the scope count at the eval body's top level (Annex B copies
    /// apply only to functions declared deeper than this).
    eval_top_scopes: usize,
    /// Block functions (by address) that Annex B does not copy to a `var`.
    annex_b_skip: Vec<usize>,
    ctx_metas: Vec<Rc<crate::heap::EvalScopeMeta>>,
    controls: Vec<Control>,
    pending_labels: Vec<String>,
    completion: Option<u32>,
    line: u32,
    col: u32,
    chain_jumps: Vec<Vec<usize>>,
    /// Byte range of this function's source text, for `Function.prototype.toString`.
    src_span: Option<(u32, u32)>,
    /// Every position at or below this may be a jump target (it was read with `here()`),
    /// so `emit` never fuses an instruction into the one before it there.
    label_floor: std::cell::Cell<usize>,
}

struct PrivateScope {
    brand_var: String,
    names: HashSet<String>,
}

pub struct Compiler {
    fns: Vec<FnState>,
    private_scopes: Vec<PrivateScope>,
    next_synth: u32,
    module_url: Option<Rc<str>>,
    /// The next `function()` compiles a function declaration: its name is bound in the
    /// enclosing scope (mutable), not inside its own body like a function expression's.
    decl_fn: bool,
    /// Bounds recursion so absurdly nested code is an error, not a process abort.
    stack: crate::stack::StackGuard,
    /// The source being compiled, when its functions should keep their source text.
    source: Option<Rc<str>>,
    /// One shared `Rc<str>` per distinct string constant across every function of this
    /// compilation, so names compare by pointer in inline caches and property tables.
    strings: std::collections::HashSet<Rc<str>, FxBuildHasher>,
    /// Each function's name walk, made once for the whole compilation.
    refs_cache: RefsCache,
    /// The scope chain last handed to a lazily compiled function, with the scope stamps
    /// it was built from: sibling functions (a bundle's thousands of module functions)
    /// share it.
    lazy_env: Option<(Vec<u64>, LazyEnv)>,
    /// Compiling module code (its functions are parsed again as module code).
    module_code: bool,
    /// For a lazily compiled function: the scopes around its definition, outermost first,
    /// looked up after every scope of `fns` (shared, not copied, between compilations).
    outer_env: Option<Rc<[Rc<Scope>]>>,
    /// The next function is compiled now, not lazily: it is called where it stands, or
    /// wrapped in parentheses, the usual sign of a function that runs at once.
    eager_next: bool,
}

/// Compiles a classic script. Top-level `var`/functions become global object
/// properties; top-level `let`/`const` go in the global lexical scope.
pub fn compile_script(program: &Program) -> CResult<Rc<FunctionCode>> {
    compile_script_from(program, None)
}

/// Compiles a classic script that was loaded from `url` (shown in `error.stack` and used
/// as the referrer of its `import()` calls).
pub fn compile_script_from(program: &Program, url: Option<&str>) -> CResult<Rc<FunctionCode>> {
    let mut c = Compiler { fns: Vec::new(), private_scopes: Vec::new(), next_synth: 0, module_url: url.map(Rc::from), decl_fn: false, stack: crate::stack::StackGuard::new(), strings: Default::default(), refs_cache: Default::default(), source: None, lazy_env: None, module_code: false, outer_env: None, eager_next: false };
    c.script(program)
}

/// `compile_script_from`, keeping each function's source text from `src`.
pub fn compile_script_with_source(program: &Program, url: Option<&str>, src: Rc<str>) -> CResult<Rc<FunctionCode>> {
    let mut c = Compiler { fns: Vec::new(), private_scopes: Vec::new(), next_synth: 0, module_url: url.map(Rc::from), decl_fn: false, stack: crate::stack::StackGuard::new(), strings: Default::default(), refs_cache: Default::default(), source: Some(src), lazy_env: None, module_code: false, outer_env: None, eager_next: false };
    c.script(program)
}

/// `compile_module`, keeping each function's source text from `src`.
pub fn compile_module_with_source(program: &Program, url: &str, src: Rc<str>) -> CResult<Rc<FunctionCode>> {
    let mut c = Compiler {
        fns: Vec::new(),
        private_scopes: Vec::new(),
        next_synth: 0,
        module_url: Some(Rc::from(url)),
        decl_fn: false,
        stack: crate::stack::StackGuard::new(),
        strings: Default::default(), refs_cache: Default::default(),
        source: Some(src),
        lazy_env: None, module_code: false, outer_env: None, eager_next: false,
    };
    c.module(program).map(|(code, _)| code)
}

/// `compile_module_with_source`, also returning the module's static record (its
/// requested modules, import and export entries, and whether it uses top-level await).
pub(crate) fn compile_module_record(program: &Program, url: &str, src: Rc<str>) -> CResult<(Rc<FunctionCode>, ModuleInfo)> {
    let mut c = Compiler {
        fns: Vec::new(),
        private_scopes: Vec::new(),
        next_synth: 0,
        module_url: Some(Rc::from(url)),
        decl_fn: false,
        stack: crate::stack::StackGuard::new(),
        strings: Default::default(), refs_cache: Default::default(),
        source: Some(src),
        lazy_env: None, module_code: false, outer_env: None, eager_next: false,
    };
    c.module(program)
}

/// Compiles a direct `eval` script with access to enclosing `Context` chains, keeping
/// each function's source text from `src`.
pub(crate) fn compile_eval_with_source(
    program: &Program,
    outer: &[EvalScopeDesc],
    caller_strict: bool,
    src: Rc<str>,
) -> CResult<Rc<FunctionCode>> {
    let mut c = Compiler { fns: Vec::new(), private_scopes: Vec::new(), next_synth: 0, module_url: None, decl_fn: false, stack: crate::stack::StackGuard::new(), strings: Default::default(), refs_cache: Default::default(), source: Some(src), lazy_env: None, module_code: false, outer_env: None, eager_next: false };
    c.eval_script(program, outer, caller_strict)
}

pub(crate) struct EvalScopeDesc {
    pub meta: Option<Rc<crate::heap::EvalScopeMeta>>,
}

/// Compiles an ES module. The module's namespace object is passed as argument 0.
pub fn compile_module(program: &Program, url: &str) -> CResult<Rc<FunctionCode>> {
    let mut c = Compiler {
        fns: Vec::new(),
        private_scopes: Vec::new(),
        next_synth: 0,
        module_url: Some(Rc::from(url)),
        decl_fn: false,
        stack: crate::stack::StackGuard::new(),
        strings: Default::default(), refs_cache: Default::default(),
        source: None,
        lazy_env: None, module_code: false, outer_env: None, eager_next: false,
    };
    c.module(program).map(|(code, _)| code)
}

/// A function whose body is compiled on its first call (see `Compiler::lazy_function`).
pub struct LazyFn {
    /// The scopes around the function where it was defined (`Compiler::lazy_env`).
    env: Rc<[Rc<Scope>]>,
    source: Rc<str>,
    /// The function's span; it starts at its `function` keyword.
    span: crate::span::Span,
    name: Rc<str>,
    is_decl: bool,
    unnamed_decl: bool,
    outer_strict: bool,
    module: bool,
    module_url: Option<Rc<str>>,
    /// The compiled function, shared with every `fresh_copy` of the code that holds it.
    shared: Rc<std::cell::OnceCell<Result<Rc<FunctionCode>, String>>>,
    /// This is a fresh copy: its result is a `fresh_copy` of the shared one, with
    /// inline caches of its own.
    copy: bool,
    local: std::cell::OnceCell<Result<Rc<FunctionCode>, String>>,
}

impl std::fmt::Debug for LazyFn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "LazyFn({} at {}:{}, compiled: {})", self.name, self.span.line, self.span.col, self.is_compiled())
    }
}

impl LazyFn {
    pub fn fresh_copy(&self) -> LazyFn {
        LazyFn {
            env: Rc::clone(&self.env),
            source: Rc::clone(&self.source),
            span: self.span,
            name: self.name.clone(),
            is_decl: self.is_decl,
            unnamed_decl: self.unnamed_decl,
            outer_strict: self.outer_strict,
            module: self.module,
            module_url: self.module_url.clone(),
            shared: Rc::clone(&self.shared),
            copy: true,
            local: std::cell::OnceCell::new(),
        }
    }

    /// Whether the body has been compiled already (for tests and statistics).
    pub fn is_compiled(&self) -> bool {
        self.local.get().is_some() || (!self.copy && self.shared.get().is_some())
    }

    fn compile(&self) -> Result<Rc<FunctionCode>, String> {
        let func = crate::parser::parse_function_at(&self.source, self.span, self.module, self.outer_strict, self.is_decl, self.unnamed_decl)
            .map_err(|e| format!("SyntaxError: {e}"))?;
        let mut c = Compiler {
            fns: Vec::new(),
            private_scopes: Vec::new(),
            next_synth: 0,
            module_url: self.module_url.clone(),
            decl_fn: false,
            stack: crate::stack::StackGuard::new(),
            strings: Default::default(),
            refs_cache: Default::default(),
            source: Some(Rc::clone(&self.source)),
            lazy_env: None,
            module_code: self.module,
            // Names resolve through the scopes around the definition exactly as they did
            // where the function was defined.
            outer_env: Some(Rc::clone(&self.env)),
            eager_next: false,
        };
        c.new_fn(self.outer_strict, false, FxSet::default());
        c.decl_fn = self.is_decl;
        c.function(&func, &self.name).map_err(|e| format!("SyntaxError: {e}"))
    }
}

/// The compiled form of a lazily compiled function (`code.lazy` must be set): its body
/// is parsed again and compiled on the first request, and the result is kept.
pub fn materialize(code: &FunctionCode) -> Result<Rc<FunctionCode>, String> {
    let Some(l) = &code.lazy else {
        return Err("internal: materialize on a compiled function".into());
    };
    l.local
        .get_or_init(|| {
            let r = l.shared.get_or_init(|| l.compile());
            match r {
                Ok(c) if l.copy => Ok(c.fresh_copy()),
                other => other.clone(),
            }
        })
        .clone()
}

fn unsupported<T>(what: &str, line: u32) -> CResult<T> {
    Err(CompileError { message: format!("priti12 does not support {what} yet"), line })
}

impl Compiler {
    /// A name walk that shares this compilation's per-function cache.
    fn new_refs(&self) -> Refs {
        Refs { cache: Some(self.refs_cache.clone()), ..Refs::default() }
    }

    fn f(&mut self) -> &mut FnState {
        self.fns.last_mut().expect("function state")
    }

    fn fr(&self) -> &FnState {
        self.fns.last().expect("function state")
    }

    fn emit(&mut self, op: Op) -> usize {
        let f = self.f();
        let len = f.code.len();
        // Peephole: `store; Pop` becomes one store-and-pop when nothing can jump between them.
        if matches!(op, Op::Pop) && len > f.label_floor.get() {
            let fused = match f.code[len - 1] {
                Op::StoreLocal(i) if i <= u16::MAX as u32 => Some(Op::StorePopLocal(i as u16)),
                Op::StoreCtx(d, i) => Some(Op::StorePopCtx(d, i)),
                _ => None,
            };
            if let Some(fused) = fused {
                f.code[len - 1] = fused;
                return len - 1;
            }
        }
        if matches!(op, Op::Return) && len > f.label_floor.get() && matches!(f.code[len - 1], Op::Undefined) {
            f.code[len - 1] = Op::ReturnUndefined;
            return len - 1;
        }
        f.code.push(op);
        f.lines.push(f.line);
        f.cols.push(f.col);
        f.code.len() - 1
    }

    fn here(&self) -> usize {
        let f = self.fr();
        let len = f.code.len();
        if f.label_floor.get() < len {
            f.label_floor.set(len);
        }
        len
    }

    fn patch(&mut self, at: usize, target: usize) {
        let t = target as u32;
        let op = &mut self.f().code[at];
        *op = match *op {
            Op::Jump(_) => Op::Jump(t),
            Op::JumpIfFalse(_) => Op::JumpIfFalse(t),
            Op::JumpIfTrue(_) => Op::JumpIfTrue(t),
            Op::JumpIfLocalNotLtConst { slot, k, .. } => Op::JumpIfLocalNotLtConst { slot, k, target: t },
            Op::JumpIfLocalNotLtLocal { a, b, .. } => Op::JumpIfLocalNotLtLocal { a, b, target: t },
            Op::JumpIfLocalNotLtEqConst { slot, k, .. } => Op::JumpIfLocalNotLtEqConst { slot, k, target: t },
            Op::JumpIfLocalNotLtEqLocal { a, b, .. } => Op::JumpIfLocalNotLtEqLocal { a, b, target: t },
            Op::JumpIfFalseKeep(_) => Op::JumpIfFalseKeep(t),
            Op::JumpIfTrueKeep(_) => Op::JumpIfTrueKeep(t),
            Op::JumpIfNotNullishKeep(_) => Op::JumpIfNotNullishKeep(t),
            Op::JumpIfNotNullish(_) => Op::JumpIfNotNullish(t),
            Op::JumpIfNotNullishPop(_) => Op::JumpIfNotNullishPop(t),
            Op::JumpIfNullishPop(_) => Op::JumpIfNullishPop(t),
            Op::JumpIfNotUndefinedKeep(_) => Op::JumpIfNotUndefinedKeep(t),
            Op::JumpIfEmpty(_) => Op::JumpIfEmpty(t),
            Op::EnterTry(_) => Op::EnterTry(t),
            Op::IterNext(_) => Op::IterNext(t),
            Op::IterNextGuarded(_) => Op::IterNextGuarded(t),
            Op::AsyncIterReturnCall(_) => Op::AsyncIterReturnCall(t),
            Op::GenReturnCheck(_) => Op::GenReturnCheck(t),
            other => other,
        };
    }

    fn patch_here(&mut self, at: usize) {
        let h = self.here();
        self.patch(at, h);
    }

    fn str_const(&mut self, s: &str) -> u32 {
        if let Some(&i) = self.fr().str_consts.get(s) {
            return i;
        }
        let rc = match self.strings.get(s) {
            Some(rc) => Rc::clone(rc),
            None => {
                let rc: Rc<str> = Rc::from(s);
                self.strings.insert(Rc::clone(&rc));
                rc
            }
        };
        let f = self.f();
        f.consts.push(Val::String(Rc::clone(&rc)));
        let i = f.consts.len() as u32 - 1;
        f.str_consts.insert(rc, i);
        i
    }

    fn num_const(&mut self, n: f64) -> u32 {
        let f = self.f();
        f.consts.push(Val::Number(n));
        f.consts.len() as u32 - 1
    }

    fn new_local(&mut self) -> u32 {
        let f = self.f();
        f.nlocals += 1;
        f.nlocals - 1
    }

    fn line(&self) -> u32 {
        self.fr().line
    }

    fn new_fn(&mut self, strict: bool, is_script: bool, captured: FxSet) {
        self.fns.push(FnState {
            code: Vec::new(),
            lines: Vec::new(),
            cols: Vec::new(),
            call_names: Vec::new(),
            consts: Vec::new(),
            str_consts: HashMap::default(),
            functions: Vec::new(),
            obj_templates: Vec::new(),
            scopes: Vec::new(),
            nlocals: 0,
            captured,
            strict,
            is_script,
            is_async: false,
            is_generator: false,
            has_eval: false,
            apply_arguments_only: false,
            in_class_field: false,
            in_eval: false,
            eval_top_scopes: 0,
            annex_b_skip: Vec::new(),
            ctx_metas: Vec::new(),
            controls: Vec::new(),
            pending_labels: Vec::new(),
            completion: None,
            line: 1,
            col: 0,
            chain_jumps: Vec::new(),
            src_span: None,
            label_floor: std::cell::Cell::new(0),
            unmapped_args: false,
        });
    }

    fn finish_fn(&mut self, name: &str, length: u32, is_arrow: bool, is_constructor: bool) -> Rc<FunctionCode> {
        self.finish_fn_flags(name, length, is_arrow, is_constructor, false, false, false, false)
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_fn_flags(
        &mut self,
        name: &str,
        length: u32,
        is_arrow: bool,
        is_constructor: bool,
        is_class_constructor: bool,
        is_derived_constructor: bool,
        is_generator: bool,
        is_async: bool,
    ) -> Rc<FunctionCode> {
        let f = self.fns.pop().expect("function state");
        let nconsts = f.consts.len();
        let (prop_ic_map, prop_ic_len) = build_prop_ic_map(&f.code);
        let (pure_leaf, leaf_max_arg, leaf_max_stack) =
            compute_pure_leaf_meta(&f.code, f.nlocals, is_derived_constructor, is_generator, is_async);
        let elem_leaf = !pure_leaf
            && compute_elem_leaf(&f.code, f.nlocals, is_derived_constructor, is_generator, is_async);
        let uses_fn_env = f.code.iter().any(|op| matches!(op, Op::SuperCall(_) | Op::SuperCallSpread | Op::NewTarget | Op::DirectEval { .. } | Op::DirectEvalSpread { .. }))
            || f.functions.iter().any(|g| g.is_arrow && g.uses_fn_env);
        Rc::new(FunctionCode {
            name: Rc::from(name),
            code: f.code,
            consts: f.consts,
            functions: f.functions,
            obj_templates: f.obj_templates,
            length,
            nlocals: f.nlocals,
            strict: f.strict,
            unmapped_args: f.unmapped_args,
            is_arrow,
            is_constructor,
            is_class_constructor,
            is_derived_constructor,
            is_generator,
            is_async,
            uses_fn_env,
            pure_leaf,
            leaf_max_arg,
            leaf_max_stack,
            elem_leaf,
            reads_this: std::cell::Cell::new(0),
            module_url: self.module_url.clone(),
            lines: f.lines,
            cols: f.cols,
            call_names: f.call_names.into(),
            global_ic: (0..nconsts).map(|_| Cell::new(0)).collect(),
            prop_ic_map,
            prop_ic: vec![PropIc::default(); prop_ic_len],
            ctx_metas: f.ctx_metas,
            jit: crate::jit::JitSlot::default(),
            lazy: None,
            source_text: match (&self.source, f.src_span) {
                (Some(s), Some((a, b))) if a < b => Some((Rc::clone(s), a, b)),
                _ => None,
            },
        })
    }

    fn fresh_synth(&mut self, prefix: &str) -> String {
        // Unique across compilations: an eval's synthetic bindings must never shadow the
        // ones of the code around it (a class brand in particular).
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.next_synth = self.next_synth.wrapping_add(1);
        format!("\0{prefix}_{id}")
    }

    fn resolve_private_brand(&self, name: &str, line: u32) -> CResult<String> {
        for s in self.private_scopes.iter().rev() {
            if s.names.contains(name) {
                return Ok(s.brand_var.clone());
            }
        }
        Err(CompileError { message: format!("Private field '#{name}' must be declared in an enclosing class"), line })
    }

    fn emit_load_private_brand(&mut self, name: &str) -> CResult<()> {
        let line = self.line();
        let var = self.resolve_private_brand(name, line)?;
        self.emit_load_name(&var)
    }

    // -----------------------------------------------------------------------
    // Scopes

    fn enter_scope(&mut self, decls: &[(String, BindKind)], global: bool) {
        self.enter_scope_meta(decls, global, false, false, false);
    }

    fn any_eval_env(&self) -> bool {
        self.fns.iter().any(|f| f.has_eval || f.in_eval)
    }

    fn enter_scope_meta(
        &mut self,
        decls: &[(String, BindKind)],
        global: bool,
        is_var_env: bool,
        is_param_env: bool,
        has_implicit_arguments: bool,
    ) {
        let mut scope = Scope { is_var_env, ..Scope::default() };
        // Only an eval inside this function (or a function nested in it) can see this
        // function's bindings by name; an eval in an enclosing function cannot, so the
        // enclosing functions' evals do not force this function's locals into contexts.
        let capture_all = !global && (self.fr().has_eval || self.fr().in_eval);
        let mut ctx_slots = 0u32;
        let mut ctx_meta_names: Vec<(Rc<str>, u8)> = Vec::new();
        let mut seen = HashSet::new();
        for (name, kind) in decls {
            if !seen.insert(name.clone()) {
                if let Some(b) = scope.find_mut(name)
                    && (*kind == BindKind::Function || kind.lexical())
                {
                    b.kind = *kind;
                }
                continue;
            }
            let loc = if global {
                Loc::Global
            } else if capture_all || self.fr().captured.contains(name.as_str()) {
                ctx_slots += 1;
                if capture_all {
                    ctx_meta_names.push((Rc::from(name.as_str()), kind.tag()));
                }
                Loc::Ctx(ctx_slots - 1)
            } else {
                Loc::Local(self.new_local())
            };
            scope.push(Binding { name: name.clone(), kind: *kind, loc, ready: false, mapped: None });
        }
        scope.has_ctx = ctx_slots > 0 || (capture_all && is_var_env);
        scope.touch();
        if scope.has_ctx {
            self.emit(Op::PushContext(ctx_slots));
            if capture_all {
                let meta = Rc::new(crate::heap::EvalScopeMeta {
                    names: ctx_meta_names,
                    is_var_env,
                    is_param_env,
                    has_implicit_arguments,
                    privates: None,
                });
                let idx = self.fr().ctx_metas.len() as u32;
                self.f().ctx_metas.push(meta);
                self.emit(Op::SetCtxMeta(idx));
            }
        }
        // Lexical locals start uninitialised; var-like context slots start undefined.
        for b in scope.bindings.clone() {
            match (b.loc, b.kind.lexical()) {
                (Loc::Local(i), true) => {
                    self.emit(Op::Empty);
                    self.emit(Op::StoreLocal(i));
                    self.emit(Op::Pop);
                }
                (Loc::Ctx(i), false) if b.kind != BindKind::Param => {
                    self.emit(Op::InitCtxUndefined(i));
                }
                _ => {}
            }
        }
        self.f().scopes.push(scope);
    }

    fn exit_scope(&mut self) {
        if let Some(s) = self.f().scopes.pop()
            && s.has_ctx
        {
            self.emit(Op::PopContext);
        }
    }

    fn resolve_full(&self, name: &str) -> CResult<(Resolved, Option<u16>)> {
        let mut depth: u16 = 0;
        let mut ctx_hops: u16 = 0;
        let mut saw_with = false;
        let last = self.fns.len() - 1;
        for (fi, f) in self.fns.iter().enumerate().rev() {
            for s in f.scopes.iter().rev() {
                if s.is_with {
                    saw_with = true;
                }
                if let Some(b) = s.find(name) {
                    let resolved = match &b.loc {
                        Loc::Local(i) if fi == last => Resolved::Local(*i, b.kind, b.ready),
                        Loc::Local(_) => {
                            return Err(CompileError {
                                message: format!("internal: '{name}' captured but not in a context"),
                                line: self.fr().line,
                            });
                        }
                        Loc::Ctx(i) => match b.mapped {
                            Some(m) => Resolved::Mapped(depth, *i, m),
                            None => Resolved::Ctx(depth, *i, b.kind, b.ready),
                        },
                        Loc::Global => Resolved::Global(Some(b.kind)),
                        Loc::Import { ns_var, prop } => Resolved::Import(ns_var.clone(), prop.clone()),
                    };
                    return Ok((resolved, saw_with.then_some(ctx_hops)));
                }
                if s.has_ctx {
                    depth += 1;
                    ctx_hops = ctx_hops.saturating_add(1);
                }
            }
            // A sloppy direct eval in `f` may declare `name` there while it runs, so a
            // binding found further out is looked up through `f`'s eval variables first.
            if f.has_eval && !f.strict {
                saw_with = true;
            }
        }
        if let Some(env) = &self.outer_env {
            for s in env.iter().rev() {
                if let Some(b) = s.find(name) {
                    let resolved = match &b.loc {
                        Loc::Local(_) => {
                            return Err(CompileError {
                                message: format!("internal: '{name}' captured but not in a context"),
                                line: self.fr().line,
                            });
                        }
                        Loc::Ctx(i) => match b.mapped {
                            Some(m) => Resolved::Mapped(depth, *i, m),
                            None => Resolved::Ctx(depth, *i, b.kind, b.ready),
                        },
                        Loc::Global => Resolved::Global(Some(b.kind)),
                        Loc::Import { ns_var, prop } => Resolved::Import(ns_var.clone(), prop.clone()),
                    };
                    return Ok((resolved, saw_with.then_some(ctx_hops)));
                }
                if s.has_ctx {
                    depth += 1;
                    ctx_hops = ctx_hops.saturating_add(1);
                }
            }
        }
        Ok((Resolved::Global(None), saw_with.then_some(ctx_hops)))
    }

    /// Marks the innermost local binding `name` as initialised (see `Binding::ready`).
    fn mark_ready(&mut self, name: &str) {
        for s in self.f().scopes.iter_mut().rev() {
            let keep = s.keep_tdz_checks;
            if let Some(b) = s.find_mut(name) {
                b.ready = !keep;
                return;
            }
        }
    }

    /// The local slot of `name` if it can be read and written without checks.
    fn plain_local(&self, name: &str) -> CResult<Option<u32>> {
        let (res, with_hops) = self.resolve_full(name)?;
        if with_hops.is_some() {
            return Ok(None);
        }
        Ok(match res {
            Resolved::Local(i, BindKind::Var | BindKind::Function | BindKind::Catch, _) => Some(i),
            Resolved::Local(i, BindKind::Let | BindKind::Param, true) => Some(i),
            _ => None,
        })
    }

    /// The local slot of `name` if it can be read without a TDZ check (includes ready `const`).
    fn plain_read_local(&self, name: &str) -> CResult<Option<u32>> {
        let (res, with_hops) = self.resolve_full(name)?;
        if with_hops.is_some() {
            return Ok(None);
        }
        Ok(match res {
            Resolved::Local(i, BindKind::Var | BindKind::Function | BindKind::Catch | BindKind::Callee, _) => Some(i),
            Resolved::Local(i, BindKind::Let | BindKind::Const | BindKind::Class | BindKind::Param, true) => Some(i),
            _ => None,
        })
    }

    fn emit_load_resolved(&mut self, name: &str, r: &Resolved) -> CResult<()> {
        let n = self.str_const(name);
        match r {
            Resolved::Local(i, k, false) if k.is_tdz() => {
                self.emit(Op::LoadLocalChecked(*i, n));
            }
            Resolved::Local(i, _, _) => {
                self.emit(Op::LoadLocal(*i));
            }
            Resolved::Ctx(d, i, k, ready)
                if (k.lexical() || (*k == BindKind::Param && !ready)) && *i <= u16::MAX as u32 =>
            {
                self.emit(Op::LoadCtxChecked(*d, *i as u16, n));
            }
            Resolved::Ctx(d, i, _, _) => {
                self.emit(Op::LoadCtx(*d, *i));
            }
            Resolved::Mapped(d, i, m) => {
                self.emit(Op::LoadMappedParam(*d, *i | (*m << 16)));
            }
            Resolved::Global(_) => {
                if name == "undefined" {
                    self.emit(Op::Undefined);
                } else if matches!(r, Resolved::Global(None)) && self.any_eval_env() {
                    self.emit(Op::LoadEvalDyn(n));
                } else {
                    self.emit(Op::LoadGlobal(n));
                }
            }
            Resolved::Import(ns_var, prop) => {
                self.emit_load_name(ns_var)?;
                let p = self.str_const(prop);
                self.emit(Op::GetProp(p));
            }
        }
        Ok(())
    }

    fn emit_load_name(&mut self, name: &str) -> CResult<()> {
        let (res, with_hops) = self.resolve_full(name)?;
        if let Some(limit) = with_hops {
            let n = self.str_const(name);
            self.emit(Op::FindWith { name: n, limit });
            let jf = self.emit(Op::JumpIfEmpty(0));
            let strict = self.fr().strict;
            self.emit(Op::GetWithBinding(n, strict));
            let done = self.emit(Op::Jump(0));
            self.patch_here(jf);
            self.emit(Op::Pop);
            self.emit_load_resolved(name, &res)?;
            self.patch_here(done);
            return Ok(());
        }
        self.emit_load_resolved(name, &res)
    }

    fn emit_store_resolved(&mut self, name: &str, r: &Resolved, init: bool) -> CResult<()> {
        let n = self.str_const(name);
        let strict = self.fr().strict;
        match r {
            Resolved::Import(..) => {
                self.emit(Op::ThrowConstAssign(n));
            }
            Resolved::Local(_, BindKind::Callee, _) | Resolved::Ctx(_, _, BindKind::Callee, _) if !init => {
                if strict {
                    self.emit(Op::ThrowConstAssign(n));
                }
            }
            Resolved::Local(_, BindKind::Const, _) | Resolved::Ctx(_, _, BindKind::Const, _) if !init => {
                self.emit(Op::ThrowConstAssign(n));
            }
            Resolved::Local(i, k, false) if k.is_tdz() && !init => {
                self.emit(Op::StoreLocalChecked(*i, n));
            }
            Resolved::Local(i, k, _) => {
                self.emit(Op::StoreLocal(*i));
                if init && k.is_tdz() {
                    self.mark_ready(name);
                }
            }
            Resolved::Ctx(d, i, k, ready)
                if (k.lexical() || (*k == BindKind::Param && !ready)) && !init && *i <= u16::MAX as u32 =>
            {
                self.emit(Op::StoreCtxChecked(*d, *i as u16, n));
            }
            Resolved::Ctx(d, i, k, _) => {
                self.emit(Op::StoreCtx(*d, *i));
                if init && k.is_tdz() {
                    self.mark_ready(name);
                }
            }
            Resolved::Mapped(d, i, m) => {
                self.emit(Op::StoreMappedParam(*d, *i | (*m << 16)));
            }
            Resolved::Global(Some(BindKind::Const)) if !init => {
                self.emit(Op::ThrowConstAssign(n));
            }
            Resolved::Global(Some(k)) if k.lexical() && init => {
                self.emit(Op::InitGlobalLex(n));
            }
            Resolved::Global(_) => {
                if matches!(r, Resolved::Global(None)) && self.any_eval_env() {
                    self.emit(Op::StoreEvalDyn(n));
                } else {
                    self.emit(Op::StoreGlobal(n));
                }
            }
        }
        Ok(())
    }

    /// Stores the top of the stack into `name`, leaving it on the stack.
    /// `init` is true for the binding's own declaration.
    fn emit_store_name(&mut self, name: &str, init: bool) -> CResult<()> {
        let (res, with_hops) = self.resolve_full(name)?;
        if !init && let Some(limit) = with_hops {
            let n = self.str_const(name);
            self.emit(Op::FindWith { name: n, limit });
            let jf = self.emit(Op::JumpIfEmpty(0));
            let strict = self.fr().strict;
            self.emit(Op::CheckWithBinding(n, strict));
            self.emit(Op::Swap);
            self.emit(Op::SetProp(n));
            let done = self.emit(Op::Jump(0));
            self.patch_here(jf);
            self.emit(Op::Pop);
            self.emit_store_resolved(name, &res, init)?;
            self.patch_here(done);
            return Ok(());
        }
        self.emit_store_resolved(name, &res, init)
    }

    /// Annex B: a function declared in a block is also assigned to the enclosing
    /// function's `var` of the same name when its declaration is reached.
    fn emit_annex_b_copy(&mut self, name: &str) -> CResult<()> {
        let f = self.fr();
        let Some((func_idx, func_scope)) = f.scopes.iter().enumerate().rev().find(|(_, s)| s.is_var_env).or_else(|| f.scopes.first().map(|s| (0, s))) else {
            return Ok(());
        };
        let Some(b) = func_scope.bindings.iter().find(|b| b.name == name && (b.kind == BindKind::Var || ((func_scope.is_var_env || (func_idx == 0 && f.is_script && !f.in_eval)) && (b.kind == BindKind::Function || (f.in_eval && b.kind == BindKind::Param))))).cloned() else {
            if f.in_eval {
                // Eval code declares its vars dynamically (`DeclareEvalVar`): store through
                // the dynamic chain, which skips the block's own lexical binding.
                self.emit_load_name(name)?;
                let n = self.str_const(name);
                self.emit(Op::StoreEvalDyn(n));
                self.emit(Op::Pop);
            }
            return Ok(());
        };
        let depth = f.scopes[func_idx + 1..].iter().filter(|s| s.has_ctx).count() as u16;
        self.emit_load_name(name)?;
        match b.loc {
            Loc::Local(i) => self.emit(Op::StoreLocal(i)),
            Loc::Ctx(i) => self.emit(Op::StoreCtx(depth, i)),
            Loc::Global => {
                let n = self.str_const(name);
                self.emit(Op::StoreGlobal(n))
            }
            Loc::Import { .. } => 0,
        };
        self.emit(Op::Pop);
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Scripts and functions

    fn script(&mut self, p: &Program) -> CResult<Rc<FunctionCode>> {
        if p.module {
            return unsupported("modules", 1);
        }
        let mut refs = self.new_refs();
        refs.stmts(&p.body);
        refs.check(1)?;
        self.new_fn(p.strict, true, refs.nested);
        self.f().has_eval = refs.has_eval;

        let mut vars = Vec::new();
        let mut skip = Vec::new();
        var_declared_names_ex(&p.body, !p.strict, &[], &mut vars, &mut skip);
        self.f().annex_b_skip = skip;
        let funcs = function_decls(&p.body);
        let lex = lexical_decls(&p.body, false);
        let mut decls: Vec<(String, BindKind)> = vars.iter().map(|n| (n.clone(), BindKind::Var)).collect();
        decls.extend(funcs.iter().filter_map(|f| f.name.as_deref().map(str::to_string)).map(|n| (n, BindKind::Function)));
        decls.extend(lex.iter().cloned());
        // GlobalDeclarationInstantiation (§16.1.7): every check runs before any binding
        // is made, so a script that fails creates none.
        let mut fn_names: Vec<String> = Vec::new();
        for f in &funcs {
            if let Some(n) = &f.name
                && !fn_names.iter().any(|x| x == n)
            {
                fn_names.push(n.to_string());
            }
        }
        let plain: Vec<&String> = vars.iter().filter(|n| !fn_names.contains(n)).collect();
        for (n, _) in &lex {
            let c = self.str_const(n);
            self.emit(Op::CheckGlobalLex(c));
        }
        for n in fn_names.iter().chain(plain.iter().copied()) {
            let c = self.str_const(n);
            self.emit(Op::CheckGlobalVar(c, 0));
        }
        for n in &fn_names {
            let c = self.str_const(n);
            self.emit(Op::CheckGlobalVar(c, 1));
        }
        for n in &plain {
            let c = self.str_const(n);
            self.emit(Op::CheckGlobalVar(c, 2));
        }
        for (n, k) in &lex {
            let c = self.str_const(n);
            self.emit(Op::DeclareLex(c, *k == BindKind::Const));
        }
        for n in &fn_names {
            let c = self.str_const(n);
            self.emit(Op::DeclareGlobalFunc(c, false));
        }
        for n in &plain {
            let c = self.str_const(n);
            self.emit(Op::DeclareVar(c));
        }
        self.enter_scope(&decls, true);
        let completion = self.new_local();
        self.f().completion = Some(completion);
        self.hoist_functions(&funcs)?;
        for s in &p.body {
            self.stmt(s)?;
        }
        self.emit(Op::LoadLocal(completion));
        self.emit(Op::Return);
        Ok(self.finish_fn("", 0, false, false))
    }

    fn eval_script(
        &mut self,
        p: &Program,
        outer: &[EvalScopeDesc],
        caller_strict: bool,
    ) -> CResult<Rc<FunctionCode>> {
        if p.module {
            return unsupported("modules in eval", 1);
        }
        let strict = caller_strict || p.strict;
        let mut refs = self.new_refs();
        refs.stmts(&p.body);
        refs.check(1)?;

        let target_var_idx = if strict {
            None
        } else {
            outer.iter().rposition(|d| d.meta.as_ref().is_some_and(|m| m.is_var_env))
        };
        // Would a `var vname` in this eval clash with a lexical binding of the caller?
        let clash = |vname: &str| -> bool {
            if strict {
                return false;
            }
            let boundary = target_var_idx.unwrap_or(0);
            for (idx, desc) in outer.iter().enumerate().rev() {
                if idx < boundary && target_var_idx.is_some() {
                    break;
                }
                let Some(meta) = &desc.meta else { continue };
                if idx > boundary || target_var_idx.is_none() {
                    if meta.names.iter().any(|(n, tag)| &**n == vname && matches!(BindKind::from_tag(*tag), BindKind::Let | BindKind::Const | BindKind::Class | BindKind::Function)) {
                        return true;
                    }
                } else {
                    if meta.is_param_env && meta.has_implicit_arguments && vname == "arguments" {
                        return true;
                    }
                    for (n, tag) in &meta.names {
                        if &**n == vname {
                            let k = BindKind::from_tag(*tag);
                            if k.lexical() || (meta.is_param_env && k == BindKind::Param) {
                                return true;
                            }
                        }
                    }
                }
            }
            false
        };

        let mut plain_vars = Vec::new();
        var_declared_names(&p.body, false, &mut plain_vars);
        let funcs = function_decls(&p.body);
        let lex = lexical_decls(&p.body, false);

        // Annex B (B.3.3.3): block functions whose `var` would clash with a caller's
        // lexical binding are not hoisted (no error).
        let mut probe = Vec::new();
        let mut probe_skip = Vec::new();
        var_declared_names_ex(&p.body, !strict, &[], &mut probe, &mut probe_skip);
        let blocked: Vec<String> = probe.iter().filter(|n| !plain_vars.contains(n) && clash(n)).cloned().collect();
        let mut vars = Vec::new();
        let mut annex_skip = Vec::new();
        var_declared_names_ex(&p.body, !strict, &blocked, &mut vars, &mut annex_skip);

        let mut all_var_names = vars.clone();
        for f in &funcs {
            if let Some(n) = &f.name
                && !all_var_names.iter().any(|x| x == n)
            {
                all_var_names.push(n.to_string());
            }
        }

        for vname in &all_var_names {
            if clash(vname) {
                return Err(CompileError { message: format!("Identifier '{vname}' has already been declared"), line: 1 });
            }
        }

        self.new_fn(strict, true, refs.nested);
        self.f().has_eval = refs.has_eval;
        self.f().in_eval = true;
        self.f().annex_b_skip = annex_skip;

        for desc in outer {
            let mut bindings = Vec::new();
            let is_var_env = desc.meta.as_ref().is_some_and(|m| m.is_var_env);
            if let Some(meta) = &desc.meta {
                for (slot, (name, tag)) in meta.names.iter().enumerate() {
                    bindings.push(Binding {
                        name: name.to_string(),
                        kind: BindKind::from_tag(*tag),
                        loc: Loc::Ctx(slot as u32),
                        ready: true,
                        mapped: None,
                    });
                }
            }
            self.f().scopes.push(Scope::new(bindings, true, false, is_var_env));
            if let Some((bv, names)) = desc.meta.as_ref().and_then(|m| m.privates.as_ref()) {
                self.private_scopes.push(PrivateScope { brand_var: bv.to_string(), names: names.iter().map(|n| n.to_string()).collect() });
            }
        }

        if strict {
            let mut decls: Vec<(String, BindKind)> = vars.iter().map(|n| (n.clone(), BindKind::Var)).collect();
            decls.extend(funcs.iter().filter_map(|f| f.name.as_deref().map(str::to_string)).map(|n| (n, BindKind::Function)));
            decls.extend(lex.iter().cloned());
            self.enter_scope_meta(&decls, false, true, false, false);
        } else {
            if !all_var_names.is_empty() {
                let depth_to_target: u16 = match target_var_idx {
                    Some(tidx) => (outer.len() - 1 - tidx) as u16,
                    None => u16::MAX,
                };
                if let Some(tidx) = target_var_idx {
                    for vname in &all_var_names {
                        let in_target = outer[tidx].meta.as_ref().is_some_and(|m| m.names.iter().any(|(n, _)| &**n == vname.as_str()));
                        if !in_target {
                            for scope in self.f().scopes.iter_mut().take(tidx) {
                                scope.bindings.retain(|b| &b.name != vname);
                                scope.reindex();
                            }
                        }
                    }
                }
                if depth_to_target == u16::MAX {
                    // The global object is the variable environment: EvalDeclarationInstantiation
                    // checks every name (steps 3.a, 8, 10) before it binds any.
                    let fn_names: Vec<String> =
                        funcs.iter().filter_map(|f| f.name.as_deref().map(str::to_string)).collect();
                    for vname in &all_var_names {
                        let c = self.str_const(vname);
                        self.emit(Op::CheckGlobalVar(c, 0));
                    }
                    for vname in &all_var_names {
                        let c = self.str_const(vname);
                        self.emit(Op::CheckGlobalVar(
                            c,
                            if fn_names.contains(vname) { 1 } else { 2 },
                        ));
                    }
                    for vname in &all_var_names {
                        let c = self.str_const(vname);
                        if fn_names.contains(vname) {
                            self.emit(Op::DeclareGlobalFunc(c, true));
                        } else {
                            self.emit(Op::DeclareEvalVar(c, depth_to_target));
                        }
                    }
                } else {
                    for vname in &all_var_names {
                        let exists_in_target = target_var_idx.is_some_and(|tidx| {
                            outer[tidx].meta.as_ref().is_some_and(|m| {
                                m.names.iter().any(|(n, _)| &**n == vname.as_str())
                            })
                        });
                        if !exists_in_target {
                            let c = self.str_const(vname);
                            self.emit(Op::DeclareEvalVar(c, depth_to_target));
                        }
                    }
                }
            }
            if !lex.is_empty() {
                self.enter_scope_meta(&lex, false, false, false, false);
            }
        }

        let completion = self.new_local();
        self.f().completion = Some(completion);
        self.f().eval_top_scopes = self.fr().scopes.len();
        self.hoist_functions(&funcs)?;
        for s in &p.body {
            self.stmt(s)?;
        }
        self.emit(Op::LoadLocal(completion));
        self.emit(Op::Return);
        Ok(self.finish_fn("", 0, false, false))
    }

    /// Compiles an ES module body.
    /// Argument 0 is the module namespace object (`__exports`).
    /// Compiles a module into its module function and its static record
    /// (ParseModule, §16.2.1.6.1).
    ///
    /// The module function is a generator over two phases. Called with
    /// `(env, ns_0, ns_1, ...)` it suspends at once; the first resumption is
    /// InitializeEnvironment: it stores the namespaces of the requested modules that
    /// it imports from (`ns_i` is the namespace of request `i`), puts one getter per
    /// exported local binding on `env` (keyed by the binding's name), instantiates
    /// the hoisted functions and suspends again. The second resumption evaluates the
    /// module body. A module with top-level `await` suspends at each `await`; the VM
    /// settles its evaluation promise when the body returns or throws.
    fn module(&mut self, p: &Program) -> CResult<(Rc<FunctionCode>, ModuleInfo)> {
        self.module_code = true;
        let mut refs = self.new_refs();
        refs.stmts(&p.body);
        refs.check(1)?;

        let mut info = ModuleInfo::default();
        // A ModuleRequest is a specifier and a phase: `import defer` of a module that is
        // also imported eagerly is a request of its own, evaluated in its own place.
        // So is a request for the same specifier with another `type` attribute.
        let mut request_of: HashMap<(String, bool, ModuleType), usize> = HashMap::new();
        let mut request = |src: &str, defer: bool, ty: ModuleType, info: &mut ModuleInfo| -> usize {
            if let Some(&i) = request_of.get(&(src.to_string(), defer, ty)) {
                return i;
            }
            info.requests.push(Rc::from(src));
            info.deferred.push(defer);
            info.types.push(ty);
            request_of.insert((src.to_string(), defer, ty), info.requests.len() - 1);
            info.requests.len() - 1
        };
        // (local, request, imported name) of `import x` / `import { a as x }`.
        let mut named_imports: Vec<(String, usize, String)> = Vec::new();
        // (local, request) of `import * as x`.
        let mut namespace_imports: Vec<(String, usize)> = Vec::new();
        // (local, exported) before imported bindings are split off as indirect exports.
        let mut local_exports: Vec<(String, String)> = Vec::new();
        let mut has_default_binding = false;
        let mut anon_default_fn: Option<&Function> = None;

        for s in &p.body {
            match s {
                Stmt::Import(imp) => {
                    let r = request(&imp.source, imp.defer, ModuleType::from_attributes(&imp.attributes), &mut info);
                    for sp in &imp.specifiers {
                        let (local, name) = match sp {
                            ImportSpecifier::Default(local) => (local, Some("default")),
                            ImportSpecifier::Named { imported, local } => (local, Some(imported.as_str())),
                            ImportSpecifier::Namespace(local) => (local, None),
                        };
                        match name {
                            Some(n) => named_imports.push((local.clone(), r, n.to_string())),
                            None => namespace_imports.push((local.clone(), r)),
                        }
                        info.imports.push(ImportEntry { request: r, name: name.map(Rc::from) });
                    }
                }
                Stmt::Export(exp) => match &**exp {
                    ExportDecl::Decl(inner, _) => {
                        let mut names = Vec::new();
                        match inner {
                            Stmt::Var(d) => {
                                for decl in &d.decls {
                                    collect_names(&decl.target, &mut names);
                                }
                            }
                            Stmt::Function(f) => names.extend(f.name.as_deref().map(str::to_string)),
                            Stmt::Class(c) => names.extend(c.name.as_deref().map(str::to_string)),
                            _ => {}
                        }
                        local_exports.extend(names.into_iter().map(|n| (n.clone(), n)));
                    }
                    ExportDecl::Default(inner, _) => match inner {
                        Stmt::Function(f) if f.name.is_some() => {
                            local_exports.push((f.name.as_deref().unwrap_or_default().to_string(), "default".to_string()));
                        }
                        Stmt::Class(c) if c.name.is_some() => {
                            local_exports.push((c.name.as_deref().unwrap_or_default().to_string(), "default".to_string()));
                        }
                        other => {
                            // `export default function () {}` is a hoistable declaration
                            // named "default" (§16.2.3.7); other forms are evaluated in place.
                            if let Stmt::Function(f) = other {
                                anon_default_fn = Some(f);
                            }
                            has_default_binding = true;
                            local_exports.push(("\0default".to_string(), "default".to_string()));
                        }
                    },
                    ExportDecl::Named { specifiers, source: None, .. } => {
                        for (local, exported) in specifiers {
                            local_exports.push((local.clone(), exported.clone()));
                        }
                    }
                    ExportDecl::Named {
                        specifiers,
                        source: Some(src),
                        ..
                    } => {
                        let r = request(src, false, ModuleType::JavaScript, &mut info);
                        for (imported, exported) in specifiers {
                            info.indirect_exports.push(IndirectExport { export: Rc::from(exported.as_str()), request: r, import: Some(Rc::from(imported.as_str())) });
                        }
                    }
                    ExportDecl::All { alias, source, .. } => {
                        let r = request(source, false, ModuleType::JavaScript, &mut info);
                        match alias {
                            Some(name) => info.indirect_exports.push(IndirectExport { export: Rc::from(name.as_str()), request: r, import: None }),
                            None => info.star_exports.push(r),
                        }
                    }
                },
                _ => {}
            }
        }

        // A local export of an imported binding is an indirect export (ParseModule step
        // 10): of the imported module's binding for a named import, and of its namespace
        // (as `export * as x from`) for a namespace import, so two paths to one module's
        // namespace are the same export and never ambiguous.
        let mut env_locals: Vec<String> = Vec::new();
        for (local, exported) in &local_exports {
            if let Some((_, r, imported)) = named_imports.iter().find(|(l, ..)| l == local) {
                info.indirect_exports.push(IndirectExport { export: Rc::from(exported.as_str()), request: *r, import: Some(Rc::from(imported.as_str())) });
                continue;
            }
            if let Some((_, r)) = namespace_imports.iter().find(|(l, _)| l == local)
                && !info.deferred[*r]
            {
                // (A deferred namespace is a value of its own, exported as a local binding.)
                info.indirect_exports.push(IndirectExport {
                    export: Rc::from(exported.as_str()),
                    request: *r,
                    import: None,
                });
                continue;
            }
            info.local_exports.push((Rc::from(exported.as_str()), Rc::from(local.as_str())));
            if !env_locals.contains(local) {
                env_locals.push(local.clone());
            }
        }

        // Requests imported by name are read through their namespace variable.
        let mut ns_requests: Vec<usize> = named_imports.iter().map(|(_, r, _)| *r).collect();
        ns_requests.sort_unstable();
        ns_requests.dedup();
        let ns_var = |r: usize| format!("\0mod_{r}");

        // Bindings read by synthesized getters and hoisted closures live in the module
        // Context so they stay reachable after the module function suspends.
        for &r in &ns_requests {
            refs.nested.insert(ns_var(r).into());
        }
        for local in &env_locals {
            refs.nested.insert(local.clone().into());
        }

        self.new_fn(true, false, refs.nested);

        let mut vars = Vec::new();
        var_declared_names(&p.body, false, &mut vars);
        let funcs = function_decls(&p.body);
        let lex = lexical_decls(&p.body, false);
        let mut decls: Vec<(String, BindKind)> = Vec::new();
        for &r in &ns_requests {
            decls.push((ns_var(r), BindKind::Let));
        }
        for (local, _) in &namespace_imports {
            decls.push((local.clone(), BindKind::Const));
        }
        if has_default_binding {
            decls.push(("\0default".to_string(), BindKind::Let));
        }
        decls.extend(vars.iter().map(|n| (n.clone(), BindKind::Var)));
        decls.extend(funcs.iter().filter_map(|f| f.name.as_deref().map(str::to_string)).map(|n| (n, BindKind::Function)));
        decls.extend(lex.iter().cloned());

        self.enter_scope(&decls, false);

        // Imported bindings read the live export through the imported module's namespace.
        if let Some(scope) = self.f().scopes.last_mut() {
            for (local, r, prop) in &named_imports {
                scope.push(Binding {
                    name: local.clone(),
                    kind: BindKind::Import,
                    loc: Loc::Import { ns_var: ns_var(*r), prop: prop.clone() },
                    ready: true,
                    mapped: None,
                });
            }
        }

        // Suspend before anything runs: the VM resumes for InitializeEnvironment.
        self.emit(Op::GenInit);

        // InitializeEnvironment.
        for &r in &ns_requests {
            self.emit(Op::LoadArg(1 + r as u32));
            self.emit_store_name(&ns_var(r), true)?;
            self.emit(Op::Pop);
        }
        for (local, r) in &namespace_imports {
            self.emit(Op::LoadArg(1 + *r as u32));
            self.emit_store_name(local, true)?;
            self.emit(Op::Pop);
        }
        for local in &env_locals {
            let getter = self.compile_module_getter(local)?;
            let parent = self.f();
            parent.functions.push(getter);
            let idx = parent.functions.len() as u32 - 1;
            let kc = self.str_const(local);
            self.emit(Op::LoadArg(0));
            self.emit(Op::Closure(idx));
            self.emit(Op::DefineField(kc));
            self.emit(Op::Pop);
        }
        self.hoist_functions(&funcs)?;
        if let Some(f) = anon_default_fn {
            self.decl_fn = true;
            self.emit_closure(f, "default")?;
            self.emit_store_name("\0default", true)?;
            self.emit(Op::Pop);
        }
        self.emit(Op::Undefined);
        self.emit(Op::YieldRaw);
        self.emit(Op::Pop);

        // Evaluation.
        for s in &p.body {
            if let Stmt::Export(exp) = s
                && let ExportDecl::Default(Stmt::Function(f), _) = &**exp
                && f.name.is_none()
            {
                continue;
            }
            self.stmt(s)?;
        }

        self.emit(Op::Undefined);
        self.emit(Op::Return);
        let code = self.finish_fn_flags("<module>", 0, false, false, false, false, true, false);
        info.has_tla = code.code.iter().any(|op| matches!(op, Op::Await));
        Ok((code, info))
    }

    /// Compiles a zero-arg getter closure for a module export live binding:
    /// `() => local` (when `prop` is None) or `() => ns_var[prop]` (when `prop` is Some).
    /// The getter a namespace uses to read exported local binding `var` (a TDZ
    /// ReferenceError before the binding is initialized).
    fn compile_module_getter(&mut self, var: &str) -> CResult<Rc<FunctionCode>> {
        self.new_fn(true, false, FxSet::default());
        self.emit_load_name(var)?;
        self.emit(Op::Return);
        Ok(self.finish_fn("get", 0, true, false))
    }

    fn hoist_functions(&mut self, funcs: &[&Function]) -> CResult<()> {
        for f in funcs {
            let name = f.name.clone().unwrap_or_default();
            self.decl_fn = true;
            self.emit_closure(f, &name)?;
            self.emit_store_name(&name, true)?;
            self.emit(Op::Pop);
        }
        Ok(())
    }

    fn emit_closure(&mut self, f: &Function, name: &str) -> CResult<()> {
        let code = match self.lazy_function(f, name) {
            Some(code) => code,
            None => self.function(f, name)?,
        };
        let parent = self.f();
        parent.functions.push(code);
        let i = parent.functions.len() as u32 - 1;
        self.emit(Op::Closure(i));
        Ok(())
    }

    /// A placeholder for `func` whose body is compiled on its first call (`materialize`),
    /// or `None` to compile it now. Page scripts define far more functions than a page
    /// load runs (a bundle registers every module up front), and compiling only the ones
    /// that run cuts the load's compile time. Taken for plain functions (not arrows,
    /// methods, generators or async functions) outside classes, `with` and direct
    /// `eval`, whose own body has no direct `eval` or `with`.
    fn lazy_function(&mut self, func: &Function, name: &str) -> Option<Rc<FunctionCode>> {
        if std::mem::take(&mut self.eager_next) || func.is_arrow || func.is_async || func.is_generator {
            return None;
        }
        let source = self.source.clone()?;
        if !self.private_scopes.is_empty()
            || self.fr().in_class_field
            || self.any_eval_env()
            || self.fns.iter().any(|f| f.scopes.iter().any(|s| s.is_with))
            || (func.span.end as usize) > source.len()
        {
            return None;
        }
        // `#name` references are checked against the enclosing classes while compiling
        // (an early error); a body that may hold one is compiled now.
        // An unparsed body has none: reading it stops at a `#name`, and the body is parsed.
        if !matches!(func.body, FunctionBody::Skipped(_))
            && source.as_bytes()[func.span.start as usize..func.span.end as usize].contains(&b'#')
        {
            return None;
        }
        let refs = Refs::take(&self.refs_cache, func);
        if refs.overflow || refs.has_eval || refs.has_with {
            // Compile now: errors are reported where they always were.
            self.refs_cache.borrow_mut().insert(func as *const Function as usize, refs);
            return None;
        }
        let is_decl = std::mem::take(&mut self.decl_fn);
        let env = self.lazy_env();
        let mut length = 0u32;
        for p in &func.params {
            if p.rest || p.default.is_some() {
                break;
            }
            length += 1;
        }
        let name: Rc<str> = Rc::from(name);
        let lazy = LazyFn {
            env,
            source: Rc::clone(&source),
            span: func.span,
            name: Rc::clone(&name),
            is_decl,
            unnamed_decl: is_decl && func.name.is_none(),
            // The parser's view of strictness where the function stands (class bodies and
            // heritage expressions are strict even inside sloppy code).
            outer_strict: func.strict || self.fr().strict,
            module: self.module_code,
            module_url: self.module_url.clone(),
            shared: Rc::new(std::cell::OnceCell::new()),
            copy: false,
            local: std::cell::OnceCell::new(),
        };
        thread_local! {
            static EMPTY_CALL_NAMES: Rc<[(u32, Rc<str>)]> = Rc::from(Vec::new());
            static EMPTY_IC_MAP: Rc<[u32]> = Rc::from(Vec::new());
        }
        Some(Rc::new(FunctionCode {
            name,
            code: Vec::new(),
            consts: Vec::new(),
            functions: Vec::new(),
            obj_templates: Vec::new(),
            length,
            nlocals: 0,
            strict: func.strict,
            unmapped_args: !func.strict && !simple_params(&func.params),
            is_arrow: false,
            is_constructor: true,
            is_class_constructor: false,
            is_derived_constructor: false,
            is_generator: false,
            is_async: false,
            uses_fn_env: false,
            pure_leaf: false,
            leaf_max_arg: 0,
            leaf_max_stack: 0,
            elem_leaf: false,
            reads_this: Cell::new(0),
            module_url: self.module_url.clone(),
            lines: Vec::new(),
            cols: Vec::new(),
            call_names: EMPTY_CALL_NAMES.with(Rc::clone),
            global_ic: Vec::new(),
            prop_ic_map: EMPTY_IC_MAP.with(Rc::clone),
            prop_ic: Vec::new(),
            ctx_metas: Vec::new(),
            jit: crate::jit::JitSlot::default(),
            source_text: (func.span.start < func.span.end).then_some((source, func.span.start, func.span.end)),
            lazy: Some(Rc::new(lazy)),
        }))
    }

    /// The scopes a function created here sees, outermost first, as `Scope::snapshot`s;
    /// shared with the previous lazily compiled function when no scope changed since.
    fn lazy_env(&mut self) -> Rc<[Rc<Scope>]> {
        let mut stamps: Vec<u64> = Vec::new();
        if let Some(env) = &self.outer_env {
            // The shared outer chain never changes; its address stands for it.
            stamps.push(env.as_ptr() as *const () as usize as u64 | (1 << 63));
        }
        for f in &mut self.fns {
            for s in &mut f.scopes {
                if s.stamp == 0 {
                    s.stamp = next_scope_stamp();
                }
                stamps.push(s.stamp);
            }
        }
        if let Some((st, env)) = &self.lazy_env
            && *st == stamps
        {
            return Rc::clone(env);
        }
        let mut env: Vec<Rc<Scope>> = self.outer_env.as_deref().map(<[Rc<Scope>]>::to_vec).unwrap_or_default();
        for f in &mut self.fns {
            for s in &mut f.scopes {
                let snap = s.snapshot();
                // A scope that holds nothing a nested function can reach, and makes no
                // context, does not change how names resolve from inside it.
                if snap.has_ctx || !snap.bindings.is_empty() {
                    env.push(snap);
                }
            }
        }
        let env: Rc<[Rc<Scope>]> = env.into();
        self.lazy_env = Some((stamps, Rc::clone(&env)));
        env
    }

    fn function(&mut self, func: &Function, name: &str) -> CResult<Rc<FunctionCode>> {
        if matches!(func.body, FunctionBody::Skipped(_)) {
            // A body left unparsed (built-in code) that has to be compiled now after all (a
            // function called at once, or one in a class or near `eval`): parse it in full.
            let source = self.source.clone().ok_or_else(|| CompileError { message: "internal: unparsed body without source".into(), line: func.span.line })?;
            let outer_strict = func.strict || self.fr().strict;
            let is_decl = self.decl_fn;
            let full = crate::parser::parse_function_at(&source, func.span, self.module_code, outer_strict, is_decl, is_decl && func.name.is_none())
                .map_err(|e| CompileError { message: e.to_string(), line: func.span.line })?;
            // The walk of the unparsed body is of no use for the parsed one.
            self.refs_cache.borrow_mut().remove(&(func as *const Function as usize));
            return self.function(&full, name);
        }
        let is_decl = std::mem::take(&mut self.decl_fn);
        let line = func.span.line;
        let col = func.span.col;
        let refs = Refs::take(&self.refs_cache, func);
        refs.check(line)?;
        // Every `arguments` here is the last argument of a top-level `f.apply(x, arguments)`:
        // those calls read the frame's arguments directly, so no arguments object is made.
        let apply_arguments_only = !func.is_arrow
            && !refs.has_eval
            && !refs.has_with
            && !refs.arguments_bound
            && refs.arguments_in_apply > 0
            && refs.arguments_mentions == refs.arguments_in_apply;
        let uses_arguments = !func.is_arrow && ((refs.arguments_mentions > 0 && !apply_arguments_only) || refs.has_eval);
        let in_class_field = func.is_arrow && self.fr().in_class_field;
        self.new_fn(func.strict, false, refs.nested);
        self.f().in_class_field = in_class_field;
        self.f().line = line;
        self.f().col = col;
        self.f().src_span = Some((func.span.start, func.span.end));
        self.f().is_async = func.is_async;
        self.f().is_generator = func.is_generator;
        self.f().has_eval = refs.has_eval;
        self.f().apply_arguments_only = apply_arguments_only;

        let body: &[Stmt] = match &func.body {
            FunctionBody::Block(b) => b,
            FunctionBody::Expr(_) | FunctionBody::Skipped(_) => &[],
        };
        let mut decls: Vec<(String, BindKind)> = Vec::new();
        let mut param_names = Vec::new();
        for p in &func.params {
            collect_names(&p.pattern, &mut param_names);
        }
        let mut vars = Vec::new();
        let mut skip = Vec::new();
        // B.3.3.1: block functions named like a parameter (or `arguments`) are not hoisted.
        let mut annex_blocked = param_names.clone();
        annex_blocked.push("arguments".into());
        var_declared_names_ex(body, !func.strict, &annex_blocked, &mut vars, &mut skip);
        self.f().annex_b_skip = skip;
        let funcs = function_decls(body);
        let lex = lexical_decls(body, false);
        let mut body_declared_names: HashSet<&str> = HashSet::new();
        for v in &vars {
            body_declared_names.insert(v);
        }
        for f in &funcs {
            if let Some(fnm) = &f.name {
                body_declared_names.insert(fnm);
            }
        }
        for (l, _) in &lex {
            body_declared_names.insert(l);
        }
        let has_param_expr = func.params.iter().any(|p| p.default.is_some() || !matches!(p.pattern, Pattern::Ident(..)));
        // §10.2.11 step 28: with parameter expressions the body's declarations live in their
        // own scope, so a default like `a = x` reads the outer `x` even when the body says
        // `var x` (minified code reuses short names this way all the time).
        let split_param_scope = has_param_expr
            && (refs.has_eval
                || param_names.iter().any(|p| body_declared_names.contains(p.as_str()))
                || body_declared_names.iter().any(|n| {
                    func.params.iter().any(|p| {
                        p.default.as_ref().is_some_and(|d| expr_mentions_ident(d, n)) || pattern_mentions_ident(&p.pattern, n)
                    })
                }));
        let declared = |n: &str| param_names.iter().any(|p| p == n) || body_declared_names.contains(n);
        let self_name = (!is_decl && !func.is_arrow && func.name.is_some() && !declared(name)).then(|| name.to_string());
        if let Some(n) = &self_name {
            decls.push((n.clone(), BindKind::Callee));
        }
        // §10.2.11 steps 16-17: only a parameter, or a function or lexical declaration,
        // named `arguments` replaces the arguments object; `var arguments` is the same
        // binding, still holding the object until something is assigned to it.
        let fn_or_lex_arguments =
            funcs.iter().any(|f| f.name.as_deref() == Some("arguments")) || lex.iter().any(|(l, _)| l == "arguments");
        let make_arguments = uses_arguments && !param_names.iter().any(|n| n == "arguments") && (split_param_scope || !fn_or_lex_arguments);
        if make_arguments {
            decls.push(("arguments".into(), BindKind::Var));
        }
        // §10.2.11 step 22: a sloppy function with simple parameters gets a mapped
        // arguments object. Its parameters live in the context so the arguments object
        // can alias them. (Functions with direct eval or `with` keep unmapped arguments.)
        let mapped_args = make_arguments
            && !func.strict
            && !has_param_expr
            && !func.params.iter().any(|p| p.rest)
            && !refs.has_eval
            && !refs.has_with
            && !param_names.is_empty()
            && param_names.len() <= 1024
            // Without a write through either side the aliasing cannot be observed.
            && (refs.arguments_escape || param_names.iter().any(|p| refs.assigned.contains(p.as_str())));
        let margs = mapped_args.then(|| self.fresh_synth("margs"));
        if let Some(m) = &margs {
            for n in &param_names {
                self.f().captured.insert(n.clone().into());
            }
            self.f().captured.insert(m.clone().into());
            decls.push((m.clone(), BindKind::Var));
        }
        decls.extend(param_names.iter().map(|n| (n.clone(), BindKind::Param)));
        if !split_param_scope {
            decls.extend(vars.iter().map(|n| (n.clone(), BindKind::Var)));
            decls.extend(funcs.iter().filter_map(|f| f.name.as_deref().map(str::to_string)).map(|n| (n, BindKind::Function)));
            decls.extend(lex.iter().cloned());
        }
        self.enter_scope_meta(&decls, false, true, has_param_expr, !func.is_arrow);
        // The mapping needs every slot to fit the packed operand; otherwise parameters
        // stay unmapped.
        let margs = margs.and_then(|m| {
            let scope = self.fr().scopes.last()?;
            let slot_of = |n: &str| match scope.find(n).map(|b| &b.loc) {
                Some(Loc::Ctx(i)) if *i <= 0xFFFF => Some(*i),
                _ => None,
            };
            let ms = slot_of(&m)?;
            param_names.iter().all(|n| slot_of(n).is_some()).then_some((m, ms))
        });
        if let Some((_, ms)) = &margs {
            let ms = *ms;
            if let Some(scope) = self.f().scopes.last_mut() {
                scope.touch();
                for b in scope.bindings.iter_mut() {
                    if b.kind == BindKind::Param {
                        b.mapped = Some(ms);
                    }
                }
            }
        }
        if has_param_expr {
            let param_locals: Vec<u32> = self
                .fr()
                .scopes
                .last()
                .map(|s| {
                    s.bindings
                        .iter()
                        .filter_map(|b| match (&b.loc, b.kind) {
                            (Loc::Local(i), BindKind::Param) => Some(*i),
                            _ => None,
                        })
                        .collect()
                })
                .unwrap_or_default();
            for i in param_locals {
                self.emit(Op::Empty);
                self.emit(Op::StoreLocal(i));
                self.emit(Op::Pop);
            }
        }

        if let Some(n) = &self_name {
            self.emit(Op::Callee);
            self.emit_store_name(n, true)?;
            self.emit(Op::Pop);
        }
        if make_arguments {
            self.f().unmapped_args = !func.strict && !simple_params(&func.params);
            self.emit(Op::CreateArguments);
            if let Some((m, _)) = &margs {
                // Later parameters with a repeated name win (§10.4.4.6 step 15).
                let mut seen: Vec<&str> = Vec::new();
                for (i, n) in param_names.iter().enumerate().rev() {
                    if seen.contains(&n.as_str()) || i > u16::MAX as usize {
                        continue;
                    }
                    seen.push(n);
                    if let (Resolved::Mapped(0, slot, _), None) = self.resolve_full(n)? {
                        self.emit(Op::MapArgParam(i as u16, slot));
                    }
                }
                let m = m.clone();
                self.emit_store_name(&m, true)?;
            }
            self.emit_store_name("arguments", true)?;
            self.emit(Op::Pop);
        }
        let mut length = 0u32;
        let mut counting = true;
        for (i, p) in func.params.iter().enumerate() {
            if p.rest {
                counting = false;
                self.emit(Op::RestArgs(i as u32));
            } else {
                if p.default.is_some() {
                    counting = false;
                }
                if counting {
                    length += 1;
                }
                if p.default.is_none()
                    && let Pattern::Ident(pn, _) = &p.pattern
                    && i <= u16::MAX as usize
                    && let (Resolved::Local(slot, kind, _), None) = self.resolve_full(pn)?
                    && slot <= u16::MAX as u32
                    && !matches!(kind, BindKind::Const | BindKind::Callee)
                {
                    self.emit(Op::ArgToLocal { arg: i as u16, slot: slot as u16 });
                    if kind.is_tdz() {
                        self.mark_ready(pn);
                    }
                    continue;
                }
                if p.default.is_none()
                    && let Pattern::Ident(pn, _) = &p.pattern
                    && i <= u16::MAX as usize
                    && let (Resolved::Ctx(0, slot, kind, _), None) = self.resolve_full(pn)?
                    && slot <= u16::MAX as u32
                    && !matches!(kind, BindKind::Const | BindKind::Callee)
                {
                    self.emit(Op::ArgToCtx { arg: i as u16, slot: slot as u16 });
                    if kind.is_tdz() {
                        self.mark_ready(pn);
                    }
                    continue;
                }
                self.emit(Op::LoadArg(i as u32));
                let hint = match &p.pattern {
                    Pattern::Ident(n, _) => n.clone(),
                    _ => Name::default(),
                };
                self.emit_default(&p.default, &hint)?;
            }
            self.destructure(&p.pattern, true)?;
        }
        if func.is_generator {
            self.emit(Op::GenInit);
        }
        if split_param_scope {
            let mut copy_slots: Vec<(String, u32)> = Vec::new();
            for v in &vars {
                if param_names.contains(v) || (make_arguments && v == "arguments") {
                    self.emit_load_name(v)?;
                    let tmp = self.new_local();
                    self.emit(Op::StoreLocal(tmp));
                    self.emit(Op::Pop);
                    copy_slots.push((v.clone(), tmp));
                }
            }
            let mut body_decls: Vec<(String, BindKind)> = vars.iter().map(|n| (n.clone(), BindKind::Var)).collect();
            body_decls.extend(funcs.iter().filter_map(|f| f.name.as_deref().map(str::to_string)).map(|n| (n, BindKind::Function)));
            body_decls.extend(lex.iter().cloned());
            self.enter_scope_meta(&body_decls, false, true, false, false);
            for (v, tmp) in copy_slots {
                self.emit(Op::LoadLocal(tmp));
                self.emit_store_name(&v, true)?;
                self.emit(Op::Pop);
            }
        }
        self.hoist_functions(&funcs)?;
        match &func.body {
            FunctionBody::Block(b) => {
                for s in b {
                    self.stmt(s)?;
                }
                self.emit(Op::Undefined);
            }
            FunctionBody::Expr(e) => self.expr(e)?,
            FunctionBody::Skipped(_) => unreachable!("parsed at the top of `function`"),
        }
        self.emit(Op::Return);
        let is_ctor = !func.is_arrow && !func.is_generator && !func.is_async;
        Ok(self.finish_fn_flags(name, length, func.is_arrow, is_ctor, false, false, func.is_generator, func.is_async))
    }

    fn method(&mut self, func: &Function, name: &str) -> CResult<()> {
        self.method_with_strict(func, name, false)
    }

    /// Whether the function just compiled into this function's table reads its
    /// [[HomeObject]]: a `super` property access in its body or in a nested arrow
    /// function, or a direct `eval` that might contain one. Object literal methods
    /// get a home object only then, so the rest keep the fast call path.
    fn last_fn_needs_home(&mut self) -> bool {
        fn needs(code: &FunctionCode) -> bool {
            code.code.iter().any(|op| {
                matches!(
                    op,
                    Op::GetSuperProp(_)
                        | Op::SuperElemRef(_)
                        | Op::SetSuperProp(_)
                        | Op::ThrowSuperDelete
                        | Op::DirectEval { .. }
                        | Op::DirectEvalSpread { .. }
                )
            }) || code.functions.iter().any(|f| f.is_arrow && needs(f))
        }
        self.f().functions.last().is_some_and(|f| needs(f))
    }

    fn class_method(&mut self, func: &Function, name: &str) -> CResult<()> {
        self.method_with_strict(func, name, true)
    }

    fn method_with_strict(&mut self, func: &Function, name: &str, force_strict: bool) -> CResult<()> {
        let mut f_owned;
        let func_ref = if force_strict && !func.strict {
            f_owned = func.clone();
            f_owned.strict = true;
            &f_owned
        } else {
            func
        };
        let code = self.function(func_ref, name)?;
        // Methods, getters and setters are not constructors.
        let code = Rc::new(FunctionCode {
            name: code.name.clone(),
            code: code.code.clone(),
            consts: code.consts.clone(),
            functions: code.functions.clone(),
            obj_templates: code.obj_templates.iter().map(ObjectTemplate::fresh).collect(),
            length: code.length,
            nlocals: code.nlocals,
            strict: code.strict,
            unmapped_args: code.unmapped_args,
            is_arrow: false,
            is_constructor: false,
            is_class_constructor: false,
            is_derived_constructor: false,
            is_generator: code.is_generator,
            is_async: code.is_async,
            uses_fn_env: code.uses_fn_env,
            pure_leaf: code.pure_leaf,
            leaf_max_arg: code.leaf_max_arg,
            leaf_max_stack: code.leaf_max_stack,
            elem_leaf: code.elem_leaf,
            reads_this: std::cell::Cell::new(0),
            module_url: code.module_url.clone(),
            lines: code.lines.clone(),
            cols: code.cols.clone(),
            call_names: code.call_names.clone(),
            global_ic: (0..code.consts.len()).map(|_| Cell::new(0)).collect(),
            prop_ic_map: Rc::clone(&code.prop_ic_map),
            prop_ic: vec![PropIc::default(); code.prop_ic.len()],
            ctx_metas: code.ctx_metas.clone(),
            jit: crate::jit::JitSlot::default(),
            lazy: None,
            source_text: code.source_text.clone(),
        });
        let parent = self.f();
        parent.functions.push(code);
        let i = parent.functions.len() as u32 - 1;
        self.emit(Op::Closure(i));
        Ok(())
    }

    fn compile_class(&mut self, c: &Class, name_hint: &str) -> CResult<()> {
        let line = c.span.line;
        if line > 0 {
            self.f().line = line;
            self.f().col = c.span.col;
        }
        let class_name = c.name.as_deref().unwrap_or(name_hint);
        let has_super = c.super_class.is_some();

        // Collect all private names declared in this class.
        // A name may be declared once, except for one getter and one setter of the same placement.
        let mut priv_names = HashSet::new();
        let mut priv_seen: HashMap<String, (u8, bool)> = HashMap::new();
        for m in &c.members {
            let (n, kind_bit, is_static) = match m {
                ClassMember::Method { key: PropKey::Private(n), kind, is_static, .. } => {
                    let bit = match kind {
                        MethodKind::Get => 1,
                        MethodKind::Set => 2,
                        _ => 4,
                    };
                    (n, bit, *is_static)
                }
                ClassMember::Field { key: PropKey::Private(n), is_static, .. } => (n, 4, *is_static),
                _ => continue,
            };
            if n == "constructor" {
                return Err(CompileError { message: "Classes may not have a private field named '#constructor'".into(), line });
            }
            match priv_seen.get_mut(n.as_str()) {
                None => {
                    priv_seen.insert(n.clone(), (kind_bit, is_static));
                }
                Some((bits, st)) => {
                    let pair = (*bits | kind_bit) == 3 && *bits != kind_bit && *st == is_static;
                    if !pair {
                        return Err(CompileError { message: format!("Identifier '#{n}' has already been declared"), line });
                    }
                    *bits |= kind_bit;
                }
            }
            priv_names.insert(n.clone());
        }
        let brand_var = (!priv_names.is_empty()).then(|| self.fresh_synth("brand"));

        // Allocate captured synthetic slots for computed field keys so they evaluate once
        // at class definition time (in source order) and are readable inside field initializers.
        let mut computed_key_vars: Vec<Option<String>> = Vec::with_capacity(c.members.len());
        for m in &c.members {
            if let ClassMember::Field { key: PropKey::Computed(_), .. } = m {
                computed_key_vars.push(Some(self.fresh_synth("ckey")));
            } else {
                computed_key_vars.push(None);
            }
        }

        // Private instance methods and accessors are made once, when the class is defined,
        // and every instance gets those same function objects.
        let mut priv_method_vars: Vec<Option<String>> = Vec::with_capacity(c.members.len());
        for m in &c.members {
            if let ClassMember::Method { key: PropKey::Private(_), is_static: false, kind, .. } = m
                && !matches!(kind, MethodKind::Constructor)
            {
                priv_method_vars.push(Some(self.fresh_synth("pmeth")));
            } else {
                priv_method_vars.push(None);
            }
        }

        // Build inner lexical scope for class name, private brand, and computed field keys.
        let mut scope_decls: Vec<(String, BindKind)> = Vec::new();
        if let Some(n) = &c.name {
            self.f().captured.insert(n.to_string().into());
            scope_decls.push((n.to_string(), BindKind::Const));
        }
        if let Some(bv) = &brand_var {
            self.f().captured.insert(bv.clone().into());
            scope_decls.push((bv.clone(), BindKind::Const));
        }
        for kv in computed_key_vars.iter().flatten() {
            self.f().captured.insert(kv.clone().into());
            scope_decls.push((kv.clone(), BindKind::Const));
        }
        for pv in priv_method_vars.iter().flatten() {
            self.f().captured.insert(pv.clone().into());
            scope_decls.push((pv.clone(), BindKind::Const));
        }
        let has_scope = !scope_decls.is_empty();
        if has_scope {
            let metas_before = self.fr().ctx_metas.len();
            self.enter_scope(&scope_decls, false);
            // A scope an eval can see by name: record which private names its brand covers.
            if let Some(bv) = &brand_var
                && self.fr().ctx_metas.len() > metas_before
                && let Some(last) = self.f().ctx_metas.last_mut()
            {
                let mut names: Vec<Rc<str>> = priv_names.iter().map(|n| Rc::from(n.as_str())).collect();
                names.sort();
                let mut m = (**last).clone();
                m.privates = Some((Rc::from(bv.as_str()), names));
                *last = Rc::new(m);
            }
        }
        if let Some(bv) = &brand_var {
            self.emit(Op::NewPrivateBrand);
            self.emit_store_name(bv, true)?;
            self.emit(Op::Pop);
        }

        // Evaluate `extends` expression (if present) before defining class constructor. It sits
        // outside the class's own private names.
        if let Some(sup) = &c.super_class {
            self.expr(sup)?;
        }
        if let Some(bv) = &brand_var {
            self.private_scopes.push(PrivateScope { brand_var: bv.clone(), names: priv_names });
        }

        // Compile explicit constructor or synthesize the default constructor.
        let explicit_ctor = c.members.iter().find_map(|m| match m {
            ClassMember::Method { func, kind: MethodKind::Constructor, is_static: false, .. } => Some(func.as_ref()),
            _ => None,
        });
        let ctor_code = match explicit_ctor {
            Some(func) => {
                let mut f_strict = func.clone();
                f_strict.strict = true;
                let base = self.function(&f_strict, class_name)?;
                let (pl, lma, lms) = compute_pure_leaf_meta(&base.code, base.nlocals, has_super, false, false);
                Rc::new(FunctionCode {
                    name: base.name.clone(),
                    code: base.code.clone(),
                    consts: base.consts.clone(),
                    functions: base.functions.clone(),
                    obj_templates: base.obj_templates.iter().map(ObjectTemplate::fresh).collect(),
                    length: base.length,
                    nlocals: base.nlocals,
                    strict: true,
                    unmapped_args: false,
                    is_arrow: false,
                    is_constructor: true,
                    is_class_constructor: true,
                    is_derived_constructor: has_super,
                    is_generator: false,
                    is_async: false,
                    uses_fn_env: base.uses_fn_env,
                    pure_leaf: pl,
                    leaf_max_arg: lma,
                    leaf_max_stack: lms,
                    elem_leaf: false,
                    reads_this: std::cell::Cell::new(0),
                    module_url: base.module_url.clone(),
                    lines: base.lines.clone(),
                    cols: base.cols.clone(),
                    call_names: base.call_names.clone(),
                    global_ic: (0..base.consts.len()).map(|_| Cell::new(0)).collect(),
                    prop_ic_map: Rc::clone(&base.prop_ic_map),
                    prop_ic: vec![PropIc::default(); base.prop_ic.len()],
                    ctx_metas: base.ctx_metas.clone(),
                    jit: crate::jit::JitSlot::default(),
            lazy: None,
                    source_text: self.source.as_ref().map(|s| (Rc::clone(s), c.span.start, c.span.end)),
                })
            }
            None => {
                self.new_fn(true, false, FxSet::default());
                self.f().line = line;
                self.f().src_span = Some((c.span.start, c.span.end));
                if has_super {
                    self.emit(Op::RestArgs(0));
                    self.emit(Op::SuperCallSpread);
                    self.emit(Op::BindThis);
                    self.emit(Op::Pop);
                }
                self.emit(Op::Undefined);
                self.emit(Op::Return);
                self.finish_fn_flags(class_name, 0, false, true, true, has_super, false, false)
            }
        };
        let parent = self.f();
        parent.functions.push(ctor_code);
        let ctor_idx = parent.functions.len() as u32 - 1;
        // Stack: `[Class, Class.prototype]`
        self.emit(Op::DefineClass { has_super, ctor: ctor_idx });

        // Initialize inner class name binding (visible to methods/fields/static blocks).
        if let Some(n) = &c.name {
            self.emit(Op::Dup2);
            self.emit(Op::Pop);
            self.emit_store_name(n, true)?;
            self.emit(Op::Pop);
        }

        // Partition members while evaluating computed keys & installing public/static methods in order.
        enum InstPrivMethod {
            Method { name: String, var: String },
            Accessor { name: String, var: String, is_get: bool },
        }
        enum FieldSpec<'a> {
            PublicStatic { name: String, value: Option<&'a Expr> },
            PublicComputed { key_var: String, value: Option<&'a Expr> },
            Private { name: String, value: Option<&'a Expr> },
        }
        enum StaticStep<'a> {
            Field(FieldSpec<'a>),
            Block(&'a [Stmt]),
        }

        let mut inst_priv_methods: Vec<InstPrivMethod> = Vec::new();
        let mut inst_fields: Vec<FieldSpec<'_>> = Vec::new();
        let mut static_steps: Vec<StaticStep<'_>> = Vec::new();

        for (idx, m) in c.members.iter().enumerate() {
            match m {
                ClassMember::Method { kind: MethodKind::Constructor, is_static: false, .. } => {}
                ClassMember::Method { key, func, kind, is_static, .. } => match key {
                    PropKey::Private(pname) => {
                        if *is_static {
                            // Stack: `[Class, proto]` -> Swap -> `[proto, Class]`
                            self.emit(Op::Swap);
                            self.class_method(func, &format!("#{pname}"))?;
                            // `[proto, Class, fn]` -> SetHomeObject sets `fn.home = Class`
                            self.emit(Op::SetHomeObject);
                            let bv = brand_var.as_ref().expect("brand");
                            self.emit_load_name(bv)?;
                            // `[proto, Class, fn, brand]` -> Swap -> `[proto, Class, brand, fn]`
                            self.emit(Op::Swap);
                            let sc = self.str_const(pname);
                            match kind {
                                MethodKind::Get => self.emit(Op::DefinePrivateAccessor { name: sc, is_get: true }),
                                MethodKind::Set => self.emit(Op::DefinePrivateAccessor { name: sc, is_get: false }),
                                _ => self.emit(Op::DefinePrivateMethod(sc)),
                            };
                            self.emit(Op::Swap);
                        } else {
                            // Stack: `[Class, proto]` -> `[Class, proto, fn]`; the method's home is the prototype.
                            let var = priv_method_vars[idx].clone().expect("pmeth");
                            let fname = match kind {
                                MethodKind::Get => format!("get #{pname}"),
                                MethodKind::Set => format!("set #{pname}"),
                                _ => format!("#{pname}"),
                            };
                            self.class_method(func, &fname)?;
                            self.emit(Op::SetHomeObject);
                            self.emit_store_name(&var, true)?;
                            self.emit(Op::Pop);
                            match kind {
                                MethodKind::Get => inst_priv_methods.push(InstPrivMethod::Accessor { name: pname.clone(), var, is_get: true }),
                                MethodKind::Set => inst_priv_methods.push(InstPrivMethod::Accessor { name: pname.clone(), var, is_get: false }),
                                _ => inst_priv_methods.push(InstPrivMethod::Method { name: pname.clone(), var }),
                            }
                        }
                    }
                    _ => {
                        if *is_static {
                            self.emit(Op::Swap);
                        }
                        match key {
                            PropKey::Computed(k) => {
                                self.expr(k)?;
                                self.emit(Op::ToPropertyKey);
                                self.class_method(func, "")?;
                                self.emit(Op::SetFnName(accessor_prefix(kind)));
                                self.emit(match kind {
                                    MethodKind::Get => Op::DefineClassAccessorComputed(true),
                                    MethodKind::Set => Op::DefineClassAccessorComputed(false),
                                    _ => Op::DefineMethodComputed,
                                });
                            }
                            other => {
                                let name = static_key(other).unwrap_or_default();
                                self.class_method(func, &prefixed_fn_name(kind, &name))?;
                                let sc = self.str_const(&name);
                                self.emit(match kind {
                                    MethodKind::Get => Op::DefineClassAccessor { name: sc, is_get: true },
                                    MethodKind::Set => Op::DefineClassAccessor { name: sc, is_get: false },
                                    _ => Op::DefineMethod(sc),
                                });
                            }
                        }
                        if *is_static {
                            self.emit(Op::Swap);
                        }
                    }
                },
                ClassMember::Field { key, value, is_static, .. } => {
                    let spec = match key {
                        PropKey::Computed(k) => {
                            let kv = computed_key_vars[idx].clone().expect("ckey");
                            self.expr(k)?;
                            // ToPropertyKey runs once, while the class is defined (§15.7.10).
                            self.emit(Op::ToPropertyKey);
                            self.emit_store_name(&kv, true)?;
                            self.emit(Op::Pop);
                            FieldSpec::PublicComputed { key_var: kv, value: value.as_deref() }
                        }
                        PropKey::Private(pname) => {
                            FieldSpec::Private { name: pname.clone(), value: value.as_deref() }
                        }
                        other => {
                            let name = static_key(other).unwrap_or_default();
                            FieldSpec::PublicStatic { name, value: value.as_deref() }
                        }
                    };
                    if *is_static {
                        static_steps.push(StaticStep::Field(spec));
                    } else {
                        inst_fields.push(spec);
                    }
                }
                ClassMember::StaticBlock(stmts, _) => {
                    static_steps.push(StaticStep::Block(stmts));
                }
            }
        }

        // Compile instance field + private instance method initializer (if any).
        if !inst_priv_methods.is_empty() || !inst_fields.is_empty() {
            let mut refs = self.new_refs();
            for f in &inst_fields {
                match f {
                    FieldSpec::PublicStatic { value: Some(v), .. }
                    | FieldSpec::PublicComputed { value: Some(v), .. }
                    | FieldSpec::Private { value: Some(v), .. } => refs.expr(v),
                    _ => {}
                }
            }
            self.new_fn(true, false, refs.nested);
            self.f().has_eval = refs.has_eval;
            self.f().in_class_field = true;
            self.f().line = line;
            for pm in &inst_priv_methods {
                let bv = brand_var.as_ref().expect("brand");
                match pm {
                    InstPrivMethod::Method { name, var } => {
                        self.emit(Op::This);
                        self.emit_load_name(bv)?;
                        self.emit_load_name(var)?;
                        let sc = self.str_const(name);
                        self.emit(Op::DefinePrivateMethod(sc));
                        self.emit(Op::Pop);
                    }
                    InstPrivMethod::Accessor { name, var, is_get } => {
                        self.emit(Op::This);
                        self.emit_load_name(bv)?;
                        self.emit_load_name(var)?;
                        let sc = self.str_const(name);
                        self.emit(Op::DefinePrivateAccessor { name: sc, is_get: *is_get });
                        self.emit(Op::Pop);
                    }
                }
            }
            for f in &inst_fields {
                match f {
                    FieldSpec::PublicStatic { name, value } => {
                        self.emit(Op::This);
                        match value {
                            Some(v) => self.expr_named(v, name)?,
                            None => {
                                self.emit(Op::Undefined);
                            }
                        }
                        let sc = self.str_const(name);
                        self.emit(Op::DefineClassField(sc));
                        self.emit(Op::Pop);
                    }
                    FieldSpec::PublicComputed { key_var, value } => {
                        self.emit(Op::This);
                        self.emit_load_name(key_var)?;
                        match value {
                            Some(v) => self.expr(v)?,
                            None => {
                                self.emit(Op::Undefined);
                            }
                        }
                        self.emit(Op::DefineClassFieldComputed);
                        self.emit(Op::Pop);
                    }
                    FieldSpec::Private { name, value } => {
                        let bv = brand_var.as_ref().expect("brand");
                        self.emit(Op::This);
                        self.emit_load_name(bv)?;
                        match value {
                            Some(v) => self.expr_named(v, &format!("#{name}"))?,
                            None => {
                                self.emit(Op::Undefined);
                            }
                        }
                        let sc = self.str_const(name);
                        self.emit(Op::DefinePrivateField(sc));
                        self.emit(Op::Pop);
                    }
                }
            }
            self.emit(Op::Undefined);
            self.emit(Op::Return);
            let init_code = self.finish_fn("<field_init>", 0, false, false);
            let parent = self.f();
            parent.functions.push(init_code);
            let init_idx = parent.functions.len() as u32 - 1;
            // Stack: `[Class, proto]` -> `[Class, proto, init_fn]`
            self.emit(Op::Closure(init_idx));
            self.emit(Op::SetHomeObject);
            self.emit(Op::SetClassFieldInit);
        }

        // Pop `Class.prototype`; stack is now `[Class]`.
        self.emit(Op::Pop);

        // Run static field initializers and `static { ... }` blocks in source order with `this = Class`.
        if !static_steps.is_empty() {
            let mut refs = self.new_refs();
            for st in &static_steps {
                match st {
                    StaticStep::Field(
                        FieldSpec::PublicStatic { value: Some(v), .. }
                        | FieldSpec::PublicComputed { value: Some(v), .. }
                        | FieldSpec::Private { value: Some(v), .. },
                    ) => refs.expr(v),
                    StaticStep::Field(_) => {}
                    StaticStep::Block(stmts) => refs.stmts(stmts),
                }
            }
            self.new_fn(true, false, refs.nested);
            self.f().has_eval = refs.has_eval;
            // Static blocks share this function; only plain static fields count as field
            // initializers for eval's `arguments` rule.
            self.f().in_class_field = !static_steps.iter().any(|st| matches!(st, StaticStep::Block(_)));
            self.f().line = line;
            for st in &static_steps {
                match st {
                    StaticStep::Field(FieldSpec::PublicStatic { name, value }) => {
                        self.emit(Op::This);
                        match value {
                            Some(v) => self.expr_named(v, name)?,
                            None => {
                                self.emit(Op::Undefined);
                            }
                        }
                        let sc = self.str_const(name);
                        self.emit(Op::DefineClassField(sc));
                        self.emit(Op::Pop);
                    }
                    StaticStep::Field(FieldSpec::PublicComputed { key_var, value }) => {
                        self.emit(Op::This);
                        self.emit_load_name(key_var)?;
                        match value {
                            Some(v) => self.expr(v)?,
                            None => {
                                self.emit(Op::Undefined);
                            }
                        }
                        self.emit(Op::DefineClassFieldComputed);
                        self.emit(Op::Pop);
                    }
                    StaticStep::Field(FieldSpec::Private { name, value }) => {
                        let bv = brand_var.as_ref().expect("brand");
                        self.emit(Op::This);
                        self.emit_load_name(bv)?;
                        match value {
                            Some(v) => self.expr_named(v, &format!("#{name}"))?,
                            None => {
                                self.emit(Op::Undefined);
                            }
                        }
                        let sc = self.str_const(name);
                        self.emit(Op::DefinePrivateField(sc));
                        self.emit(Op::Pop);
                    }
                    StaticStep::Block(stmts) => {
                        // Each static block is its own function body (§15.7.11): its `var`s
                        // live in a fresh variable environment, not the enclosing scope and
                        // not another static block's.
                        let mut vars = Vec::new();
                        var_declared_names(stmts, false, &mut vars);
                        let decls: Vec<(String, BindKind)> = vars.into_iter().map(|n| (n, BindKind::Var)).collect();
                        self.enter_scope_meta(&decls, false, true, false, false);
                        self.block(stmts)?;
                        self.exit_scope();
                    }
                }
            }
            self.emit(Op::Undefined);
            self.emit(Op::Return);
            let sinit_code = self.finish_fn("<static_init>", 0, false, false);
            let parent = self.f();
            parent.functions.push(sinit_code);
            let sinit_idx = parent.functions.len() as u32 - 1;
            // Stack: `[Class]` -> `[Class, Class, fn]` -> SetHomeObject -> `[Class, fn, Class]` -> Call(0) -> Pop -> `[Class]`
            self.emit(Op::Dup);
            self.emit(Op::Closure(sinit_idx));
            self.emit(Op::SetHomeObject);
            self.emit(Op::Swap);
            self.emit(Op::Call(0));
            self.emit(Op::Pop);
        }

        if brand_var.is_some() {
            self.private_scopes.pop();
        }
        if has_scope {
            self.exit_scope();
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Statements

    fn block(&mut self, stmts: &[Stmt]) -> CResult<()> {
        let lex = lexical_decls(stmts, true);
        let funcs = function_decls(stmts);
        let scoped = !lex.is_empty();
        if scoped {
            self.enter_scope(&lex, false);
            self.hoist_functions(&funcs)?;
        }
        for s in stmts {
            self.stmt(s)?;
        }
        if scoped {
            self.exit_scope();
        }
        Ok(())
    }

    fn stmt(&mut self, s: &Stmt) -> CResult<()> {
        if self.stack.exceeded() {
            return Err(CompileError { message: crate::stack::STACK_EXCEEDED.into(), line: stmt_line(s).map_or(0, |(l, _)| l) });
        }
        if let Some((line, col)) = stmt_line(s) {
            self.f().line = line;
            self.f().col = col;
        }
        // Statements whose completion is UpdateEmpty(C, undefined) start by making the
        // tracked completion value `undefined` (eval and script results).
        // The parser's own statements (the `using` lowering, named `%...`) are not.
        if matches!(s, Stmt::If { .. } | Stmt::With { .. } | Stmt::While { .. } | Stmt::DoWhile { .. } | Stmt::For { .. } | Stmt::ForIn { .. } | Stmt::ForOf { .. } | Stmt::Switch { .. } | Stmt::Try { .. }) && !is_lowered_stmt(s) && !always_sets_completion(s) {
            self.reset_completion();
        }
        match s {
            Stmt::Expr(e, _) => {
                if let Some(c) = self.fr().completion {
                    self.expr(e)?;
                    self.emit(Op::StoreLocal(c));
                    self.emit(Op::Pop);
                } else {
                    self.emit_expr_discard(e)?;
                }
            }
            Stmt::Directive(_, value, _) => {
                if let Some(c) = self.fr().completion {
                    let k = self.str_const(value);
                    self.emit(Op::Const(k));
                    self.emit(Op::StoreLocal(c));
                    self.emit(Op::Pop);
                }
            }
            Stmt::Empty(_) => {}
            Stmt::Debugger(_) => {
                self.emit(Op::Debugger);
            }
            Stmt::Block(stmts, _) => self.block(stmts)?,
            Stmt::Var(d) => self.var_decl(d)?,
            Stmt::Function(f) => {
                // Hoisted at scope entry; in sloppy blocks also copied to the var (Annex B).
                let nested = if self.fr().in_eval {
                    self.fr().scopes.len() > self.fr().eval_top_scopes
                } else {
                    self.fr().scopes.len() > 1 && !self.fr().is_script_top()
                };
                if !self.fr().strict && nested
                    && !self.fr().annex_b_skip.contains(&(&**f as *const Function as usize))
                    && let Some(n) = &f.name
                {
                    self.emit_annex_b_copy(n)?;
                }
            }
            Stmt::Class(c) => {
                let name = c.name.clone().unwrap_or_default();
                self.compile_class(c, &name)?;
                if !name.is_empty() {
                    self.emit_store_name(&name, true)?;
                }
                self.emit(Op::Pop);
            }
            Stmt::Return(arg, _) => {
                match arg {
                    Some(e) => self.expr(e)?,
                    None => {
                        self.emit(Op::Undefined);
                    }
                }
                if self.needs_exit_cleanup() {
                    let tmp = self.new_local();
                    self.emit(Op::StoreLocal(tmp));
                    self.emit(Op::Pop);
                    self.emit_cleanup(None)?;
                    self.emit(Op::LoadLocal(tmp));
                }
                if self.fr().is_async && self.fr().is_generator {
                    self.emit(Op::Await);
                }
                self.emit(Op::Return);
            }
            Stmt::If { test, cons, alt, .. } => {
                let jf = self.emit_jump_if_false(test)?;
                self.sub_stmt(cons)?;
                if let Some(alt) = alt {
                    let j = self.emit(Op::Jump(0));
                    self.patch_here(jf);
                    self.sub_stmt(alt)?;
                    self.patch_here(j);
                } else {
                    self.patch_here(jf);
                }
            }
            Stmt::Labeled { label, body, .. } => {
                self.f().pending_labels.push(label.clone());
                let is_loop = matches!(**body, Stmt::For { .. } | Stmt::ForIn { .. } | Stmt::ForOf { .. } | Stmt::While { .. } | Stmt::DoWhile { .. } | Stmt::Labeled { .. });
                if is_loop {
                    self.stmt(body)?;
                } else {
                    let labels = std::mem::take(&mut self.f().pending_labels);
                    self.push_control(ControlKind::Label, labels, 0);
                    self.sub_stmt(body)?;
                    self.pop_control(None);
                }
            }
            Stmt::Break(label, _) => self.jump_out(label.as_deref(), false)?,
            Stmt::Continue(label, _) => self.jump_out(label.as_deref(), true)?,
            Stmt::Throw(e, _) => {
                self.expr(e)?;
                self.emit(Op::Throw);
            }
            Stmt::Try { block, handler, finalizer, .. } => self.try_stmt(block, handler.as_deref(), finalizer.as_deref())?,
            Stmt::While { test, body, .. } => {
                let j_test = self.emit(Op::Jump(0));
                let body_start = self.here();
                self.loop_control(0);
                self.sub_stmt(body)?;
                let cont = self.here();
                self.patch_here(j_test);
                self.emit_jump_if_true_to(test, body_start as u32)?;
                self.pop_control(Some(cont));
            }
            Stmt::DoWhile { body, test, .. } => {
                let top = self.here();
                self.loop_control(0);
                self.sub_stmt(body)?;
                let cont = self.here();
                self.expr(test)?;
                self.emit(Op::JumpIfTrue(top as u32));
                self.pop_control(Some(cont));
            }
            Stmt::For { init, test, update, body, .. } => self.for_stmt(init.as_ref(), test.as_deref(), update.as_deref(), body)?,
            Stmt::ForIn { left, right, body, .. } => self.for_in_of(left, right, body, false)?,
            Stmt::ForOf { left, right, body, is_await, .. } => {
                if *is_await {
                    self.for_await_of(left, right, body)?;
                } else {
                    self.for_in_of(left, right, body, true)?;
                }
            }
            Stmt::Switch { discriminant, cases, .. } => self.switch_stmt(discriminant, cases)?,
            Stmt::With { object, body, .. } => {
                self.expr(object)?;
                self.emit(Op::PushWith);
                self.f().scopes.push(Scope::new(Vec::new(), true, true, false));
                self.sub_stmt(body)?;
                self.exit_scope();
            }
            Stmt::Import(_) => {}
            Stmt::Export(exp) => match &**exp {
                ExportDecl::Decl(inner, _) => self.stmt(inner)?,
                ExportDecl::Default(inner, _) => match inner {
                    Stmt::Function(f) if f.name.is_some() => {
                        // Already hoisted in module().
                    }
                    Stmt::Class(c) if c.name.is_some() => {
                        self.stmt(inner)?;
                    }
                    Stmt::Expr(e, _) => {
                        self.expr_named(e, "default")?;
                        self.emit_store_name("\0default", true)?;
                        self.emit(Op::Pop);
                    }
                    Stmt::Function(f) => {
                        self.decl_fn = true;
                        self.emit_closure(f, "default")?;
                        self.emit_store_name("\0default", true)?;
                        self.emit(Op::Pop);
                    }
                    Stmt::Class(c) => {
                        self.compile_class(c, "default")?;
                        self.emit_store_name("\0default", true)?;
                        self.emit(Op::Pop);
                    }
                    other => self.stmt(other)?,
                },
                ExportDecl::Named { .. } | ExportDecl::All { .. } => {}
            },
        }
        Ok(())
    }

    /// A statement in a position that is not a statement list (if/loop bodies).
    /// Sets the tracked completion value (eval and script results) to `undefined`.
    fn reset_completion(&mut self) {
        if let Some(c) = self.fr().completion {
            self.emit(Op::Undefined);
            self.emit(Op::StoreLocal(c));
            self.emit(Op::Pop);
        }
    }

    /// A `finally` block: its normal completion leaves the tracked completion value as
    /// the try (or catch) block left it.
    fn finally_block(&mut self, body: &[Stmt]) -> CResult<()> {
        let Some(c) = self.fr().completion else {
            return self.block(body);
        };
        let saved = self.new_local();
        self.emit(Op::LoadLocal(c));
        self.emit(Op::StoreLocal(saved));
        self.emit(Op::Pop);
        self.block(body)?;
        self.emit(Op::LoadLocal(saved));
        self.emit(Op::StoreLocal(c));
        self.emit(Op::Pop);
        Ok(())
    }

    fn sub_stmt(&mut self, s: &Stmt) -> CResult<()> {
        if let Stmt::Function(f) = s {
            // Annex B `if (x) function f(){}`: as if wrapped in a block.
            self.block(std::slice::from_ref(s))?;
            let _ = f;
            return Ok(());
        }
        self.stmt(s)
    }

    fn var_decl(&mut self, d: &VarDecl) -> CResult<()> {
        let init_kind = d.kind != VarKind::Var;
        for decl in &d.decls {
            match &decl.init {
                Some(init) => {
                    let hint = match &decl.target {
                        Pattern::Ident(n, _) => n.clone(),
                        _ => Name::default(),
                    };
                    self.expr_named(init, &hint)?;
                    self.destructure(&decl.target, init_kind)?;
                }
                None if d.kind == VarKind::Var => {}
                None => {
                    self.emit(Op::Undefined);
                    self.destructure(&decl.target, true)?;
                }
            }
        }
        Ok(())
    }

    fn push_control(&mut self, kind: ControlKind, labels: Vec<String>, stack_items: u32) {
        let scope_len = self.fr().scopes.len();
        self.f().controls.push(Control { kind, labels, breaks: Vec::new(), continues: Vec::new(), scope_len, stack_items, iter_close: 0, iter_slot: 0, done_slot: 0 });
    }

    fn loop_control(&mut self, stack_items: u32) {
        let labels = std::mem::take(&mut self.f().pending_labels);
        self.push_control(ControlKind::Loop, labels, stack_items);
    }

    /// Pops the innermost control; breaks go to the current position, continues to `cont`.
    fn pop_control(&mut self, cont: Option<usize>) {
        let c = self.f().controls.pop().expect("control");
        for b in c.breaks {
            self.patch_here(b);
        }
        if let Some(cont) = cont {
            for j in c.continues {
                self.patch(j, cont);
            }
        }
    }

    /// Emits the cleanup for leaving every control above `target` (all of them if None):
    /// closing contexts, popping kept stack values, leaving `try`s and running `finally`s.
    /// After a `yield` inside a try statement: if the generator is resumed by
    /// `return(value)`, return from here the way a `return` statement would, running the
    /// enclosing finally blocks (GeneratorResumeAbrupt with a return completion).
    fn emit_yield_return_path(&mut self) -> CResult<()> {
        if !self.needs_exit_cleanup() {
            return Ok(());
        }
        let normal = self.emit(Op::GenReturnCheck(0));
        let tmp = self.new_local();
        self.emit(Op::StoreLocal(tmp));
        self.emit(Op::Pop);
        self.emit_cleanup(None)?;
        self.emit(Op::LoadLocal(tmp));
        self.emit(Op::Return);
        self.patch_here(normal);
        Ok(())
    }

    /// Whether leaving the function from here has work to do: a `try` to leave, a
    /// `finally` to run or a for-of iterator to close.
    fn needs_exit_cleanup(&self) -> bool {
        self.fr().controls.iter().any(|c| c.iter_close != 0 || matches!(c.kind, ControlKind::Try | ControlKind::Finally(_)))
    }

    /// IteratorClose / AsyncIteratorClose with a normal completion for the iterator kept
    /// in local `slot`. A sync for-of loop first leaves the handler it keeps installed
    /// for the whole loop.
    fn emit_iter_close(&mut self, mode: u8, slot: u32) {
        if mode == 1 {
            self.emit(Op::ExitTry);
            self.emit(Op::LoadLocal(slot));
            self.emit(Op::IterClose);
        } else {
            self.emit(Op::LoadLocal(slot));
            let skip = self.emit(Op::AsyncIterReturnCall(0));
            self.emit(Op::Await);
            self.emit(Op::CheckIterResultObject);
            self.patch_here(skip);
        }
    }

    fn emit_cleanup(&mut self, target: Option<usize>) -> CResult<()> {
        let controls = self.fr().controls.clone();
        let first = target.map(|t| t + 1).unwrap_or(0);
        let mut cur_scopes = self.fr().scopes.len();
        for i in (first..controls.len()).rev() {
            let c = &controls[i];
            self.pop_scopes(cur_scopes, c.scope_len);
            cur_scopes = cur_scopes.min(c.scope_len);
            if matches!(c.iter_close, 1 | 2) {
                // Leaving a for-of loop closes its iterator (IteratorClose with a
                // normal completion) before dropping it.
                self.emit_iter_close(c.iter_close, c.iter_slot);
            }
            for _ in 0..c.stack_items {
                self.emit(Op::Pop);
            }
            match &c.kind {
                ControlKind::Try => {
                    self.emit(Op::ExitTry);
                    if c.iter_close == 3 {
                        self.emit(Op::IterCloseLocalIfNotDone { iter: c.iter_slot, done: c.done_slot });
                    }
                }
                ControlKind::Finally(body) => self.inline_finally(body, i, c.scope_len)?,
                _ => {}
            }
        }
        if let Some(t) = target {
            self.pop_scopes(cur_scopes, controls[t].scope_len);
        }
        Ok(())
    }

    fn pop_scopes(&mut self, from: usize, to: usize) {
        for i in (to..from).rev() {
            if self.fr().scopes.get(i).is_some_and(|s| s.has_ctx) {
                self.emit(Op::PopContext);
            }
        }
    }

    fn inline_finally(&mut self, body: &[Stmt], control_index: usize, scope_len: usize) -> CResult<()> {
        let saved_scopes = self.fr().scopes.clone();
        let saved_controls = self.fr().controls.clone();
        self.f().scopes.truncate(scope_len);
        self.f().controls.truncate(control_index);
        let r = self.finally_block(body);
        let inner = std::mem::take(&mut self.f().controls);
        let f = self.f();
        f.scopes = saved_scopes;
        f.controls = saved_controls;
        for (i, c) in inner.into_iter().enumerate() {
            f.controls[i] = c;
        }
        r
    }

    fn jump_out(&mut self, label: Option<&str>, is_continue: bool) -> CResult<()> {
        let line = self.line();
        let controls = &self.fr().controls;
        let target = controls.iter().rposition(|c| match label {
            Some(l) => c.labels.iter().any(|x| x == l) && (!is_continue || matches!(c.kind, ControlKind::Loop)),
            None => matches!(c.kind, ControlKind::Loop) || (!is_continue && matches!(c.kind, ControlKind::Switch)),
        });
        let Some(target) = target else {
            return Err(CompileError { message: "jump target not found".into(), line });
        };
        self.emit_cleanup(Some(target))?;
        let (iter_close, iter_slot) = (self.fr().controls[target].iter_close, self.fr().controls[target].iter_slot);
        if !is_continue && matches!(iter_close, 1 | 2) {
            self.emit_iter_close(iter_close, iter_slot);
        }
        let j = self.emit(Op::Jump(0));
        let c = &mut self.f().controls[target];
        if is_continue {
            c.continues.push(j);
        } else {
            c.breaks.push(j);
        }
        Ok(())
    }

    fn for_stmt(&mut self, init: Option<&ForInit>, test: Option<&Expr>, update: Option<&Expr>, body: &Stmt) -> CResult<()> {
        let lexical = match init {
            Some(ForInit::Var(d)) if d.kind != VarKind::Var => {
                let kind = if d.kind == VarKind::Let { BindKind::Let } else { BindKind::Const };
                let mut names = Vec::new();
                for decl in &d.decls {
                    collect_names(&decl.target, &mut names);
                }
                let decls: Vec<_> = names.into_iter().map(|n| (n, kind)).collect();
                self.enter_scope(&decls, false);
                true
            }
            _ => false,
        };
        match init {
            Some(ForInit::Var(d)) => self.var_decl(d)?,
            Some(ForInit::Expr(e)) => self.emit_expr_discard(e)?,
            None => {}
        }
        let per_iteration = lexical && self.fr().scopes.last().is_some_and(|s| s.has_ctx);
        if per_iteration {
            // CreatePerIterationEnvironment runs once before the first test too, so a
            // closure made by the initializer keeps the initializer's environment.
            self.emit(Op::CloneContext);
        }
        let j_test = if test.is_some() {
            Some(self.emit(Op::Jump(0)))
        } else {
            None
        };
        let body_start = self.here();
        self.loop_control(0);
        self.sub_stmt(body)?;
        let cont = self.here();
        if per_iteration {
            self.emit(Op::CloneContext);
        }
        if let Some(u) = update {
            self.emit_expr_discard(u)?;
        }
        if let Some(j_test) = j_test {
            self.patch_here(j_test);
        }
        match test {
            Some(t) => self.emit_jump_if_true_to(t, body_start as u32)?,
            None => {
                self.emit(Op::Jump(body_start as u32));
            }
        }
        self.pop_control(Some(cont));
        if lexical {
            self.exit_scope();
        }
        Ok(())
    }

    /// ForIn/OfHeadEvaluation step 2: with a lexical ForDeclaration, the head expression
    /// runs in a new environment where the declared names exist but are uninitialized,
    /// so `for (let x of [x])` is a ReferenceError. Returns whether a scope was entered.
    fn enter_for_head_tdz(&mut self, left: &ForHead) -> bool {
        let ForHead::Var(kind, p) = left else {
            return false;
        };
        if *kind == VarKind::Var {
            return false;
        }
        let mut names = Vec::new();
        collect_names(p, &mut names);
        if names.is_empty() {
            return false;
        }
        let decls: Vec<_> = names.into_iter().map(|n| (n, BindKind::Let)).collect();
        self.enter_scope(&decls, false);
        true
    }

    fn for_head_expr(&mut self, left: &ForHead, right: &Expr) -> CResult<()> {
        let tdz = self.enter_for_head_tdz(left);
        self.expr(right)?;
        if tdz {
            self.exit_scope();
        }
        Ok(())
    }

    fn for_in_of(&mut self, left: &ForHead, right: &Expr, body: &Stmt, is_of: bool) -> CResult<()> {
        self.for_head_expr(left, right)?;
        self.emit(if is_of {
            Op::GetIterator
        } else {
            Op::ForInPrepare
        });
        // for-of: one handler covers every iteration, so an exception thrown by the
        // head's assignment or the body closes the iterator (IteratorClose with a throw
        // completion). IterNextGuarded leaves the handler first when `next()` itself
        // throws, since that error must not close the iterator.
        let iter_slot = if is_of {
            let slot = self.new_local();
            self.emit(Op::StoreLocal(slot));
            Some(slot)
        } else {
            None
        };
        let handler = is_of.then(|| self.emit(Op::EnterTry(0)));
        let top = self.here();
        let next = self.emit(if is_of { Op::IterNextGuarded(0) } else { Op::IterNext(0) });
        self.loop_control(1);
        if let Some(slot) = iter_slot {
            let c = self.f().controls.last_mut().expect("loop");
            c.iter_close = 1;
            c.iter_slot = slot;
        }
        let lexical = match left {
            ForHead::Var(VarKind::Var, p) => {
                self.destructure(p, false)?;
                false
            }
            ForHead::Var(kind, p) => {
                let k = if *kind == VarKind::Let { BindKind::Let } else { BindKind::Const };
                let mut names = Vec::new();
                collect_names(p, &mut names);
                let decls: Vec<_> = names.into_iter().map(|n| (n, k)).collect();
                self.enter_scope(&decls, false);
                self.destructure(p, true)?;
                true
            }
            ForHead::Pattern(p) => {
                self.destructure(p, false)?;
                false
            }
        };
        self.sub_stmt(body)?;
        if lexical {
            self.exit_scope();
        }
        let cont = self.here();
        self.emit(Op::Jump(top as u32));
        self.patch_here(next);
        if let Some(h) = handler {
            self.emit(Op::ExitTry);
            self.pop_control(Some(cont));
            self.emit(Op::Pop);
            let end = self.emit(Op::Jump(0));
            self.patch_here(h);
            self.emit(Op::IterCloseThrow);
            self.patch_here(end);
        } else {
            self.pop_control(Some(cont));
            self.emit(Op::Pop);
        }
        Ok(())
    }

    fn for_await_of(&mut self, left: &ForHead, right: &Expr, body: &Stmt) -> CResult<()> {
        self.for_head_expr(left, right)?;
        self.emit(Op::GetAsyncIterator);
        let iter_slot = self.new_local();
        self.emit(Op::StoreLocal(iter_slot));
        let done_c = self.str_const("done");
        let val_c = self.str_const("value");
        let top = self.here();
        self.emit(Op::Dup);
        self.emit(Op::AsyncIterNext);
        self.emit(Op::Await);
        self.emit(Op::Dup);
        self.emit(Op::GetProp(done_c));
        let done_jump = self.emit(Op::JumpIfTrue(0));
        self.emit(Op::GetProp(val_c));
        self.loop_control(1);
        {
            let c = self.f().controls.last_mut().expect("loop");
            c.iter_close = 2;
            c.iter_slot = iter_slot;
        }
        // An exception from the head's assignment or the body closes the iterator
        // (AsyncIteratorClose with a throw completion); errors from next() do not.
        // The handler is entered with only the iterator on the stack.
        let value_tmp = self.new_local();
        self.emit(Op::StoreLocal(value_tmp));
        self.emit(Op::Pop);
        let handler = self.emit(Op::EnterTry(0));
        self.emit(Op::LoadLocal(value_tmp));
        self.push_control(ControlKind::Try, Vec::new(), 0);
        let lexical = match left {
            ForHead::Var(VarKind::Var, p) => {
                self.destructure(p, false)?;
                false
            }
            ForHead::Var(kind, p) => {
                let k = if *kind == VarKind::Let { BindKind::Let } else { BindKind::Const };
                let mut names = Vec::new();
                collect_names(p, &mut names);
                let decls: Vec<_> = names.into_iter().map(|n| (n, k)).collect();
                self.enter_scope(&decls, false);
                self.destructure(p, true)?;
                true
            }
            ForHead::Pattern(p) => {
                self.destructure(p, false)?;
                false
            }
        };
        self.sub_stmt(body)?;
        if lexical {
            self.exit_scope();
        }
        self.f().controls.pop();
        self.emit(Op::ExitTry);
        let cont = self.here();
        self.emit(Op::Jump(top as u32));
        // Throw path: [iterator, exception] -> call return(), await it, ignore whatever
        // it does, rethrow the original exception.
        self.patch_here(handler);
        let exc = self.new_local();
        self.emit(Op::StoreLocal(exc));
        self.emit(Op::Pop);
        // Stack [iterator] at every merge point below.
        let h2 = self.emit(Op::EnterTry(0));
        self.emit(Op::Dup);
        let skip = self.emit(Op::AsyncIterReturnCall(0));
        self.emit(Op::Await);
        self.emit(Op::Pop);
        self.patch_here(skip);
        self.emit(Op::ExitTry);
        let merge = self.emit(Op::Jump(0));
        self.patch_here(h2);
        self.emit(Op::Pop);
        self.patch_here(merge);
        self.emit(Op::Pop);
        self.emit(Op::LoadLocal(exc));
        self.emit(Op::Throw);
        self.patch_here(done_jump);
        self.emit(Op::Pop); // pop { value, done: true }
        self.pop_control(Some(cont));
        self.emit(Op::Pop); // pop async iterator
        Ok(())
    }

    fn switch_stmt(&mut self, disc: &Expr, cases: &[SwitchCase]) -> CResult<()> {
        self.expr(disc)?;
        let all: Vec<Stmt> = cases.iter().flat_map(|c| c.body.iter().cloned()).collect();
        let lex = lexical_decls(&all, true);
        let funcs = function_decls(&all);
        let labels = std::mem::take(&mut self.f().pending_labels);
        self.push_control(ControlKind::Switch, labels, 1);
        let scoped = !lex.is_empty();
        if scoped {
            self.enter_scope(&lex, false);
            if let Some(s) = self.f().scopes.last_mut() {
                s.touch();
                s.keep_tdz_checks = true;
            }
            self.hoist_functions(&funcs)?;
        }
        let mut case_jumps = Vec::new();
        for c in cases {
            if let Some(t) = &c.test {
                self.emit(Op::Dup);
                self.expr(t)?;
                self.emit(Op::StrictEq);
                case_jumps.push(Some(self.emit(Op::JumpIfTrue(0))));
            } else {
                case_jumps.push(None);
            }
        }
        let to_default = self.emit(Op::Jump(0));
        let mut default_target = None;
        for (c, j) in cases.iter().zip(case_jumps) {
            match j {
                Some(j) => self.patch_here(j),
                None => default_target = Some(self.here()),
            }
            for s in &c.body {
                self.stmt(s)?;
            }
        }
        // No match and no default: land here, before the scope is closed.
        let bodies_end = self.here();
        if scoped {
            self.exit_scope();
        }
        self.patch(to_default, default_target.unwrap_or(bodies_end));
        self.pop_control(None);
        self.emit(Op::Pop);
        Ok(())
    }

    fn try_stmt(&mut self, block: &[Stmt], handler: Option<&CatchClause>, finalizer: Option<&[Stmt]>) -> CResult<()> {
        if let Some(fin) = finalizer {
            self.push_control(ControlKind::Finally(fin.to_vec()), Vec::new(), 0);
        }
        let h1 = self.emit(Op::EnterTry(0));
        self.push_control(ControlKind::Try, Vec::new(), 0);
        self.block(block)?;
        self.f().controls.pop();
        self.emit(Op::ExitTry);
        let to_after = self.emit(Op::Jump(0));
        self.patch_here(h1);
        let mut fin_exc_handler = None;
        match handler {
            Some(h) => {
                let h2 = if finalizer.is_some() {
                    let h2 = self.emit(Op::EnterTry(0));
                    self.push_control(ControlKind::Try, Vec::new(), 0);
                    Some(h2)
                } else {
                    None
                };
                match &h.param {
                    Some(p) => {
                        let mut names = Vec::new();
                        collect_names(p, &mut names);
                        let decls: Vec<_> = names.into_iter().map(|n| (n, BindKind::Catch)).collect();
                        self.enter_scope(&decls, false);
                        self.destructure(p, true)?;
                        if !matches!(p, Pattern::Ident(n, _) if n.starts_with('%')) {
                            self.reset_completion();
                        }
                        self.block(&h.body)?;
                        self.exit_scope();
                    }
                    None => {
                        self.emit(Op::Pop);
                        self.reset_completion();
                        self.block(&h.body)?;
                    }
                }
                if let Some(h2) = h2 {
                    self.f().controls.pop();
                    self.emit(Op::ExitTry);
                    fin_exc_handler = Some(h2);
                }
            }
            None => {
                // try/finally: the first handler is the exceptional finally path.
                fin_exc_handler = Some(usize::MAX);
            }
        }
        let after_catch_jump = if handler.is_none() { Some(self.emit(Op::Jump(0))) } else { None };
        self.patch_here(to_after);
        if let Some(j) = after_catch_jump {
            // try/finally without catch: the code just emitted above was not reachable
            // as a handler; route the handler to the exceptional path below instead.
            let _ = j;
        }
        if let Some(fin) = finalizer {
            self.f().controls.pop();
            self.finally_block(fin)?;
            let to_end = self.emit(Op::Jump(0));
            // Exceptional path: keep the exception, run finally, rethrow.
            let exc_path = self.here();
            match fin_exc_handler {
                Some(usize::MAX) => self.patch(h1, exc_path),
                Some(h2) => self.patch(h2, exc_path),
                None => {}
            }
            if let Some(j) = after_catch_jump {
                // Normal completion of the try block in try/finally reaches `to_after`;
                // this jump is dead code but must not fall into the exception path.
                self.patch(j, exc_path);
            }
            let tmp = self.new_local();
            self.emit(Op::StoreLocal(tmp));
            self.emit(Op::Pop);
            self.finally_block(fin)?;
            self.emit(Op::LoadLocal(tmp));
            self.emit(Op::Throw);
            self.patch_here(to_end);
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Patterns

    fn emit_default(&mut self, default: &Option<Box<Expr>>, hint: &str) -> CResult<()> {
        if let Some(d) = default {
            let j = self.emit(Op::JumpIfNotUndefinedKeep(0));
            self.expr_named(d, hint)?;
            self.patch_here(j);
        }
        Ok(())
    }

    /// Binds or assigns the value on top of the stack to `pat`, consuming it.
    fn destructure(&mut self, pat: &Pattern, init: bool) -> CResult<()> {
        let line = self.line();
        match pat {
            Pattern::Ident(name, _) => {
                self.emit_store_name(name, init)?;
                self.emit(Op::Pop);
            }
            Pattern::Expr(e) => match strip_paren(e) {
                Expr::Member { object, prop, optional: false, .. } => match prop {
                    MemberProp::Ident(n) => {
                        self.expr(object)?;
                        self.emit(Op::Swap);
                        let c = self.str_const(n);
                        self.emit(Op::SetProp(c));
                        self.emit(Op::Pop);
                    }
                    MemberProp::Computed(k) => {
                        self.expr(object)?;
                        self.expr(k)?;
                        self.emit(Op::Rot3);
                        self.emit(Op::Rot3);
                        self.emit(Op::SetElem);
                        self.emit(Op::Pop);
                    }
                    MemberProp::Private(p) => {
                        self.expr(object)?;
                        self.emit_load_private_brand(p)?;
                        self.emit(Op::Rot3);
                        self.emit(Op::Rot3);
                        let c = self.str_const(p);
                        self.emit(Op::SetPrivate(c));
                        self.emit(Op::Pop);
                    }
                },
                Expr::Ident(n, _) => {
                    self.emit_store_name(n, init)?;
                    self.emit(Op::Pop);
                }
                Expr::Call { .. } => {
                    self.emit_call_target_error(e)?;
                    self.emit(Op::Pop);
                }
                _ => return unsupported("this assignment target", line),
            },
            Pattern::Object { props, rest, .. } => {
                self.emit(Op::RequireObjectCoercible);
                let mut keys = Vec::new();
                for p in props {
                    self.emit(Op::Dup);
                    let tref;
                    match &p.key {
                        PropKey::Computed(k) => {
                            self.expr(k)?;
                            // The key is a property key before the target is evaluated.
                            self.emit(Op::ToPropertyKey);
                            if rest.is_some() {
                                // Keep the evaluated key so the rest object can exclude it.
                                let tmp = self.new_local();
                                self.emit(Op::StoreLocal(tmp));
                                keys.push(RestKey::Temp(tmp));
                            }
                            tref = self.eval_target_ref(&p.value)?;
                            self.emit(Op::GetElem);
                        }
                        key => {
                            let name = static_key(key).unwrap_or_default();
                            keys.push(RestKey::Static(name.clone()));
                            tref = self.eval_target_ref(&p.value)?;
                            let c = self.str_const(&name);
                            self.emit(Op::GetProp(c));
                        }
                    }
                    let hint = match &p.value {
                        Pattern::Ident(n, _) => n.clone(),
                        _ => Name::default(),
                    };
                    self.emit_default(&p.default, &hint)?;
                    self.store_target(&p.value, tref, init)?;
                }
                match rest {
                    Some(r) => {
                        for k in &keys {
                            match k {
                                RestKey::Static(name) => {
                                    let c = self.str_const(name);
                                    self.emit(Op::Const(c));
                                }
                                RestKey::Temp(slot) => {
                                    self.emit(Op::LoadLocal(*slot));
                                }
                            }
                        }
                        self.emit(Op::ObjectRest(keys.len() as u32));
                        self.destructure(r, init)?;
                    }
                    None => {
                        self.emit(Op::Pop);
                    }
                }
            }
            Pattern::Array { elems, rest, .. } => {
                self.emit(Op::GetIterator);
                let iter_slot = self.new_local();
                self.emit(Op::StoreLocal(iter_slot));
                // [[Done]] of the iterator record: an abrupt completion while it is
                // false closes the iterator (IteratorClose with a throw completion).
                let slot = self.new_local();
                self.emit(Op::False);
                self.emit(Op::StoreLocal(slot));
                self.emit(Op::Pop);
                let handler = self.emit(Op::EnterTry(0));
                self.push_control(ControlKind::Try, Vec::new(), 0);
                {
                    let c = self.f().controls.last_mut().expect("try");
                    c.iter_close = 3;
                    c.iter_slot = iter_slot;
                    c.done_slot = slot;
                }
                for el in elems {
                    match el {
                        None => {
                            self.emit(Op::IterStepTracked(slot));
                            self.emit(Op::Pop);
                        }
                        Some(el) => {
                            // A target that is not a pattern is evaluated before the
                            // iterator steps (IteratorDestructuringAssignmentEvaluation).
                            let tref = self.eval_target_ref(&el.target)?;
                            self.emit(Op::IterStepTracked(slot));
                            let hint = match &el.target {
                                Pattern::Ident(n, _) => n.clone(),
                                _ => Name::default(),
                            };
                            self.emit_default(&el.default, &hint)?;
                            self.store_target(&el.target, tref, init)?;
                        }
                    }
                }
                if let Some(r) = rest {
                    let tref = self.eval_target_ref(r)?;
                    // The rest element runs the iterator to completion (or to an error
                    // from next(), which also marks it done), so nothing closes it after.
                    self.emit(Op::True);
                    self.emit(Op::StoreLocal(slot));
                    self.emit(Op::Pop);
                    self.emit(Op::IterRest);
                    self.store_target(r, tref, init)?;
                }
                self.f().controls.pop();
                self.emit(Op::ExitTry);
                if rest.is_none() {
                    self.emit(Op::IterCloseIfNotDone(slot));
                }
                self.emit(Op::Pop);
                let end = self.emit(Op::Jump(0));
                self.patch_here(handler);
                self.emit(Op::IterCloseThrowIfNotDone(slot));
                self.patch_here(end);
            }
        }
        Ok(())
    }

    /// Evaluates the reference of a destructuring target that is a property access
    /// (its object, and its key when computed) into locals, leaving the stack as it
    /// was. Other targets are resolved when stored.
    fn eval_target_ref(&mut self, pat: &Pattern) -> CResult<Option<TargetRef>> {
        let Pattern::Expr(e) = pat else { return Ok(None) };
        let Expr::Member { object, prop, optional: false, .. } = strip_paren(e) else { return Ok(None) };
        self.expr(object)?;
        let obj = self.new_local();
        self.emit(Op::StoreLocal(obj));
        self.emit(Op::Pop);
        Ok(Some(match prop {
            MemberProp::Ident(n) => TargetRef::Named(obj, self.str_const(n)),
            MemberProp::Computed(k) => {
                self.expr(k)?;
                let key = self.new_local();
                self.emit(Op::StoreLocal(key));
                self.emit(Op::Pop);
                TargetRef::Keyed(obj, key)
            }
            MemberProp::Private(p) => {
                self.emit_load_private_brand(p)?;
                let brand = self.new_local();
                self.emit(Op::StoreLocal(brand));
                self.emit(Op::Pop);
                TargetRef::Private(obj, brand, self.str_const(p))
            }
        }))
    }

    /// Stores the value on top of the stack (consuming it) into `pat`, through the
    /// reference `eval_target_ref` evaluated for it, if any.
    fn store_target(&mut self, pat: &Pattern, tref: Option<TargetRef>, init: bool) -> CResult<()> {
        match tref {
            None => self.destructure(pat, init),
            Some(TargetRef::Named(obj, c)) => {
                self.emit(Op::LoadLocal(obj));
                self.emit(Op::Swap);
                self.emit(Op::SetProp(c));
                self.emit(Op::Pop);
                Ok(())
            }
            Some(TargetRef::Keyed(obj, key)) => {
                self.emit(Op::LoadLocal(obj));
                self.emit(Op::LoadLocal(key));
                self.emit(Op::Rot3);
                self.emit(Op::Rot3);
                self.emit(Op::SetElem);
                self.emit(Op::Pop);
                Ok(())
            }
            Some(TargetRef::Private(obj, brand, c)) => {
                self.emit(Op::LoadLocal(obj));
                self.emit(Op::LoadLocal(brand));
                self.emit(Op::Rot3);
                self.emit(Op::Rot3);
                self.emit(Op::SetPrivate(c));
                self.emit(Op::Pop);
                Ok(())
            }
        }
    }

    // -----------------------------------------------------------------------
    // Expressions

    /// Emits a branch taken when `cond` is falsy, fusing common `local < const/local`
    /// and `local <= const/local` comparisons into a single superinstruction.
    fn emit_jump_if_false(&mut self, cond: &Expr) -> CResult<usize> {
        if let Expr::Binary { op: op @ (BinaryOp::Lt | BinaryOp::LtEq), left, right, .. } = strip_paren(cond)
            && let Expr::Ident(lhs_name, _) = strip_paren(left)
            && let Some(lhs_slot) = self.plain_read_local(lhs_name)?
            && lhs_slot <= u16::MAX as u32
        {
            let is_lte = *op == BinaryOp::LtEq;
            match strip_paren(right) {
                Expr::Number(n, _) => {
                    let k = self.num_const(*n);
                    if k <= u16::MAX as u32 {
                        return Ok(self.emit(if is_lte {
                            Op::JumpIfLocalNotLtEqConst { slot: lhs_slot as u16, k: k as u16, target: 0 }
                        } else {
                            Op::JumpIfLocalNotLtConst { slot: lhs_slot as u16, k: k as u16, target: 0 }
                        }));
                    }
                }
                Expr::Ident(rhs_name, _) => {
                    if let Some(rhs_slot) = self.plain_read_local(rhs_name)?
                        && rhs_slot <= u16::MAX as u32
                    {
                        return Ok(self.emit(if is_lte {
                            Op::JumpIfLocalNotLtEqLocal { a: lhs_slot as u16, b: rhs_slot as u16, target: 0 }
                        } else {
                            Op::JumpIfLocalNotLtLocal { a: lhs_slot as u16, b: rhs_slot as u16, target: 0 }
                        }));
                    }
                }
                _ => {}
            }
        }
        if let Expr::Binary { op: op @ (BinaryOp::Eq | BinaryOp::NotEq), left, right, .. } = strip_paren(cond)
            && matches!(strip_paren(right), Expr::Null(_))
        {
            self.expr(left)?;
            return Ok(self.emit(if *op == BinaryOp::Eq { Op::JumpIfNotNullishPop(0) } else { Op::JumpIfNullishPop(0) }));
        }
        self.expr(cond)?;
        Ok(self.emit(Op::JumpIfFalse(0)))
    }

    /// Emits a loop back-edge taken when `cond` is truthy, fusing `local < const/local`
    /// and `local <= const/local` into a single bottom-tested jump.
    fn emit_jump_if_true_to(&mut self, cond: &Expr, target: u32) -> CResult<()> {
        if let Expr::Binary { op: op @ (BinaryOp::Lt | BinaryOp::LtEq), left, right, .. } = strip_paren(cond)
            && let Expr::Ident(lhs_name, _) = strip_paren(left)
            && let Some(lhs_slot) = self.plain_read_local(lhs_name)?
            && lhs_slot <= u16::MAX as u32
        {
            let is_lte = *op == BinaryOp::LtEq;
            match strip_paren(right) {
                Expr::Number(n, _) => {
                    let k = self.num_const(*n);
                    if k <= u16::MAX as u32 {
                        self.emit(if is_lte {
                            Op::JumpIfLocalLtEqConst { slot: lhs_slot as u16, k: k as u16, target }
                        } else {
                            Op::JumpIfLocalLtConst { slot: lhs_slot as u16, k: k as u16, target }
                        });
                        return Ok(());
                    }
                }
                Expr::Ident(rhs_name, _) => {
                    if let Some(rhs_slot) = self.plain_read_local(rhs_name)?
                        && rhs_slot <= u16::MAX as u32
                    {
                        self.emit(if is_lte {
                            Op::JumpIfLocalLtEqLocal { a: lhs_slot as u16, b: rhs_slot as u16, target }
                        } else {
                            Op::JumpIfLocalLtLocal { a: lhs_slot as u16, b: rhs_slot as u16, target }
                        });
                        return Ok(());
                    }
                }
                _ => {}
            }
        }
        self.expr(cond)?;
        self.emit(Op::JumpIfTrue(target));
        Ok(())
    }

    /// Evaluates `e` for side effects and discards its value, fusing common local updates.
    fn emit_expr_discard(&mut self, e: &Expr) -> CResult<()> {
        let sp = e.span();
        let line = sp.line;
        if line > 0 {
            self.f().line = line;
            self.f().col = sp.col;
        }
        match strip_paren(e) {
            Expr::Assign { op: AssignOp::Assign, target, value, .. } => {
                match &**target {
                    Pattern::Ident(n, _) => {
                        if let Some(slot) = self.plain_local(n)?
                            && slot <= u16::MAX as u32
                        {
                            self.expr_named(value, n)?;
                            self.emit(Op::StorePopLocal(slot as u16));
                            return Ok(());
                        }
                    }
                    Pattern::Expr(lhs) => {
                        if let Expr::Member { object, prop, optional: false, .. } = strip_paren(lhs.as_ref())
                            && !matches!(strip_paren(object), Expr::Super(_))
                        {
                            match prop {
                                MemberProp::Computed(key) => {
                                    if let (Expr::Ident(arr_name, _), Expr::Ident(idx_name, _)) =
                                        (strip_paren(object), strip_paren(key))
                                        && let Some(arr) = self.plain_read_local(arr_name)?
                                        && let Some(idx) = self.plain_read_local(idx_name)?
                                        && arr <= u16::MAX as u32
                                        && idx <= u16::MAX as u32
                                    {
                                        match strip_paren(value) {
                                            Expr::Number(n, _) => {
                                                let k = self.num_const(*n);
                                                if k <= u16::MAX as u32 {
                                                    self.emit(Op::SetElemLocalConst {
                                                        arr: arr as u16,
                                                        idx: idx as u16,
                                                        k: k as u16,
                                                    });
                                                    return Ok(());
                                                }
                                            }
                                            Expr::Ident(val_name, _) => {
                                                if let Some(val) = self.plain_read_local(val_name)?
                                                    && val <= u16::MAX as u32
                                                {
                                                    self.emit(Op::SetElemLocalLocal {
                                                        arr: arr as u16,
                                                        idx: idx as u16,
                                                        val: val as u16,
                                                    });
                                                    return Ok(());
                                                }
                                            }
                                            _ => {}
                                        }
                                    }
                                    self.expr(object)?;
                                    self.expr(key)?;
                                    self.expr(value)?;
                                    self.emit(Op::SetElemPop);
                                    return Ok(());
                                }
                                MemberProp::Ident(prop_name) => {
                                    if matches!(strip_paren(object), Expr::This(_))
                                        && let Expr::Ident(vname, _) = strip_paren(value)
                                        && let Some(slot) = self.plain_read_local(vname)?
                                        && slot <= u16::MAX as u32
                                    {
                                        let c = self.str_const(prop_name);
                                        self.emit(Op::ThisSetPropLocal { slot: slot as u16, name: c });
                                        return Ok(());
                                    }
                                    self.expr(object)?;
                                    self.expr_named(value, prop_name)?;
                                    let c = self.str_const(prop_name);
                                    self.emit(Op::SetPropPop(c));
                                    return Ok(());
                                }
                                MemberProp::Private(_) => {}
                            }
                        }
                    }
                    _ => {}
                }
                self.expr(e)?;
                self.emit(Op::Pop);
                return Ok(());
            }
            Expr::Assign {
                op: AssignOp::Binary(b),
                target,
                value,
                ..
            } if matches!(
                &**target,
                Pattern::Expr(lhs)
                    if matches!(
                        strip_paren(lhs.as_ref()),
                        Expr::Member { object, prop: MemberProp::Ident(_), optional: false, .. }
                            if !matches!(strip_paren(object), Expr::Super(_))
                    )
            ) => {
                if let Pattern::Expr(lhs) = &**target
                    && let Expr::Member { object, prop: MemberProp::Ident(prop_name), .. } = strip_paren(lhs.as_ref())
                {
                    let c = self.str_const(prop_name);
                    self.expr(object)?;
                    self.emit(Op::Dup);
                    self.emit(Op::GetProp(c));
                    self.expr(value)?;
                    self.emit(binary_op(*b));
                    self.emit(Op::SetPropPop(c));
                    return Ok(());
                }
            }
            Expr::Update { op, arg, .. } => {
                if let Expr::Ident(n, _) = strip_paren(arg)
                    && let Some(slot) = self.plain_local(n)?
                {
                    self.emit(if *op == UpdateOp::Inc { Op::IncLocal(slot) } else { Op::DecLocal(slot) });
                    return Ok(());
                }
            }
            Expr::Assign { op: AssignOp::Binary(BinaryOp::Add), target, value, .. } => {
                let name = match &**target {
                    Pattern::Ident(n, _) => Some(n.as_str()),
                    Pattern::Expr(pe) => match strip_paren(pe) {
                        Expr::Ident(n, _) => Some(n.as_str()),
                        _ => None,
                    },
                    _ => None,
                };
                if let Some(n) = name
                    && let Some(dst) = self.plain_local(n)?
                    && dst <= u16::MAX as u32
                {
                    match strip_paren(value) {
                        Expr::Number(num, _) => {
                            let k = self.num_const(*num);
                            if k <= u16::MAX as u32 {
                                self.emit(Op::AddLocalConst { slot: dst as u16, k: k as u16 });
                                return Ok(());
                            }
                        }
                        Expr::Ident(m, _) => {
                            if let Some(src) = self.plain_read_local(m)?
                                && src <= u16::MAX as u32
                            {
                                self.emit(Op::AddLocalLocal { dst: dst as u16, src: src as u16 });
                                return Ok(());
                            }
                        }
                        _ => {
                            if !expr_mentions_ident(value, n) {
                                self.expr(value)?;
                                self.emit(Op::AddToLocalPop(dst as u16));
                                return Ok(());
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        self.expr(e)?;
        self.emit(Op::Pop);
        Ok(())
    }

    /// Compiles `e`, naming it `name` if it is an anonymous function.
    fn expr_named(&mut self, e: &Expr, name: &str) -> CResult<()> {
        match strip_paren(e) {
            Expr::Function(f) if f.name.is_none() => self.emit_closure(f, name),
            Expr::Arrow(f) => self.emit_closure(f, name),
            Expr::Class(c) if c.name.is_none() => self.compile_class(c, name),
            _ => self.expr(e),
        }
    }

    fn args(&mut self, args: &[ArrayElem]) -> CResult<Option<u32>> {
        if args.iter().any(|a| matches!(a, ArrayElem::Spread(_))) {
            self.emit(Op::NewArray);
            for a in args {
                match a {
                    ArrayElem::Expr(e) => {
                        self.expr(e)?;
                        self.emit(Op::ArrayPush);
                    }
                    ArrayElem::Spread(e) => {
                        self.expr(e)?;
                        self.emit(Op::ArrayPushSpread);
                    }
                }
            }
            return Ok(None);
        }
        for a in args {
            if let ArrayElem::Expr(e) = a {
                self.expr(e)?;
            }
        }
        Ok(Some(args.len() as u32))
    }

    /// Short-circuits the current optional chain when the top `k` stack items' top is nullish.
    fn optional_check(&mut self, k: u32) {
        let cont = self.emit(Op::JumpIfNotNullish(0));
        for _ in 0..k {
            self.emit(Op::Pop);
        }
        self.emit(Op::Undefined);
        let j = self.emit(Op::Jump(0));
        if let Some(list) = self.f().chain_jumps.last_mut() {
            list.push(j);
        }
        self.patch_here(cont);
    }

    /// Pushes `[function, this]` for a call.
    fn callee(&mut self, callee: &Expr) -> CResult<()> {
        let line = self.line();
        match callee {
            Expr::Member { object, prop, optional, .. } if matches!(strip_paren(object), Expr::Super(_)) => {
                let _ = optional;
                match prop {
                    MemberProp::Ident(n) => {
                        let c = self.str_const(n);
                        self.emit(Op::GetSuperProp(c));
                    }
                    MemberProp::Computed(k) => {
                        self.super_elem_ref(k)?;
                        self.emit(Op::GetSuperRef);
                    }
                    MemberProp::Private(_) => return unsupported("private fields on super", line),
                }
                self.emit(Op::This);
            }
            Expr::Member { object, prop: MemberProp::Ident(n), optional: false, .. } => {
                let c = self.str_const(n);
                if matches!(strip_paren(object), Expr::This(_)) {
                    self.emit(Op::ThisGetMethod(c));
                } else {
                    self.expr(object)?;
                    self.emit(Op::GetMethod(c));
                }
            }
            Expr::Member { object, prop, optional, .. } => {
                self.expr(object)?;
                if *optional {
                    self.optional_check(1);
                }
                self.emit(Op::Dup);
                match prop {
                    MemberProp::Ident(n) => {
                        let c = self.str_const(n);
                        self.emit(Op::GetProp(c));
                    }
                    MemberProp::Computed(k) => {
                        self.expr(k)?;
                        self.emit(Op::GetElem);
                    }
                    MemberProp::Private(p) => {
                        self.emit_load_private_brand(p)?;
                        let c = self.str_const(p);
                        self.emit(Op::GetPrivate(c));
                    }
                }
                self.emit(Op::Swap);
            }
            Expr::Super(_) => return unsupported("super", line),
            Expr::Paren(inner, _) if matches!(**inner, Expr::Member { .. }) => {
                self.callee(inner)?
            }
            // `(a?.b)()` calls with `this` = `a`, like `a?.b()`; a short-circuited chain
            // leaves `[undefined, undefined]` (the call then throws).
            Expr::Paren(inner, _) if matches!(&**inner, Expr::OptionalChain(m, _) if matches!(strip_paren(m), Expr::Member { .. })) =>
            {
                let Expr::OptionalChain(m, _) = &**inner else {
                    unreachable!()
                };
                self.f().chain_jumps.push(Vec::new());
                self.callee(strip_paren(m))?;
                let jumps = self.f().chain_jumps.pop().unwrap_or_default();
                if !jumps.is_empty() {
                    let end = self.emit(Op::Jump(0));
                    for j in jumps {
                        self.patch_here(j);
                    }
                    self.emit(Op::Undefined);
                    self.patch_here(end);
                }
            }
            Expr::Ident(n, _) => {
                let (res, with_hops) = self.resolve_full(n)?;
                if let Some(limit) = with_hops {
                    let c = self.str_const(n);
                    self.emit(Op::FindWith { name: c, limit });
                    let jf = self.emit(Op::JumpIfEmpty(0));
                    self.emit(Op::Dup);
                    let strict = self.fr().strict;
                    self.emit(Op::GetWithBinding(c, strict));
                    self.emit(Op::Swap);
                    // Only a `with` object is the call's `this`; the scope object that
                    // holds a sloppy eval's variables is not.
                    if !self.fns.iter().any(|f| f.scopes.iter().any(|s| s.is_with)) {
                        self.emit(Op::Pop);
                        self.emit(Op::Undefined);
                    }
                    let done = self.emit(Op::Jump(0));
                    self.patch_here(jf);
                    self.emit(Op::Pop);
                    self.emit_load_resolved(n, &res)?;
                    self.emit(Op::Undefined);
                    self.patch_here(done);
                } else if matches!(res, Resolved::Global(None)) && self.any_eval_env() {
                    let c = self.str_const(n);
                    self.emit(Op::CalleeEvalDyn(c));
                } else {
                    self.emit_load_resolved(n, &res)?;
                    self.emit(Op::Undefined);
                }
            }
            other => {
                self.expr(other)?;
                self.emit(Op::Undefined);
            }
        }
        Ok(())
    }

    /// Emits `right` and the operator of a binary expression whose left operand is
    /// already on the stack.
    fn binary_tail(&mut self, op: BinaryOp, right: &Expr) -> CResult<()> {
        if matches!(
            op,
            BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Mod | BinaryOp::BitAnd
        ) {
            match strip_paren(right) {
                Expr::Number(n, _) => {
                    let k = self.num_const(*n);
                    if k <= u16::MAX as u32 {
                        self.emit(match op {
                            BinaryOp::Add => Op::AddConst(k as u16),
                            BinaryOp::Sub => Op::SubConst(k as u16),
                            BinaryOp::Mul => Op::MulConst(k as u16),
                            BinaryOp::Mod => Op::ModConst(k as u16),
                            BinaryOp::BitAnd => Op::BitAndConst(k as u16),
                            _ => unreachable!(),
                        });
                        return Ok(());
                    }
                }
                Expr::Ident(rname, _) if matches!(op, BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul) => {
                    if let Some(rslot) = self.plain_read_local(rname)?
                        && rslot <= u16::MAX as u32
                    {
                        self.emit(match op {
                            BinaryOp::Add => Op::AddLocal(rslot as u16),
                            BinaryOp::Sub => Op::SubLocal(rslot as u16),
                            BinaryOp::Mul => Op::MulLocal(rslot as u16),
                            _ => unreachable!(),
                        });
                        return Ok(());
                    }
                }
                _ => {}
            }
        }
        if matches!(strip_paren(right), Expr::Null(_)) {
            let fused = match op {
                BinaryOp::Eq => Some(Op::EqNull),
                BinaryOp::NotEq => Some(Op::NotEqNull),
                BinaryOp::StrictEq => Some(Op::StrictEqNull),
                BinaryOp::StrictNotEq => Some(Op::StrictNotEqNull),
                _ => None,
            };
            if let Some(fused) = fused {
                self.emit(fused);
                return Ok(());
            }
        }
        self.expr(right)?;
        self.emit(binary_op(op));
        Ok(())
    }

    /// Compiles a left-deep chain of binary/logical operators (`a + b + c + ...`)
    /// without recursing once per operator: generated code can chain 10^5 terms.
    fn binary_chain(&mut self, e: &Expr) -> CResult<()> {
        let mut spine: Vec<&Expr> = Vec::new();
        let mut cur = e;
        while let Expr::Binary { left, .. } | Expr::Logical { left, .. } = cur {
            spine.push(cur);
            cur = left;
        }
        self.expr(cur)?;
        for node in spine.into_iter().rev() {
            match node {
                Expr::Binary { op, right, .. } => self.binary_tail(*op, right)?,
                Expr::Logical { op, right, .. } => {
                    let j = self.emit(logical_jump(*op));
                    self.expr(right)?;
                    self.patch_here(j);
                }
                _ => unreachable!(),
            }
        }
        Ok(())
    }

    fn expr(&mut self, e: &Expr) -> CResult<()> {
        if self.stack.exceeded() {
            return Err(CompileError { message: crate::stack::STACK_EXCEEDED.into(), line: e.span().line });
        }
        let sp = e.span();
        let line = sp.line;
        if line > 0 {
            self.f().line = line;
            self.f().col = sp.col;
        }
        match e {
            Expr::Ident(n, _) => self.emit_load_name(n)?,
            Expr::This(_) => {
                self.emit(Op::This);
            }
            Expr::Null(_) => {
                self.emit(Op::Null);
            }
            Expr::Bool(b, _) => {
                self.emit(if *b { Op::True } else { Op::False });
            }
            Expr::Number(n, _) => {
                let c = self.num_const(*n);
                self.emit(Op::Const(c));
            }
            Expr::Str(s, _) => {
                let c = self.str_const(s);
                self.emit(Op::Const(c));
            }
            Expr::BigInt(raw, _) => {
                let bi = crate::bigint::BigInt::parse_literal(raw)
                    .map_err(|message| CompileError { message: message.to_string(), line })?;
                let f = self.f();
                f.consts.push(Val::from_bigint(bi));
                let c = f.consts.len() as u32 - 1;
                self.emit(Op::Const(c));
            }
            Expr::RegExp { pattern, flags, .. } => {
                // The parser has already checked the pattern (an early error); the
                // interpreter compiles it, once, when the literal is first evaluated.
                let pc = self.str_const(pattern);
                let fc = self.str_const(flags);
                self.emit(Op::NewRegExp(pc, fc));
            }
            Expr::Template { quasis, exprs, .. } => {
                let mut n = 0;
                for (i, q) in quasis.iter().enumerate() {
                    let text = q.cooked.clone().unwrap_or_default();
                    if !text.is_empty() || exprs.is_empty() {
                        let c = self.str_const(&text);
                        self.emit(Op::Const(c));
                        n += 1;
                    }
                    if let Some(e) = exprs.get(i) {
                        self.expr(e)?;
                        n += 1;
                    }
                }
                self.emit(Op::ConcatN(n));
            }
            Expr::TaggedTemplate { tag, quasis, exprs, .. } => {
                // Evaluate tag (preserving `this` for `obj.tag\`...\``).
                self.callee(tag)?;
                // Build template strings object (cooked array + `.raw` array).
                self.emit(Op::NewArray);
                for q in quasis {
                    match &q.cooked {
                        Some(s) => {
                            let c = self.str_const(s);
                            self.emit(Op::Const(c));
                        }
                        None => {
                            self.emit(Op::Undefined);
                        }
                    }
                    self.emit(Op::ArrayPush);
                }
                self.emit(Op::NewArray);
                for q in quasis {
                    let c = self.str_const(&q.raw);
                    self.emit(Op::Const(c));
                    self.emit(Op::ArrayPush);
                }
                static NEXT_TEMPLATE_SITE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
                let site = NEXT_TEMPLATE_SITE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                self.emit(Op::TemplateObject(site));
                // Evaluate substitution expressions as remaining arguments.
                for e in exprs {
                    self.expr(e)?;
                }
                self.emit(Op::Call((1 + exprs.len()) as u32));
            }
            Expr::Array(elems, _) => {
                self.emit(Op::NewArray);
                for el in elems {
                    match el {
                        None => {
                            self.emit(Op::ArrayPushHole);
                        }
                        Some(ArrayElem::Expr(e)) => {
                            self.expr(e)?;
                            self.emit(Op::ArrayPush);
                        }
                        Some(ArrayElem::Spread(e)) => {
                            self.expr(e)?;
                            self.emit(Op::ArrayPushSpread);
                        }
                    }
                }
            }
            Expr::Object(props, _) => self.object_literal(props)?,
            Expr::Function(f) => {
                let name = f.name.clone().unwrap_or_default();
                self.emit_closure(f, &name)?;
            }
            Expr::Arrow(f) => self.emit_closure(f, "")?,
            Expr::Class(c) => self.compile_class(c, "")?,
            Expr::Unary { op, arg, .. } => self.unary(*op, arg)?,
            Expr::Update { op, prefix, arg, .. } => self.update(*op, *prefix, arg)?,
            Expr::Binary { .. } => self.binary_chain(e)?,
            Expr::PrivateIn { name, right, .. } => {
                self.expr(right)?;
                self.emit_load_private_brand(name)?;
                let c = self.str_const(name);
                self.emit(Op::HasPrivate(c));
            }
            Expr::Logical { .. } => self.binary_chain(e)?,
            Expr::Assign { op, target, value, .. } => self.assign(*op, target, value)?,
            Expr::Conditional { test, cons, alt, .. } => {
                let jf = self.emit_jump_if_false(test)?;
                self.expr(cons)?;
                let j = self.emit(Op::Jump(0));
                self.patch_here(jf);
                self.expr(alt)?;
                self.patch_here(j);
            }
            Expr::Member { object, prop, optional, .. } => {
                if matches!(strip_paren(object), Expr::Super(_)) {
                    match prop {
                        MemberProp::Ident(n) => {
                            let c = self.str_const(n);
                            self.emit(Op::GetSuperProp(c));
                        }
                        MemberProp::Computed(k) => {
                            self.super_elem_ref(k)?;
                            self.emit(Op::GetSuperRef);
                        }
                        MemberProp::Private(_) => return unsupported("private fields on super", line),
                    }
                    return Ok(());
                }
                if !*optional
                    && let MemberProp::Ident(n) = prop
                    && let Expr::Ident(obj_name, _) = strip_paren(object)
                    && let (Resolved::Ctx(d, slot, kind, ready), None) = self.resolve_full(obj_name)?
                    && slot <= u16::MAX as u32
                    && !(kind.lexical() || (kind == BindKind::Param && !ready))
                {
                    let c = self.str_const(n);
                    self.emit(Op::LoadCtxGetProp { depth: d, slot: slot as u16, name: c });
                    return Ok(());
                }
                if !*optional
                    && let MemberProp::Ident(n) = prop
                    && let Expr::This(_) = strip_paren(object)
                {
                    let c = self.str_const(n);
                    self.emit(Op::ThisGetProp(c));
                    return Ok(());
                }
                if !*optional
                    && let MemberProp::Ident(n) = prop
                    && let Expr::Ident(obj_name, _) = strip_paren(object)
                    && let Some(slot) = self.plain_read_local(obj_name)?
                    && slot <= u16::MAX as u32
                {
                    let c = self.str_const(n);
                    self.emit(Op::LoadLocalGetProp { slot: slot as u16, name: c });
                    return Ok(());
                }
                if !*optional
                    && let MemberProp::Computed(k) = prop
                    && let Expr::Ident(arr_name, _) = strip_paren(object)
                    && let Expr::Ident(idx_name, _) = strip_paren(k)
                    && let Some(arr) = self.plain_read_local(arr_name)?
                    && let Some(idx) = self.plain_read_local(idx_name)?
                    && arr <= u16::MAX as u32
                    && idx <= u16::MAX as u32
                {
                    self.emit(Op::GetElemLocal { arr: arr as u16, idx: idx as u16 });
                    return Ok(());
                }
                self.expr(object)?;
                if *optional {
                    self.optional_check(1);
                }
                match prop {
                    MemberProp::Ident(n) => {
                        let c = self.str_const(n);
                        self.emit(Op::GetProp(c));
                    }
                    MemberProp::Computed(k) => {
                        self.expr(k)?;
                        self.emit(Op::GetElem);
                    }
                    MemberProp::Private(p) => {
                        self.emit_load_private_brand(p)?;
                        let c = self.str_const(p);
                        self.emit(Op::GetPrivate(c));
                    }
                }
            }
            Expr::Call { callee, args, optional, .. } => {
                // `(function () {...})()`, `!function () {...}()`, `(function () {...}).call(this)`:
                // the function runs right away, so it is compiled now.
                let runs_now = match strip_paren(callee) {
                    Expr::Function(_) => true,
                    Expr::Member { object, .. } => matches!(strip_paren(object), Expr::Function(_)),
                    _ => false,
                };
                if runs_now {
                    self.eager_next = true;
                }
                if matches!(strip_paren(callee), Expr::Super(_)) {
                    match self.args(args)? {
                        Some(n) => self.emit(Op::SuperCall(n)),
                        None => self.emit(Op::SuperCallSpread),
                    };
                    self.emit(Op::BindThis);
                    return Ok(());
                }
                if let Expr::Ident(n, _) = &**callee
                    && let Some((id, argc)) = crate::disposal::intrinsic_id(n)
                {
                    // A hidden helper of a lowered `using` scope: never a user binding,
                    // since no identifier in source text can start with `%`.
                    for a in args {
                        match a {
                            ArrayElem::Expr(e) => self.expr(e)?,
                            ArrayElem::Spread(_) => unreachable!("intrinsic calls never spread"),
                        }
                    }
                    debug_assert_eq!(args.len(), argc as usize);
                    self.emit(Op::Intrinsic(id, argc));
                    return Ok(());
                }
                if self.fr().apply_arguments_only
                    && is_apply_arguments_call(callee, args, *optional)
                    && let [ArrayElem::Expr(this_arg), _] = &args[..]
                {
                    self.callee(callee)?;
                    self.expr(this_arg)?;
                    let at = self.emit(Op::CallApplyArgs);
                    if let Some(name) = callee_text(callee, 0) {
                        self.f().call_names.push((at as u32, Rc::from(name)));
                    }
                    return Ok(());
                }
                let is_direct_eval = !*optional && matches!(strip_paren(callee), Expr::Ident(n, _) if n == "eval");
                self.callee(callee)?;
                if *optional {
                    // Stack is [f, this]; test f, which is under `this`.
                    self.emit(Op::Swap);
                    self.optional_check(2);
                    self.emit(Op::Swap);
                }
                let at = match self.args(args)? {
                    Some(n) => {
                        if is_direct_eval {
                            self.emit(Op::DirectEval { argc: n, field: self.fr().in_class_field })
                        } else {
                            self.emit(Op::Call(n))
                        }
                    }
                    None => {
                        if is_direct_eval {
                            self.emit(Op::DirectEvalSpread { field: self.fr().in_class_field })
                        } else {
                            self.emit(Op::CallSpread)
                        }
                    }
                };
                if let Some(name) = callee_text(callee, 0) {
                    self.f().call_names.push((at as u32, Rc::from(name)));
                }
            }
            Expr::OptionalChain(inner, _) => {
                self.f().chain_jumps.push(Vec::new());
                self.expr(inner)?;
                let jumps = self.f().chain_jumps.pop().unwrap_or_default();
                for j in jumps {
                    self.patch_here(j);
                }
            }
            Expr::New { callee, args, .. } => {
                self.expr(callee)?;
                match self.args(args)? {
                    Some(n) => self.emit(Op::New(n)),
                    None => self.emit(Op::NewSpread),
                };
            }
            Expr::Sequence(list, _) => {
                for (i, e) in list.iter().enumerate() {
                    self.expr(e)?;
                    if i + 1 < list.len() {
                        self.emit(Op::Pop);
                    }
                }
            }
            Expr::Yield { arg, delegate, .. } => {
                if *delegate {
                    // `yield* iterable` (§15.5.5): every resumption of this generator
                    // (next, throw, return) is forwarded to the inner iterator; the
                    // expression's value is the inner iterator's final value.
                    let is_async = self.fr().is_async;
                    let it_slot = self.new_local();
                    let next_slot = self.new_local();
                    let rv = self.new_local();
                    let rk = self.new_local();
                    let tmp = self.new_local();
                    match arg {
                        Some(e) => self.expr(e)?,
                        None => {
                            self.emit(Op::Undefined);
                        }
                    }
                    self.emit(Op::YieldStarInit);
                    self.emit(Op::StoreLocal(next_slot));
                    self.emit(Op::Pop);
                    self.emit(Op::StoreLocal(it_slot));
                    self.emit(Op::Pop);
                    self.emit(Op::Undefined);
                    self.emit(Op::StoreLocal(rv));
                    self.emit(Op::Pop);
                    let zero = self.num_const(0.0);
                    self.emit(Op::Const(zero));
                    self.emit(Op::StoreLocal(rk));
                    self.emit(Op::Pop);

                    let loop_top = self.here();
                    self.emit(Op::LoadLocal(it_slot));
                    self.emit(Op::LoadLocal(next_slot));
                    self.emit(Op::LoadLocal(rv));
                    self.emit(Op::LoadLocal(rk));
                    let call_at = self.emit(Op::YieldStarCall { ret: 0, close: 0 });
                    if is_async {
                        self.emit(Op::Await);
                    }
                    self.emit(Op::LoadLocal(rk));
                    let check_at = self.emit(Op::YieldStarCheck { done: 0, ret: 0 });
                    if is_async {
                        self.emit(Op::Yield);
                    } else {
                        self.emit(Op::YieldRaw);
                    }
                    self.emit(Op::YieldStarResume { val: rv, kind: rk });
                    self.emit(Op::Jump(loop_top as u32));

                    // An async inner iterator without `throw`: await its `return()`
                    // result, then throw the protocol TypeError.
                    let l_close = self.here();
                    if is_async {
                        self.emit(Op::Await);
                    }
                    self.emit(Op::YieldStarNoThrow);

                    // A forwarded return completed: return from this generator.
                    let l_ret = self.here();
                    if is_async {
                        self.emit(Op::Await);
                    }
                    self.emit(Op::StoreLocal(tmp));
                    self.emit(Op::Pop);
                    self.emit_cleanup(None)?;
                    self.emit(Op::LoadLocal(tmp));
                    self.emit(Op::Return);

                    let l_done = self.here() as u32;
                    self.f().code[call_at] = Op::YieldStarCall { ret: l_ret as u32, close: l_close as u32 };
                    self.f().code[check_at] = Op::YieldStarCheck { done: l_done, ret: l_ret as u32 };
                } else {
                    match arg {
                        Some(e) => self.expr(e)?,
                        None => {
                            self.emit(Op::Undefined);
                        }
                    }
                    if self.fr().is_async {
                        self.emit(Op::Await);
                    }
                    self.emit(Op::Yield);
                    self.emit_yield_return_path()?;
                }
            }
            Expr::Await(arg, _) => {
                self.expr(arg)?;
                self.emit(Op::Await);
            }
            Expr::Super(_) => return unsupported("bare super", line),
            Expr::NewTarget(_) => {
                self.emit(Op::NewTarget);
            }
            Expr::ImportMeta(_) => {
                self.emit(Op::ImportMeta);
            }
            Expr::ImportCall {
                source,
                options,
                source_phase,
                defer_phase,
                ..
            } => {
                self.expr(source)?;
                match options {
                    Some(o) => self.expr(o)?,
                    None => {
                        self.emit(Op::Undefined);
                    }
                }
                self.emit(if *source_phase {
                    Op::DynamicImportSource
                } else if *defer_phase {
                    Op::DynamicImportDefer
                } else {
                    Op::DynamicImport
                });
            }
            Expr::Paren(inner, _) => {
                if matches!(**inner, Expr::Function(_)) {
                    self.eager_next = true;
                }
                self.expr(inner)?
            }
        }
        Ok(())
    }

    fn object_literal(&mut self, props: &[ObjectProp]) -> CResult<()> {
        let line = self.line();
        if !props.is_empty() && props.len() <= crate::heap::MAX_SHAPE_PROPS {
            let mut template_keys: Vec<Rc<str>> = Vec::with_capacity(props.len());
            let mut seen: HashSet<String> = HashSet::with_capacity(props.len());
            let mut can_template = true;
            for p in props {
                match p {
                    ObjectProp::KeyValue(key, _) if !matches!(key, PropKey::Computed(_)) => {
                        if let Some(name) = static_key(key)
                            && name != "__proto__"
                            && seen.insert(name.clone())
                        {
                            template_keys.push(Rc::from(name));
                        } else {
                            can_template = false;
                            break;
                        }
                    }
                    ObjectProp::Shorthand(name, None, _)
                        if name != "__proto__" && seen.insert(name.to_string()) => {
                            template_keys.push(Rc::from(name.as_str()));
                        }
                    _ => {
                        can_template = false;
                        break;
                    }
                }
            }
            if can_template {
                for (i, p) in props.iter().enumerate() {
                    match p {
                        ObjectProp::KeyValue(_, v) => self.expr_named(v, &template_keys[i])?,
                        ObjectProp::Shorthand(name, None, _) => self.emit_load_name(name)?,
                        _ => unreachable!(),
                    }
                }
                let f = self.f();
                let tpl_idx = f.obj_templates.len() as u32;
                f.obj_templates.push(ObjectTemplate::new(template_keys));
                self.emit(Op::NewObjectShape(tpl_idx));
                return Ok(());
            }
        }
        self.emit(Op::NewObject);
        for p in props {
            match p {
                ObjectProp::KeyValue(PropKey::Computed(k), v) => {
                    self.expr(k)?;
                    self.emit(Op::ToPropertyKey);
                    if is_anonymous_fn_def(v) {
                        self.expr_named(v, "")?;
                        self.emit(Op::SetFnName(0));
                    } else {
                        self.expr(v)?;
                    }
                    self.emit(Op::DefineComputed);
                }
                ObjectProp::KeyValue(key, v) => {
                    let name = static_key(key).unwrap_or_default();
                    // `__proto__: v` sets the prototype (ES 13.2.5.5): it defines nothing,
                    // so an anonymous function there gets no name.
                    if name == "__proto__" {
                        self.expr(v)?;
                    } else {
                        self.expr_named(v, &name)?;
                    }
                    let c = self.str_const(&name);
                    self.emit(Op::DefineField(c));
                }
                ObjectProp::Shorthand(name, None, _) if name == "__proto__" => {
                    // `{ __proto__ }` is an ordinary own property, not the prototype.
                    let c = self.str_const(name);
                    self.emit(Op::Const(c));
                    self.emit_load_name(name)?;
                    self.emit(Op::DefineComputed);
                }
                ObjectProp::Shorthand(name, None, _) => {
                    self.emit_load_name(name)?;
                    let c = self.str_const(name);
                    self.emit(Op::DefineField(c));
                }
                ObjectProp::Shorthand(_, Some(_), _) => return unsupported("this shorthand initializer", line),
                ObjectProp::Method { key, func, kind } => {
                    if let PropKey::Computed(k) = key {
                        self.expr(k)?;
                        self.emit(Op::ToPropertyKey);
                        self.method(func, "")?;
                        self.emit(Op::SetFnName(accessor_prefix(kind)));
                        // `[obj, key, fn]`: the object is the method's [[HomeObject]].
                        if self.last_fn_needs_home() {
                            self.emit(Op::SetHomeObjectUnder);
                        }
                        self.emit(match kind {
                            MethodKind::Get => Op::DefineGetterComputed,
                            MethodKind::Set => Op::DefineSetterComputed,
                            _ => Op::DefineComputed,
                        });
                    } else {
                        let name = static_key(key).unwrap_or_default();
                        self.method(func, &prefixed_fn_name(kind, &name))?;
                        // `[obj, fn]`: the object is the method's [[HomeObject]].
                        if self.last_fn_needs_home() {
                            self.emit(Op::SetHomeObject);
                        }
                        let c = self.str_const(&name);
                        self.emit(match kind {
                            MethodKind::Get => Op::DefineGetter(c),
                            MethodKind::Set => Op::DefineSetter(c),
                            _ => Op::DefineField(c),
                        });
                    }
                }
                ObjectProp::Spread(e) => {
                    self.expr(e)?;
                    self.emit(Op::CopyDataProps);
                }
            }
        }
        Ok(())
    }

    fn unary(&mut self, op: UnaryOp, arg: &Expr) -> CResult<()> {
        let line = self.line();
        match op {
            UnaryOp::TypeOf => {
                if let Expr::Ident(n, _) = strip_paren(arg) {
                    let (res, with_hops) = self.resolve_full(n)?;
                    if let Some(limit) = with_hops {
                        let c = self.str_const(n);
                        self.emit(Op::FindWith { name: c, limit });
                        let jf = self.emit(Op::JumpIfEmpty(0));
                        let strict = self.fr().strict;
                        self.emit(Op::GetWithBinding(c, strict));
                        self.emit(Op::TypeOf);
                        let done = self.emit(Op::Jump(0));
                        self.patch_here(jf);
                        self.emit(Op::Pop);
                        if matches!(res, Resolved::Global(None)) && self.any_eval_env() {
                            self.emit(Op::TypeofEvalDyn(c));
                        } else if matches!(res, Resolved::Global(_)) {
                            self.emit(Op::TypeofGlobal(c));
                        } else {
                            self.emit_load_resolved(n, &res)?;
                            self.emit(Op::TypeOf);
                        }
                        self.patch_here(done);
                    } else if matches!(res, Resolved::Global(None)) && self.any_eval_env() {
                        let c = self.str_const(n);
                        self.emit(Op::TypeofEvalDyn(c));
                    } else if matches!(res, Resolved::Global(_)) {
                        let c = self.str_const(n);
                        self.emit(Op::TypeofGlobal(c));
                    } else {
                        self.emit_load_resolved(n, &res)?;
                        self.emit(Op::TypeOf);
                    }
                } else {
                    self.expr(arg)?;
                    self.emit(Op::TypeOf);
                }
            }
            UnaryOp::Void => {
                self.expr(arg)?;
                self.emit(Op::Pop);
                self.emit(Op::Undefined);
            }
            UnaryOp::Delete => match strip_paren(arg) {
                // `delete super.x` / `delete super[x]`: evaluate the reference (the `this`
                // check, then the key expression, but no ToPropertyKey), then throw.
                Expr::Member { object, prop, .. }
                    if matches!(strip_paren(object), Expr::Super(_)) =>
                {
                    self.emit(Op::This);
                    self.emit(Op::Pop);
                    match prop {
                        MemberProp::Computed(k) => {
                            self.expr(k)?;
                            self.emit(Op::Pop);
                        }
                        MemberProp::Ident(_) => {}
                        MemberProp::Private(_) => {
                            return unsupported("private fields on super", line);
                        }
                    }
                    self.emit(Op::ThrowSuperDelete);
                    self.emit(Op::Undefined);
                }
                Expr::Member { object, prop, .. } => {
                    self.expr(object)?;
                    match prop {
                        MemberProp::Ident(n) => {
                            let c = self.str_const(n);
                            self.emit(Op::DeleteProp(c));
                        }
                        MemberProp::Computed(k) => {
                            self.expr(k)?;
                            self.emit(Op::DeleteElem);
                        }
                        MemberProp::Private(_) => return unsupported("private fields", line),
                    }
                }
                Expr::Ident(n, _) => {
                    let (res, with_hops) = self.resolve_full(n)?;
                    if let Some(limit) = with_hops {
                        let c = self.str_const(n);
                        self.emit(Op::FindWith { name: c, limit });
                        let jf = self.emit(Op::JumpIfEmpty(0));
                        self.emit(Op::DeleteProp(c));
                        let done = self.emit(Op::Jump(0));
                        self.patch_here(jf);
                        self.emit(Op::Pop);
                        if matches!(res, Resolved::Global(None)) && self.any_eval_env() {
                            self.emit(Op::DeleteEvalDyn(c));
                        } else if matches!(res, Resolved::Global(None)) {
                            self.emit(Op::DeleteGlobal(c));
                        } else {
                            self.emit(Op::False);
                        }
                        self.patch_here(done);
                    } else if matches!(res, Resolved::Global(None)) && self.any_eval_env() {
                        let c = self.str_const(n);
                        self.emit(Op::DeleteEvalDyn(c));
                    } else if matches!(res, Resolved::Global(None)) {
                        let c = self.str_const(n);
                        self.emit(Op::DeleteGlobal(c));
                    } else {
                        self.emit(Op::False);
                    }
                }
                other => {
                    self.expr(other)?;
                    self.emit(Op::Pop);
                    self.emit(Op::True);
                }
            },
            _ => {
                self.expr(arg)?;
                self.emit(match op {
                    UnaryOp::Minus => Op::Neg,
                    UnaryOp::Plus => Op::Plus,
                    UnaryOp::Not => Op::Not,
                    _ => Op::BitNot,
                });
            }
        }
        Ok(())
    }

    /// Annex B (runtime errors for function call assignment targets): evaluates the call,
    /// then throws a ReferenceError. Leaves one (unreachable) value on the stack.
    fn emit_call_target_error(&mut self, call: &Expr) -> CResult<()> {
        self.expr(call)?;
        self.emit(Op::ThrowInvalidAssignTarget);
        Ok(())
    }

    /// `super[k]`: GetThisBinding (a ReferenceError before `super()`) runs before the key
    /// expression, then MakeSuperPropertyReference leaves `[base, key]`.
    fn super_elem_ref(&mut self, k: &Expr) -> CResult<()> {
        self.super_elem_ref_with(k, true)
    }

    fn super_elem_ref_with(&mut self, k: &Expr, convert: bool) -> CResult<()> {
        self.emit(Op::This);
        self.emit(Op::Pop);
        self.expr(k)?;
        self.emit(Op::SuperElemRef(convert));
        Ok(())
    }

    fn update(&mut self, op: UpdateOp, prefix: bool, arg: &Expr) -> CResult<()> {
        let line = self.line();
        let step = if op == UpdateOp::Inc { Op::Inc } else { Op::Dec };
        if let Expr::Call { .. } = strip_paren(arg) {
            return self.emit_call_target_error(arg);
        }
        match strip_paren(arg) {
            Expr::Ident(n, _) if self.plain_local(n)?.is_some() => {
                let slot = self.plain_local(n)?.expect("checked");
                self.emit(Op::UpdateLocal { slot, inc: op == UpdateOp::Inc, prefix });
            }
            Expr::Ident(n, _) => {
                let (res, with_hops) = self.resolve_full(n)?;
                if let Some(limit) = with_hops {
                    let c = self.str_const(n);
                    let target_slot = self.new_local();
                    self.emit(Op::FindWith { name: c, limit });
                    self.emit(Op::Dup);
                    self.emit(Op::StoreLocal(target_slot));
                    let jf = self.emit(Op::JumpIfEmpty(0));
                    let strict = self.fr().strict;
                    self.emit(Op::GetWithBinding(c, strict));
                    let got = self.emit(Op::Jump(0));
                    self.patch_here(jf);
                    self.emit(Op::Pop);
                    self.emit_load_resolved(n, &res)?;
                    self.patch_here(got);
                    self.emit(Op::ToNumeric);
                    if !prefix {
                        self.emit(Op::Dup);
                    }
                    self.emit(step);
                    self.emit(Op::LoadLocal(target_slot));
                    let sf = self.emit(Op::JumpIfEmpty(0));
                    let strict = self.fr().strict;
                    self.emit(Op::CheckWithBinding(c, strict));
                    self.emit(Op::Swap);
                    self.emit(Op::SetProp(c));
                    let sdone = self.emit(Op::Jump(0));
                    self.patch_here(sf);
                    self.emit(Op::Pop);
                    self.emit_store_resolved(n, &res, false)?;
                    self.patch_here(sdone);
                    if !prefix {
                        self.emit(Op::Pop);
                    }
                } else {
                    self.emit_load_resolved(n, &res)?;
                    self.emit(Op::ToNumeric);
                    if !prefix {
                        self.emit(Op::Dup);
                    }
                    self.emit(step);
                    self.emit_store_resolved(n, &res, false)?;
                    if !prefix {
                        self.emit(Op::Pop);
                    }
                }
            }
            Expr::Member { object, prop: MemberProp::Ident(n), .. } if matches!(strip_paren(object), Expr::Super(_)) => {
                let c = self.str_const(n);
                self.emit(Op::GetSuperProp(c));
                self.emit(Op::ToNumeric);
                if prefix {
                    self.emit(step);
                    self.emit(Op::SetSuperProp(c));
                } else {
                    self.emit(Op::Dup);
                    self.emit(step);
                    self.emit(Op::SetSuperProp(c));
                    self.emit(Op::Pop);
                }
            }
            Expr::Member {
                object,
                prop: MemberProp::Computed(k),
                ..
            } if matches!(strip_paren(object), Expr::Super(_)) => {
                self.super_elem_ref(k)?;
                self.emit(Op::Dup2);
                self.emit(Op::GetSuperRef);
                self.emit(Op::ToNumeric);
                if prefix {
                    self.emit(step);
                    self.emit(Op::SetSuperRef);
                } else {
                    // [base, key, old] -> [old, base, key, old] -> [old, new] -> [old]
                    self.emit(Op::Dup);
                    self.emit(Op::Rot4);
                    self.emit(step);
                    self.emit(Op::SetSuperRef);
                    self.emit(Op::Pop);
                }
            }
            Expr::Member {
                object,
                prop: MemberProp::Private(p),
                ..
            } => {
                let c = self.str_const(p);
                self.expr(object)?;
                self.emit_load_private_brand(p)?;
                self.emit(Op::Dup2);
                self.emit(Op::GetPrivate(c));
                self.emit(Op::ToNumeric);
                if prefix {
                    self.emit(step);
                    self.emit(Op::SetPrivate(c));
                } else {
                    self.emit(Op::Dup);
                    self.emit(Op::Rot4);
                    self.emit(step);
                    self.emit(Op::SetPrivate(c));
                    self.emit(Op::Pop);
                }
            }
            Expr::Member { object, prop: MemberProp::Ident(n), .. } => {
                let c = self.str_const(n);
                self.expr(object)?;
                self.emit(Op::Dup);
                self.emit(Op::GetProp(c));
                self.emit(Op::ToNumeric);
                if prefix {
                    self.emit(step);
                    self.emit(Op::SetProp(c));
                } else {
                    self.emit(Op::Dup);
                    self.emit(Op::Rot3);
                    self.emit(step);
                    self.emit(Op::SetProp(c));
                    self.emit(Op::Pop);
                }
            }
            Expr::Member { object, prop: MemberProp::Computed(k), .. } => {
                self.expr(object)?;
                self.expr(k)?;
                self.emit_key_once(k);
                self.emit(Op::Dup2);
                self.emit(Op::GetElem);
                self.emit(Op::ToNumeric);
                if prefix {
                    self.emit(step);
                    self.emit(Op::SetElem);
                } else {
                    self.emit(Op::Dup);
                    self.emit(Op::Rot4);
                    self.emit(step);
                    self.emit(Op::SetElem);
                    self.emit(Op::Pop);
                }
            }
            _ => return unsupported("this update target", line),
        }
        Ok(())
    }

    /// A computed key read and then written (`o[k] += v`, `o[k]++`) is converted to a
    /// property key once, before the read (§13.15.2). Literal keys need nothing.
    fn emit_key_once(&mut self, k: &Expr) {
        if !matches!(k, Expr::Number(..) | Expr::Str(..)) {
            self.emit(Op::ToElemKey);
        }
    }

    fn assign(&mut self, op: AssignOp, target: &Pattern, value: &Expr) -> CResult<()> {
        let line = self.line();
        if let Pattern::Expr(e) = target
            && let Expr::Call { .. } = strip_paren(e)
        {
            // Annex B: `f() = v` calls `f`, then throws before `v` is evaluated. A
            // logical assignment to a call is always an early error.
            if matches!(op, AssignOp::Logical(_)) {
                return Err(CompileError { message: "Invalid left-hand side in assignment".into(), line });
            }
            return self.emit_call_target_error(e);
        }
        // Simple targets.
        let simple: Option<&Expr> = match target {
            Pattern::Expr(e) => Some(strip_paren(e)),
            _ => None,
        };
        let ident = match target {
            Pattern::Ident(n, _) => Some(n.as_str()),
            Pattern::Expr(e) => match strip_paren(e) {
                Expr::Ident(n, _) => Some(n.as_str()),
                _ => None,
            },
            _ => None,
        };
        // NamedEvaluation needs IsIdentifierRef: `(f) = function () {}` names nothing.
        let named = match target {
            Pattern::Ident(..) => true,
            Pattern::Expr(e) => matches!(**e, Expr::Ident(..)),
            _ => false,
        };
        if let Some(name) = ident {
            let fn_name = if named { name } else { "" };
            let (res, with_hops) = self.resolve_full(name)?;
            if let Some(limit) = with_hops {
                let c = self.str_const(name);
                let target_slot = self.new_local();
                self.emit(Op::FindWith { name: c, limit });
                self.emit(Op::StoreLocal(target_slot));
                self.emit(Op::Pop);
                let emit_read = |c_self: &mut Self| -> CResult<()> {
                    c_self.emit(Op::LoadLocal(target_slot));
                    let jf = c_self.emit(Op::JumpIfEmpty(0));
                    let strict = c_self.fr().strict;
                    c_self.emit(Op::GetWithBinding(c, strict));
                    let done = c_self.emit(Op::Jump(0));
                    c_self.patch_here(jf);
                    c_self.emit(Op::Pop);
                    c_self.emit_load_resolved(name, &res)?;
                    c_self.patch_here(done);
                    Ok(())
                };
                let emit_write = |c_self: &mut Self| -> CResult<()> {
                    c_self.emit(Op::LoadLocal(target_slot));
                    let jf = c_self.emit(Op::JumpIfEmpty(0));
                    let strict = c_self.fr().strict;
                    c_self.emit(Op::CheckWithBinding(c, strict));
                    c_self.emit(Op::Swap);
                    c_self.emit(Op::SetProp(c));
                    let done = c_self.emit(Op::Jump(0));
                    c_self.patch_here(jf);
                    c_self.emit(Op::Pop);
                    c_self.emit_store_resolved(name, &res, false)?;
                    c_self.patch_here(done);
                    Ok(())
                };
                match op {
                    AssignOp::Assign => {
                        self.expr_named(value, fn_name)?;
                        emit_write(self)?;
                    }
                    AssignOp::Binary(b) => {
                        emit_read(self)?;
                        self.expr(value)?;
                        self.emit(binary_op(b));
                        emit_write(self)?;
                    }
                    AssignOp::Logical(l) => {
                        emit_read(self)?;
                        let j = self.emit(logical_jump(l));
                        self.expr_named(value, fn_name)?;
                        emit_write(self)?;
                        self.patch_here(j);
                    }
                }
                return Ok(());
            }
            match op {
                AssignOp::Assign => {
                    self.expr_named(value, fn_name)?;
                    self.emit_store_resolved(name, &res, false)?;
                }
                AssignOp::Binary(b) => {
                    self.emit_load_resolved(name, &res)?;
                    self.expr(value)?;
                    self.emit(binary_op(b));
                    self.emit_store_resolved(name, &res, false)?;
                }
                AssignOp::Logical(l) => {
                    self.emit_load_resolved(name, &res)?;
                    let j = self.emit(logical_jump(l));
                    self.expr_named(value, fn_name)?;
                    self.emit_store_resolved(name, &res, false)?;
                    self.patch_here(j);
                }
            }
            return Ok(());
        }
        if let Some(Expr::Member { object, prop, optional: false, .. }) = simple {
            if matches!(strip_paren(object), Expr::Super(_)) {
                match prop {
                    MemberProp::Ident(n) => {
                        let c = self.str_const(n);
                        match op {
                            AssignOp::Assign => {
                                self.expr(value)?;
                                self.emit(Op::SetSuperProp(c));
                            }
                            AssignOp::Binary(b) => {
                                self.emit(Op::GetSuperProp(c));
                                self.expr(value)?;
                                self.emit(binary_op(b));
                                self.emit(Op::SetSuperProp(c));
                            }
                            AssignOp::Logical(l) => {
                                self.emit(Op::GetSuperProp(c));
                                let short = self.emit(logical_jump(l));
                                self.expr(value)?;
                                self.emit(Op::SetSuperProp(c));
                                self.patch_here(short);
                            }
                        }
                    }
                    MemberProp::Computed(k) => {
                        self.super_elem_ref_with(k, !matches!(op, AssignOp::Assign))?;
                        match op {
                            AssignOp::Assign => {
                                self.expr(value)?;
                                self.emit(Op::SetSuperRef);
                            }
                            AssignOp::Binary(b) => {
                                self.emit(Op::Dup2);
                                self.emit(Op::GetSuperRef);
                                self.expr(value)?;
                                self.emit(binary_op(b));
                                self.emit(Op::SetSuperRef);
                            }
                            AssignOp::Logical(l) => {
                                self.emit(Op::Dup2);
                                self.emit(Op::GetSuperRef);
                                let short = self.emit(logical_jump(l));
                                self.expr(value)?;
                                self.emit(Op::SetSuperRef);
                                let end = self.emit(Op::Jump(0));
                                self.patch_here(short);
                                self.emit(Op::Rot3);
                                self.emit(Op::Pop);
                                self.emit(Op::Pop);
                                self.patch_here(end);
                            }
                        }
                    }
                    MemberProp::Private(_) => return unsupported("private fields on super", line),
                }
                return Ok(());
            }
            match prop {
                MemberProp::Ident(n) => {
                    let c = self.str_const(n);
                    self.expr(object)?;
                    match op {
                        AssignOp::Assign => {
                            self.expr(value)?;
                            self.emit(Op::SetProp(c));
                        }
                        AssignOp::Binary(b) => {
                            self.emit(Op::Dup);
                            self.emit(Op::GetProp(c));
                            self.expr(value)?;
                            self.emit(binary_op(b));
                            self.emit(Op::SetProp(c));
                        }
                        AssignOp::Logical(l) => {
                            self.emit(Op::Dup);
                            self.emit(Op::GetProp(c));
                            let short = self.emit(logical_jump(l));
                            self.expr(value)?;
                            self.emit(Op::SetProp(c));
                            let end = self.emit(Op::Jump(0));
                            self.patch_here(short);
                            self.emit(Op::Swap);
                            self.emit(Op::Pop);
                            self.patch_here(end);
                        }
                    }
                }
                MemberProp::Computed(k) => {
                    self.expr(object)?;
                    self.expr(k)?;
                    match op {
                        AssignOp::Assign => {
                            self.expr(value)?;
                            self.emit(Op::SetElem);
                        }
                        AssignOp::Binary(b) => {
                            self.emit_key_once(k);
                            self.emit(Op::Dup2);
                            self.emit(Op::GetElem);
                            self.expr(value)?;
                            self.emit(binary_op(b));
                            self.emit(Op::SetElem);
                        }
                        AssignOp::Logical(l) => {
                            self.emit_key_once(k);
                            self.emit(Op::Dup2);
                            self.emit(Op::GetElem);
                            let short = self.emit(logical_jump(l));
                            self.expr(value)?;
                            self.emit(Op::SetElem);
                            let end = self.emit(Op::Jump(0));
                            self.patch_here(short);
                            // [obj key v] -> [v]
                            self.emit(Op::Rot3);
                            self.emit(Op::Pop);
                            self.emit(Op::Pop);
                            self.patch_here(end);
                        }
                    }
                }
                MemberProp::Private(p) => {
                    let c = self.str_const(p);
                    self.expr(object)?;
                    self.emit_load_private_brand(p)?;
                    match op {
                        AssignOp::Assign => {
                            self.expr(value)?;
                            self.emit(Op::SetPrivate(c));
                        }
                        AssignOp::Binary(b) => {
                            self.emit(Op::Dup2);
                            self.emit(Op::GetPrivate(c));
                            self.expr(value)?;
                            self.emit(binary_op(b));
                            self.emit(Op::SetPrivate(c));
                        }
                        AssignOp::Logical(l) => {
                            self.emit(Op::Dup2);
                            self.emit(Op::GetPrivate(c));
                            let short = self.emit(logical_jump(l));
                            self.expr(value)?;
                            self.emit(Op::SetPrivate(c));
                            let end = self.emit(Op::Jump(0));
                            self.patch_here(short);
                            self.emit(Op::Rot3);
                            self.emit(Op::Pop);
                            self.emit(Op::Pop);
                            self.patch_here(end);
                        }
                    }
                }
            }
            return Ok(());
        }
        if op != AssignOp::Assign {
            return unsupported("this compound assignment target", line);
        }
        // Destructuring assignment: the expression's value is the right-hand side.
        self.expr(value)?;
        self.emit(Op::Dup);
        self.destructure(target, false)?;
        Ok(())
    }
}

impl FnState {
    /// True while compiling directly in the script's top-level scope.
    fn is_script_top(&self) -> bool {
        self.is_script && self.scopes.len() == 1
    }
}

fn binary_op(op: BinaryOp) -> Op {
    use BinaryOp::*;
    match op {
        Add => Op::Add,
        Sub => Op::Sub,
        Mul => Op::Mul,
        Div => Op::Div,
        Mod => Op::Mod,
        Exp => Op::Exp,
        Shl => Op::Shl,
        Shr => Op::Shr,
        UShr => Op::UShr,
        BitAnd => Op::BitAnd,
        BitOr => Op::BitOr,
        BitXor => Op::BitXor,
        Eq => Op::Eq,
        NotEq => Op::NotEq,
        StrictEq => Op::StrictEq,
        StrictNotEq => Op::StrictNotEq,
        Lt => Op::Lt,
        LtEq => Op::LtEq,
        Gt => Op::Gt,
        GtEq => Op::GtEq,
        In => Op::In,
        InstanceOf => Op::InstanceOf,
    }
}

fn logical_jump(op: LogicalOp) -> Op {
    match op {
        LogicalOp::And => Op::JumpIfFalseKeep(0),
        LogicalOp::Or => Op::JumpIfTrueKeep(0),
        LogicalOp::Nullish => Op::JumpIfNotNullishKeep(0),
    }
}

fn strip_paren(e: &Expr) -> &Expr {
    match e {
        Expr::Paren(i, _) => strip_paren(i),
        other => other,
    }
}

fn static_key(k: &PropKey) -> Option<String> {
    match k {
        PropKey::Ident(s) => Some(s.to_string()),
        PropKey::Str(s) => Some(s.clone()),
        PropKey::Number(n) => Some(number_to_string(*n)),
        PropKey::BigInt(b) => Some(b.clone()),
        PropKey::Computed(_) | PropKey::Private(_) => None,
    }
}

fn stmt_line(s: &Stmt) -> Option<(u32, u32)> {
    let span = match s {
        Stmt::Expr(_, sp) | Stmt::Block(_, sp) | Stmt::Return(_, sp) | Stmt::Throw(_, sp) | Stmt::Break(_, sp) | Stmt::Continue(_, sp) => *sp,
        Stmt::Var(d) => d.span,
        Stmt::If { span, .. } | Stmt::While { span, .. } | Stmt::DoWhile { span, .. } | Stmt::For { span, .. } | Stmt::ForIn { span, .. } | Stmt::ForOf { span, .. } | Stmt::Try { span, .. } | Stmt::Switch { span, .. } | Stmt::Labeled { span, .. } => *span,
        Stmt::Function(f) => f.span,
        _ => return None,
    };
    (span.line > 0).then_some((span.line, span.col))
}

// ---------------------------------------------------------------------------
// Declaration collection

fn collect_names(p: &Pattern, out: &mut Vec<String>) {
    match p {
        Pattern::Ident(n, _) => out.push(n.to_string()),
        Pattern::Object { props, rest, .. } => {
            for prop in props {
                collect_names(&prop.value, out);
            }
            if let Some(r) = rest {
                collect_names(r, out);
            }
        }
        Pattern::Array { elems, rest, .. } => {
            for el in elems.iter().flatten() {
                collect_names(&el.target, out);
            }
            if let Some(r) = rest {
                collect_names(r, out);
            }
        }
        Pattern::Expr(_) => {}
    }
}

/// Names declared with `var` anywhere in `stmts` (not inside nested functions), plus,
/// in sloppy code, functions declared in blocks (Annex B).
fn var_declared_names(stmts: &[Stmt], annex_b: bool, out: &mut Vec<String>) {
    let mut skip = Vec::new();
    var_declared_names_ex(stmts, annex_b, &[], out, &mut skip);
}

/// Like [`var_declared_names`], and also records (by address) the block functions that
/// Annex B B.3.3 does *not* hoist, because a `var` of that name would clash with an
/// enclosing lexical declaration (`blocked` adds names that clash from outside `stmts`,
/// as for eval code).
fn var_declared_names_ex(stmts: &[Stmt], annex_b: bool, blocked: &[String], out: &mut Vec<String>, skip: &mut Vec<usize>) {
    let mut w = VarWalk { annex_b, lex: vec![blocked.to_vec()], out, skip };
    for s in stmts {
        w.stmt(s, true);
    }
}

struct VarWalk<'a> {
    annex_b: bool,
    /// Lexical names of each enclosing block (innermost last).
    lex: Vec<Vec<String>>,
    out: &'a mut Vec<String>,
    skip: &'a mut Vec<usize>,
}

impl VarWalk<'_> {
    fn scoped(&mut self, names: Vec<String>, f: impl FnOnce(&mut Self)) {
        self.lex.push(names);
        f(self);
        self.lex.pop();
    }

    fn block_names(stmts: &[Stmt]) -> Vec<String> {
        lexical_decls(stmts, true).into_iter().map(|(n, _)| n).collect()
    }

    fn block(&mut self, stmts: &[Stmt]) {
        let names = Self::block_names(stmts);
        self.scoped(names, |w| stmts.iter().for_each(|s| w.stmt(s, false)));
    }

    fn stmt(&mut self, s: &Stmt, top: bool) {
        match s {
            Stmt::Var(d) if d.kind == VarKind::Var => {
                for decl in &d.decls {
                    collect_names(&decl.target, self.out);
                }
            }
            Stmt::Export(e) => {
                if let ExportDecl::Decl(inner, _) = &**e {
                    self.stmt(inner, top);
                }
            }
            Stmt::Function(f) if !top && self.annex_b => {
                if let Some(n) = &f.name {
                    // The function's own block is the last frame (or, for a bare
                    // `if (x) function f(){}`, no frame of its own).
                    let outer = self.lex.len().saturating_sub(1);
                    let clash = self.lex[..outer].iter().any(|frame| frame.iter().any(|x| x == n));
                    if clash || f.is_async || f.is_generator {
                        self.skip.push(&**f as *const Function as usize);
                    } else {
                        self.out.push(n.to_string());
                    }
                }
            }
            Stmt::Block(b, _) => self.block(b),
            Stmt::If { cons, alt, .. } => {
                // A function directly in an `if` arm acts as if wrapped in its own block.
                self.arm(cons);
                if let Some(a) = alt {
                    self.arm(a);
                }
            }
            Stmt::Labeled { body, .. } => self.stmt(body, top),
            Stmt::While { body, .. } | Stmt::DoWhile { body, .. } | Stmt::With { body, .. } => self.stmt(body, false),
            Stmt::For { init, body, .. } => {
                let mut names = Vec::new();
                match init {
                    Some(ForInit::Var(d)) if d.kind == VarKind::Var => {
                        for decl in &d.decls {
                            collect_names(&decl.target, self.out);
                        }
                    }
                    Some(ForInit::Var(d)) => {
                        for decl in &d.decls {
                            collect_names(&decl.target, &mut names);
                        }
                    }
                    _ => {}
                }
                self.scoped(names, |w| w.stmt(body, false));
            }
            Stmt::ForIn { left, body, .. } | Stmt::ForOf { left, body, .. } => {
                let mut names = Vec::new();
                match left {
                    ForHead::Var(VarKind::Var, p) => collect_names(p, self.out),
                    ForHead::Var(_, p) => collect_names(p, &mut names),
                    ForHead::Pattern(_) => {}
                }
                self.scoped(names, |w| w.stmt(body, false));
            }
            Stmt::Try { block, handler, finalizer, .. } => {
                self.block(block);
                if let Some(h) = handler {
                    // B.3.5: a plain identifier catch parameter may be redeclared by
                    // `var`; a destructuring one may not.
                    let mut names = Vec::new();
                    if let Some(p) = &h.param
                        && !matches!(p, Pattern::Ident(..))
                    {
                        collect_names(p, &mut names);
                    }
                    self.scoped(names, |w| w.block(&h.body));
                }
                if let Some(f) = finalizer {
                    self.block(f);
                }
            }
            Stmt::Switch { cases, .. } => {
                let mut names = Vec::new();
                for c in cases {
                    names.extend(Self::block_names(&c.body));
                }
                self.scoped(names, |w| {
                    for c in cases {
                        c.body.iter().for_each(|s| w.stmt(s, false));
                    }
                });
            }
            _ => {}
        }
    }

    fn arm(&mut self, s: &Stmt) {
        if let Stmt::Function(_) = s {
            self.scoped(Vec::new(), |w| w.stmt(s, false));
        } else {
            self.stmt(s, false);
        }
    }
}

/// Function declarations directly in a statement list (hoisted to its scope).
fn function_decls(stmts: &[Stmt]) -> Vec<&Function> {
    stmts
        .iter()
        .filter_map(|s| match s {
            Stmt::Function(f) => Some(&**f),
            Stmt::Export(e) => match &**e {
                ExportDecl::Decl(Stmt::Function(f), _) => Some(&**f),
                ExportDecl::Default(Stmt::Function(f), _) if f.name.is_some() => Some(&**f),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

/// `let`/`const`/`class` (and, for blocks, function) declarations of a statement list.
fn lexical_decls(stmts: &[Stmt], include_functions: bool) -> Vec<(String, BindKind)> {
    let mut out = Vec::new();
    for s in stmts {
        let target = match s {
            Stmt::Export(e) => match &**e {
                ExportDecl::Decl(inner, _) => inner,
                ExportDecl::Default(inner @ Stmt::Class(c), _) if c.name.is_some() => inner,
                _ => continue,
            },
            other => other,
        };
        match target {
            Stmt::Var(d) if d.kind != VarKind::Var => {
                let k = if d.kind == VarKind::Let { BindKind::Let } else { BindKind::Const };
                let mut names = Vec::new();
                for decl in &d.decls {
                    collect_names(&decl.target, &mut names);
                }
                out.extend(names.into_iter().map(|n| (n, k)));
            }
            Stmt::Class(c) => {
                if let Some(n) = &c.name {
                    out.push((n.to_string(), BindKind::Class));
                }
            }
            Stmt::Function(f) if include_functions => {
                if let Some(n) = &f.name {
                    out.push((n.to_string(), BindKind::Function));
                }
            }
            _ => {}
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Reference collection: which names do nested functions mention?

/// Each function's finished [`Refs`] walk, keyed by the address of its AST node. A walk
/// that meets a nested function reuses (or makes and keeps) that function's own walk
/// instead of walking it again, and compiling the function later takes the same result,
/// so every function body is walked once however deep it is nested. Without this, a
/// bundle that wraps everything in one function walked each body once per enclosing
/// function.
type RefsCache = Rc<std::cell::RefCell<HashMap<usize, Refs, crate::heap::FxBuildHasher>>>;

#[derive(Default)]
struct Refs {
    /// Shared walks of nested functions; `None` walks them inline.
    cache: Option<RefsCache>,
    depth: u32,
    nested: FxSet,
    /// Names mentioned in this function's own code (not in nested functions); kept only
    /// until the enclosing function's walk folds them into its `nested`.
    own: FxSet,
    has_eval: bool,
    has_with: bool,
    /// Every mention of `arguments`, and those that are the last argument of a top-level
    /// `f.apply(x, arguments)` call; equal counts let the call skip the arguments object.
    arguments_mentions: u32,
    arguments_in_apply: u32,
    /// `arguments` is declared or assigned somewhere (so it may not be the arguments object).
    arguments_bound: bool,
    /// `arguments` is used other than as `arguments.length` or an `arguments[k]` read,
    /// so code outside this function's own reads could change or observe its elements.
    arguments_escape: bool,
    /// Names that are assigned (or redeclared with a value) somewhere, nested code included.
    assigned: FxSet,
    guard: crate::stack::StackGuard,
    /// Set when the walk stopped early because nesting used up the stack budget.
    overflow: bool,
}

impl Refs {
    /// `true` (and remembers it) once nesting has used up the stack budget.
    #[inline]
    fn too_deep(&mut self) -> bool {
        if !self.overflow && self.guard.exceeded() {
            self.overflow = true;
        }
        self.overflow
    }

    fn check(&self, line: u32) -> CResult<()> {
        if self.overflow {
            return Err(CompileError { message: crate::stack::STACK_EXCEEDED.into(), line });
        }
        Ok(())
    }

    fn name(&mut self, n: &Name) {
        if n == "arguments" {
            self.arguments_mentions += 1;
        }
        let set = if self.depth > 0 { &mut self.nested } else { &mut self.own };
        if !set.contains(n) {
            set.insert(n.clone());
        }
    }

    /// An unparsed body (`FunctionBody::Skipped`): each identifier it mentions counts as
    /// mentioned and assigned here, and any `arguments` as escaping, which covers
    /// whatever the body really does with them.
    fn unparsed(&mut self, names: &[Name]) {
        for n in names {
            self.name(n);
            if !self.assigned.contains(n) {
                self.assigned.insert(n.clone());
            }
            if n == "arguments" {
                self.arguments_escape = true;
            }
        }
    }

    /// `f`'s parameters and body, walked as the function's own code (depth 0).
    fn own(&mut self, f: &Function) {
        for p in &f.params {
            self.pattern(&p.pattern);
            if let Some(d) = &p.default {
                self.expr(d);
            }
        }
        match &f.body {
            FunctionBody::Block(b) => self.stmts(b),
            FunctionBody::Expr(e) => self.expr(e),
            FunctionBody::Skipped(names) => self.unparsed(names),
        }
    }

    /// Folds in a nested function's own walk: everything it mentions is nested here, and
    /// its `f.apply(x, arguments)` calls are not this function's.
    fn absorb(&mut self, c: &Refs) {
        for n in c.own.iter().chain(&c.nested) {
            if !self.nested.contains(n) {
                self.nested.insert(n.clone());
            }
        }
        for n in &c.assigned {
            if !self.assigned.contains(n) {
                self.assigned.insert(n.clone());
            }
        }
        self.has_eval |= c.has_eval;
        self.has_with |= c.has_with;
        self.arguments_mentions += c.arguments_mentions;
        self.arguments_bound |= c.arguments_bound;
        self.arguments_escape |= c.arguments_escape;
        self.overflow |= c.overflow;
    }

    /// Walks `f` into the cache unless it is there already.
    fn ensure(cache: &RefsCache, f: &Function, guard: crate::stack::StackGuard) {
        let key = f as *const Function as usize;
        if cache.borrow().contains_key(&key) {
            return;
        }
        let mut r = Refs { cache: Some(cache.clone()), guard, ..Refs::default() };
        r.own(f);
        r.cache = None;
        cache.borrow_mut().insert(key, r);
    }

    /// The finished walk of `f`, taken out of the cache (the function is being compiled,
    /// so nothing needs it again).
    fn take(cache: &RefsCache, f: &Function) -> Refs {
        let key = f as *const Function as usize;
        if let Some(r) = cache.borrow_mut().remove(&key) {
            return r;
        }
        let mut r = Refs { cache: Some(cache.clone()), ..Refs::default() };
        r.own(f);
        r.cache = None;
        r
    }

    fn func(&mut self, f: &Function) {
        if let Some(cache) = self.cache.clone() {
            if let Some(n) = &f.name {
                self.arguments_bound |= n == "arguments";
                self.depth += 1;
                self.name(n);
                self.depth -= 1;
            }
            if self.too_deep() {
                return;
            }
            Refs::ensure(&cache, f, self.guard);
            let mut map = cache.borrow_mut();
            if let Some(c) = map.get_mut(&(f as *const Function as usize)) {
                self.absorb(c);
                // A function has one enclosing function, so its own names are not needed again.
                c.own = FxSet::default();
            }
            return;
        }
        self.depth += 1;
        if let Some(n) = &f.name {
            self.arguments_bound |= n == "arguments";
            self.name(n);
        }
        for p in &f.params {
            self.pattern(&p.pattern);
            if let Some(d) = &p.default {
                self.expr(d);
            }
        }
        match &f.body {
            FunctionBody::Block(b) => self.stmts(b),
            FunctionBody::Expr(e) => self.expr(e),
            FunctionBody::Skipped(names) => self.unparsed(names),
        }
        self.depth -= 1;
    }

    fn stmts(&mut self, list: &[Stmt]) {
        for s in list {
            self.stmt(s);
        }
    }

    fn stmt(&mut self, s: &Stmt) {
        if self.too_deep() {
            return;
        }
        match s {
            Stmt::Expr(e, _) | Stmt::Throw(e, _) => self.expr(e),
            Stmt::Block(b, _) => self.stmts(b),
            Stmt::Var(d) => self.var_decl(d),
            Stmt::Function(f) => {
                if let Some(n) = &f.name {
                    self.assigned.insert(n.to_string().into());
                }
                self.func(f)
            }
            Stmt::Class(c) => self.class(c),
            Stmt::Return(e, _) => {
                if let Some(e) = e {
                    self.expr(e)
                }
            }
            Stmt::If { test, cons, alt, .. } => {
                self.expr(test);
                self.stmt(cons);
                if let Some(a) = alt {
                    self.stmt(a);
                }
            }
            Stmt::Labeled { body, .. } => self.stmt(body),
            Stmt::With { object, body, .. } => {
                self.has_with = true;
                self.expr(object);
                self.stmt(body);
            }
            Stmt::Switch { discriminant, cases, .. } => {
                self.expr(discriminant);
                for c in cases {
                    if let Some(t) = &c.test {
                        self.expr(t);
                    }
                    self.stmts(&c.body);
                }
            }
            Stmt::Try { block, handler, finalizer, .. } => {
                self.stmts(block);
                if let Some(h) = handler {
                    if let Some(p) = &h.param {
                        self.pattern(p);
                    }
                    self.stmts(&h.body);
                }
                if let Some(f) = finalizer {
                    self.stmts(f);
                }
            }
            Stmt::While { test, body, .. } | Stmt::DoWhile { body, test, .. } => {
                self.expr(test);
                self.stmt(body);
            }
            Stmt::For { init, test, update, body, .. } => {
                match init {
                    Some(ForInit::Var(d)) => self.var_decl(d),
                    Some(ForInit::Expr(e)) => self.expr(e),
                    None => {}
                }
                if let Some(t) = test {
                    self.expr(t);
                }
                if let Some(u) = update {
                    self.expr(u);
                }
                self.stmt(body);
            }
            Stmt::ForIn { left, right, body, .. } | Stmt::ForOf { left, right, body, .. } => {
                match left {
                    ForHead::Var(_, p) | ForHead::Pattern(p) => self.target(p),
                }
                self.expr(right);
                self.stmt(body);
            }
            Stmt::Export(e) => match &**e {
                ExportDecl::Decl(s, _) | ExportDecl::Default(s, _) => self.stmt(s),
                _ => {}
            },
            Stmt::Directive(..) | Stmt::Empty(_) | Stmt::Debugger(_) | Stmt::Break(..) | Stmt::Continue(..) | Stmt::Import(_) => {}
        }
    }

    fn var_decl(&mut self, d: &VarDecl) {
        for decl in &d.decls {
            if decl.init.is_some() {
                self.target(&decl.target);
            } else {
                self.pattern(&decl.target);
            }
            if let Some(i) = &decl.init {
                self.expr(i);
            }
        }
    }

    fn class(&mut self, c: &Class) {
        if let Some(n) = &c.name {
            self.arguments_bound |= n == "arguments";
            self.name(n);
        }
        if let Some(s) = &c.super_class {
            self.expr(s);
        }
        self.depth += 1;
        for m in &c.members {
            match m {
                ClassMember::Method { key, func, .. } => {
                    self.key(key);
                    self.func(func);
                }
                ClassMember::Field { key, value, .. } => {
                    self.key(key);
                    if let Some(v) = value {
                        self.expr(v);
                    }
                }
                ClassMember::StaticBlock(b, _) => self.stmts(b),
            }
        }
        self.depth -= 1;
    }

    fn key(&mut self, k: &PropKey) {
        if let PropKey::Computed(e) = k {
            self.expr(e);
        }
    }

    fn pattern(&mut self, p: &Pattern) {
        match p {
            Pattern::Ident(n, _) => {
                self.arguments_bound |= n == "arguments";
                self.name(n)
            }
            Pattern::Expr(e) => self.expr(e),
            Pattern::Object { props, rest, .. } => {
                for prop in props {
                    self.key(&prop.key);
                    self.pattern(&prop.value);
                    if let Some(d) = &prop.default {
                        self.expr(d);
                    }
                }
                if let Some(r) = rest {
                    self.pattern(r);
                }
            }
            Pattern::Array { elems, rest, .. } => {
                for el in elems.iter().flatten() {
                    self.pattern(&el.target);
                    if let Some(d) = &el.default {
                        self.expr(d);
                    }
                }
                if let Some(r) = rest {
                    self.pattern(r);
                }
            }
        }
    }

    /// A pattern that is written to: its names are assigned, and an `arguments` member in
    /// it is a write to the arguments object.
    fn target(&mut self, p: &Pattern) {
        let mut names = Vec::new();
        collect_names(p, &mut names);
        self.assigned.extend(names.into_iter().map(Name::from));
        if pattern_has_arguments_member(p) {
            self.arguments_escape = true;
        }
        self.pattern(p);
    }

    fn elems(&mut self, list: &[ArrayElem]) {
        for a in list {
            match a {
                ArrayElem::Expr(e) | ArrayElem::Spread(e) => self.expr(e),
            }
        }
    }

    fn expr(&mut self, e: &Expr) {
        if self.too_deep() {
            return;
        }
        match e {
            Expr::Ident(n, _) => {
                self.arguments_escape |= n == "arguments";
                self.name(n)
            }
            Expr::Template { exprs, .. } => exprs.iter().for_each(|e| self.expr(e)),
            Expr::TaggedTemplate { tag, exprs, .. } => {
                self.arguments_escape |= is_arguments_member(tag);
                self.expr(tag);
                exprs.iter().for_each(|e| self.expr(e));
            }
            Expr::Array(elems, _) => {
                for el in elems.iter().flatten() {
                    match el {
                        ArrayElem::Expr(e) | ArrayElem::Spread(e) => self.expr(e),
                    }
                }
            }
            Expr::Object(props, _) => {
                for p in props {
                    match p {
                        ObjectProp::KeyValue(k, v) => {
                            self.key(k);
                            self.expr(v);
                        }
                        ObjectProp::Shorthand(n, init, _) => {
                            self.name(n);
                            if let Some(i) = init {
                                self.expr(i);
                            }
                        }
                        ObjectProp::Method { key, func, .. } => {
                            self.key(key);
                            self.func(func);
                        }
                        ObjectProp::Spread(e) => self.expr(e),
                    }
                }
            }
            Expr::Function(f) | Expr::Arrow(f) => self.func(f),
            Expr::Class(c) => self.class(c),
            Expr::Update { arg, .. } => {
                if let Expr::Ident(n, _) = strip_paren(arg) {
                    self.assigned.insert(n.to_string().into());
                }
                self.arguments_escape |= is_arguments_member(arg);
                self.expr(arg)
            }
            Expr::Unary { arg, .. } => {
                self.arguments_escape |= is_arguments_member(arg);
                self.expr(arg)
            }
            Expr::Await(arg, _) | Expr::Paren(arg, _) | Expr::OptionalChain(arg, _) => self.expr(arg),
            Expr::Binary { .. } | Expr::Logical { .. } => {
                let mut rights = Vec::new();
                let mut cur = e;
                while let Expr::Binary { left, right, .. } | Expr::Logical { left, right, .. } = cur {
                    rights.push(&**right);
                    cur = left;
                }
                self.expr(cur);
                for r in rights.into_iter().rev() {
                    self.expr(r);
                }
            }
            Expr::PrivateIn { right, .. } => self.expr(right),
            Expr::Assign { target, value, .. } => {
                self.target(target);
                self.expr(value);
            }
            Expr::Conditional { test, cons, alt, .. } => {
                self.expr(test);
                self.expr(cons);
                self.expr(alt);
            }
            Expr::Member { object, prop, .. } => {
                if is_arguments_member(e) {
                    self.name(&Name::from("arguments"));
                } else {
                    self.expr(object);
                }
                if let MemberProp::Computed(k) = prop {
                    self.expr(k);
                }
            }
            Expr::Call { callee, optional, args, .. } => {
                // `arguments[k]()` passes the arguments object as `this`.
                self.arguments_escape |= is_arguments_member(callee);
                if !*optional && matches!(strip_paren(callee), Expr::Ident(n, _) if n == "eval") {
                    self.has_eval = true;
                }
                if self.depth == 0 && is_apply_arguments_call(callee, args, *optional) {
                    self.arguments_in_apply += 1;
                }
                self.expr(callee);
                self.elems(args);
            }
            Expr::New { callee, args, .. } => {
                self.expr(callee);
                self.elems(args);
            }
            Expr::Sequence(list, _) => list.iter().for_each(|e| self.expr(e)),
            Expr::Yield { arg, .. } => {
                if let Some(a) = arg {
                    self.expr(a);
                }
            }
            Expr::ImportCall { source, options, .. } => {
                self.expr(source);
                if let Some(o) = options {
                    self.expr(o);
                }
            }
            Expr::This(_) | Expr::Super(_) | Expr::Null(_) | Expr::Bool(..) | Expr::Number(..) | Expr::BigInt(..) | Expr::Str(..) | Expr::RegExp { .. } | Expr::NewTarget(_) | Expr::ImportMeta(_) => {}
        }
    }
}

fn pattern_has_arguments_member(p: &Pattern) -> bool {
    match p {
        Pattern::Ident(..) => false,
        Pattern::Expr(e) => is_arguments_member(e),
        Pattern::Object { props, rest, .. } => {
            props.iter().any(|x| pattern_has_arguments_member(&x.value)) || rest.as_deref().is_some_and(pattern_has_arguments_member)
        }
        Pattern::Array { elems, rest, .. } => {
            elems.iter().flatten().any(|x| pattern_has_arguments_member(&x.target))
                || rest.as_deref().is_some_and(pattern_has_arguments_member)
        }
    }
}

/// `arguments.length` or `arguments[k]`.
fn is_arguments_member(e: &Expr) -> bool {
    matches!(strip_paren(e), Expr::Member { object, prop: MemberProp::Ident(_) | MemberProp::Computed(_), .. }
        if matches!(strip_paren(object), Expr::Ident(n, _) if n == "arguments"))
}

/// `callee(x, arguments)` where `callee` is a plain `<expr>.apply` member: a call whose
/// arguments object can be skipped when `apply` turns out to be the intrinsic one.
fn is_apply_arguments_call(callee: &Expr, args: &[ArrayElem], optional: bool) -> bool {
    !optional
        && matches!(callee, Expr::Member { prop: MemberProp::Ident(p), optional: false, object, .. }
            if p == "apply" && !matches!(strip_paren(object), Expr::Super(_)))
        && matches!(args, [ArrayElem::Expr(_), ArrayElem::Expr(Expr::Ident(a, _))] if a == "arguments")
}

/// Returns `true` if `e` references `name` (or contains nested scopes/assignments where evaluation order matters).
fn expr_mentions_ident(e: &Expr, name: &str) -> bool {
    let any_elem = |elems: &[ArrayElem]| {
        elems.iter().any(|el| match el {
            ArrayElem::Expr(x) | ArrayElem::Spread(x) => expr_mentions_ident(x, name),
        })
    };
    match e {
        Expr::Ident(n, _) => n == name,
        Expr::This(_) | Expr::Super(_) | Expr::Null(_) | Expr::Bool(..) | Expr::Number(..) | Expr::BigInt(..) | Expr::Str(..) | Expr::RegExp { .. } | Expr::NewTarget(_) | Expr::ImportMeta(_) => false,
        Expr::Unary { arg, .. } | Expr::Update { arg, .. } | Expr::Await(arg, _) | Expr::Paren(arg, _) | Expr::OptionalChain(arg, _) => expr_mentions_ident(arg, name),
        Expr::Binary { .. } | Expr::Logical { .. } => {
            let mut cur = e;
            while let Expr::Binary { left, right, .. } | Expr::Logical { left, right, .. } = cur {
                if expr_mentions_ident(right, name) {
                    return true;
                }
                cur = left;
            }
            expr_mentions_ident(cur, name)
        }
        Expr::PrivateIn { right, .. } => expr_mentions_ident(right, name),
        Expr::Conditional { test, cons, alt, .. } => expr_mentions_ident(test, name) || expr_mentions_ident(cons, name) || expr_mentions_ident(alt, name),
        Expr::Member { object, prop, .. } => expr_mentions_ident(object, name) || matches!(prop, MemberProp::Computed(k) if expr_mentions_ident(k, name)),
        Expr::Call { callee, args, .. } | Expr::New { callee, args, .. } => expr_mentions_ident(callee, name) || any_elem(args),
        Expr::Template { exprs, .. } => exprs.iter().any(|x| expr_mentions_ident(x, name)),
        Expr::TaggedTemplate { tag, exprs, .. } => expr_mentions_ident(tag, name) || exprs.iter().any(|x| expr_mentions_ident(x, name)),
        Expr::Array(elems, _) => elems.iter().flatten().any(|el| match el {
            ArrayElem::Expr(x) | ArrayElem::Spread(x) => expr_mentions_ident(x, name),
        }),
        Expr::Sequence(list, _) => list.iter().any(|x| expr_mentions_ident(x, name)),
        Expr::Yield { arg, .. } => arg.as_ref().is_some_and(|a| expr_mentions_ident(a, name)),
        Expr::ImportCall { source, options, .. } => expr_mentions_ident(source, name) || options.as_ref().is_some_and(|o| expr_mentions_ident(o, name)),
        Expr::Object(_, _) | Expr::Function(_) | Expr::Arrow(_) | Expr::Class(_) | Expr::Assign { .. } => true,
    }
}

/// Whether a binding pattern's defaults or computed keys may read `name`
/// (conservative like [`expr_mentions_ident`]).
fn pattern_mentions_ident(p: &Pattern, name: &str) -> bool {
    let key = |k: &PropKey| matches!(k, PropKey::Computed(e) if expr_mentions_ident(e, name));
    let default = |d: &Option<Box<Expr>>| d.as_ref().is_some_and(|d| expr_mentions_ident(d, name));
    match p {
        Pattern::Ident(..) => false,
        Pattern::Expr(e) => expr_mentions_ident(e, name),
        Pattern::Object { props, rest, .. } => {
            props.iter().any(|pr| key(&pr.key) || default(&pr.default) || pattern_mentions_ident(&pr.value, name))
                || rest.as_ref().is_some_and(|r| pattern_mentions_ident(r, name))
        }
        Pattern::Array { elems, rest, .. } => {
            elems.iter().flatten().any(|el| default(&el.default) || pattern_mentions_ident(&el.target, name))
                || rest.as_ref().is_some_and(|r| pattern_mentions_ident(r, name))
        }
    }
}

/// Short source text for a callee (`a.b.c`, `foo`), used in error messages.
fn callee_text(e: &Expr, depth: u32) -> Option<String> {
    if depth > 6 {
        return None;
    }
    match strip_paren(e) {
        Expr::Ident(n, _) => Some(n.to_string()),
        Expr::This(_) => Some("this".into()),
        Expr::Member { object, prop: MemberProp::Ident(p), .. } => {
            let base = callee_text(object, depth + 1).unwrap_or_else(|| "(intermediate value)".into());
            Some(format!("{}.{}", base, p.as_str()))
        }
        Expr::Member { object, prop: MemberProp::Computed(_), .. } => {
            let base = callee_text(object, depth + 1).unwrap_or_else(|| "(intermediate value)".into());
            Some(format!("{base}[...]"))
        }
        _ => None,
    }
}

/// IsAnonymousFunctionDefinition (§8.4.3).
fn is_anonymous_fn_def(e: &Expr) -> bool {
    match strip_paren(e) {
        Expr::Function(f) => f.name.is_none(),
        Expr::Arrow(_) => true,
        Expr::Class(c) => c.name.is_none(),
        _ => false,
    }
}

/// The SetFunctionName prefix operand for a method of this kind.
fn accessor_prefix(kind: &MethodKind) -> u8 {
    match kind {
        MethodKind::Get => 1,
        MethodKind::Set => 2,
        _ => 0,
    }
}

/// A method's own `name`: `get x` and `set x` for accessors.
fn prefixed_fn_name(kind: &MethodKind, name: &str) -> String {
    match kind {
        MethodKind::Get => format!("get {name}"),
        MethodKind::Set => format!("set {name}"),
        _ => name.to_string(),
    }
}

/// A statement the parser made for a `using` declaration (its hidden names start with
/// `%`): it leaves the tracked completion value alone.
fn is_lowered_stmt(s: &Stmt) -> bool {
    match s {
        Stmt::If { test, cons, alt: None, .. } => {
            matches!(**cons, Stmt::Empty(_)) && matches!(strip_paren(test), Expr::Call { callee, .. } if matches!(&**callee, Expr::Ident(n, _) if n.starts_with('%')))
        }
        Stmt::Try { handler: Some(h), .. } => matches!(&h.param, Some(Pattern::Ident(n, _)) if n.starts_with('%')),
        _ => false,
    }
}

/// True when every normal path through `s` ends by storing a completion value (an
/// expression statement on each branch), so resetting it to `undefined` first is dead.
fn always_sets_completion(s: &Stmt) -> bool {
    match s {
        Stmt::Expr(..) => true,
        Stmt::If { cons, alt: Some(alt), .. } => always_sets_completion(cons) && always_sets_completion(alt),
        Stmt::Block(list, _) => {
            for st in list {
                if always_sets_completion(st) {
                    return true;
                }
                let skippable = match st {
                    Stmt::Empty(_) | Stmt::Function(_) | Stmt::Class(_) => true,
                    Stmt::Var(d) => !matches!(d.kind, VarKind::Using | VarKind::AwaitUsing),
                    _ => false,
                };
                if !skippable {
                    return false;
                }
            }
            false
        }
        _ => false,
    }
}

/// IsSimpleParameterList: plain identifiers only, with no default and no rest.
fn simple_params(params: &[crate::ast::Param]) -> bool {
    params.iter().all(|p| !p.rest && p.default.is_none() && matches!(p.pattern, crate::ast::Pattern::Ident(..)))
}

#[cfg(test)]
mod lazy_tests {
    use std::rc::Rc;

    fn compile(src: &str) -> Rc<super::FunctionCode> {
        let p = crate::parser::parse_script(src).expect("parses");
        super::compile_script_with_source(&p, None, Rc::from(src)).expect("compiles")
    }

    /// Plain functions wait for their first call; ones that run where they stand, arrows,
    /// generators and code without its source kept are compiled at once.
    #[test]
    fn which_functions_wait() {
        let top = compile("function a() { return 1; } var b = function () {}; (function c() {})(); !function d() {}(); var e = () => 1; function* g() {}");
        let mut lazy: Vec<(String, bool)> = top.functions.iter().map(|f| (f.name.to_string(), f.lazy.is_some())).collect();
        lazy.sort();
        let want = [("a", true), ("b", true), ("c", false), ("d", false), ("e", false), ("g", false)];
        let want: Vec<(String, bool)> = want.iter().map(|(n, l)| (n.to_string(), *l)).collect();
        assert_eq!(lazy, want);
        let p = crate::parser::parse_script("function a() {}").expect("parses");
        let no_src = super::compile_script(&p).expect("compiles");
        assert!(no_src.functions[0].lazy.is_none());
    }

    /// The first `materialize` compiles the body once; a fresh copy gets code of its own.
    #[test]
    fn materialize_compiles_once() {
        let top = compile("function a(x) { return x + 1; }");
        let f = &top.functions[0];
        assert!(f.code.is_empty() && f.length == 1 && &*f.name == "a");
        let c1 = super::materialize(f).expect("compiles");
        let c2 = super::materialize(f).expect("compiles");
        assert!(Rc::ptr_eq(&c1, &c2));
        assert!(!c1.code.is_empty() && c1.lazy.is_none());
        let copy = top.fresh_copy();
        let c3 = super::materialize(&copy.functions[0]).expect("compiles");
        assert!(!Rc::ptr_eq(&c1, &c3));
        assert_eq!(c1.code.len(), c3.code.len());
    }

    /// Sibling functions defined in one unchanged scope share one snapshot of it.
    #[test]
    fn siblings_share_their_scope_snapshot() {
        let top = compile("(function () { var M = {}; M[0] = function () { return M; }; M[1] = function () { return M; }; })();");
        let iife = &top.functions[0];
        assert!(iife.lazy.is_none());
        let envs: Vec<_> = iife.functions.iter().filter_map(|f| f.lazy.as_ref().map(|l| Rc::clone(&l.env))).collect();
        assert_eq!(envs.len(), 2);
        assert!(Rc::ptr_eq(&envs[0], &envs[1]));
    }
}
