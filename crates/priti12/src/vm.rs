//! The interpreter: runs bytecode, owns the heap and implements the language's
//! object model, conversions and operators.

use std::cell::Cell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::time::Instant;

use crate::bytecode::{
    FunctionCode, Op, PROP_IC_OWN_READONLY, PROP_IC_OWN_WRITABLE, PROP_IC_PROTO, PROP_IC_TRANSITION, PropIc,
};
use crate::heap::*;
use crate::numconv::*;
use crate::value::*;

/// Built-ins written in JavaScript, run once per realm after the native ones.
const PRELUDE: &str = include_str!("prelude.js");
const MAX_FRAMES: usize = 10_000;

/// A top-level `let`/`const`/`class` binding, shared by every script in the realm.
struct GlobalLex {
    value: Value,
    is_const: bool,
}

enum StepOutcome {
    SwitchFrame,
    Return(Value),
    Yield(Value),
    Await(Value),
}

enum ColdAction {
    Continue,
    SwitchFrame,
    Yield(Value),
    Await(Value),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum GenResume {
    Next,
    Throw,
    Return,
}

#[derive(Clone, Debug)]
pub enum Job {
    PromiseReaction { reaction: PromiseReaction, fulfilled: bool, value: Value },
    Callback { func: Value, this: Value, args: Vec<Value> },
}

#[derive(Clone, Copy)]
enum NumBinOp {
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
}

impl NumBinOp {
    fn apply(self, x: f64, y: f64) -> f64 {
        match self {
            NumBinOp::Sub => x - y,
            NumBinOp::Mul => x * y,
            NumBinOp::Div => x / y,
            NumBinOp::Mod => js_rem(x, y),
            NumBinOp::Exp => js_pow(x, y),
            NumBinOp::Shl => to_int32(x).wrapping_shl(to_uint32(y) & 31) as f64,
            NumBinOp::Shr => (to_int32(x) >> (to_uint32(y) & 31)) as f64,
            NumBinOp::UShr => (to_uint32(x) >> (to_uint32(y) & 31)) as f64,
            NumBinOp::BitAnd => (to_int32(x) & to_int32(y)) as f64,
            NumBinOp::BitOr => (to_int32(x) | to_int32(y)) as f64,
            NumBinOp::BitXor => (to_int32(x) ^ to_int32(y)) as f64,
        }
    }
}

#[derive(Clone, Copy)]
enum UnaryNumOp {
    Neg,
    Plus,
    ToNumeric,
    BitNot,
    Inc,
    Dec,
}

#[derive(Clone, Copy)]
enum CmpOp {
    Lt,
    Gt,
    LtEq,
    GtEq,
}

// Inline-cache tags for global-name instructions (see `FunctionCode::global_ic`).
const IC_LEX: u64 = 1 << 62;
const IC_PROP: u64 = 2 << 62;
const IC_TAG: u64 = 3 << 62;

struct Handler {
    target: usize,
    stack_len: usize,
    ctx: Option<CtxRef>,
}

struct Frame {
    code: Rc<FunctionCode>,
    ip: usize,
    base: usize,
    this: Value,
    ctx: Option<CtxRef>,
    args: Vec<Value>,
    callee: Option<ObjRef>,
    home: Option<ObjRef>,
    new_target: Option<ObjRef>,
    handlers: Vec<Handler>,
    construct: Option<ObjRef>,
    /// Set when this frame is executing a generator or async function body.
    generator: Option<ObjRef>,
    /// Returning from this frame ends the current `run` (a call from Rust).
    stop: bool,
}

/// Prototypes and constructors every realm needs.
#[derive(Clone, Copy)]
pub struct Realm {
    pub object_proto: ObjRef,
    pub function_proto: ObjRef,
    pub array_proto: ObjRef,
    pub string_proto: ObjRef,
    pub number_proto: ObjRef,
    pub bigint_proto: ObjRef,
    pub boolean_proto: ObjRef,
    pub symbol_proto: ObjRef,
    pub error_proto: ObjRef,
    pub type_error_proto: ObjRef,
    pub range_error_proto: ObjRef,
    pub reference_error_proto: ObjRef,
    pub syntax_error_proto: ObjRef,
    pub uri_error_proto: ObjRef,
    pub regexp_proto: ObjRef,
    pub promise_proto: ObjRef,
    pub map_proto: ObjRef,
    pub set_proto: ObjRef,
    pub weak_map_proto: ObjRef,
    pub weak_set_proto: ObjRef,
    pub date_proto: ObjRef,
    pub array_buffer_proto: ObjRef,
    pub data_view_proto: ObjRef,
    pub typed_array_proto: ObjRef,
    pub typed_array_protos: [ObjRef; TypedArrayKind::COUNT],
    pub iterator_proto: ObjRef,
    pub generator_proto: ObjRef,
    pub async_generator_proto: ObjRef,
    pub sym_iterator: SymId,
    pub sym_async_iterator: SymId,
    pub sym_to_primitive: SymId,
    pub sym_has_instance: SymId,
    pub sym_to_string_tag: SymId,
    pub sym_species: SymId,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Hint {
    Default,
    Number,
    String,
}

pub struct Vm {
    pub heap: Heap,
    stack: Vec<Value>,
    frames: Vec<Frame>,
    /// Recycled `Frame::args` vectors to avoid per-call heap allocations on hot recursion.
    args_pool: Vec<Vec<Value>>,
    pub global: ObjRef,
    global_lex: Vec<GlobalLex>,
    global_lex_index: HashMap<Rc<str>, u32>,
    /// Bumped whenever a global lexical is declared: it may shadow a cached global property.
    lex_epoch: u64,
    pub realm: Realm,
    /// Lines written with `console.log` and friends.
    pub console: Vec<String>,
    /// Loop iterations plus calls left before the script is terminated (`u64::MAX`: unlimited).
    pub budget: u64,
    /// Maximum live heap objects allowed after GC before terminating with `RangeError`.
    pub max_live_objects: usize,
    /// The last string a regex searched, encoded (see `builtins::rx`).
    pub(crate) regex_input: Option<(Rc<str>, Rc<crate::regexp::Encoded>)>,
    /// The last string split into UTF-16 units for regex results.
    pub(crate) utf16_units: Option<(Rc<str>, Rc<[u16]>)>,
    /// Wall-clock time after which the script is terminated.
    pub deadline: Option<Instant>,
    terminating: bool,
    ticks: u64,
    next_brand: u64,
    /// FIFO microtask queue (Promise reactions, `async`/`await` resumptions, `queueMicrotask`).
    pub jobs: VecDeque<Job>,
    /// Symbol descriptions indexed by `SymId`.
    symbols: Vec<Option<Rc<str>>>,
    /// Global symbol registry (`Symbol.for` / `Symbol.keyFor`).
    sym_registry: HashMap<Rc<str>, SymId>,
    /// Host-pinned objects kept alive across GC (e.g., Nirvana DOM wrappers).
    host_roots: Vec<ObjRef>,
    /// Nesting depth of Rust native `call`/`construct` frames; auto-GC defers while > 0.
    native_depth: u32,
    /// Registered ES module source texts keyed by normalized specifier/URL.
    module_sources: HashMap<Rc<str>, Rc<str>>,
    /// Evaluated ES module namespace objects keyed by normalized specifier/URL.
    module_cache: HashMap<Rc<str>, ObjRef>,
    /// `import.meta` objects keyed by normalized module URL.
    module_meta_cache: HashMap<Rc<str>, ObjRef>,
    /// Extra GC roots owned by the embedder (listener tables, timer queues, DOM wrapper
    /// caches). Called at the start of every collection.
    pub root_provider: Option<RootProvider>,
    /// Embedder hook that resolves and fetches ES modules not registered up front.
    pub module_host: Option<Rc<dyn ModuleHost>>,
    /// URL of the classic script the next `eval` runs. Its functions keep it: it labels
    /// their `error.stack` frames and is the referrer of their `import()` calls.
    pub script_name: Option<Rc<str>>,
    /// The `stack` of the last error that escaped `eval`, if it had one.
    pub last_error_stack: Option<String>,
    /// Call frames captured when an Error was created or thrown, formatted into its
    /// `stack` string only when a script reads it (capturing is cheap, formatting is not).
    error_traces: HashMap<ObjRef, Box<[(Rc<FunctionCode>, u32)]>>,
}

/// Pushes every object the embedder holds into the given list, so the collector keeps it.
pub type RootProvider = Rc<dyn Fn(&mut Vec<ObjRef>)>;

/// Resolves and loads ES module sources for an embedder (a browser fetches them).
pub trait ModuleHost {
    /// Turns `specifier`, imported from `referrer`, into a canonical URL.
    fn resolve(&self, referrer: Option<&str>, specifier: &str) -> Option<String>;
    /// Returns the source text of the module at `url`.
    fn fetch(&self, url: &str) -> Result<String, String>;
}

impl Default for Vm {
    fn default() -> Self {
        Self::new()
    }
}

impl Vm {
    pub fn new() -> Self {
        let mut heap = Heap::default();
        let object_proto = heap.alloc(Object::new(None, ObjectKind::Ordinary));
        let mut proto = |kind| heap.alloc(Object::new(Some(object_proto), kind));
        let function_proto = proto(ObjectKind::Native { f: |_, _, _, _| Ok(Value::Undefined), ctor: false });
        let array_proto = proto(ObjectKind::Array(Vec::new()));
        let string_proto = proto(ObjectKind::StringBox(Rc::from("")));
        let number_proto = proto(ObjectKind::NumberBox(0.0));
        let bigint_proto = proto(ObjectKind::Ordinary);
        let boolean_proto = proto(ObjectKind::BooleanBox(false));
        let symbol_proto = proto(ObjectKind::Ordinary);
        let error_proto = proto(ObjectKind::Ordinary);
        let regexp_proto = proto(ObjectKind::Ordinary);
        let promise_proto = proto(ObjectKind::Ordinary);
        let map_proto = proto(ObjectKind::Ordinary);
        let set_proto = proto(ObjectKind::Ordinary);
        let weak_map_proto = proto(ObjectKind::Ordinary);
        let weak_set_proto = proto(ObjectKind::Ordinary);
        let date_proto = proto(ObjectKind::Ordinary);
        let array_buffer_proto = proto(ObjectKind::Ordinary);
        let data_view_proto = proto(ObjectKind::Ordinary);
        let typed_array_proto = proto(ObjectKind::Ordinary);
        let iterator_proto = proto(ObjectKind::Ordinary);
        let global = proto(ObjectKind::Ordinary);
        let mut sub = |p| heap.alloc(Object::new(Some(p), ObjectKind::Ordinary));
        let typed_array_protos = [
            sub(typed_array_proto),
            sub(typed_array_proto),
            sub(typed_array_proto),
            sub(typed_array_proto),
            sub(typed_array_proto),
            sub(typed_array_proto),
            sub(typed_array_proto),
            sub(typed_array_proto),
            sub(typed_array_proto),
            sub(typed_array_proto),
            sub(typed_array_proto),
        ];
        let generator_proto = sub(iterator_proto);
        let async_generator_proto = sub(object_proto);
        let type_error_proto = sub(error_proto);
        let range_error_proto = sub(error_proto);
        let reference_error_proto = sub(error_proto);
        let syntax_error_proto = sub(error_proto);
        let uri_error_proto = sub(error_proto);
        let mut symbols: Vec<Option<Rc<str>>> = Vec::new();
        let mut wk = |desc: &str| {
            let id = SymId(symbols.len() as u32);
            symbols.push(Some(Rc::from(desc)));
            id
        };
        let sym_iterator = wk("Symbol.iterator");
        let sym_async_iterator = wk("Symbol.asyncIterator");
        let sym_to_primitive = wk("Symbol.toPrimitive");
        let sym_has_instance = wk("Symbol.hasInstance");
        let sym_to_string_tag = wk("Symbol.toStringTag");
        let sym_species = wk("Symbol.species");
        let realm = Realm {
            object_proto,
            function_proto,
            array_proto,
            string_proto,
            number_proto,
            bigint_proto,
            boolean_proto,
            symbol_proto,
            error_proto,
            type_error_proto,
            range_error_proto,
            reference_error_proto,
            syntax_error_proto,
            uri_error_proto,
            regexp_proto,
            promise_proto,
            map_proto,
            set_proto,
            weak_map_proto,
            weak_set_proto,
            date_proto,
            array_buffer_proto,
            data_view_proto,
            typed_array_proto,
            typed_array_protos,
            iterator_proto,
            generator_proto,
            async_generator_proto,
            sym_iterator,
            sym_async_iterator,
            sym_to_primitive,
            sym_has_instance,
            sym_to_string_tag,
            sym_species,
        };
        let mut vm = Vm {
            heap,
            stack: Vec::with_capacity(1024),
            frames: Vec::new(),
            args_pool: Vec::with_capacity(32),
            global,
            global_lex: Vec::new(),
            global_lex_index: HashMap::new(),
            lex_epoch: 0,
            realm,
            console: Vec::new(),
            budget: u64::MAX,
            max_live_objects: 2_000_000,
            regex_input: None,
            utf16_units: None,
            deadline: None,
            terminating: false,
            ticks: 0,
            next_brand: 1,
            jobs: VecDeque::new(),
            symbols,
            sym_registry: HashMap::new(),
            host_roots: Vec::new(),
            native_depth: 0,
            module_sources: HashMap::new(),
            module_cache: HashMap::new(),
            module_meta_cache: HashMap::new(),
            root_provider: None,
            module_host: None,
            script_name: None,
            last_error_stack: None,
            error_traces: HashMap::new(),
        };
        crate::builtins::install(&mut vm);
        if let Err(e) = vm.run_prelude() {
            debug_assert!(false, "priti12 prelude failed: {e}");
            eprintln!("priti12: prelude failed: {e}");
        }
        vm
    }

    /// Parses, compiles and runs a classic script. Returns its completion value, or the
    /// uncaught exception rendered as `Name: message`.
    /// Runs the JavaScript part of the standard library. It is parsed and compiled once
    /// per thread; each realm runs its own copy.
    fn run_prelude(&mut self) -> Result<(), String> {
        thread_local! {
            static COMPILED: Result<Rc<FunctionCode>, String> = crate::parser::parse_script(PRELUDE)
                .map_err(|e| e.to_string())
                .and_then(|p| crate::compiler::compile_script(&p).map_err(|e| e.to_string()));
        }
        let code = COMPILED.with(|c| c.as_ref().map(|c| c.fresh_copy()).map_err(Clone::clone))?;
        let global = Value::Object(self.global);
        self.push_frame(code, None, global, Vec::new(), None, None, None, None, None, true).map_err(|e| self.describe_error(&e))?;
        let r = self.run().map(|_| ()).map_err(|e| self.describe_error(&e));
        self.terminating = false;
        r
    }

    pub fn eval(&mut self, src: &str) -> Result<Value, String> {
        let program = crate::parser::parse_script(src).map_err(|e| e.to_string())?;
        let code = crate::compiler::compile_script_from(&program, self.script_name.as_deref()).map_err(|e| format!("SyntaxError: {e}"))?;
        self.terminating = false;
        let global = Value::Object(self.global);
        self.push_frame(code, None, global, Vec::new(), None, None, None, None, None, true).map_err(|e| self.describe_error(&e))?;
        match self.run() {
            Ok(v) => {
                if let Err(e) = self.run_jobs() {
                    self.terminating = false;
                    self.last_error_stack = self.error_stack(&e);
                    return Err(self.describe_error(&e));
                }
                if self.native_depth == 0 && self.heap.should_gc() {
                    // The result is only on the Rust stack here; keep it alive.
                    if let Value::Object(o) = v {
                        self.host_roots.push(o);
                        self.collect_garbage();
                        self.host_roots.pop();
                    } else {
                        self.collect_garbage();
                    }
                }
                Ok(v)
            }
            Err(e) => {
                self.terminating = false;
                self.last_error_stack = self.error_stack(&e);
                Err(self.describe_error(&e))
            }
        }
    }

    /// Parses, compiles and runs a classic script, returning a JS exception value on error.
    /// Used by JS `eval()` and `new Function(...)`.
    pub fn eval_script(&mut self, src: &str) -> Result<Value, Value> {
        let program = match crate::parser::parse_script(src) {
            Ok(p) => p,
            Err(e) => return Err(self.syntax_error(&e.to_string())),
        };
        let code = match crate::compiler::compile_script(&program) {
            Ok(c) => c,
            Err(e) => return Err(self.syntax_error(&e.to_string())),
        };
        let global = Value::Object(self.global);
        self.push_frame(code, None, global, Vec::new(), None, None, None, None, None, true)?;
        self.run()
    }

    /// Registers an ES module's source code under `specifier` (e.g. `"./math.js"` or `"https://..."`).
    pub fn register_module(&mut self, specifier: &str, src: &str) {
        let key = resolve_module_specifier(None, specifier);
        self.module_sources.insert(key, Rc::from(src));
    }

    /// Parses, compiles, links and evaluates an ES module, returning its namespace object.
    pub fn eval_module(&mut self, specifier: &str, src: &str) -> Result<ObjRef, String> {
        let key = resolve_module_specifier(None, specifier);
        self.module_sources.insert(Rc::clone(&key), Rc::from(src));
        self.terminating = false;
        match self.load_resolved_module(Rc::clone(&key), &key) {
            Ok(ns) => {
                if let Err(e) = self.run_jobs() {
                    self.terminating = false;
                    self.last_error_stack = self.error_stack(&e);
                    return Err(self.describe_error(&e));
                }
                if self.native_depth == 0 && self.heap.should_gc() {
                    self.collect_garbage();
                }
                Ok(ns)
            }
            Err(e) => {
                self.terminating = false;
                Err(self.describe_error(&e))
            }
        }
    }

    /// Loads (or returns cached) ES module namespace object for `specifier` relative to `referrer`.
    pub fn load_module(&mut self, referrer: Option<&str>, specifier: &str) -> Result<ObjRef, Value> {
        let resolved = match self.module_host.as_ref().and_then(|h| h.resolve(referrer, specifier)) {
            Some(url) => Rc::from(url.as_str()),
            None => resolve_module_specifier(referrer, specifier),
        };
        self.load_resolved_module(resolved, specifier)
    }

    /// Loads (or returns cached) the module whose canonical URL is `resolved`.
    fn load_resolved_module(&mut self, resolved: Rc<str>, specifier: &str) -> Result<ObjRef, Value> {
        let host = self.module_host.clone();
        if let Some(&ns) = self.module_cache.get(&resolved) {
            return Ok(ns);
        }
        let src = match self.module_sources.get(&resolved).cloned() {
            Some(src) => src,
            None => match host {
                Some(h) => match h.fetch(&resolved) {
                    Ok(text) => Rc::from(text.as_str()),
                    Err(e) => return Err(self.type_error(&format!("Failed to load module '{resolved}': {e}"))),
                },
                None => return Err(self.type_error(&format!("Cannot find module '{specifier}' (resolved '{resolved}')"))),
            },
        };
        let program = match crate::parser::parse_module(&src) {
            Ok(p) => p,
            Err(e) => return Err(self.syntax_error(&e.to_string())),
        };
        let code = match crate::compiler::compile_module(&program, &resolved) {
            Ok(c) => c,
            Err(e) => return Err(self.syntax_error(&e.to_string())),
        };
        // Allocate namespace object BEFORE evaluating so circular imports see it.
        let ns = self.heap.alloc(Object::new(None, ObjectKind::Ordinary));
        let tag_sym = self.realm.sym_to_string_tag;
        self.heap.get_mut(ns).insert_sym(
            tag_sym,
            Property { slot: Slot::Data(Value::str("Module")), enumerable: false, writable: false, configurable: false },
        );
        self.module_cache.insert(Rc::clone(&resolved), ns);
        self.push_frame(code, None, Value::Undefined, vec![Value::Object(ns)], None, None, None, None, None, true)?;
        if let Err(e) = self.run() {
            self.module_cache.remove(&resolved);
            return Err(e);
        }
        Ok(ns)
    }

    fn module_meta_object(&mut self, url: &str) -> ObjRef {
        let key: Rc<str> = Rc::from(url);
        if let Some(&o) = self.module_meta_cache.get(&key) {
            return o;
        }
        let o = self.heap.alloc(Object::new(None, ObjectKind::Ordinary));
        self.define(o, Rc::from("url"), Value::String(Rc::clone(&key)));
        self.module_meta_cache.insert(key, o);
        o
    }

    /// `Name: message` for an exception value.
    pub fn describe_error(&mut self, e: &Value) -> String {
        if let Value::Object(o) = e
            && matches!(self.heap.get(*o).kind, ObjectKind::Error)
        {
            let name = self.get(e, "name").ok().map(|v| self.display(&v)).unwrap_or_default();
            let msg = self.get(e, "message").ok().map(|v| self.display(&v)).unwrap_or_default();
            return if msg.is_empty() { name } else { format!("{name}: {msg}") };
        }
        format!("Uncaught {}", self.display(e))
    }

    // -----------------------------------------------------------------------
    // Errors

    /// The current call stack in V8's `error.stack` frame format, innermost first, at
    /// most 10 frames: `    at name (url:line)`.
    pub fn stack_trace(&self) -> String {
        let frames: Vec<(Rc<FunctionCode>, u32)> = self.capture_frames();
        format_frames(&frames)
    }

    fn capture_frames(&self) -> Vec<(Rc<FunctionCode>, u32)> {
        self.frames.iter().rev().take(10).map(|f| (f.code.clone(), f.ip as u32)).collect()
    }

    /// Records the current frames for an Error object's `stack`, unless it already has one.
    pub fn attach_stack(&mut self, o: ObjRef) {
        if !matches!(self.heap.get(o).kind, ObjectKind::Error)
            || self.error_traces.contains_key(&o)
            || self.heap.get_prop(o, "stack").is_some()
        {
            return;
        }
        let frames = self.capture_frames().into_boxed_slice();
        self.error_traces.insert(o, frames);
    }

    /// Formats (once) the captured stack of an Error object: `Name: message` plus its
    /// frames. The result is stored on the object as an own `stack` data property.
    pub(crate) fn materialize_stack(&mut self, o: ObjRef) -> Option<Value> {
        let frames = self.error_traces.remove(&o)?;
        let header = self.describe_error(&Value::Object(o));
        let v = Value::String(Rc::from(header + &format_frames(&frames)));
        self.heap.insert_prop(o, Rc::from("stack"), Property::hidden(v.clone()));
        Some(v)
    }

    /// The `stack` string of an error value, if it is an object that has one.
    pub fn error_stack(&mut self, e: &Value) -> Option<String> {
        let Value::Object(o) = e else { return None };
        if let Some(Value::String(s)) = self.materialize_stack(*o) {
            return Some(s.to_string());
        }
        match &self.heap.get_prop(*o, "stack")?.slot {
            Slot::Data(Value::String(s)) => Some(s.to_string()),
            _ => None,
        }
    }

    pub fn make_error(&mut self, proto: ObjRef, msg: &str) -> Value {
        let o = self.heap.alloc(Object::new(Some(proto), ObjectKind::Error));
        self.heap.insert_prop(o, Rc::from("message"), Property::hidden(Value::str(msg)));
        Value::Object(o)
    }

    pub fn type_error(&mut self, msg: &str) -> Value {
        let p = self.realm.type_error_proto;
        self.make_error(p, msg)
    }

    pub fn range_error(&mut self, msg: &str) -> Value {
        let p = self.realm.range_error_proto;
        self.make_error(p, msg)
    }

    pub fn reference_error(&mut self, msg: &str) -> Value {
        let p = self.realm.reference_error_proto;
        self.make_error(p, msg)
    }

    pub fn syntax_error(&mut self, msg: &str) -> Value {
        let p = self.realm.syntax_error_proto;
        self.make_error(p, msg)
    }

    pub fn uri_error(&mut self, msg: &str) -> Value {
        let p = self.realm.uri_error_proto;
        self.make_error(p, msg)
    }

    fn check_budget(&mut self) -> Result<(), Value> {
        self.budget = self.budget.saturating_sub(256);
        let out_of_time = self.deadline.is_some_and(|d| Instant::now() >= d);
        if self.budget == 0 || out_of_time {
            self.terminating = true;
            return Err(self.range_error("script terminated: it ran too long"));
        }
        if self.heap.live_objects > self.max_live_objects {
            if self.native_depth == 0 {
                self.collect_garbage();
            }
            if self.heap.live_objects > self.max_live_objects {
                self.terminating = true;
                return Err(self.range_error("Memory limit exceeded"));
            }
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Frames and calls

    #[allow(clippy::too_many_arguments)]
    fn push_frame(
        &mut self,
        code: Rc<FunctionCode>,
        ctx: Option<CtxRef>,
        this: Value,
        args: Vec<Value>,
        callee: Option<ObjRef>,
        home: Option<ObjRef>,
        new_target: Option<ObjRef>,
        construct: Option<ObjRef>,
        generator: Option<ObjRef>,
        stop: bool,
    ) -> Result<(), Value> {
        if self.frames.len() >= MAX_FRAMES {
            return Err(self.range_error("Maximum call stack size exceeded"));
        }
        self.ticks += 1;
        if self.ticks & 255 == 0 {
            self.check_budget()?;
        }
        let base = self.stack.len();
        self.stack.resize(base + code.nlocals as usize, Value::Undefined);
        self.frames.push(Frame {
            code,
            ip: 0,
            base,
            this,
            ctx,
            args,
            callee,
            home,
            new_target,
            handlers: Vec::new(),
            construct,
            generator,
            stop,
        });
        Ok(())
    }

    /// Sets up a call. Script functions get a frame (returns None); natives run now.
    fn prepare_call(&mut self, callee: Value, this: Value, args: Vec<Value>, stop: bool) -> Result<Option<Value>, Value> {
        let Value::Object(f) = callee else {
            let s = self.display(&callee);
            return Err(self.type_error(&format!("{s} is not a function")));
        };
        match &self.heap.get(f).kind {
            ObjectKind::Closure { code, ctx, this: lexical_this, home, .. } => {
                if code.is_class_constructor {
                    let name = code.name.clone();
                    return Err(self.type_error(&format!("Class constructor {name} cannot be invoked without 'new'")));
                }
                let code = code.clone();
                let ctx = *ctx;
                let home = *home;
                let this = match lexical_this {
                    Some(t) => t.clone(),
                    None if !code.strict && this.is_nullish() => Value::Object(self.global),
                    None => this,
                };
                if code.is_generator && !code.is_async {
                    let saved = SavedFrame {
                        saved_stack: vec![Value::Undefined; code.nlocals as usize],
                        code,
                        ip: 0,
                        this,
                        ctx,
                        args,
                        callee: Some(f),
                        home,
                        new_target: None,
                        handlers: Vec::new(),
                    };
                    let g = self.heap.alloc(Object::new(
                        Some(self.realm.generator_proto),
                        ObjectKind::Generator(GeneratorData {
                            state: GenState::SuspendedStart,
                            frame: Some(saved),
                            async_promise: None,
                            is_async_gen: false,
                            active_promise: None,
                            async_queue: VecDeque::new(),
                        }),
                    ));
                    return Ok(Some(Value::Object(g)));
                }
                if code.is_generator && code.is_async {
                    let saved = SavedFrame {
                        saved_stack: vec![Value::Undefined; code.nlocals as usize],
                        code,
                        ip: 0,
                        this,
                        ctx,
                        args,
                        callee: Some(f),
                        home,
                        new_target: None,
                        handlers: Vec::new(),
                    };
                    let g = self.heap.alloc(Object::new(
                        Some(self.realm.async_generator_proto),
                        ObjectKind::Generator(GeneratorData {
                            state: GenState::SuspendedStart,
                            frame: Some(saved),
                            async_promise: None,
                            is_async_gen: true,
                            active_promise: None,
                            async_queue: VecDeque::new(),
                        }),
                    ));
                    return Ok(Some(Value::Object(g)));
                }
                if code.is_async && !code.is_generator {
                    let p = self.new_promise(None);
                    let g = self.heap.alloc(Object::new(
                        Some(self.realm.generator_proto),
                        ObjectKind::Generator(GeneratorData {
                            state: GenState::Executing,
                            frame: None,
                            async_promise: Some(p),
                            is_async_gen: false,
                            active_promise: None,
                            async_queue: VecDeque::new(),
                        }),
                    ));
                    self.push_frame(code, ctx, this, args, Some(f), home, None, None, Some(g), true)?;
                    let res = self.run()?;
                    return Ok(Some(res));
                }
                self.push_frame(code, ctx, this, args, Some(f), home, None, None, None, stop)?;
                Ok(None)
            }
            ObjectKind::Native { f: native, .. } => {
                let native = *native;
                Ok(Some(native(self, this, &args, None)?))
            }
            ObjectKind::HostFn { f: host_fn, .. } => {
                let host_fn = host_fn.0.clone();
                Ok(Some(host_fn(self, this, &args, None)?))
            }
            ObjectKind::Bound { target, this: bound_this, args: bound_args } => {
                let target = *target;
                let this = bound_this.clone();
                let mut all = bound_args.clone();
                all.extend(args);
                self.prepare_call(Value::Object(target), this, all, stop)
            }
            ObjectKind::PromiseResolver { promise, reject, settled } => {
                let promise = *promise;
                let reject = *reject;
                let settled = Rc::clone(settled);
                if !settled.get() {
                    settled.set(true);
                    let val = args.into_iter().next().unwrap_or(Value::Undefined);
                    if reject {
                        self.reject_promise(promise, val);
                    } else {
                        self.resolve_promise(promise, val)?;
                    }
                }
                Ok(Some(Value::Undefined))
            }
            ObjectKind::PromiseHelper(kind) => {
                let kind = kind.clone();
                Ok(Some(self.run_promise_helper(kind, &args)?))
            }
            ObjectKind::ProxyRevoker(flag) => {
                flag.set(true);
                Ok(Some(Value::Undefined))
            }
            ObjectKind::Proxy(_) => {
                let (target, handler, trap) = self.proxy_trap(f, "apply")?;
                if let Some(trap_fn) = trap {
                    let args_arr = self.new_array(args);
                    let res = self.call(&trap_fn, Value::Object(handler), &[Value::Object(target), this, args_arr])?;
                    Ok(Some(res))
                } else {
                    self.prepare_call(Value::Object(target), this, args, stop)
                }
            }
            _ => {
                let s = self.display(&callee);
                Err(self.type_error(&format!("{s} is not a function")))
            }
        }
    }

    /// Calls a function from Rust (natives, callbacks).
    pub fn call(&mut self, callee: &Value, this: Value, args: &[Value]) -> Result<Value, Value> {
        self.native_depth += 1;
        let res = match self.prepare_call(callee.clone(), this, args.to_vec(), true) {
            Ok(Some(v)) => Ok(v),
            Ok(None) => self.run(),
            Err(e) => Err(e),
        };
        self.native_depth -= 1;
        res
    }

    /// Calls a function from the embedder's top level, outside any native frame. Unlike
    /// [`Vm::call`] the collector may run during the call, so every object the embedder
    /// keeps across it must be reachable from a host root or the [`Vm::root_provider`].
    pub fn call_toplevel(&mut self, callee: &Value, this: Value, args: &[Value]) -> Result<Value, Value> {
        if self.native_depth > 0 {
            return self.call(callee, this, args);
        }
        let res = match self.prepare_call(callee.clone(), this, args.to_vec(), true) {
            Ok(Some(v)) => Ok(v),
            Ok(None) => self.run(),
            Err(e) => Err(e),
        };
        self.terminating = false;
        res
    }

    /// Runs a collection if enough has been allocated since the last one. Embedders call
    /// this between top-level tasks (timers, events) where no unrooted handles are live.
    pub fn gc_if_needed(&mut self) {
        if self.native_depth == 0 && self.heap.should_gc() {
            self.collect_garbage();
        }
    }

    /// Sets up `new callee(...args)`. Script constructors get a frame (returns None).
    fn prepare_construct(&mut self, callee: Value, args: Vec<Value>, new_target: ObjRef, stop: bool) -> Result<Option<Value>, Value> {
        let not_ctor = |vm: &mut Vm, v: &Value| {
            let s = vm.display(v);
            Err(vm.type_error(&format!("{s} is not a constructor")))
        };
        let Value::Object(f) = callee else {
            return not_ctor(self, &callee);
        };
        match &self.heap.get(f).kind {
            ObjectKind::Closure { code, ctx, home, field_init, .. } if code.is_constructor => {
                let code = code.clone();
                let ctx = *ctx;
                let home = *home;
                let field_init = *field_init;
                if code.is_derived_constructor {
                    self.push_frame(code, ctx, Value::Empty, args, Some(f), home, Some(new_target), None, None, stop)?;
                } else {
                    let proto = match self.get(&Value::Object(new_target), "prototype")? {
                        Value::Object(p) => p,
                        _ => self.realm.object_proto,
                    };
                    let this = self.heap.alloc(Object::new(Some(proto), ObjectKind::Ordinary));
                    if let Some(init_fn) = field_init {
                        self.call(&Value::Object(init_fn), Value::Object(this), &[])?;
                    }
                    self.push_frame(code, ctx, Value::Object(this), args, Some(f), home, Some(new_target), Some(this), None, stop)?;
                }
                Ok(None)
            }
            ObjectKind::Native { f: native, ctor: true } => {
                let native = *native;
                Ok(Some(native(self, Value::Undefined, &args, Some(new_target))?))
            }
            ObjectKind::HostFn { f: host_fn, ctor: true } => {
                let host_fn = host_fn.0.clone();
                Ok(Some(host_fn(self, Value::Undefined, &args, Some(new_target))?))
            }
            ObjectKind::Bound { target, args: bound_args, .. } => {
                let target = *target;
                let mut all = bound_args.clone();
                all.extend(args);
                let nt = if new_target == f { target } else { new_target };
                self.prepare_construct(Value::Object(target), all, nt, stop)
            }
            ObjectKind::Proxy(_) => {
                let (target, handler, trap) = self.proxy_trap(f, "construct")?;
                if let Some(trap_fn) = trap {
                    let args_arr = self.new_array(args);
                    let res = self.call(
                        &trap_fn,
                        Value::Object(handler),
                        &[Value::Object(target), args_arr, Value::Object(new_target)],
                    )?;
                    if !matches!(res, Value::Object(_)) {
                        return Err(self.type_error("'construct' on proxy: trap returned non-object"));
                    }
                    Ok(Some(res))
                } else {
                    let nt = if new_target == f { target } else { new_target };
                    self.prepare_construct(Value::Object(target), args, nt, stop)
                }
            }
            _ => not_ctor(self, &callee),
        }
    }

    pub fn construct(&mut self, callee: &Value, args: &[Value]) -> Result<Value, Value> {
        self.construct_with_new_target(callee, args, None)
    }

    pub fn construct_with_new_target(
        &mut self,
        callee: &Value,
        args: &[Value],
        new_target: Option<ObjRef>,
    ) -> Result<Value, Value> {
        let Some(callee_obj) = callee.as_object() else {
            let s = self.display(callee);
            return Err(self.type_error(&format!("{s} is not a constructor")));
        };
        let nt = new_target.unwrap_or(callee_obj);
        self.native_depth += 1;
        let res = match self.prepare_construct(callee.clone(), args.to_vec(), nt, true) {
            Ok(Some(v)) => Ok(v),
            Ok(None) => self.run(),
            Err(e) => Err(e),
        };
        self.native_depth -= 1;
        res
    }

    /// Runs until the frame that started this run returns, unwinding exceptions.
    fn run(&mut self) -> Result<Value, Value> {
        self.run_inner(None)
    }

    fn run_with_throw(&mut self, initial_err: Value) -> Result<Value, Value> {
        self.run_inner(Some(initial_err))
    }

    fn run_inner(&mut self, mut pending_err: Option<Value>) -> Result<Value, Value> {
        loop {
            let err = match pending_err.take() {
                Some(e) => e,
                None => match self.step_loop() {
                    Ok(v) => return Ok(v),
                    Err(e) => e,
                },
            };
            if !self.terminating
                && let Value::Object(o) = err
            {
                self.attach_stack(o);
            }
            // Unwind to the nearest handler, or out of this run.
            loop {
                let Some(frame) = self.frames.last_mut() else {
                    return Err(err);
                };
                if !self.terminating
                    && let Some(h) = frame.handlers.pop()
                {
                    frame.ctx = h.ctx;
                    frame.ip = h.target;
                    self.stack.truncate(h.stack_len);
                    self.stack.push(err);
                    break;
                }
                let mut f = self.frames.pop().expect("frame");
                self.stack.truncate(f.base);
                if f.args.capacity() > 0 && self.args_pool.len() < 64 {
                    f.args.clear();
                    self.args_pool.push(f.args);
                }
                if let Some(gen_obj) = f.generator {
                    let (async_p, active_p, is_async_gen) = self.complete_generator(gen_obj);
                    if is_async_gen {
                        if let Some(p) = active_p {
                            self.reject_promise(p, err);
                            self.async_gen_drain_done(gen_obj);
                            return Ok(Value::Object(p));
                        }
                    } else if let Some(p) = async_p {
                        self.reject_promise(p, err);
                        return Ok(Value::Object(p));
                    }
                }
                if f.stop {
                    return Err(err);
                }
            }
        }
    }

    fn ctx_at(&self, mut ctx: Option<CtxRef>, depth: u16) -> CtxRef {
        for _ in 0..depth {
            ctx = ctx.and_then(|c| self.heap.ctx(c).parent);
        }
        ctx.expect("context chain")
    }

    fn take_call_args(&mut self, argc: usize) -> Vec<Value> {
        let at = self.stack.len() - argc;
        if argc == 0 {
            return Vec::new();
        }
        let mut args = self.args_pool.pop().unwrap_or_else(|| Vec::with_capacity(argc));
        args.extend(self.stack.drain(at..));
        args
    }

    fn recycle_args(&mut self, mut args: Vec<Value>) {
        if args.capacity() > 0 && self.args_pool.len() < 64 {
            args.clear();
            self.args_pool.push(args);
        }
    }

    fn step_loop(&mut self) -> Result<Value, Value> {
        loop {
            let fi = self.frames.len() - 1;
            let code = Rc::clone(&self.frames[fi].code);
            match self.exec_frame(fi, &code)? {
                StepOutcome::SwitchFrame => continue,
                StepOutcome::Return(v) => return Ok(v),
                StepOutcome::Yield(val) => {
                    let (gen_obj, _, active_p, is_async_gen) = self.suspend_current_frame();
                    if is_async_gen {
                        if let Some(g) = gen_obj {
                            if let ObjectKind::Generator(gd) = &mut self.heap.get_mut(g).kind {
                                gd.active_promise = None;
                            }
                            if let Some(p) = active_p {
                                let resolved = self.promise_resolve_value(val)?;
                                let wrap = self.heap.alloc(Object::new(
                                    Some(self.realm.function_proto),
                                    ObjectKind::PromiseHelper(PromiseHelperKind::WrapIterResult),
                                ));
                                self.attach_promise_reaction(
                                    resolved,
                                    PromiseReaction {
                                        on_fulfilled: Some(Value::Object(wrap)),
                                        on_rejected: None,
                                        next: Some(p),
                                        async_resume: None,
                                    },
                                );
                                self.async_gen_pump(g);
                                return Ok(Value::Object(p));
                            }
                        }
                        return Ok(Value::Undefined);
                    }
                    return Ok(self.make_iter_result(val, false));
                }
                StepOutcome::Await(val) => {
                    let (gen_obj, async_promise, active_p, is_async_gen) = self.suspend_current_frame();
                    let p = self.promise_resolve_value(val)?;
                    self.attach_promise_reaction(
                        p,
                        PromiseReaction {
                            on_fulfilled: None,
                            on_rejected: None,
                            next: None,
                            async_resume: gen_obj,
                        },
                    );
                    let ret_p = if is_async_gen { active_p } else { async_promise };
                    return Ok(ret_p.map(Value::Object).unwrap_or(Value::Undefined));
                }
            }
        }
    }

    fn suspend_current_frame(&mut self) -> (Option<ObjRef>, Option<ObjRef>, Option<ObjRef>, bool) {
        let frame = self.frames.pop().expect("frame");
        let saved_stack = self.stack.split_off(frame.base);
        let handlers = frame
            .handlers
            .into_iter()
            .map(|h| SavedHandler {
                target: h.target,
                stack_offset: h.stack_len.saturating_sub(frame.base),
                ctx: h.ctx,
            })
            .collect();
        let saved = SavedFrame {
            code: frame.code,
            ip: frame.ip,
            this: frame.this,
            ctx: frame.ctx,
            args: frame.args,
            callee: frame.callee,
            home: frame.home,
            new_target: frame.new_target,
            handlers,
            saved_stack,
        };
        let gen_obj = frame.generator;
        let mut async_promise = None;
        let mut active_promise = None;
        let mut is_async_gen = false;
        if let Some(g) = gen_obj
            && let ObjectKind::Generator(gd) = &mut self.heap.get_mut(g).kind
        {
            gd.state = GenState::SuspendedYield;
            gd.frame = Some(saved);
            async_promise = gd.async_promise;
            active_promise = gd.active_promise;
            is_async_gen = gd.is_async_gen;
        }
        (gen_obj, async_promise, active_promise, is_async_gen)
    }

    fn complete_generator(&mut self, gen_obj: ObjRef) -> (Option<ObjRef>, Option<ObjRef>, bool) {
        if let ObjectKind::Generator(gd) = &mut self.heap.get_mut(gen_obj).kind {
            gd.state = GenState::Completed;
            gd.frame = None;
            let active = gd.active_promise.take();
            return (gd.async_promise, active, gd.is_async_gen);
        }
        (None, None, false)
    }

    pub fn async_gen_enqueue(&mut self, gen_obj: ObjRef, kind: GenResume, arg: Value) -> ObjRef {
        let p = self.new_promise(None);
        let kind_code = match kind {
            GenResume::Next => 0,
            GenResume::Throw => 1,
            GenResume::Return => 2,
        };
        let should_pump = if let ObjectKind::Generator(gd) = &mut self.heap.get_mut(gen_obj).kind {
            gd.async_queue.push_back(AsyncGenRequest { kind: kind_code, arg, promise: p });
            gd.active_promise.is_none()
        } else {
            false
        };
        if should_pump {
            self.async_gen_pump(gen_obj);
        }
        p
    }

    fn async_gen_drain_done(&mut self, gen_obj: ObjRef) {
        let queued: Vec<AsyncGenRequest> = match &mut self.heap.get_mut(gen_obj).kind {
            ObjectKind::Generator(gd) => gd.async_queue.drain(..).collect(),
            _ => return,
        };
        for req in queued {
            match req.kind {
                1 => self.reject_promise(req.promise, req.arg),
                2 => {
                    let r = self.make_iter_result(req.arg, true);
                    let _ = self.resolve_promise(req.promise, r);
                }
                _ => {
                    let r = self.make_iter_result(Value::Undefined, true);
                    let _ = self.resolve_promise(req.promise, r);
                }
            }
        }
    }

    fn async_gen_pump(&mut self, gen_obj: ObjRef) {
        loop {
            let (req, state) = match &mut self.heap.get_mut(gen_obj).kind {
                ObjectKind::Generator(gd) => {
                    if gd.active_promise.is_some() {
                        return;
                    }
                    let Some(req) = gd.async_queue.pop_front() else {
                        return;
                    };
                    (req, gd.state)
                }
                _ => return,
            };
            if state == GenState::Completed {
                match req.kind {
                    1 => self.reject_promise(req.promise, req.arg),
                    2 => {
                        let r = self.make_iter_result(req.arg, true);
                        let _ = self.resolve_promise(req.promise, r);
                    }
                    _ => {
                        let r = self.make_iter_result(Value::Undefined, true);
                        let _ = self.resolve_promise(req.promise, r);
                    }
                }
                continue;
            }
            if req.kind == 2 {
                self.complete_generator(gen_obj);
                let r = self.make_iter_result(req.arg, true);
                let _ = self.resolve_promise(req.promise, r);
                continue;
            }
            if let ObjectKind::Generator(gd) = &mut self.heap.get_mut(gen_obj).kind {
                gd.active_promise = Some(req.promise);
            }
            let resume_kind = if req.kind == 1 { GenResume::Throw } else { GenResume::Next };
            if let Err(e) = self.resume_generator(gen_obj, resume_kind, req.arg) {
                if let ObjectKind::Generator(gd) = &mut self.heap.get_mut(gen_obj).kind {
                    gd.active_promise = None;
                }
                self.reject_promise(req.promise, e);
                self.async_gen_drain_done(gen_obj);
                return;
            }
            if let ObjectKind::Generator(gd) = &self.heap.get(gen_obj).kind
                && gd.active_promise.is_some()
            {
                return;
            }
        }
    }

    pub fn make_iter_result(&mut self, value: Value, done: bool) -> Value {
        let o = self.heap.alloc(Object::new(Some(self.realm.object_proto), ObjectKind::Ordinary));
        self.define(o, Rc::from("value"), value);
        self.define(o, Rc::from("done"), Value::Bool(done));
        Value::Object(o)
    }

    pub fn resume_generator(&mut self, gen_obj: ObjRef, kind: GenResume, arg: Value) -> Result<Value, Value> {
        let (state, saved_frame, async_promise) = match &mut self.heap.get_mut(gen_obj).kind {
            ObjectKind::Generator(gd) => {
                let s = gd.state;
                let ap = gd.async_promise;
                if s == GenState::Executing {
                    return Err(self.type_error("Generator is already running"));
                }
                if s == GenState::Completed {
                    return match kind {
                        GenResume::Next => Ok(self.make_iter_result(Value::Undefined, true)),
                        GenResume::Return => Ok(self.make_iter_result(arg, true)),
                        GenResume::Throw => Err(arg),
                    };
                }
                if s == GenState::SuspendedStart && kind != GenResume::Next {
                    gd.state = GenState::Completed;
                    gd.frame = None;
                    return match kind {
                        GenResume::Return => Ok(self.make_iter_result(arg, true)),
                        GenResume::Throw => Err(arg),
                        GenResume::Next => unreachable!(),
                    };
                }
                if s == GenState::SuspendedYield && kind == GenResume::Return {
                    gd.state = GenState::Completed;
                    gd.frame = None;
                    return Ok(self.make_iter_result(arg, true));
                }
                gd.state = GenState::Executing;
                (s, gd.frame.take(), ap)
            }
            _ => return Err(self.type_error("Method Generator.prototype called on incompatible receiver")),
        };
        let Some(sf) = saved_frame else {
            return Ok(self.make_iter_result(Value::Undefined, true));
        };
        let _ = async_promise;
        let base = self.stack.len();
        self.stack.extend(sf.saved_stack);
        let handlers = sf
            .handlers
            .into_iter()
            .map(|h| Handler { target: h.target, stack_len: base + h.stack_offset, ctx: h.ctx })
            .collect();
        self.frames.push(Frame {
            code: sf.code,
            ip: sf.ip,
            base,
            this: sf.this,
            ctx: sf.ctx,
            args: sf.args,
            callee: sf.callee,
            home: sf.home,
            new_target: sf.new_target,
            handlers,
            construct: None,
            generator: Some(gen_obj),
            stop: true,
        });
        match kind {
            GenResume::Next => {
                if state == GenState::SuspendedYield {
                    self.stack.push(arg);
                }
                self.run()
            }
            GenResume::Throw => self.run_with_throw(arg),
            GenResume::Return => unreachable!(),
        }
    }

    // -----------------------------------------------------------------------
    // Promises and Microtask Job Queue

    pub fn new_promise(&mut self, proto: Option<ObjRef>) -> ObjRef {
        let p = proto.unwrap_or(self.realm.promise_proto);
        self.heap.alloc(Object::new(
            Some(p),
            ObjectKind::Promise(PromiseData {
                state: PromiseState::Pending,
                value: Value::Undefined,
                reactions: Vec::new(),
            }),
        ))
    }

    pub fn make_promise_resolvers(&mut self, promise: ObjRef) -> (Value, Value) {
        let settled = Rc::new(Cell::new(false));
        let res = self.heap.alloc(Object::new(
            Some(self.realm.function_proto),
            ObjectKind::PromiseResolver { promise, reject: false, settled: Rc::clone(&settled) },
        ));
        let rej = self.heap.alloc(Object::new(
            Some(self.realm.function_proto),
            ObjectKind::PromiseResolver { promise, reject: true, settled },
        ));
        (Value::Object(res), Value::Object(rej))
    }

    pub fn resolve_promise(&mut self, promise: ObjRef, val: Value) -> Result<(), Value> {
        if let Value::Object(o) = val {
            if o == promise {
                let e = self.type_error("Chaining cycle detected for promise");
                self.reject_promise(promise, e);
                return Ok(());
            }
            if matches!(self.heap.get(o).kind, ObjectKind::Promise(_)) {
                let (res, rej) = self.make_promise_resolvers(promise);
                self.attach_promise_reaction(
                    o,
                    PromiseReaction {
                        on_fulfilled: Some(res),
                        on_rejected: Some(rej),
                        next: None,
                        async_resume: None,
                    },
                );
                return Ok(());
            }
            // Thenable check: look up `.then`
            match self.get(&Value::Object(o), "then") {
                Ok(then) if self.is_callable(&then) => {
                    let (res, rej) = self.make_promise_resolvers(promise);
                    if let Err(e) = self.call(&then, Value::Object(o), &[res, rej]) {
                        self.reject_promise(promise, e);
                    }
                    return Ok(());
                }
                Err(e) => {
                    self.reject_promise(promise, e);
                    return Ok(());
                }
                _ => {}
            }
        }
        let reactions = match &mut self.heap.get_mut(promise).kind {
            ObjectKind::Promise(pd) if pd.state == PromiseState::Pending => {
                pd.state = PromiseState::Fulfilled;
                pd.value = val.clone();
                std::mem::take(&mut pd.reactions)
            }
            _ => return Ok(()),
        };
        for r in reactions {
            self.jobs.push_back(Job::PromiseReaction { reaction: r, fulfilled: true, value: val.clone() });
        }
        Ok(())
    }

    pub fn reject_promise(&mut self, promise: ObjRef, err: Value) {
        let reactions = match &mut self.heap.get_mut(promise).kind {
            ObjectKind::Promise(pd) if pd.state == PromiseState::Pending => {
                pd.state = PromiseState::Rejected;
                pd.value = err.clone();
                std::mem::take(&mut pd.reactions)
            }
            _ => return,
        };
        for r in reactions {
            self.jobs.push_back(Job::PromiseReaction { reaction: r, fulfilled: false, value: err.clone() });
        }
    }

    pub fn attach_promise_reaction(&mut self, promise: ObjRef, reaction: PromiseReaction) {
        let settled = match &mut self.heap.get_mut(promise).kind {
            ObjectKind::Promise(pd) => match pd.state {
                PromiseState::Pending => {
                    pd.reactions.push(reaction);
                    return;
                }
                PromiseState::Fulfilled => (true, pd.value.clone()),
                PromiseState::Rejected => (false, pd.value.clone()),
            },
            _ => return,
        };
        self.jobs.push_back(Job::PromiseReaction { reaction, fulfilled: settled.0, value: settled.1 });
    }

    pub fn promise_resolve_value(&mut self, val: Value) -> Result<ObjRef, Value> {
        if let Value::Object(o) = val
            && matches!(self.heap.get(o).kind, ObjectKind::Promise(_))
        {
            return Ok(o);
        }
        let p = self.new_promise(None);
        self.resolve_promise(p, val)?;
        Ok(p)
    }

    pub fn promise_then(&mut self, promise: ObjRef, on_fulfilled: Option<Value>, on_rejected: Option<Value>) -> ObjRef {
        let next = self.new_promise(None);
        self.attach_promise_reaction(
            promise,
            PromiseReaction { on_fulfilled, on_rejected, next: Some(next), async_resume: None },
        );
        next
    }

    /// Drains all queued microtasks (Promise reactions, `async`/`await`, `queueMicrotask`).
    /// Drains the job queue from the embedder's top level. A job that runs out of budget
    /// ends the drain, and the VM is left ready for the next script.
    pub fn run_jobs_toplevel(&mut self) -> Result<(), Value> {
        let r = self.run_jobs();
        self.terminating = false;
        r
    }

    pub fn run_jobs(&mut self) -> Result<(), Value> {
        while let Some(job) = self.jobs.pop_front() {
            self.ticks += 1;
            if self.ticks & 255 == 0 {
                self.check_budget()?;
            }
            match job {
                Job::Callback { func, this, args } => {
                    let _ = self.call(&func, this, &args);
                }
                Job::PromiseReaction { reaction, fulfilled, value } => {
                    if let Some(gen_obj) = reaction.async_resume {
                        let resume_kind = if fulfilled { GenResume::Next } else { GenResume::Throw };
                        let _ = self.resume_generator(gen_obj, resume_kind, value);
                        continue;
                    }
                    let handler = if fulfilled { reaction.on_fulfilled } else { reaction.on_rejected };
                    if let Some(h) = handler
                        && self.is_callable(&h)
                    {
                        match self.call(&h, Value::Undefined, &[value]) {
                            Ok(res) => {
                                if let Some(next) = reaction.next {
                                    self.resolve_promise(next, res)?;
                                }
                            }
                            Err(err) => {
                                if self.terminating {
                                    return Err(err);
                                }
                                if let Some(next) = reaction.next {
                                    self.reject_promise(next, err);
                                }
                            }
                        }
                    } else if let Some(next) = reaction.next {
                        if fulfilled {
                            self.resolve_promise(next, value)?;
                        } else {
                            self.reject_promise(next, value);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn run_promise_helper(&mut self, kind: PromiseHelperKind, args: &[Value]) -> Result<Value, Value> {
        let v = args.first().cloned().unwrap_or(Value::Undefined);
        match kind {
            PromiseHelperKind::Finally { on_finally, is_reject } => {
                let res = self.call(&on_finally, Value::Undefined, &[])?;
                let p = self.promise_resolve_value(res)?;
                let cont_kind = if is_reject {
                    PromiseHelperKind::ThrowValue(v)
                } else {
                    PromiseHelperKind::ReturnValue(v)
                };
                let cont = self.heap.alloc(Object::new(
                    Some(self.realm.function_proto),
                    ObjectKind::PromiseHelper(cont_kind),
                ));
                let next = self.promise_then(p, Some(Value::Object(cont)), None);
                Ok(Value::Object(next))
            }
            PromiseHelperKind::ReturnValue(val) => Ok(val),
            PromiseHelperKind::ThrowValue(err) => Err(err),
            PromiseHelperKind::AllElement { index, results, remaining, promise, settled } => {
                if !settled.get() {
                    if let ObjectKind::Array(el) = &mut self.heap.get_mut(results).kind
                        && index < el.len()
                    {
                        el[index] = v;
                    }
                    let rem = remaining.get().saturating_sub(1);
                    remaining.set(rem);
                    if rem == 0 {
                        settled.set(true);
                        self.resolve_promise(promise, Value::Object(results))?;
                    }
                }
                Ok(Value::Undefined)
            }
            PromiseHelperKind::AllSettledElement { index, results, remaining, promise, is_reject } => {
                let entry = self.heap.alloc(Object::new(Some(self.realm.object_proto), ObjectKind::Ordinary));
                if is_reject {
                    self.define(entry, Rc::from("status"), Value::str("rejected"));
                    self.define(entry, Rc::from("reason"), v);
                } else {
                    self.define(entry, Rc::from("status"), Value::str("fulfilled"));
                    self.define(entry, Rc::from("value"), v);
                }
                if let ObjectKind::Array(el) = &mut self.heap.get_mut(results).kind
                    && index < el.len()
                {
                    el[index] = Value::Object(entry);
                }
                let rem = remaining.get().saturating_sub(1);
                remaining.set(rem);
                if rem == 0 {
                    self.resolve_promise(promise, Value::Object(results))?;
                }
                Ok(Value::Undefined)
            }
            PromiseHelperKind::AnyReject { index, errors, remaining, promise, settled } => {
                if !settled.get() {
                    if let ObjectKind::Array(el) = &mut self.heap.get_mut(errors).kind
                        && index < el.len()
                    {
                        el[index] = v;
                    }
                    let rem = remaining.get().saturating_sub(1);
                    remaining.set(rem);
                    if rem == 0 {
                        settled.set(true);
                        let err = self.make_error(self.realm.error_proto, "All promises were rejected");
                        if let Value::Object(eo) = err {
                            self.define_hidden(eo, "name", Value::str("AggregateError"));
                            self.define(eo, Rc::from("errors"), Value::Object(errors));
                        }
                        self.reject_promise(promise, err);
                    }
                }
                Ok(Value::Undefined)
            }
            PromiseHelperKind::WrapIterResult => Ok(self.make_iter_result(v, false)),
        }
    }

    /// Hot interpreter loop for a single activation frame.
    ///
    /// Keeps `code` as a borrowed `&FunctionCode` (no per-op `Rc` traffic) and routes all
    /// rare / cold / error-formatting instructions to `#[inline(never)]` helpers so LLVM
    /// keeps `ip`, `base`, `ops` and `stack` in registers with a tiny stack frame.
    #[inline(never)]
    #[allow(clippy::cognitive_complexity)]
    fn exec_frame(&mut self, fi: usize, code: &FunctionCode) -> Result<StepOutcome, Value> {
        let ops: &[Op] = &code.code;
        let consts: &[Value] = &code.consts;
        let base = self.frames[fi].base;
        let mut ip = self.frames[fi].ip;

        macro_rules! tri {
            ($e:expr) => {
                match $e {
                    Ok(v) => v,
                    Err(e) => {
                        self.frames[fi].ip = ip;
                        return Err(e);
                    }
                }
            };
        }
        macro_rules! pop {
            () => {
                self.stack.pop().unwrap_or(Value::Undefined)
            };
        }
        macro_rules! backedge {
            ($t:expr) => {
                if ($t as usize) < ip {
                    self.ticks += 1;
                    if self.ticks & 255 == 0 {
                        tri!(self.check_budget());
                        if self.native_depth == 0 && self.heap.should_gc() {
                            self.frames[fi].ip = ip;
                            self.collect_garbage();
                        }
                    }
                }
            };
        }
        // In-place numeric binary op: pops RHS as `f64` (zero drop glue) and mutates LHS
        // in place on the stack (zero push/pop/drop glue). Falls back to cold helper.
        macro_rules! num_binop {
            ($f:expr, $kind:expr) => {{
                match self.stack.pop() {
                    Some(Value::Number(y)) => {
                        if let Some(Value::Number(x)) = self.stack.last_mut() {
                            *x = $f(*x, y);
                        } else {
                            tri!(self.op_num_binop_rhs_num(y, $kind));
                        }
                    }
                    Some(b) => tri!(self.op_num_binop_slow(b, $kind)),
                    None => tri!(self.op_num_binop_slow(Value::Undefined, $kind)),
                }
            }};
        }

        loop {
            let op = ops[ip];
            ip += 1;
            match op {
                Op::Const(i) => self.stack.push(consts[i as usize].clone()),
                Op::Undefined => self.stack.push(Value::Undefined),
                Op::Null => self.stack.push(Value::Null),
                Op::True => self.stack.push(Value::Bool(true)),
                Op::False => self.stack.push(Value::Bool(false)),
                Op::Empty => self.stack.push(Value::Empty),
                Op::Pop => {
                    self.stack.pop();
                }
                Op::Dup => {
                    let v = self.stack.last().cloned().unwrap_or(Value::Undefined);
                    self.stack.push(v);
                }
                Op::Swap => {
                    let n = self.stack.len();
                    self.stack.swap(n - 1, n - 2);
                }
                Op::LoadLocal(i) => {
                    let v = self.stack[base + i as usize].clone();
                    self.stack.push(v);
                }
                Op::StoreLocal(i) => {
                    let at = base + i as usize;
                    if let Some(Value::Number(n)) = self.stack.last() {
                        let n = *n;
                        if let Value::Number(dst) = &mut self.stack[at] {
                            *dst = n;
                        } else {
                            self.stack[at] = Value::Number(n);
                        }
                    } else {
                        let v = self.stack.last().cloned().unwrap_or(Value::Undefined);
                        self.stack[at] = v;
                    }
                }
                Op::IncLocal(slot) => {
                    let at = base + slot as usize;
                    if let Value::Number(n) = &mut self.stack[at] {
                        *n += 1.0;
                    } else {
                        tri!(self.op_inc_local_slow(at, 1.0));
                    }
                }
                Op::DecLocal(slot) => {
                    let at = base + slot as usize;
                    if let Value::Number(n) = &mut self.stack[at] {
                        *n -= 1.0;
                    } else {
                        tri!(self.op_inc_local_slow(at, -1.0));
                    }
                }
                Op::UpdateLocal { slot, inc, prefix } => {
                    let at = base + slot as usize;
                    if let Value::Number(n) = &mut self.stack[at] {
                        let old = *n;
                        let new = if inc { old + 1.0 } else { old - 1.0 };
                        *n = new;
                        self.stack.push(Value::Number(if prefix { new } else { old }));
                    } else {
                        tri!(self.op_update_local_slow(at, inc, prefix));
                    }
                }
                Op::AddLocalConst { slot, k } => {
                    let at = base + slot as usize;
                    if let (Value::Number(dst), Value::Number(rhs)) = (&mut self.stack[at], &consts[k as usize]) {
                        *dst += *rhs;
                    } else {
                        tri!(self.op_add_local_val_slow(at, &consts[k as usize]));
                    }
                }
                Op::AddLocalLocal { dst, src } => {
                    let d = base + dst as usize;
                    let s = base + src as usize;
                    if let Value::Number(rhs) = self.stack[s] {
                        if let Value::Number(lhs) = &mut self.stack[d] {
                            *lhs += rhs;
                        } else {
                            tri!(self.op_add_local_val_slow(d, &Value::Number(rhs)));
                        }
                    } else {
                        let rhs = self.stack[s].clone();
                        tri!(self.op_add_local_val_slow(d, &rhs));
                    }
                }
                Op::LoadLocalGetProp { slot, name } => {
                    let o = self.stack[base + slot as usize].clone();
                    let ic_idx = ip - 1;
                    if let Value::Object(r) = o {
                        let ic = code.prop_ic[ic_idx].get();
                        let obj = self.heap.get(r);
                        if obj.shape.0 == ic.shape && ic.shape != 0 {
                            if ic.kind == PROP_IC_OWN_WRITABLE || ic.kind == PROP_IC_OWN_READONLY {
                                if let Slot::Data(ref v) = obj.slots[ic.slot as usize] {
                                    let v = v.clone();
                                    self.stack.push(v);
                                    continue;
                                }
                            } else if ic.kind == PROP_IC_PROTO
                                && ic.epoch == self.heap.proto_epoch
                                && obj.proto.map_or(u32::MAX, |p| p.0) == ic.proto
                                && let Slot::Data(ref v) = self.heap.get(ObjRef(ic.aux)).slots[ic.slot as usize] {
                                    let v = v.clone();
                                    self.stack.push(v);
                                    continue;
                                }
                        }
                    }
                    let v = tri!(self.get_const_prop_ic(&o, code, ic_idx, name));
                    self.stack.push(v);
                }
                Op::LoadCtx(d, i) => {
                    let c = self.ctx_at(self.frames[fi].ctx, d);
                    self.stack.push(self.heap.ctx(c).slots[i as usize].clone());
                }
                Op::StoreCtx(d, i) => {
                    let c = self.ctx_at(self.frames[fi].ctx, d);
                    let v = self.stack.last().cloned().unwrap_or(Value::Undefined);
                    self.heap.ctx_mut(c).slots[i as usize] = v;
                }
                Op::LoadGlobal(n) => {
                    if let Some(v) = self.global_ic_load(code, n) {
                        self.stack.push(v);
                    } else {
                        tri!(self.op_load_global_slow(code, n));
                    }
                }
                Op::StoreGlobal(n) => {
                    let v = self.stack.last().cloned().unwrap_or(Value::Undefined);
                    if !self.global_ic_store(code, n, &v) {
                        tri!(self.op_store_global_slow(code, n));
                    }
                }
                Op::LoadArg(i) => {
                    let v = self.frames[fi].args.get(i as usize).cloned().unwrap_or(Value::Undefined);
                    self.stack.push(v);
                }
                Op::Callee => {
                    let c = self.frames[fi].callee.map(Value::Object).unwrap_or(Value::Undefined);
                    self.stack.push(c);
                }
                Op::This => {
                    let t = self.frames[fi].this.clone();
                    if matches!(t, Value::Empty) {
                        tri!(self.op_uninit_this_error());
                    }
                    self.stack.push(t);
                }
                Op::GetProp(n) => {
                    let o = pop!();
                    let ic_idx = ip - 1;
                    if let Value::Object(r) = o {
                        let ic = code.prop_ic[ic_idx].get();
                        let obj = self.heap.get(r);
                        if obj.shape.0 == ic.shape && ic.shape != 0 {
                            if ic.kind == PROP_IC_OWN_WRITABLE || ic.kind == PROP_IC_OWN_READONLY {
                                if let Slot::Data(ref v) = obj.slots[ic.slot as usize] {
                                    let v = v.clone();
                                    self.stack.push(v);
                                    continue;
                                }
                            } else if ic.kind == PROP_IC_PROTO
                                && ic.epoch == self.heap.proto_epoch
                                && obj.proto.map_or(u32::MAX, |p| p.0) == ic.proto
                                && let Slot::Data(ref v) = self.heap.get(ObjRef(ic.aux)).slots[ic.slot as usize] {
                                    let v = v.clone();
                                    self.stack.push(v);
                                    continue;
                                }
                        }
                    }
                    let v = tri!(self.get_const_prop_ic(&o, code, ic_idx, n));
                    self.stack.push(v);
                }
                Op::SetProp(n) => {
                    let v = pop!();
                    let o = pop!();
                    let ic_idx = ip - 1;
                    if let Value::Object(r) = o {
                        let ic = code.prop_ic[ic_idx].get();
                        let epoch = self.heap.proto_epoch;
                        let obj = self.heap.get_mut(r);
                        if obj.shape.0 == ic.shape && ic.shape != 0 {
                            if ic.kind == PROP_IC_OWN_WRITABLE {
                                obj.slots[ic.slot as usize] = Slot::Data(v.clone());
                                self.stack.push(v);
                                continue;
                            } else if ic.kind == PROP_IC_TRANSITION
                                && ic.epoch == epoch
                                && obj.proto.map_or(u32::MAX, |p| p.0) == ic.proto
                                && obj.extensible
                                && !obj.is_proto
                            {
                                obj.shape = ShapeId(ic.aux);
                                obj.slots.push(Slot::Data(v.clone()));
                                self.stack.push(v);
                                continue;
                            }
                        }
                    }
                    tri!(self.set_const_prop_ic(&o, code, ic_idx, n, v.clone(), code.strict));
                    self.stack.push(v);
                }
                Op::DefineField(n) => {
                    let v = pop!();
                    let ic_idx = ip - 1;
                    if let Some(Value::Object(r)) = self.stack.last() {
                        let r = *r;
                        let ic = code.prop_ic[ic_idx].get();
                        let obj = self.heap.get_mut(r);
                        if obj.shape.0 == ic.shape && ic.kind == PROP_IC_TRANSITION && !obj.is_proto {
                            obj.shape = ShapeId(ic.aux);
                            obj.slots.push(Slot::Data(v));
                            continue;
                        }
                        tri!(self.op_define_field_ic(r, code, ic_idx, n, v));
                    }
                }
                Op::GetElem => {
                    let k = pop!();
                    let o = pop!();
                    let v = tri!(self.get_elem(&o, &k));
                    self.stack.push(v);
                }
                Op::SetElem => {
                    let v = pop!();
                    let k = pop!();
                    let o = pop!();
                    tri!(self.set_elem(&o, &k, v.clone(), code.strict));
                    self.stack.push(v);
                }
                Op::NewObject => {
                    let o = self.new_object();
                    self.stack.push(o);
                }
                Op::NewArray => {
                    let a = self.new_array(Vec::new());
                    self.stack.push(a);
                }
                Op::ArrayPush => {
                    let v = pop!();
                    if let Some(Value::Object(a)) = self.stack.last()
                        && let ObjectKind::Array(el) = &mut self.heap.get_mut(*a).kind
                    {
                        el.push(v);
                    }
                }
                Op::Call(argc) => {
                    let args = self.take_call_args(argc as usize);
                    let this = pop!();
                    let callee = pop!();
                    self.frames[fi].ip = ip;
                    if !self.is_callable(&callee) {
                        let shown = self.display(&callee);
                        let msg = match self.frames[fi].code.call_name(ip - 1) {
                            Some(name) => format!("{name} is not a function (it is {shown})"),
                            None => format!("{shown} is not a function"),
                        };
                        let e = self.type_error(&msg);
                        tri!(Err(e));
                    }
                    match tri!(self.prepare_call(callee, this, args, false)) {
                        Some(v) => self.stack.push(v),
                        None => return Ok(StepOutcome::SwitchFrame),
                    }
                }
                Op::Return => {
                    let result = pop!();
                    let frame = self.frames.pop().expect("frame");
                    self.stack.truncate(frame.base);
                    let stop = frame.stop;
                    let construct = frame.construct;
                    let generator = frame.generator;
                    let is_derived = frame.code.is_derived_constructor;
                    let this_val = frame.this;
                    self.recycle_args(frame.args);
                    let result = if let Some(gen_obj) = generator {
                        let (async_p, active_p, is_async_gen) = self.complete_generator(gen_obj);
                        if is_async_gen {
                            let iter_res = self.make_iter_result(result, true);
                            if let Some(p) = active_p {
                                self.resolve_promise(p, iter_res)?;
                                self.async_gen_drain_done(gen_obj);
                                Value::Object(p)
                            } else {
                                iter_res
                            }
                        } else if let Some(async_p) = async_p {
                            self.resolve_promise(async_p, result)?;
                            Value::Object(async_p)
                        } else {
                            self.make_iter_result(result, true)
                        }
                    } else if is_derived {
                        self.op_derived_return(result, this_val)?
                    } else {
                        match construct {
                            Some(t) if !matches!(result, Value::Object(_)) => Value::Object(t),
                            _ => result,
                        }
                    };
                    if stop {
                        return Ok(StepOutcome::Return(result));
                    }
                    self.stack.push(result);
                    return Ok(StepOutcome::SwitchFrame);
                }
                Op::Add => match self.stack.pop() {
                    Some(Value::Number(y)) => {
                        if let Some(Value::Number(x)) = self.stack.last_mut() {
                            *x += y;
                        } else {
                            tri!(self.op_add_slow(Value::Number(y)));
                        }
                    }
                    Some(b) => tri!(self.op_add_slow(b)),
                    None => tri!(self.op_add_slow(Value::Undefined)),
                },
                Op::Sub => num_binop!(|x: f64, y: f64| x - y, NumBinOp::Sub),
                Op::Mul => num_binop!(|x: f64, y: f64| x * y, NumBinOp::Mul),
                Op::Div => num_binop!(|x: f64, y: f64| x / y, NumBinOp::Div),
                Op::Mod => num_binop!(js_rem, NumBinOp::Mod),
                Op::Exp => num_binop!(js_pow, NumBinOp::Exp),
                Op::Shl => num_binop!(|x: f64, y: f64| to_int32(x).wrapping_shl(to_uint32(y) & 31) as f64, NumBinOp::Shl),
                Op::Shr => num_binop!(|x: f64, y: f64| (to_int32(x) >> (to_uint32(y) & 31)) as f64, NumBinOp::Shr),
                Op::UShr => num_binop!(|x: f64, y: f64| (to_uint32(x) >> (to_uint32(y) & 31)) as f64, NumBinOp::UShr),
                Op::BitAnd => num_binop!(|x: f64, y: f64| (to_int32(x) & to_int32(y)) as f64, NumBinOp::BitAnd),
                Op::BitOr => num_binop!(|x: f64, y: f64| (to_int32(x) | to_int32(y)) as f64, NumBinOp::BitOr),
                Op::BitXor => num_binop!(|x: f64, y: f64| (to_int32(x) ^ to_int32(y)) as f64, NumBinOp::BitXor),
                Op::Neg => {
                    if let Some(Value::Number(n)) = self.stack.last_mut() {
                        *n = -*n;
                    } else {
                        tri!(self.op_unary_num_slow(UnaryNumOp::Neg));
                    }
                }
                Op::Plus => {
                    if !matches!(self.stack.last(), Some(Value::Number(_))) {
                        tri!(self.op_unary_num_slow(UnaryNumOp::Plus));
                    }
                }
                Op::ToNumeric => {
                    if !matches!(self.stack.last(), Some(Value::Number(_))) {
                        tri!(self.op_unary_num_slow(UnaryNumOp::ToNumeric));
                    }
                }
                Op::Not => {
                    if let Some(top) = self.stack.last_mut() {
                        *top = Value::Bool(!top.truthy());
                    }
                }
                Op::BitNot => {
                    if let Some(Value::Number(n)) = self.stack.last_mut() {
                        *n = !to_int32(*n) as f64;
                    } else {
                        tri!(self.op_unary_num_slow(UnaryNumOp::BitNot));
                    }
                }
                Op::Inc => {
                    if let Some(Value::Number(n)) = self.stack.last_mut() {
                        *n += 1.0;
                    } else {
                        tri!(self.op_unary_num_slow(UnaryNumOp::Inc));
                    }
                }
                Op::Dec => {
                    if let Some(Value::Number(n)) = self.stack.last_mut() {
                        *n -= 1.0;
                    } else {
                        tri!(self.op_unary_num_slow(UnaryNumOp::Dec));
                    }
                }
                Op::StrictEq => {
                    let b = pop!();
                    if let Some(a) = self.stack.last_mut() {
                        *a = Value::Bool(strict_equals(a, &b));
                    }
                }
                Op::StrictNotEq => {
                    let b = pop!();
                    if let Some(a) = self.stack.last_mut() {
                        *a = Value::Bool(!strict_equals(a, &b));
                    }
                }
                Op::Eq => tri!(self.op_eq_stack(false)),
                Op::NotEq => tri!(self.op_eq_stack(true)),
                Op::Lt => match self.stack.pop() {
                    Some(Value::Number(y)) => {
                        if let Some(top) = self.stack.last_mut() {
                            if let Value::Number(x) = *top {
                                *top = Value::Bool(x < y);
                            } else {
                                tri!(self.op_cmp_slow(Value::Number(y), CmpOp::Lt));
                            }
                        }
                    }
                    Some(b) => tri!(self.op_cmp_slow(b, CmpOp::Lt)),
                    None => tri!(self.op_cmp_slow(Value::Undefined, CmpOp::Lt)),
                },
                Op::Gt => match self.stack.pop() {
                    Some(Value::Number(y)) => {
                        if let Some(top) = self.stack.last_mut() {
                            if let Value::Number(x) = *top {
                                *top = Value::Bool(x > y);
                            } else {
                                tri!(self.op_cmp_slow(Value::Number(y), CmpOp::Gt));
                            }
                        }
                    }
                    Some(b) => tri!(self.op_cmp_slow(b, CmpOp::Gt)),
                    None => tri!(self.op_cmp_slow(Value::Undefined, CmpOp::Gt)),
                },
                Op::LtEq => match self.stack.pop() {
                    Some(Value::Number(y)) => {
                        if let Some(top) = self.stack.last_mut() {
                            if let Value::Number(x) = *top {
                                *top = Value::Bool(x <= y);
                            } else {
                                tri!(self.op_cmp_slow(Value::Number(y), CmpOp::LtEq));
                            }
                        }
                    }
                    Some(b) => tri!(self.op_cmp_slow(b, CmpOp::LtEq)),
                    None => tri!(self.op_cmp_slow(Value::Undefined, CmpOp::LtEq)),
                },
                Op::GtEq => match self.stack.pop() {
                    Some(Value::Number(y)) => {
                        if let Some(top) = self.stack.last_mut() {
                            if let Value::Number(x) = *top {
                                *top = Value::Bool(x >= y);
                            } else {
                                tri!(self.op_cmp_slow(Value::Number(y), CmpOp::GtEq));
                            }
                        }
                    }
                    Some(b) => tri!(self.op_cmp_slow(b, CmpOp::GtEq)),
                    None => tri!(self.op_cmp_slow(Value::Undefined, CmpOp::GtEq)),
                },
                Op::Jump(t) => {
                    backedge!(t);
                    ip = t as usize;
                }
                Op::JumpIfFalse(t) => {
                    let falsy = match self.stack.pop() {
                        Some(Value::Bool(b)) => !b,
                        Some(v) => !v.truthy(),
                        None => true,
                    };
                    if falsy {
                        backedge!(t);
                        ip = t as usize;
                    }
                }
                Op::JumpIfTrue(t) => {
                    let truthy = match self.stack.pop() {
                        Some(Value::Bool(b)) => b,
                        Some(v) => v.truthy(),
                        None => false,
                    };
                    if truthy {
                        backedge!(t);
                        ip = t as usize;
                    }
                }
                Op::JumpIfLocalNotLtConst { slot, k, target } => {
                    let at = base + slot as usize;
                    if let (Value::Number(x), Value::Number(y)) = (&self.stack[at], &consts[k as usize]) {
                        if !(*x < *y) {
                            backedge!(target);
                            ip = target as usize;
                        }
                    } else if tri!(self.op_not_lt_slow(at, &consts[k as usize], false)) {
                        backedge!(target);
                        ip = target as usize;
                    }
                }
                Op::JumpIfLocalNotLtLocal { a, b, target } => {
                    let ai = base + a as usize;
                    let bi = base + b as usize;
                    if let (Value::Number(x), Value::Number(y)) = (&self.stack[ai], &self.stack[bi]) {
                        if !(*x < *y) {
                            backedge!(target);
                            ip = target as usize;
                        }
                    } else {
                        let rhs = self.stack[bi].clone();
                        if tri!(self.op_not_lt_slow(ai, &rhs, false)) {
                            backedge!(target);
                            ip = target as usize;
                        }
                    }
                }
                Op::JumpIfLocalNotLtEqConst { slot, k, target } => {
                    let at = base + slot as usize;
                    if let (Value::Number(x), Value::Number(y)) = (&self.stack[at], &consts[k as usize]) {
                        if !(*x <= *y) {
                            backedge!(target);
                            ip = target as usize;
                        }
                    } else if tri!(self.op_not_lt_slow(at, &consts[k as usize], true)) {
                        backedge!(target);
                        ip = target as usize;
                    }
                }
                Op::JumpIfLocalNotLtEqLocal { a, b, target } => {
                    let ai = base + a as usize;
                    let bi = base + b as usize;
                    if let (Value::Number(x), Value::Number(y)) = (&self.stack[ai], &self.stack[bi]) {
                        if !(*x <= *y) {
                            backedge!(target);
                            ip = target as usize;
                        }
                    } else {
                        let rhs = self.stack[bi].clone();
                        if tri!(self.op_not_lt_slow(ai, &rhs, true)) {
                            backedge!(target);
                            ip = target as usize;
                        }
                    }
                }
                Op::JumpIfFalseKeep(t) => {
                    if !self.stack.last().is_some_and(Value::truthy) {
                        ip = t as usize;
                    } else {
                        self.stack.pop();
                    }
                }
                Op::JumpIfTrueKeep(t) => {
                    if self.stack.last().is_some_and(Value::truthy) {
                        ip = t as usize;
                    } else {
                        self.stack.pop();
                    }
                }
                Op::JumpIfNotNullishKeep(t) => {
                    if !self.stack.last().is_none_or(Value::is_nullish) {
                        ip = t as usize;
                    } else {
                        self.stack.pop();
                    }
                }
                Op::JumpIfNotNullish(t) => {
                    if !self.stack.last().is_none_or(Value::is_nullish) {
                        ip = t as usize;
                    }
                }
                Op::JumpIfNotUndefinedKeep(t) => {
                    if !self.stack.last().is_none_or(Value::is_undefined) {
                        ip = t as usize;
                    } else {
                        self.stack.pop();
                    }
                }
                cold => match tri!(self.exec_cold_op(fi, base, &mut ip, code, cold)) {
                    ColdAction::Continue => {}
                    ColdAction::SwitchFrame => return Ok(StepOutcome::SwitchFrame),
                    ColdAction::Yield(v) => return Ok(StepOutcome::Yield(v)),
                    ColdAction::Await(v) => return Ok(StepOutcome::Await(v)),
                },
            }
        }
    }

    #[inline(never)]
    fn get_const_prop_ic(&mut self, obj: &Value, code: &FunctionCode, ic_idx: usize, idx: u32) -> Result<Value, Value> {
        let key: &str = match &code.consts[idx as usize] {
            Value::String(s) => s,
            _ => "",
        };
        let val = self.get(obj, key)?;
        // Populate monomorphic IC for non-special keys on shape-backed objects.
        if let Value::Object(r) = *obj
            && key != "prototype"
            && key != "length"
            && array_index(key).is_none()
        {
            let recv_shape = self.heap.get(r).shape;
            let recv_proto = self.heap.get(r).proto.map_or(u32::MAX, |p| p.0);
            if recv_shape != DICT_SHAPE {
                if let Some((slot_idx, attrs, Slot::Data(_))) = self.heap.get_prop_slot(r, key)
                    && slot_idx <= u16::MAX as u32
                {
                    code.prop_ic[ic_idx].set(PropIc {
                        shape: recv_shape.0,
                        proto: recv_proto,
                        aux: 0,
                        epoch: 0,
                        slot: slot_idx as u16,
                        kind: if attrs.writable { PROP_IC_OWN_WRITABLE } else { PROP_IC_OWN_READONLY },
                    });
                } else {
                    // Check prototype chain for a shape-backed data property (e.g. `p.add`, `a.push`).
                    let mut cur = self.heap.get(r).proto;
                    while let Some(h) = cur {
                        let h_shape = self.heap.get(h).shape;
                        if h_shape != DICT_SHAPE
                            && let Some((slot_idx, _, Slot::Data(_))) = self.heap.get_prop_slot(h, key)
                            && slot_idx <= u16::MAX as u32
                        {
                            code.prop_ic[ic_idx].set(PropIc {
                                shape: recv_shape.0,
                                proto: recv_proto,
                                aux: h.0,
                                epoch: self.heap.proto_epoch,
                                slot: slot_idx as u16,
                                kind: PROP_IC_PROTO,
                            });
                            break;
                        }
                        if self.heap.get_prop_slot(h, key).is_some() {
                            break;
                        }
                        cur = self.heap.get(h).proto;
                    }
                }
            }
        }
        Ok(val)
    }

    #[inline(never)]
    fn set_const_prop_ic(
        &mut self,
        obj: &Value,
        code: &FunctionCode,
        ic_idx: usize,
        idx: u32,
        val: Value,
        strict: bool,
    ) -> Result<(), Value> {
        let key = match &code.consts[idx as usize] {
            Value::String(s) => Rc::clone(s),
            _ => Rc::from(""),
        };
        let pre = if let Value::Object(r) = *obj {
            let o = self.heap.get(r);
            Some((r, o.shape, o.proto.map_or(u32::MAX, |p| p.0), o.slots.len(), o.is_proto, matches!(o.kind, ObjectKind::Array(_))))
        } else {
            None
        };
        self.set(obj, Rc::clone(&key), val, strict)?;
        if let Some((r, old_shape, old_proto, old_len, was_proto, is_arr)) = pre
            && old_shape != DICT_SHAPE
            && !was_proto
            && !is_arr
            && key.as_ref() != "prototype"
        {
            let new_shape = self.heap.get(r).shape;
            let new_len = self.heap.get(r).slots.len();
            if new_shape == old_shape {
                if let Some((slot_idx, attrs, Slot::Data(_))) = self.heap.get_prop_slot(r, &key)
                    && attrs.writable
                    && slot_idx <= u16::MAX as u32
                {
                    code.prop_ic[ic_idx].set(PropIc {
                        shape: old_shape.0,
                        proto: old_proto,
                        aux: 0,
                        epoch: 0,
                        slot: slot_idx as u16,
                        kind: PROP_IC_OWN_WRITABLE,
                    });
                }
            } else if new_shape != DICT_SHAPE && new_len == old_len + 1 {
                code.prop_ic[ic_idx].set(PropIc {
                    shape: old_shape.0,
                    proto: old_proto,
                    aux: new_shape.0,
                    epoch: self.heap.proto_epoch,
                    slot: old_len as u16,
                    kind: PROP_IC_TRANSITION,
                });
            }
        }
        Ok(())
    }

    #[inline(never)]
    fn op_define_field_ic(&mut self, o: ObjRef, code: &FunctionCode, ic_idx: usize, idx: u32, v: Value) -> Result<(), Value> {
        let key = match &code.consts[idx as usize] {
            Value::String(s) => Rc::clone(s),
            _ => Rc::from(""),
        };
        if &*key == "__proto__" {
            match v {
                Value::Object(p) => self.heap.set_proto(o, Some(p)),
                Value::Null => self.heap.set_proto(o, None),
                _ => {}
            }
            return Ok(());
        }
        let old_shape = self.heap.get(o).shape;
        let old_len = self.heap.get(o).slots.len();
        let is_arr = matches!(self.heap.get(o).kind, ObjectKind::Array(_));
        self.define(o, key, v);
        if old_shape != DICT_SHAPE && !is_arr && !self.heap.get(o).is_proto {
            let new_shape = self.heap.get(o).shape;
            if new_shape != DICT_SHAPE && new_shape != old_shape && self.heap.get(o).slots.len() == old_len + 1 {
                code.prop_ic[ic_idx].set(PropIc {
                    shape: old_shape.0,
                    proto: 0,
                    aux: new_shape.0,
                    epoch: 0,
                    slot: old_len as u16,
                    kind: PROP_IC_TRANSITION,
                });
            }
        }
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn op_uninit_this_error(&mut self) -> Result<(), Value> {
        Err(self.reference_error("Must call super constructor in derived class before accessing 'this' or returning from derived constructor"))
    }

    #[cold]
    #[inline(never)]
    fn op_derived_return(&mut self, result: Value, this_val: Value) -> Result<Value, Value> {
        if matches!(result, Value::Object(_)) {
            return Ok(result);
        }
        if matches!(result, Value::Undefined) {
            if matches!(this_val, Value::Empty) {
                return Err(self.reference_error("Must call super constructor in derived class before accessing 'this' or returning from derived constructor"));
            }
            return Ok(this_val);
        }
        Err(self.type_error("Derived constructors may only return object or undefined"))
    }

    fn set_closure_home(&mut self, fn_obj: ObjRef, home: ObjRef) {
        if let ObjectKind::Closure { home: h, .. } = &mut self.heap.get_mut(fn_obj).kind {
            *h = Some(home);
        }
    }

    fn define_class_accessor(&mut self, o: ObjRef, key: Rc<str>, get: Option<ObjRef>, set: Option<ObjRef>) {
        let (mut g, mut s) = (None, None);
        if let Some(Property { slot: Slot::Accessor { get, set }, .. }) = self.heap.get_prop(o, &key) {
            g = get;
            s = set;
        }
        let slot = Slot::Accessor { get: get.or(g), set: set.or(s) };
        self.heap.insert_prop(o, key, Property { slot, enumerable: false, writable: true, configurable: true });
    }

    fn super_base(&mut self, fi: usize) -> Result<ObjRef, Value> {
        let home = self.frames[fi].home.ok_or_else(|| self.type_error("Invalid 'super' reference"))?;
        self.heap.get(home).proto.ok_or_else(|| self.type_error("Cannot read properties of null (super)"))
    }

    fn set_super(&mut self, fi: usize, key: Rc<str>, v: Value, strict: bool) -> Result<(), Value> {
        let receiver = self.frames[fi].this.clone();
        if matches!(receiver, Value::Empty) {
            self.op_uninit_this_error()?;
        }
        let base = self.super_base(fi)?;
        // Check prototype chain starting at `base` for an accessor setter.
        let mut cur = Some(base);
        while let Some(o) = cur {
            if let Some(Slot::Accessor { set, .. }) = self.own_slot(o, &key) {
                return match set {
                    Some(s) => {
                        self.call(&Value::Object(s), receiver, &[v])?;
                        Ok(())
                    }
                    None if strict => Err(self.type_error(&format!("Cannot set property {key} which has only a getter"))),
                    None => Ok(()),
                };
            }
            cur = self.heap.get(o).proto;
        }
        // Otherwise define/set on `receiver`.
        self.set(&receiver, key, v, strict)
    }

    fn brand_id(v: &Value) -> u64 {
        match v {
            Value::Number(n) => *n as u64,
            _ => 0,
        }
    }

    #[cold]
    #[inline(never)]
    fn op_inc_local_slow(&mut self, at: usize, delta: f64) -> Result<(), Value> {
        let cur = self.stack[at].clone();
        match self.to_numeric(&cur)? {
            Value::BigInt(b) => {
                let step = crate::bigint::BigInt::one();
                let next = if delta >= 0.0 { b.add(&step) } else { b.sub(&step) };
                self.stack[at] = Value::BigInt(Rc::new(next));
            }
            Value::Number(n) => self.stack[at] = Value::Number(n + delta),
            _ => unreachable!(),
        }
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn op_update_local_slow(&mut self, at: usize, inc: bool, prefix: bool) -> Result<(), Value> {
        let cur = self.stack[at].clone();
        match self.to_numeric(&cur)? {
            Value::BigInt(b) => {
                let step = crate::bigint::BigInt::one();
                let next = Rc::new(if inc { b.add(&step) } else { b.sub(&step) });
                self.stack[at] = Value::BigInt(Rc::clone(&next));
                self.stack.push(Value::BigInt(if prefix { next } else { b }));
            }
            Value::Number(old) => {
                let new = if inc { old + 1.0 } else { old - 1.0 };
                self.stack[at] = Value::Number(new);
                self.stack.push(Value::Number(if prefix { new } else { old }));
            }
            _ => unreachable!(),
        }
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn op_add_local_val_slow(&mut self, at: usize, rhs: &Value) -> Result<(), Value> {
        let lhs = self.stack[at].clone();
        let res = match (&lhs, rhs) {
            (Value::String(x), Value::String(y)) => {
                let mut s = String::with_capacity(x.len() + y.len());
                s.push_str(x);
                s.push_str(y);
                Value::String(Rc::from(s))
            }
            _ => self.add(&lhs, rhs)?,
        };
        self.stack[at] = res;
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn op_add_slow(&mut self, b: Value) -> Result<(), Value> {
        let a = self.stack.pop().unwrap_or(Value::Undefined);
        let r = match (&a, &b) {
            (Value::Number(x), Value::Number(y)) => Value::Number(x + y),
            (Value::String(x), Value::String(y)) => {
                let mut s = String::with_capacity(x.len() + y.len());
                s.push_str(x);
                s.push_str(y);
                Value::String(Rc::from(s))
            }
            _ => self.add(&a, &b)?,
        };
        self.stack.push(r);
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn op_num_binop_rhs_num(&mut self, y: f64, kind: NumBinOp) -> Result<(), Value> {
        let a = self.stack.pop().unwrap_or(Value::Undefined);
        let x = self.to_number(&a)?;
        self.stack.push(Value::Number(kind.apply(x, y)));
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn op_num_binop_slow(&mut self, b: Value, kind: NumBinOp) -> Result<(), Value> {
        let a = self.stack.pop().unwrap_or(Value::Undefined);
        let na = self.to_numeric(&a)?;
        let nb = self.to_numeric(&b)?;
        match (na, nb) {
            (Value::Number(x), Value::Number(y)) => {
                self.stack.push(Value::Number(kind.apply(x, y)));
            }
            (Value::BigInt(x), Value::BigInt(y)) => {
                let res = match kind {
                    NumBinOp::Sub => x.sub(&y),
                    NumBinOp::Mul => x.mul(&y).map_err(|m| self.range_error(m))?,
                    NumBinOp::Div => x.div_rem(&y).map_err(|m| self.range_error(m))?.0,
                    NumBinOp::Mod => x.div_rem(&y).map_err(|m| self.range_error(m))?.1,
                    NumBinOp::Exp => x.pow(&y).map_err(|m| self.range_error(m))?,
                    NumBinOp::Shl => x.shl(&y).map_err(|m| self.range_error(m))?,
                    NumBinOp::Shr => x.shr(&y).map_err(|m| self.range_error(m))?,
                    NumBinOp::UShr => return Err(self.type_error("BigInts have no unsigned right shift, use >> instead")),
                    NumBinOp::BitAnd => x.bit_and(&y),
                    NumBinOp::BitOr => x.bit_or(&y),
                    NumBinOp::BitXor => x.bit_xor(&y),
                };
                self.stack.push(Value::BigInt(Rc::new(res)));
            }
            _ => return Err(self.type_error("Cannot mix BigInt and other types, use explicit conversions")),
        }
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn op_unary_num_slow(&mut self, kind: UnaryNumOp) -> Result<(), Value> {
        let v = self.stack.pop().unwrap_or(Value::Undefined);
        if matches!(kind, UnaryNumOp::Plus) {
            let n = self.to_number(&v)?;
            self.stack.push(Value::Number(n));
            return Ok(());
        }
        match self.to_numeric(&v)? {
            Value::Number(n) => {
                let r = match kind {
                    UnaryNumOp::Neg => -n,
                    UnaryNumOp::Plus | UnaryNumOp::ToNumeric => n,
                    UnaryNumOp::BitNot => !to_int32(n) as f64,
                    UnaryNumOp::Inc => n + 1.0,
                    UnaryNumOp::Dec => n - 1.0,
                };
                self.stack.push(Value::Number(r));
            }
            Value::BigInt(b) => {
                let r = match kind {
                    UnaryNumOp::Neg => Rc::new(b.neg()),
                    UnaryNumOp::ToNumeric => b,
                    UnaryNumOp::BitNot => Rc::new(b.bit_not()),
                    UnaryNumOp::Inc => Rc::new(b.add(&crate::bigint::BigInt::one())),
                    UnaryNumOp::Dec => Rc::new(b.sub(&crate::bigint::BigInt::one())),
                    UnaryNumOp::Plus => unreachable!(),
                };
                self.stack.push(Value::BigInt(r));
            }
            _ => unreachable!(),
        }
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn op_eq_stack(&mut self, invert: bool) -> Result<(), Value> {
        let b = self.stack.pop().unwrap_or(Value::Undefined);
        let a = self.stack.pop().unwrap_or(Value::Undefined);
        let r = if invert { self.op_loose_neq(&a, &b)? } else { self.op_loose_eq(&a, &b)? };
        self.stack.push(r);
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn op_cmp_slow(&mut self, b: Value, kind: CmpOp) -> Result<(), Value> {
        let a = self.stack.pop().unwrap_or(Value::Undefined);
        let r = match kind {
            CmpOp::Lt => self.compare(&a, &b, true)? == Some(true),
            CmpOp::Gt => self.compare(&b, &a, false)? == Some(true),
            CmpOp::LtEq => self.compare(&b, &a, false)? == Some(false),
            CmpOp::GtEq => self.compare(&a, &b, true)? == Some(false),
        };
        self.stack.push(Value::Bool(r));
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn op_not_lt_slow(&mut self, at: usize, rhs: &Value, is_lte: bool) -> Result<bool, Value> {
        let lhs = self.stack[at].clone();
        if is_lte {
            Ok(self.compare(rhs, &lhs, false)? != Some(false))
        } else {
            Ok(self.compare(&lhs, rhs, true)? != Some(true))
        }
    }

    #[cold]
    #[inline(never)]
    fn op_load_global_slow(&mut self, code: &FunctionCode, n: u32) -> Result<(), Value> {
        let key = match &code.consts[n as usize] {
            Value::String(s) => Rc::clone(s),
            _ => Rc::from(""),
        };
        let v = self.load_global(&key)?;
        self.global_ic_fill(code, n, &key);
        self.stack.push(v);
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn op_store_global_slow(&mut self, code: &FunctionCode, n: u32) -> Result<(), Value> {
        let v = self.stack.last().cloned().unwrap_or(Value::Undefined);
        let key = match &code.consts[n as usize] {
            Value::String(s) => Rc::clone(s),
            _ => Rc::from(""),
        };
        self.store_global(Rc::clone(&key), v, code.strict)?;
        self.global_ic_fill(code, n, &key);
        Ok(())
    }

    /// Out-of-line handler for all rare, complex, or allocation-heavy instructions.
    #[inline(never)]
    fn exec_cold_op(&mut self, fi: usize, base: usize, ip: &mut usize, code: &FunctionCode, op: Op) -> Result<ColdAction, Value> {
        let const_name = |i: u32| -> Rc<str> {
            match &code.consts[i as usize] {
                Value::String(s) => Rc::clone(s),
                _ => Rc::from(""),
            }
        };
        let pop = |s: &mut Vec<Value>| s.pop().unwrap_or(Value::Undefined);
        let peek = |s: &Vec<Value>| s.last().cloned().unwrap_or(Value::Undefined);

        match op {
            Op::Dup2 => {
                let n = self.stack.len();
                let a = self.stack[n - 2].clone();
                let b = self.stack[n - 1].clone();
                self.stack.push(a);
                self.stack.push(b);
            }
            Op::Rot3 => {
                let v = pop(&mut self.stack);
                let n = self.stack.len();
                self.stack.insert(n - 2, v);
            }
            Op::Rot4 => {
                let v = pop(&mut self.stack);
                let n = self.stack.len();
                self.stack.insert(n - 3, v);
            }
            Op::LoadLocalChecked(i, n) => {
                let v = self.stack[base + i as usize].clone();
                if matches!(v, Value::Empty) {
                    let msg = format!("Cannot access '{}' before initialization", const_name(n));
                    return Err(self.reference_error(&msg));
                }
                self.stack.push(v);
            }
            Op::StoreLocalChecked(i, n) => {
                if matches!(self.stack[base + i as usize], Value::Empty) {
                    let msg = format!("Cannot access '{}' before initialization", const_name(n));
                    return Err(self.reference_error(&msg));
                }
                self.stack[base + i as usize] = peek(&self.stack);
            }
            Op::LoadCtxChecked(d, i, n) => {
                let c = self.ctx_at(self.frames[fi].ctx, d);
                let v = self.heap.ctx(c).slots[i as usize].clone();
                if matches!(v, Value::Empty) {
                    let msg = format!("Cannot access '{}' before initialization", const_name(n));
                    return Err(self.reference_error(&msg));
                }
                self.stack.push(v);
            }
            Op::StoreCtxChecked(d, i, n) => {
                let c = self.ctx_at(self.frames[fi].ctx, d);
                if matches!(self.heap.ctx(c).slots[i as usize], Value::Empty) {
                    let msg = format!("Cannot access '{}' before initialization", const_name(n));
                    return Err(self.reference_error(&msg));
                }
                let v = peek(&self.stack);
                self.heap.ctx_mut(c).slots[i as usize] = v;
            }
            Op::PushContext(n) => {
                let parent = self.frames[fi].ctx;
                let c = self.heap.alloc_context(n as usize, parent);
                self.frames[fi].ctx = Some(c);
            }
            Op::PopContext => {
                let c = self.frames[fi].ctx;
                self.frames[fi].ctx = c.and_then(|c| self.heap.ctx(c).parent);
            }
            Op::CloneContext => {
                if let Some(c) = self.frames[fi].ctx {
                    self.frames[fi].ctx = Some(self.heap.clone_context(c));
                }
            }
            Op::TypeofGlobal(n) => {
                let key = const_name(n);
                let lex = self.global_lex_index.get(&key).map(|&i| self.global_lex[i as usize].value.clone());
                let v = match lex {
                    Some(Value::Empty) => {
                        return Err(self.reference_error(&format!("Cannot access '{key}' before initialization")));
                    }
                    Some(v) => v,
                    None if self.has_property(self.global, &key)? => self.get(&Value::Object(self.global), &key)?,
                    None => Value::Undefined,
                };
                let t = self.type_of(&v);
                self.stack.push(Value::str(t));
            }
            Op::DeleteGlobal(n) => {
                let key = const_name(n);
                let g = self.global;
                let ok = self.delete_property(g, &key);
                self.stack.push(Value::Bool(ok));
            }
            Op::DeclareVar(n) => {
                let key = const_name(n);
                if self.heap.get_prop_slot(self.global, &key).is_none() {
                    let g = self.global;
                    self.heap.insert_prop(g, key, Property::data(Value::Undefined));
                }
            }
            Op::DeclareLex(n, is_const) => {
                let key = const_name(n);
                if self.global_lex_index.contains_key(&key) {
                    return Err(self.syntax_error(&format!("Identifier '{key}' has already been declared")));
                }
                self.global_lex_index.insert(key, self.global_lex.len() as u32);
                self.global_lex.push(GlobalLex { value: Value::Empty, is_const });
                self.lex_epoch += 1;
            }
            Op::InitGlobalLex(n) => {
                let v = peek(&self.stack);
                if let Some(&i) = self.global_lex_index.get(&const_name(n)) {
                    self.global_lex[i as usize].value = v;
                }
            }
            Op::ThrowConstAssign(n) => {
                return Err(self.type_error(&format!("Assignment to constant variable '{}'.", const_name(n))));
            }
            Op::RestArgs(i) => {
                let rest: Vec<Value> = self.frames[fi].args.iter().skip(i as usize).cloned().collect();
                let a = self.new_array(rest);
                self.stack.push(a);
            }
            Op::CreateArguments => {
                let args = self.frames[fi].args.clone();
                let o = self.heap.alloc(Object::new(Some(self.realm.object_proto), ObjectKind::Ordinary));
                let len = args.len();
                for (i, a) in args.into_iter().enumerate() {
                    self.heap.insert_prop(o, Rc::from(i.to_string()), Property::data(a));
                }
                self.heap.insert_prop(o, Rc::from("length"), Property::hidden(Value::Number(len as f64)));
                self.stack.push(Value::Object(o));
            }
            Op::DeleteProp(n) => {
                let o = pop(&mut self.stack);
                let key = Value::String(const_name(n));
                let r = match o {
                    Value::Object(r) => self.delete_key(r, &key)?,
                    _ => true,
                };
                self.stack.push(Value::Bool(r));
            }
            Op::DeleteElem => {
                let k = pop(&mut self.stack);
                let o = pop(&mut self.stack);
                let r = match o {
                    Value::Object(r) => self.delete_key(r, &k)?,
                    _ => true,
                };
                self.stack.push(Value::Bool(r));
            }
            Op::RequireObjectCoercible => {
                if self.stack.last().is_some_and(Value::is_nullish) {
                    let v = peek(&self.stack);
                    let s = self.display(&v);
                    return Err(self.type_error(&format!("Cannot destructure '{s}' as it is {s}.")));
                }
            }
            Op::ArrayPushHole => {
                if let Some(Value::Object(a)) = self.stack.last()
                    && let ObjectKind::Array(el) = &mut self.heap.get_mut(*a).kind
                {
                    el.push(Value::Empty);
                }
            }
            Op::ArrayPushSpread => {
                let src = pop(&mut self.stack);
                let items = self.iterate_to_vec(&src)?;
                if let Some(Value::Object(a)) = self.stack.last()
                    && let ObjectKind::Array(el) = &mut self.heap.get_mut(*a).kind
                {
                    el.extend(items);
                }
            }
            Op::DefineComputed => {
                let v = pop(&mut self.stack);
                let k = pop(&mut self.stack);
                if let Some(Value::Object(o)) = self.stack.last().cloned() {
                    if let Value::Symbol(sym) = k {
                        self.define_sym(o, sym, v);
                    } else {
                        let key = self.to_property_key(&k)?;
                        self.define(o, key, v);
                    }
                }
            }
            Op::DefineGetter(_) | Op::DefineSetter(_) | Op::DefineGetterComputed | Op::DefineSetterComputed => {
                let f = pop(&mut self.stack).as_object();
                let is_get = matches!(op, Op::DefineGetter(_) | Op::DefineGetterComputed);
                match op {
                    Op::DefineGetter(n) | Op::DefineSetter(n) => {
                        let key = const_name(n);
                        if let Some(Value::Object(o)) = self.stack.last().cloned() {
                            self.define_accessor(o, key, if is_get { f } else { None }, if is_get { None } else { f });
                        }
                    }
                    _ => {
                        let k = pop(&mut self.stack);
                        if let Some(Value::Object(o)) = self.stack.last().cloned() {
                            if let Value::Symbol(sym) = k {
                                self.define_sym_accessor(o, sym, if is_get { f } else { None }, if is_get { None } else { f }, true);
                            } else {
                                let key = self.to_property_key(&k)?;
                                self.define_accessor(o, key, if is_get { f } else { None }, if is_get { None } else { f });
                            }
                        }
                    }
                }
            }
            Op::CopyDataProps => {
                let src = pop(&mut self.stack);
                if let Some(Value::Object(o)) = self.stack.last().cloned() {
                    self.copy_data_props(o, &src, &[])?;
                }
            }
            Op::ObjectRest(n) => {
                let mut keys = Vec::with_capacity(n as usize);
                for _ in 0..n {
                    let k = pop(&mut self.stack);
                    keys.push(self.to_property_key(&k)?);
                }
                let src = pop(&mut self.stack);
                let o = self.new_object();
                if let Value::Object(r) = o {
                    self.copy_data_props(r, &src, &keys)?;
                }
                self.stack.push(o);
            }
            Op::Closure(i) => {
                let fcode = Rc::clone(&code.functions[i as usize]);
                let ctx = self.frames[fi].ctx;
                let (this, home) = if fcode.is_arrow {
                    (Some(self.frames[fi].this.clone()), self.frames[fi].home)
                } else {
                    (None, None)
                };
                let f = self.make_closure(fcode, ctx, this, home);
                self.stack.push(Value::Object(f));
            }
            Op::NewRegExp(p, f) => {
                let pat = const_name(p);
                let fl = const_name(f);
                let re = self.new_regexp(&pat, &fl, None)?;
                self.stack.push(Value::Object(re));
            }
            Op::NewTarget => {
                let nt = self.frames[fi].new_target.map(Value::Object).unwrap_or(Value::Undefined);
                self.stack.push(nt);
            }
            Op::DefineClass { has_super, ctor } => {
                let (ctor_proto, proto_proto) = if has_super {
                    let sup = pop(&mut self.stack);
                    match sup {
                        Value::Null => (self.realm.function_proto, None),
                        Value::Object(s) => {
                            let is_ctor = match &self.heap.get(s).kind {
                                ObjectKind::Closure { code, .. } => code.is_constructor,
                                ObjectKind::Native { ctor, .. } => *ctor,
                                ObjectKind::Bound { .. } => true,
                                _ => false,
                            };
                            if !is_ctor {
                                let name = self.display(&sup);
                                return Err(self.type_error(&format!("Class extends value {name} is not a constructor or null")));
                            }
                            let sp = match self.get(&Value::Object(s), "prototype")? {
                                Value::Object(p) => Some(p),
                                Value::Null => None,
                                _ => {
                                    return Err(self.type_error("Class extends value does not have valid prototype property"));
                                }
                            };
                            (s, sp)
                        }
                        _ => {
                            let name = self.display(&sup);
                            return Err(self.type_error(&format!("Class extends value {name} is not a constructor or null")));
                        }
                    }
                } else {
                    (self.realm.function_proto, Some(self.realm.object_proto))
                };
                let fcode = Rc::clone(&code.functions[ctor as usize]);
                let ctx = self.frames[fi].ctx;
                let proto = self.heap.alloc(Object::new(proto_proto, ObjectKind::Ordinary));
                let cls = self.make_closure(fcode, ctx, None, Some(proto));
                self.heap.set_proto(cls, Some(ctor_proto));
                self.heap.insert_prop(proto, Rc::from("constructor"), Property::hidden(Value::Object(cls)));
                self.heap.insert_prop(
                    cls,
                    Rc::from("prototype"),
                    Property { slot: Slot::Data(Value::Object(proto)), enumerable: false, writable: false, configurable: false },
                );
                self.stack.push(Value::Object(cls));
                self.stack.push(Value::Object(proto));
            }
            Op::SetClassFieldInit => {
                let init_fn = pop(&mut self.stack).as_object();
                let n = self.stack.len();
                if n >= 2
                    && let Value::Object(cls) = self.stack[n - 2]
                    && let ObjectKind::Closure { field_init, .. } = &mut self.heap.get_mut(cls).kind
                {
                    *field_init = init_fn;
                }
            }
            Op::DefineMethod(n) => {
                let f = pop(&mut self.stack);
                let key = const_name(n);
                if let Some(Value::Object(o)) = self.stack.last().cloned() {
                    if let Value::Object(fo) = f {
                        self.set_closure_home(fo, o);
                    }
                    self.heap.insert_prop(o, key, Property::hidden(f));
                }
            }
            Op::DefineMethodComputed => {
                let f = pop(&mut self.stack);
                let k = pop(&mut self.stack);
                if let Some(Value::Object(o)) = self.stack.last().cloned() {
                    if let Value::Object(fo) = f {
                        self.set_closure_home(fo, o);
                    }
                    if let Value::Symbol(sym) = k {
                        self.define_sym_hidden(o, sym, f);
                    } else {
                        let key = self.to_property_key(&k)?;
                        self.heap.insert_prop(o, key, Property::hidden(f));
                    }
                }
            }
            Op::DefineClassAccessor { name, is_get } => {
                let f = pop(&mut self.stack).as_object();
                let key = const_name(name);
                if let Some(Value::Object(o)) = self.stack.last().cloned() {
                    if let Some(fo) = f {
                        self.set_closure_home(fo, o);
                    }
                    self.define_class_accessor(o, key, if is_get { f } else { None }, if is_get { None } else { f });
                }
            }
            Op::DefineClassAccessorComputed(is_get) => {
                let f = pop(&mut self.stack).as_object();
                let k = pop(&mut self.stack);
                if let Some(Value::Object(o)) = self.stack.last().cloned() {
                    if let Some(fo) = f {
                        self.set_closure_home(fo, o);
                    }
                    if let Value::Symbol(sym) = k {
                        self.define_sym_accessor(o, sym, if is_get { f } else { None }, if is_get { None } else { f }, false);
                    } else {
                        let key = self.to_property_key(&k)?;
                        self.define_class_accessor(o, key, if is_get { f } else { None }, if is_get { None } else { f });
                    }
                }
            }
            Op::SetHomeObject => {
                let n = self.stack.len();
                if n >= 2
                    && let (Value::Object(home), Value::Object(fo)) = (&self.stack[n - 2], &self.stack[n - 1])
                {
                    let (home, fo) = (*home, *fo);
                    self.set_closure_home(fo, home);
                }
            }
            Op::SuperCall(_) | Op::SuperCallSpread => {
                let args = match op {
                    Op::SuperCall(argc) => self.take_call_args(argc as usize),
                    _ => {
                        let a = pop(&mut self.stack);
                        self.array_values(&a)
                    }
                };
                let callee = self.frames[fi].callee.ok_or_else(|| self.type_error("Invalid super() call"))?;
                let super_ctor = self.heap.get(callee).proto.ok_or_else(|| self.type_error("Super constructor is not a constructor"))?;
                let nt = self.frames[fi].new_target.unwrap_or(callee);
                self.frames[fi].ip = *ip;
                match self.prepare_construct(Value::Object(super_ctor), args, nt, false)? {
                    Some(v) => self.stack.push(v),
                    None => return Ok(ColdAction::SwitchFrame),
                }
            }
            Op::BindThis => {
                let val = pop(&mut self.stack);
                if !matches!(self.frames[fi].this, Value::Empty) {
                    return Err(self.reference_error("Super constructor may only be called once"));
                }
                self.frames[fi].this = val.clone();
                self.frames[fi].construct = val.as_object();
                if let Some(callee) = self.frames[fi].callee
                    && let ObjectKind::Closure { field_init: Some(init_fn), .. } = self.heap.get(callee).kind
                {
                    self.call(&Value::Object(init_fn), val.clone(), &[])?;
                }
                self.stack.push(val);
            }
            Op::GetSuperProp(n) => {
                let receiver = self.frames[fi].this.clone();
                if matches!(receiver, Value::Empty) {
                    self.op_uninit_this_error()?;
                }
                let base = self.super_base(fi)?;
                let key = const_name(n);
                let v = self.get_from(base, &key, &receiver)?;
                self.stack.push(v);
            }
            Op::GetSuperElem => {
                let k = pop(&mut self.stack);
                let receiver = self.frames[fi].this.clone();
                if matches!(receiver, Value::Empty) {
                    self.op_uninit_this_error()?;
                }
                let base = self.super_base(fi)?;
                let key = self.to_property_key(&k)?;
                let v = self.get_from(base, &key, &receiver)?;
                self.stack.push(v);
            }
            Op::SetSuperProp(n) => {
                let v = pop(&mut self.stack);
                let key = const_name(n);
                self.set_super(fi, key, v.clone(), code.strict)?;
                self.stack.push(v);
            }
            Op::SetSuperElem => {
                let v = pop(&mut self.stack);
                let k = pop(&mut self.stack);
                let key = self.to_property_key(&k)?;
                self.set_super(fi, key, v.clone(), code.strict)?;
                self.stack.push(v);
            }
            Op::NewPrivateBrand => {
                let id = self.next_brand;
                self.next_brand += 1;
                self.stack.push(Value::Number(id as f64));
            }
            Op::DefinePrivateField(n) => {
                let val = pop(&mut self.stack);
                let brand = Self::brand_id(&pop(&mut self.stack));
                let key = const_name(n);
                let Some(Value::Object(o)) = self.stack.last().cloned() else {
                    return Err(self.type_error("Cannot define private field on non-object"));
                };
                let map = self.heap.get_mut(o).private.get_or_insert_with(HashMap::new);
                if map.contains_key(&(brand, Rc::clone(&key))) {
                    return Err(self.type_error(&format!("Cannot initialize private field #{key} twice on the same object")));
                }
                map.insert((brand, key), Slot::Data(val));
            }
            Op::DefinePrivateAccessor { name, is_get } => {
                let f = pop(&mut self.stack).as_object();
                let brand = Self::brand_id(&pop(&mut self.stack));
                let key = const_name(name);
                let Some(Value::Object(o)) = self.stack.last().cloned() else {
                    return Err(self.type_error("Cannot define private accessor on non-object"));
                };
                let map = self.heap.get_mut(o).private.get_or_insert_with(HashMap::new);
                let (mut g, mut s) = (None, None);
                if let Some(Slot::Accessor { get, set }) = map.get(&(brand, Rc::clone(&key))) {
                    g = *get;
                    s = *set;
                }
                map.insert(
                    (brand, key),
                    Slot::Accessor {
                        get: if is_get { f.or(g) } else { g },
                        set: if !is_get { f.or(s) } else { s },
                    },
                );
            }
            Op::GetPrivate(n) => {
                let brand = Self::brand_id(&pop(&mut self.stack));
                let obj = pop(&mut self.stack);
                let key = const_name(n);
                let Value::Object(o) = obj else {
                    return Err(self.type_error(&format!("Cannot read private member #{key} from an object whose class did not declare it")));
                };
                let slot = self.heap.get(o).private.as_ref().and_then(|m| m.get(&(brand, Rc::clone(&key)))).cloned();
                match slot {
                    Some(Slot::Data(v)) => self.stack.push(v),
                    Some(Slot::Accessor { get: Some(g), .. }) => {
                        let v = self.call(&Value::Object(g), Value::Object(o), &[])?;
                        self.stack.push(v);
                    }
                    Some(Slot::Accessor { get: None, .. }) => {
                        return Err(self.type_error(&format!("Private accessor #{key} was defined without a getter")));
                    }
                    None => {
                        return Err(self.type_error(&format!("Cannot read private member #{key} from an object whose class did not declare it")));
                    }
                }
            }
            Op::SetPrivate(n) => {
                let val = pop(&mut self.stack);
                let brand = Self::brand_id(&pop(&mut self.stack));
                let obj = pop(&mut self.stack);
                let key = const_name(n);
                let Value::Object(o) = obj else {
                    return Err(self.type_error(&format!("Cannot write private member #{key} to an object whose class did not declare it")));
                };
                let slot = self.heap.get(o).private.as_ref().and_then(|m| m.get(&(brand, Rc::clone(&key)))).cloned();
                match slot {
                    Some(Slot::Data(_)) => {
                        if let Some(map) = &mut self.heap.get_mut(o).private {
                            map.insert((brand, key), Slot::Data(val.clone()));
                        }
                        self.stack.push(val);
                    }
                    Some(Slot::Accessor { set: Some(s), .. }) => {
                        self.call(&Value::Object(s), Value::Object(o), std::slice::from_ref(&val))?;
                        self.stack.push(val);
                    }
                    Some(Slot::Accessor { set: None, .. }) => {
                        return Err(self.type_error(&format!("Private accessor #{key} was defined without a setter")));
                    }
                    None => {
                        return Err(self.type_error(&format!("Cannot write private member #{key} to an object whose class did not declare it")));
                    }
                }
            }
            Op::HasPrivate(n) => {
                let brand = Self::brand_id(&pop(&mut self.stack));
                let obj = pop(&mut self.stack);
                let key = const_name(n);
                let Value::Object(o) = obj else {
                    return Err(self.type_error("Cannot use 'in' operator to search for private field in non-object"));
                };
                let has = self.heap.get(o).private.as_ref().is_some_and(|m| m.contains_key(&(brand, key)));
                self.stack.push(Value::Bool(has));
            }
            Op::CallSpread => {
                let a = pop(&mut self.stack);
                let args = self.array_values(&a);
                let this = pop(&mut self.stack);
                let callee = pop(&mut self.stack);
                self.frames[fi].ip = *ip;
                match self.prepare_call(callee, this, args, false)? {
                    Some(v) => self.stack.push(v),
                    None => return Ok(ColdAction::SwitchFrame),
                }
            }
            Op::New(_) | Op::NewSpread => {
                let args = match op {
                    Op::New(argc) => self.take_call_args(argc as usize),
                    _ => {
                        let a = pop(&mut self.stack);
                        self.array_values(&a)
                    }
                };
                let callee = pop(&mut self.stack);
                self.frames[fi].ip = *ip;
                let Some(nt) = callee.as_object() else {
                    let s = self.display(&callee);
                    return Err(self.type_error(&format!("{s} is not a constructor")));
                };
                match self.prepare_construct(callee, args, nt, false)? {
                    Some(v) => self.stack.push(v),
                    None => return Ok(ColdAction::SwitchFrame),
                }
            }
            Op::TypeOf => {
                let v = pop(&mut self.stack);
                let t = self.type_of(&v);
                self.stack.push(Value::str(t));
            }
            Op::ConcatN(n) => {
                let at = self.stack.len() - n as usize;
                let parts = self.stack.split_off(at);
                let mut s = String::new();
                for p in &parts {
                    let t = self.to_string(p)?;
                    s.push_str(&t);
                }
                self.stack.push(Value::String(Rc::from(s)));
            }
            Op::In => {
                let b = pop(&mut self.stack);
                let a = pop(&mut self.stack);
                let r = self.op_in(&a, &b)?;
                self.stack.push(r);
            }
            Op::InstanceOf => {
                let b = pop(&mut self.stack);
                let a = pop(&mut self.stack);
                let r = self.op_instance_of(&a, &b)?;
                self.stack.push(r);
            }
            Op::Throw => {
                let v = pop(&mut self.stack);
                return Err(v);
            }
            Op::EnterTry(t) => {
                let h = Handler { target: t as usize, stack_len: self.stack.len(), ctx: self.frames[fi].ctx };
                self.frames[fi].handlers.push(h);
            }
            Op::ExitTry => {
                self.frames[fi].handlers.pop();
            }
            Op::GetIterator => {
                let v = pop(&mut self.stack);
                let it = self.get_iterator(&v)?;
                self.stack.push(it);
            }
            Op::ForInPrepare => {
                let v = pop(&mut self.stack);
                let it = self.for_in_iterator(&v)?;
                self.stack.push(it);
            }
            Op::IterNext(t) => {
                let it = peek(&self.stack);
                match self.iter_next(&it)? {
                    Some(v) => self.stack.push(v),
                    None => *ip = t as usize,
                }
            }
            Op::IterStep => {
                let it = peek(&self.stack);
                let v = self.iter_next(&it)?.unwrap_or(Value::Undefined);
                self.stack.push(v);
            }
            Op::IterRest => {
                let it = peek(&self.stack);
                let mut rest = Vec::new();
                while let Some(v) = self.iter_next(&it)? {
                    rest.push(v);
                }
                let a = self.new_array(rest);
                self.stack.push(a);
            }
            Op::Yield => {
                let v = pop(&mut self.stack);
                self.frames[fi].ip = *ip;
                return Ok(ColdAction::Yield(v));
            }
            Op::Await => {
                let v = pop(&mut self.stack);
                self.frames[fi].ip = *ip;
                return Ok(ColdAction::Await(v));
            }
            Op::GetAsyncIterator => {
                let v = pop(&mut self.stack);
                let it = self.get_async_iterator(&v)?;
                self.stack.push(it);
            }
            Op::AsyncIterNext => {
                let it = pop(&mut self.stack);
                let p = self.async_iter_next(&it)?;
                self.stack.push(p);
            }
            Op::ImportModule(n) => {
                let spec = const_name(n);
                let referrer = self.frames[fi].code.module_url.clone();
                let ns = self.load_module(referrer.as_deref(), &spec)?;
                self.stack.push(Value::Object(ns));
            }
            Op::DynamicImport => {
                let spec_val = pop(&mut self.stack);
                let referrer = self.frames[fi].code.module_url.clone();
                let p = self.new_promise(None);
                match self.to_string(&spec_val).and_then(|spec| self.load_module(referrer.as_deref(), &spec)) {
                    Ok(ns) => self.resolve_promise(p, Value::Object(ns))?,
                    Err(e) => self.reject_promise(p, e),
                }
                self.stack.push(Value::Object(p));
            }
            Op::ImportMeta => {
                let url = self.frames[fi].code.module_url.clone().unwrap_or_else(|| Rc::from(""));
                let meta = self.module_meta_object(&url);
                self.stack.push(Value::Object(meta));
            }
            Op::ExportStar => {
                let src = pop(&mut self.stack);
                let dst = pop(&mut self.stack);
                if let (Value::Object(d), Value::Object(s)) = (dst, src) {
                    let keys = self.own_keys(s, true);
                    for k in keys {
                        if &*k == "default" || self.heap.get_prop_slot(d, &k).is_some() {
                            continue;
                        }
                        if let Some(prop) = self.heap.get_prop(s, &k) {
                            self.heap.insert_prop(d, k, prop);
                        }
                    }
                }
            }
            Op::Debugger => {}
            _ => unreachable!("hot op dispatched to exec_cold_op"),
        }
        Ok(ColdAction::Continue)
    }

    // -----------------------------------------------------------------------
    // Object creation

    pub fn new_object(&mut self) -> Value {
        Value::Object(self.heap.alloc(Object::new(Some(self.realm.object_proto), ObjectKind::Ordinary)))
    }

    pub fn new_array(&mut self, items: Vec<Value>) -> Value {
        Value::Object(self.heap.alloc(Object::new(Some(self.realm.array_proto), ObjectKind::Array(items))))
    }

    pub fn new_regexp(&mut self, pattern: &str, flags: &str, proto: Option<ObjRef>) -> Result<ObjRef, Value> {
        let compiled = match crate::regexp::CompiledRegExp::compile(pattern, flags) {
            Ok(c) => c,
            Err(msg) => return Err(self.syntax_error(&msg)),
        };
        let p = proto.unwrap_or(self.realm.regexp_proto);
        let o = self.heap.alloc(Object::new(Some(p), ObjectKind::RegExp(Rc::new(compiled))));
        self.heap.insert_prop(
            o,
            Rc::from("lastIndex"),
            Property { slot: Slot::Data(Value::Number(0.0)), enumerable: false, writable: true, configurable: false },
        );
        Ok(o)
    }

    fn make_closure(&mut self, code: Rc<FunctionCode>, ctx: Option<CtxRef>, this: Option<Value>, home: Option<ObjRef>) -> ObjRef {
        let len = code.length as f64;
        let name = code.name.clone();
        let f = self.heap.alloc(Object::new(
            Some(self.realm.function_proto),
            ObjectKind::Closure { code, ctx, this, home, field_init: None },
        ));
        self.heap.insert_prop(f, Rc::from("length"), Property { slot: Slot::Data(Value::Number(len)), enumerable: false, writable: false, configurable: true });
        self.heap.insert_prop(f, Rc::from("name"), Property { slot: Slot::Data(Value::String(name)), enumerable: false, writable: false, configurable: true });
        f
    }

    /// Creates a constructor's `prototype` object the first time it is needed.
    fn ensure_prototype(&mut self, f: ObjRef) {
        let needs = match &self.heap.get(f).kind {
            ObjectKind::Closure { code, .. } => code.is_constructor && self.heap.get_prop_slot(f, "prototype").is_none(),
            _ => false,
        };
        if needs {
            let p = self.heap.alloc(Object::new(Some(self.realm.object_proto), ObjectKind::Ordinary));
            self.heap.insert_prop(p, Rc::from("constructor"), Property::hidden(Value::Object(f)));
            self.heap.insert_prop(
                f,
                Rc::from("prototype"),
                Property { slot: Slot::Data(Value::Object(p)), enumerable: false, writable: true, configurable: false },
            );
        }
    }

    /// Defines an own enumerable data property (CreateDataProperty).
    pub fn define(&mut self, o: ObjRef, key: Rc<str>, v: Value) {
        if let ObjectKind::Array(el) = &mut self.heap.get_mut(o).kind
            && let Some(i) = array_index(&key)
        {
            if i >= el.len() {
                el.resize(i + 1, Value::Empty);
            }
            el[i] = v;
            return;
        }
        self.heap.insert_prop(o, key, Property::data(v));
    }

    pub fn define_hidden(&mut self, o: ObjRef, key: &str, v: Value) {
        self.heap.insert_prop(o, Rc::from(key), Property::hidden(v));
    }

    /// Creates a closure-capturing host function object callable from JS.
    pub fn new_host_fn<F>(&mut self, name: &str, len: u32, f: F) -> ObjRef
    where
        F: Fn(&mut Vm, Value, &[Value], Option<ObjRef>) -> Result<Value, Value> + 'static,
    {
        self.alloc_host_fn(name, len, HostClosure(Rc::new(f)), false)
    }

    /// Creates a closure-capturing host constructor callable with or without `new`.
    pub fn new_host_ctor<F>(&mut self, name: &str, len: u32, f: F) -> ObjRef
    where
        F: Fn(&mut Vm, Value, &[Value], Option<ObjRef>) -> Result<Value, Value> + 'static,
    {
        self.alloc_host_fn(name, len, HostClosure(Rc::new(f)), true)
    }

    fn alloc_host_fn(&mut self, name: &str, len: u32, f: HostClosure, ctor: bool) -> ObjRef {
        let o = self.heap.alloc(Object::new(Some(self.realm.function_proto), ObjectKind::HostFn { f, ctor }));
        let ro = |v| Property { slot: Slot::Data(v), enumerable: false, writable: false, configurable: true };
        self.heap.insert_prop(o, Rc::from("length"), ro(Value::Number(len as f64)));
        self.heap.insert_prop(o, Rc::from("name"), ro(Value::str(name)));
        o
    }

    pub fn define_host_fn<F>(&mut self, target: ObjRef, name: &str, len: u32, f: F)
    where
        F: Fn(&mut Vm, Value, &[Value], Option<ObjRef>) -> Result<Value, Value> + 'static,
    {
        let m = self.new_host_fn(name, len, f);
        self.define_hidden(target, name, Value::Object(m));
    }

    pub fn define_host_accessor(&mut self, target: ObjRef, name: &str, get: Option<ObjRef>, set: Option<ObjRef>) {
        self.heap.insert_prop(
            target,
            Rc::from(name),
            Property { slot: Slot::Accessor { get, set }, enumerable: true, writable: false, configurable: true },
        );
    }

    fn define_accessor(&mut self, o: ObjRef, key: Rc<str>, get: Option<ObjRef>, set: Option<ObjRef>) {
        let (mut g, mut s) = (None, None);
        if let Some(Property { slot: Slot::Accessor { get, set }, .. }) = self.heap.get_prop(o, &key) {
            g = get;
            s = set;
        }
        let slot = Slot::Accessor { get: get.or(g), set: set.or(s) };
        self.heap.insert_prop(o, key, Property { slot, enumerable: true, writable: true, configurable: true });
    }

    fn copy_data_props(&mut self, target: ObjRef, src: &Value, exclude: &[Rc<str>]) -> Result<(), Value> {
        let Value::Object(s) = src else {
            if let Value::String(st) = src {
                for (i, c) in st.chars().enumerate() {
                    self.define(target, Rc::from(i.to_string()), Value::String(Rc::from(c.to_string())));
                }
            }
            return Ok(());
        };
        for key in self.own_keys(*s, true) {
            if exclude.contains(&key) {
                continue;
            }
            let v = self.get(src, &key)?;
            self.define(target, key, v);
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Property access

    fn own_slot(&self, o: ObjRef, key: &str) -> Option<Slot> {
        let obj = self.heap.get(o);
        match &obj.kind {
            ObjectKind::Array(el) => {
                if key == "length" {
                    return Some(Slot::Data(Value::Number(el.len() as f64)));
                }
                if let Some(i) = array_index(key) {
                    return el.get(i).filter(|v| !matches!(v, Value::Empty)).cloned().map(Slot::Data);
                }
            }
            ObjectKind::StringBox(s) => {
                if key == "length" {
                    return Some(Slot::Data(Value::Number(utf16_len(s) as f64)));
                }
                if let Some(i) = array_index(key) {
                    return utf16_at(s, i).map(|u| Slot::Data(Value::String(Rc::from(String::from_utf16_lossy(&[u])))));
                }
            }
            ObjectKind::TypedArray { kind, buffer, byte_offset, length } => {
                if let Some(i) = array_index(key) {
                    if i < *length {
                        let v = crate::typed_array::read_typed_element(self, *kind, *buffer, *byte_offset, i);
                        return Some(Slot::Data(v));
                    }
                    return None;
                }
            }
            _ => {}
        }
        self.heap.get_prop_slot(o, key).map(|(_, _, s)| s.clone())
    }

    pub fn get_own_property(&mut self, o: ObjRef, key: &str) -> Option<Property> {
        if key == "prototype" {
            self.ensure_prototype(o);
        }
        if let Some(p) = self.heap.get_prop(o, key) {
            return Some(p);
        }
        let slot = self.own_slot(o, key)?;
        let length_like = key == "length";
        Some(Property { slot, enumerable: !length_like, writable: true, configurable: !length_like })
    }

    pub fn has_property(&mut self, mut o: ObjRef, key: &str) -> Result<bool, Value> {
        loop {
            if matches!(self.heap.get(o).kind, ObjectKind::Proxy(_)) {
                let (target, handler, trap) = self.proxy_trap(o, "has")?;
                if let Some(trap_fn) = trap {
                    let res = self.call(&trap_fn, Value::Object(handler), &[Value::Object(target), Value::str(key)])?;
                    return Ok(res.truthy());
                }
                return self.has_property(target, key);
            }
            if key == "prototype" {
                self.ensure_prototype(o);
            }
            if self.own_slot(o, key).is_some() {
                return Ok(true);
            }
            match self.heap.get(o).proto {
                Some(p) => o = p,
                None => return Ok(false),
            }
        }
    }

    pub fn has_sym_trapped(&mut self, mut o: ObjRef, sym: SymId) -> Result<bool, Value> {
        loop {
            if matches!(self.heap.get(o).kind, ObjectKind::Proxy(_)) {
                let (target, handler, trap) = self.proxy_trap(o, "has")?;
                if let Some(trap_fn) = trap {
                    let res = self.call(&trap_fn, Value::Object(handler), &[Value::Object(target), Value::Symbol(sym)])?;
                    return Ok(res.truthy());
                }
                return self.has_sym_trapped(target, sym);
            }
            if self.heap.get(o).get_sym(sym).is_some() {
                return Ok(true);
            }
            match self.heap.get(o).proto {
                Some(p) => o = p,
                None => return Ok(false),
            }
        }
    }

    fn proto_for_primitive(&mut self, v: &Value, key: &str) -> Result<ObjRef, Value> {
        Ok(match v {
            Value::Object(o) => *o,
            Value::String(_) => self.realm.string_proto,
            Value::Number(_) => self.realm.number_proto,
            Value::BigInt(_) => self.realm.bigint_proto,
            Value::Bool(_) => self.realm.boolean_proto,
            Value::Symbol(_) => self.realm.symbol_proto,
            _ => {
                let s = self.display(v);
                return Err(self.type_error(&format!("Cannot read properties of {s} (reading '{key}')")));
            }
        })
    }

    pub fn new_symbol(&mut self, desc: Option<Rc<str>>) -> SymId {
        let id = SymId(self.symbols.len() as u32);
        self.symbols.push(desc);
        id
    }

    pub fn symbol_description(&self, id: SymId) -> Option<Rc<str>> {
        self.symbols.get(id.0 as usize).cloned().flatten()
    }

    pub fn symbol_to_string(&self, id: SymId) -> String {
        match self.symbol_description(id) {
            Some(d) => format!("Symbol({d})"),
            None => "Symbol()".to_string(),
        }
    }

    pub fn symbol_for(&mut self, key: Rc<str>) -> SymId {
        if let Some(&id) = self.sym_registry.get(&key) {
            return id;
        }
        let id = self.new_symbol(Some(Rc::clone(&key)));
        self.sym_registry.insert(key, id);
        id
    }

    pub fn symbol_key_for(&self, id: SymId) -> Option<Rc<str>> {
        self.sym_registry.iter().find(|&(_, &v)| v == id).map(|(k, _)| Rc::clone(k))
    }

    pub fn define_sym(&mut self, o: ObjRef, sym: SymId, v: Value) {
        self.heap.get_mut(o).insert_sym(sym, Property::data(v));
    }

    pub fn define_sym_hidden(&mut self, o: ObjRef, sym: SymId, v: Value) {
        self.heap.get_mut(o).insert_sym(sym, Property::hidden(v));
    }

    pub fn define_sym_accessor(&mut self, o: ObjRef, sym: SymId, get: Option<ObjRef>, set: Option<ObjRef>, enumerable: bool) {
        let (mut g, mut s) = (None, None);
        if let Some(Property { slot: Slot::Accessor { get, set }, .. }) = self.heap.get(o).get_sym(sym) {
            g = *get;
            s = *set;
        }
        let slot = Slot::Accessor { get: get.or(g), set: set.or(s) };
        self.heap.get_mut(o).insert_sym(sym, Property { slot, enumerable, writable: true, configurable: true });
    }

    pub fn has_sym(&self, mut o: ObjRef, sym: SymId) -> bool {
        loop {
            if self.heap.get(o).get_sym(sym).is_some() {
                return true;
            }
            match self.heap.get(o).proto {
                Some(p) => o = p,
                None => return false,
            }
        }
    }

    pub fn get_sym(&mut self, base: &Value, sym: SymId) -> Result<Value, Value> {
        let mut o = self.proto_for_primitive(base, "Symbol")?;
        loop {
            if matches!(self.heap.get(o).kind, ObjectKind::Proxy(_)) {
                let (target, handler, trap) = self.proxy_trap(o, "get")?;
                if let Some(trap_fn) = trap {
                    return self.call(
                        &trap_fn,
                        Value::Object(handler),
                        &[Value::Object(target), Value::Symbol(sym), base.clone()],
                    );
                }
                o = target;
                continue;
            }
            if let Some(p) = self.heap.get(o).get_sym(sym) {
                return match &p.slot {
                    Slot::Data(v) => Ok(v.clone()),
                    Slot::Accessor { get: Some(g), .. } => {
                        let g = *g;
                        self.call(&Value::Object(g), base.clone(), &[])
                    }
                    Slot::Accessor { get: None, .. } => Ok(Value::Undefined),
                };
            }
            match self.heap.get(o).proto {
                Some(p) => o = p,
                None => return Ok(Value::Undefined),
            }
        }
    }

    pub fn set_sym(&mut self, base: &Value, sym: SymId, v: Value, strict: bool) -> Result<(), Value> {
        let o = match base {
            Value::Object(o) => *o,
            Value::Undefined | Value::Null => {
                let s = self.display(base);
                return Err(self.type_error(&format!("Cannot set symbol property of {s}")));
            }
            _ => return Ok(()),
        };
        if matches!(self.heap.get(o).kind, ObjectKind::Proxy(_)) {
            let (target, handler, trap) = self.proxy_trap(o, "set")?;
            if let Some(trap_fn) = trap {
                let ok = self
                    .call(
                        &trap_fn,
                        Value::Object(handler),
                        &[Value::Object(target), Value::Symbol(sym), v, base.clone()],
                    )?
                    .truthy();
                if !ok && strict {
                    return Err(self.type_error("'set' on proxy: trap returned falsish"));
                }
                return Ok(());
            }
            return self.set_sym(&Value::Object(target), sym, v, strict);
        }
        let mut cur = Some(o);
        while let Some(c) = cur {
            if let Some(p) = self.heap.get(c).get_sym(sym).cloned() {
                match p.slot {
                    Slot::Accessor { set: Some(s), .. } => {
                        self.call(&Value::Object(s), base.clone(), &[v])?;
                        return Ok(());
                    }
                    Slot::Accessor { set: None, .. } => {
                        return if strict {
                            Err(self.type_error("Cannot set property which has only a getter"))
                        } else {
                            Ok(())
                        };
                    }
                    Slot::Data(_) => {
                        if !p.writable {
                            return if strict {
                                Err(self.type_error("Cannot assign to read only property"))
                            } else {
                                Ok(())
                            };
                        }
                        if c == o {
                            if let Some(prop) = self.heap.get_mut(o).get_sym_mut(sym) {
                                prop.slot = Slot::Data(v);
                            }
                            return Ok(());
                        }
                        break;
                    }
                }
            }
            cur = self.heap.get(c).proto;
        }
        if !self.heap.get(o).extensible {
            return if strict { Err(self.type_error("Cannot add property, object is not extensible")) } else { Ok(()) };
        }
        self.define_sym(o, sym, v);
        Ok(())
    }

    pub fn get(&mut self, base: &Value, key: &str) -> Result<Value, Value> {
        if let Value::String(s) = base {
            if key == "length" {
                return Ok(Value::Number(utf16_len(s) as f64));
            }
            if let Some(i) = array_index(key) {
                return Ok(utf16_at(s, i).map(|u| Value::String(Rc::from(String::from_utf16_lossy(&[u])))).unwrap_or(Value::Undefined));
            }
        }
        let o = self.proto_for_primitive(base, key)?;
        self.get_from(o, key, base)
    }

    fn get_from(&mut self, mut o: ObjRef, key: &str, receiver: &Value) -> Result<Value, Value> {
        loop {
            if matches!(self.heap.get(o).kind, ObjectKind::Proxy(_)) {
                let (target, handler, trap) = self.proxy_trap(o, "get")?;
                if let Some(trap_fn) = trap {
                    return self.call(
                        &trap_fn,
                        Value::Object(handler),
                        &[Value::Object(target), Value::str(key), receiver.clone()],
                    );
                }
                o = target;
                continue;
            }
            if key == "prototype" {
                self.ensure_prototype(o);
            }
            match self.own_slot(o, key) {
                Some(Slot::Data(v)) => return Ok(v),
                Some(Slot::Accessor { get, .. }) => {
                    return match get {
                        Some(g) => self.call(&Value::Object(g), receiver.clone(), &[]),
                        None => Ok(Value::Undefined),
                    };
                }
                None => {}
            }
            match self.heap.get(o).proto {
                Some(p) => o = p,
                None => return Ok(Value::Undefined),
            }
        }
    }

    pub fn get_elem(&mut self, base: &Value, key: &Value) -> Result<Value, Value> {
        if let (Value::Object(o), Value::Number(n)) = (base, key) {
            if *n >= 0.0 && n.fract() == 0.0 {
                let idx = *n as usize;
                match &self.heap.get(*o).kind {
                    ObjectKind::Array(el) => {
                        if let Some(v) = el.get(idx)
                            && !matches!(v, Value::Empty)
                        {
                            return Ok(v.clone());
                        }
                    }
                    ObjectKind::TypedArray { kind, buffer, byte_offset, length } => {
                        return Ok(if idx < *length {
                            crate::typed_array::read_typed_element(self, *kind, *buffer, *byte_offset, idx)
                        } else {
                            Value::Undefined
                        });
                    }
                    _ => {}
                }
            } else if matches!(self.heap.get(*o).kind, ObjectKind::TypedArray { .. }) {
                return Ok(Value::Undefined);
            }
        }
        if let Value::Symbol(sym) = key {
            return self.get_sym(base, *sym);
        }
        if base.is_nullish() {
            let k = self.display(key);
            let s = self.display(base);
            return Err(self.type_error(&format!("Cannot read properties of {s} (reading '{k}')")));
        }
        let k = self.to_property_key(key)?;
        self.get(base, &k)
    }

    pub fn set_elem(&mut self, base: &Value, key: &Value, v: Value, strict: bool) -> Result<(), Value> {
        if let Value::Symbol(sym) = key {
            return self.set_sym(base, *sym, v, strict);
        }
        if let (Value::Object(o), Value::Number(n)) = (base, key) {
            if let ObjectKind::TypedArray { kind, buffer, byte_offset, length } = self.heap.get(*o).kind {
                if *n >= 0.0 && n.fract() == 0.0 && (*n as usize) < length {
                    crate::typed_array::write_typed_element(self, kind, buffer, byte_offset, *n as usize, &v)?;
                }
                return Ok(());
            }
            if *n >= 0.0
                && n.fract() == 0.0
                && let ObjectKind::Array(el) = &mut self.heap.get_mut(*o).kind
            {
                let i = *n as usize;
                if i < el.len() {
                    el[i] = v;
                    return Ok(());
                }
                if i == el.len() {
                    el.push(v);
                    return Ok(());
                }
            }
        }
        if base.is_nullish() {
            let s = self.display(base);
            let k = self.display(key);
            return Err(self.type_error(&format!("Cannot set properties of {s} (setting '{k}')")));
        }
        let k = self.to_property_key(key)?;
        self.set(base, k, v, strict)
    }

    pub fn set(&mut self, base: &Value, key: Rc<str>, v: Value, strict: bool) -> Result<(), Value> {
        let o = match base {
            Value::Object(o) => *o,
            Value::Undefined | Value::Null => {
                let s = self.display(base);
                return Err(self.type_error(&format!("Cannot set properties of {s} (setting '{key}')")));
            }
            _ => return Ok(()),
        };
        if matches!(self.heap.get(o).kind, ObjectKind::Proxy(_)) {
            let (target, handler, trap) = self.proxy_trap(o, "set")?;
            if let Some(trap_fn) = trap {
                let ok = self
                    .call(
                        &trap_fn,
                        Value::Object(handler),
                        &[Value::Object(target), Value::String(key.clone()), v, base.clone()],
                    )?
                    .truthy();
                if !ok && strict {
                    return Err(self.type_error(&format!("'set' on proxy: trap returned falsish for property '{key}'")));
                }
                return Ok(());
            }
            return self.set(&Value::Object(target), key, v, strict);
        }
        // TypedArrays: canonical numeric indices write into backing ArrayBuffer.
        if let ObjectKind::TypedArray { kind, buffer, byte_offset, length } = self.heap.get(o).kind
            && let Some(i) = array_index(&key)
        {
            if i < length {
                crate::typed_array::write_typed_element(self, kind, buffer, byte_offset, i, &v)?;
            }
            return Ok(());
        }
        // Arrays: indices and length.
        if let ObjectKind::Array(el) = &mut self.heap.get_mut(o).kind {
            if let Some(i) = array_index(&key) {
                if i >= el.len() {
                    el.resize(i + 1, Value::Empty);
                }
                el[i] = v;
                return Ok(());
            }
            if &*key == "length" {
                let n = match &v {
                    Value::Number(n) => *n,
                    _ => self.to_number(&v)?,
                };
                if n < 0.0 || n.fract() != 0.0 || n > 4294967295.0 {
                    return Err(self.range_error("Invalid array length"));
                }
                if let ObjectKind::Array(el) = &mut self.heap.get_mut(o).kind {
                    el.resize(n as usize, Value::Empty);
                }
                return Ok(());
            }
        }
        if key.as_ref() == "prototype" {
            self.ensure_prototype(o);
        }
        // Own property.
        if let Some((slot_idx, attrs, slot)) = self.heap.get_prop_slot(o, &key).map(|(i, a, s)| (i, a, s.clone())) {
            match slot {
                Slot::Data(_) if attrs.writable => {
                    if slot_idx != u32::MAX {
                        self.heap.get_mut(o).slots[slot_idx as usize] = Slot::Data(v);
                    } else if let Some(p) = self.heap.get_mut(o).dict.as_mut().and_then(|d| d.get_mut(&key)) {
                        p.slot = Slot::Data(v);
                    }
                    return Ok(());
                }
                Slot::Data(_) => return self.readonly(strict, &key),
                Slot::Accessor { set, .. } => {
                    return self.call_setter(set, base, v, strict, &key);
                }
            }
        }
        // Inherited setters and read-only properties.
        let mut p = self.heap.get(o).proto;
        while let Some(pr) = p {
            if let Some((_, attrs, slot)) = self.heap.get_prop_slot(pr, &key).map(|(i, a, s)| (i, a, s.clone())) {
                match slot {
                    Slot::Accessor { set, .. } => {
                        return self.call_setter(set, base, v, strict, &key);
                    }
                    Slot::Data(_) if !attrs.writable => return self.readonly(strict, &key),
                    Slot::Data(_) => break,
                }
            }
            p = self.heap.get(pr).proto;
        }
        if !self.heap.get(o).extensible {
            return if strict { Err(self.type_error(&format!("Cannot add property {key}, object is not extensible"))) } else { Ok(()) };
        }
        self.heap.insert_prop(o, key, Property::data(v));
        Ok(())
    }

    fn readonly(&mut self, strict: bool, key: &str) -> Result<(), Value> {
        if strict {
            return Err(self.type_error(&format!("Cannot assign to read only property '{key}' of object")));
        }
        Ok(())
    }

    fn call_setter(&mut self, set: Option<ObjRef>, receiver: &Value, v: Value, strict: bool, key: &str) -> Result<(), Value> {
        match set {
            Some(s) => self.call(&Value::Object(s), receiver.clone(), &[v]).map(|_| ()),
            None if strict => Err(self.type_error(&format!("Cannot set property {key} which has only a getter"))),
            None => Ok(()),
        }
    }

    pub fn delete_property(&mut self, o: ObjRef, key: &str) -> bool {
        if let ObjectKind::TypedArray { length, .. } = self.heap.get(o).kind
            && let Some(i) = array_index(key)
        {
            return i >= length;
        }
        if let ObjectKind::Array(el) = &mut self.heap.get_mut(o).kind
            && let Some(i) = array_index(key)
        {
            if i < el.len() {
                el[i] = Value::Empty;
            }
            return true;
        }
        match self.heap.get_prop_slot(o, key) {
            Some((_, attrs, _)) if !attrs.configurable => false,
            Some(_) => self.heap.remove_prop(o, key),
            None => true,
        }
    }

    // -----------------------------------------------------------------------
    // Proxy / Reflect Meta-Object Protocol helpers

    pub fn proxy_trap(&mut self, proxy: ObjRef, trap: &str) -> Result<(ObjRef, ObjRef, Option<Value>), Value> {
        let (target, handler, revoked) = match &self.heap.get(proxy).kind {
            ObjectKind::Proxy(pd) => (pd.target, pd.handler, pd.revoked.get()),
            _ => return Err(self.type_error("Expected a Proxy object")),
        };
        if revoked {
            return Err(self.type_error(&format!("Cannot perform '{trap}' on a proxy that has been revoked")));
        }
        let f = self.get(&Value::Object(handler), trap)?;
        if f.is_nullish() {
            Ok((target, handler, None))
        } else if self.is_callable(&f) {
            Ok((target, handler, Some(f)))
        } else {
            Err(self.type_error(&format!("Proxy handler trap '{trap}' is not a function")))
        }
    }

    pub fn get_key_with_receiver(&mut self, target: ObjRef, key: &Value, receiver: &Value) -> Result<Value, Value> {
        if let Value::Symbol(sym) = key {
            if matches!(self.heap.get(target).kind, ObjectKind::Proxy(_)) {
                let (t, handler, trap) = self.proxy_trap(target, "get")?;
                if let Some(trap_fn) = trap {
                    return self.call(&trap_fn, Value::Object(handler), &[Value::Object(t), Value::Symbol(*sym), receiver.clone()]);
                }
                return self.get_key_with_receiver(t, key, receiver);
            }
            let mut o = target;
            loop {
                if let Some(p) = self.heap.get(o).get_sym(*sym) {
                    return match &p.slot {
                        Slot::Data(v) => Ok(v.clone()),
                        Slot::Accessor { get: Some(g), .. } => {
                            let g = *g;
                            self.call(&Value::Object(g), receiver.clone(), &[])
                        }
                        Slot::Accessor { get: None, .. } => Ok(Value::Undefined),
                    };
                }
                match self.heap.get(o).proto {
                    Some(p) => o = p,
                    None => return Ok(Value::Undefined),
                }
            }
        }
        let k = self.to_property_key(key)?;
        self.get_from(target, &k, receiver)
    }

    pub fn set_key_with_receiver(&mut self, target: ObjRef, key: &Value, val: Value, receiver: &Value) -> Result<bool, Value> {
        if matches!(self.heap.get(target).kind, ObjectKind::Proxy(_)) {
            let (t, handler, trap) = self.proxy_trap(target, "set")?;
            if let Some(trap_fn) = trap {
                let key_v = if matches!(key, Value::Symbol(_)) {
                    key.clone()
                } else {
                    Value::String(self.to_property_key(key)?)
                };
                return Ok(self
                    .call(&trap_fn, Value::Object(handler), &[Value::Object(t), key_v, val, receiver.clone()])?
                    .truthy());
            }
            return self.set_key_with_receiver(t, key, val, receiver);
        }
        if let Value::Symbol(sym) = key {
            let mut cur = Some(target);
            while let Some(c) = cur {
                if let Some(p) = self.heap.get(c).get_sym(*sym).cloned() {
                    return match p.slot {
                        Slot::Accessor { set: Some(s), .. } => {
                            self.call(&Value::Object(s), receiver.clone(), &[val])?;
                            Ok(true)
                        }
                        Slot::Accessor { set: None, .. } => Ok(false),
                        Slot::Data(_) if !p.writable => Ok(false),
                        Slot::Data(_) => {
                            let Some(recv) = receiver.as_object() else { return Ok(false) };
                            if let Some(prop) = self.heap.get_mut(recv).get_sym_mut(*sym) {
                                prop.slot = Slot::Data(val);
                                Ok(true)
                            } else if self.heap.get(recv).extensible {
                                self.define_sym(recv, *sym, val);
                                Ok(true)
                            } else {
                                Ok(false)
                            }
                        }
                    };
                }
                cur = self.heap.get(c).proto;
            }
            let Some(recv) = receiver.as_object() else { return Ok(false) };
            if !self.heap.get(recv).extensible {
                return Ok(false);
            }
            self.define_sym(recv, *sym, val);
            return Ok(true);
        }
        let k = self.to_property_key(key)?;
        // Check setter / writable along target prototype chain, then write to receiver.
        let mut cur = Some(target);
        while let Some(c) = cur {
            if let Some((_, attrs, slot)) = self.heap.get_prop_slot(c, &k).map(|(i, a, s)| (i, a, s.clone())) {
                match slot {
                    Slot::Accessor { set: Some(s), .. } => {
                        self.call(&Value::Object(s), receiver.clone(), &[val])?;
                        return Ok(true);
                    }
                    Slot::Accessor { set: None, .. } => return Ok(false),
                    Slot::Data(_) if !attrs.writable => return Ok(false),
                    Slot::Data(_) => break,
                }
            }
            cur = self.heap.get(c).proto;
        }
        let Some(recv) = receiver.as_object() else { return Ok(false) };
        if matches!(self.heap.get(recv).kind, ObjectKind::Proxy(_)) {
            let key_v = Value::String(k);
            let existing = self.get_own_property_descriptor_val(recv, &key_v)?;
            let desc = self.heap.alloc(Object::new(Some(self.realm.object_proto), ObjectKind::Ordinary));
            if matches!(existing, Value::Object(_)) {
                if !self.get(&existing, "get")?.is_undefined() || !self.get(&existing, "set")?.is_undefined() {
                    return Ok(false);
                }
                if !self.get(&existing, "writable")?.truthy() {
                    return Ok(false);
                }
                self.define(desc, Rc::from("value"), val);
            } else {
                self.define(desc, Rc::from("value"), val);
                self.define(desc, Rc::from("writable"), Value::Bool(true));
                self.define(desc, Rc::from("enumerable"), Value::Bool(true));
                self.define(desc, Rc::from("configurable"), Value::Bool(true));
            }
            return self.define_own_property(recv, &key_v, &Value::Object(desc));
        }
        if !self.heap.get(recv).extensible && self.heap.get_prop_slot(recv, &k).is_none() {
            return Ok(false);
        }
        self.set(&Value::Object(recv), k, val, true).map(|_| true).or(Ok(false))
    }

    pub fn delete_key(&mut self, o: ObjRef, key: &Value) -> Result<bool, Value> {
        if matches!(self.heap.get(o).kind, ObjectKind::Proxy(_)) {
            let (target, handler, trap) = self.proxy_trap(o, "deleteProperty")?;
            if let Some(trap_fn) = trap {
                let key_v = if matches!(key, Value::Symbol(_)) {
                    key.clone()
                } else {
                    Value::String(self.to_property_key(key)?)
                };
                return Ok(self.call(&trap_fn, Value::Object(handler), &[Value::Object(target), key_v])?.truthy());
            }
            return self.delete_key(target, key);
        }
        if let Value::Symbol(sym) = key {
            if let Some(p) = self.heap.get(o).get_sym(*sym)
                && !p.configurable
            {
                return Ok(false);
            }
            self.heap.get_mut(o).remove_sym(*sym);
            return Ok(true);
        }
        let k = self.to_property_key(key)?;
        Ok(self.delete_property(o, &k))
    }

    pub fn get_proto_of(&mut self, o: ObjRef) -> Result<Option<ObjRef>, Value> {
        if matches!(self.heap.get(o).kind, ObjectKind::Proxy(_)) {
            let (target, handler, trap) = self.proxy_trap(o, "getPrototypeOf")?;
            if let Some(trap_fn) = trap {
                let res = self.call(&trap_fn, Value::Object(handler), &[Value::Object(target)])?;
                return match res {
                    Value::Object(p) => Ok(Some(p)),
                    Value::Null => Ok(None),
                    _ => Err(self.type_error("'getPrototypeOf' on proxy: trap returned neither object nor null")),
                };
            }
            return self.get_proto_of(target);
        }
        Ok(self.heap.get(o).proto)
    }

    pub fn set_proto_of(&mut self, o: ObjRef, proto: Option<ObjRef>) -> Result<bool, Value> {
        if matches!(self.heap.get(o).kind, ObjectKind::Proxy(_)) {
            let (target, handler, trap) = self.proxy_trap(o, "setPrototypeOf")?;
            if let Some(trap_fn) = trap {
                let pv = proto.map(Value::Object).unwrap_or(Value::Null);
                return Ok(self.call(&trap_fn, Value::Object(handler), &[Value::Object(target), pv])?.truthy());
            }
            return self.set_proto_of(target, proto);
        }
        if self.heap.get(o).proto == proto {
            return Ok(true);
        }
        if !self.heap.get(o).extensible {
            return Ok(false);
        }
        let mut p = proto;
        while let Some(x) = p {
            if x == o {
                return Ok(false);
            }
            p = self.heap.get(x).proto;
        }
        self.heap.set_proto(o, proto);
        Ok(true)
    }

    pub fn is_extensible_obj(&mut self, o: ObjRef) -> Result<bool, Value> {
        if matches!(self.heap.get(o).kind, ObjectKind::Proxy(_)) {
            let (target, handler, trap) = self.proxy_trap(o, "isExtensible")?;
            if let Some(trap_fn) = trap {
                return Ok(self.call(&trap_fn, Value::Object(handler), &[Value::Object(target)])?.truthy());
            }
            return self.is_extensible_obj(target);
        }
        Ok(self.heap.get(o).extensible)
    }

    pub fn prevent_extensions_obj(&mut self, o: ObjRef) -> Result<bool, Value> {
        if matches!(self.heap.get(o).kind, ObjectKind::Proxy(_)) {
            let (target, handler, trap) = self.proxy_trap(o, "preventExtensions")?;
            if let Some(trap_fn) = trap {
                return Ok(self.call(&trap_fn, Value::Object(handler), &[Value::Object(target)])?.truthy());
            }
            return self.prevent_extensions_obj(target);
        }
        self.heap.get_mut(o).extensible = false;
        Ok(true)
    }

    pub fn get_own_property_descriptor_val(&mut self, o: ObjRef, key: &Value) -> Result<Value, Value> {
        if matches!(self.heap.get(o).kind, ObjectKind::Proxy(_)) {
            let (target, handler, trap) = self.proxy_trap(o, "getOwnPropertyDescriptor")?;
            if let Some(trap_fn) = trap {
                let key_v = if matches!(key, Value::Symbol(_)) {
                    key.clone()
                } else {
                    Value::String(self.to_property_key(key)?)
                };
                let res = self.call(&trap_fn, Value::Object(handler), &[Value::Object(target), key_v])?;
                if !res.is_undefined() && !matches!(res, Value::Object(_)) {
                    return Err(self.type_error("'getOwnPropertyDescriptor' on proxy: trap returned neither object nor undefined"));
                }
                return Ok(res);
            }
            return self.get_own_property_descriptor_val(target, key);
        }
        let prop = if let Value::Symbol(sym) = key {
            self.heap.get(o).get_sym(*sym).cloned()
        } else {
            let k = self.to_property_key(key)?;
            self.get_own_property(o, &k)
        };
        let Some(p) = prop else { return Ok(Value::Undefined) };
        let d = self.heap.alloc(Object::new(Some(self.realm.object_proto), ObjectKind::Ordinary));
        match p.slot {
            Slot::Data(v) => {
                self.define(d, Rc::from("value"), v);
                self.define(d, Rc::from("writable"), Value::Bool(p.writable));
            }
            Slot::Accessor { get, set } => {
                self.define(d, Rc::from("get"), get.map(Value::Object).unwrap_or(Value::Undefined));
                self.define(d, Rc::from("set"), set.map(Value::Object).unwrap_or(Value::Undefined));
            }
        }
        self.define(d, Rc::from("enumerable"), Value::Bool(p.enumerable));
        self.define(d, Rc::from("configurable"), Value::Bool(p.configurable));
        Ok(Value::Object(d))
    }

    pub fn define_own_property(&mut self, o: ObjRef, key: &Value, desc: &Value) -> Result<bool, Value> {
        if matches!(self.heap.get(o).kind, ObjectKind::Proxy(_)) {
            let (target, handler, trap) = self.proxy_trap(o, "defineProperty")?;
            if let Some(trap_fn) = trap {
                let key_v = if matches!(key, Value::Symbol(_)) {
                    key.clone()
                } else {
                    Value::String(self.to_property_key(key)?)
                };
                return Ok(self
                    .call(&trap_fn, Value::Object(handler), &[Value::Object(target), key_v, desc.clone()])?
                    .truthy());
            }
            return self.define_own_property(target, key, desc);
        }
        if !matches!(desc, Value::Object(_)) {
            return Err(self.type_error("Property description must be an object"));
        }
        let d_obj = desc.as_object().expect("object");
        let get = if self.has_property(d_obj, "get")? { Some(self.get(desc, "get")?) } else { None };
        let set = if self.has_property(d_obj, "set")? { Some(self.get(desc, "set")?) } else { None };
        let value = if self.has_property(d_obj, "value")? { Some(self.get(desc, "value")?) } else { None };
        let writable = if self.has_property(d_obj, "writable")? { Some(self.get(desc, "writable")?.truthy()) } else { None };
        let enumerable = if self.has_property(d_obj, "enumerable")? { Some(self.get(desc, "enumerable")?.truthy()) } else { None };
        let configurable = if self.has_property(d_obj, "configurable")? { Some(self.get(desc, "configurable")?.truthy()) } else { None };

        let existing = if let Value::Symbol(sym) = key {
            self.heap.get(o).get_sym(*sym).cloned()
        } else {
            let k = self.to_property_key(key)?;
            self.heap.get_prop(o, &k)
        };
        if let Some(e) = &existing
            && !e.configurable
        {
            return Ok(false);
        }
        if existing.is_none() && !self.heap.get(o).extensible {
            return Ok(false);
        }
        let base = existing.unwrap_or(Property {
            slot: Slot::Data(Value::Undefined),
            enumerable: false,
            writable: false,
            configurable: false,
        });
        let slot = if get.is_some() || set.is_some() {
            if value.is_some() || writable.is_some() {
                return Err(self.type_error("Invalid property descriptor. Cannot both specify accessors and a value or writable attribute"));
            }
            let (old_g, old_s) = match base.slot {
                Slot::Accessor { get, set } => (get, set),
                _ => (None, None),
            };
            let g = match get {
                None => old_g,
                Some(Value::Undefined) => None,
                Some(f) if self.is_callable(&f) => f.as_object(),
                Some(_) => return Err(self.type_error("Getter must be a function")),
            };
            let s = match set {
                None => old_s,
                Some(Value::Undefined) => None,
                Some(f) if self.is_callable(&f) => f.as_object(),
                Some(_) => return Err(self.type_error("Setter must be a function")),
            };
            Slot::Accessor { get: g, set: s }
        } else {
            match (value, base.slot) {
                (Some(v), _) => Slot::Data(v),
                (None, Slot::Data(v)) => Slot::Data(v),
                (None, Slot::Accessor { .. }) => Slot::Data(Value::Undefined),
            }
        };
        let prop = Property {
            slot,
            enumerable: enumerable.unwrap_or(base.enumerable),
            writable: writable.unwrap_or(base.writable),
            configurable: configurable.unwrap_or(base.configurable),
        };
        if let Value::Symbol(sym) = key {
            self.heap.get_mut(o).insert_sym(*sym, prop);
            return Ok(true);
        }
        let k = self.to_property_key(key)?;
        if matches!(self.heap.get(o).kind, ObjectKind::Array(_)) && (array_index(&k).is_some() || &*k == "length") {
            if let Slot::Data(v) = prop.slot {
                self.set(&Value::Object(o), k, v, true)?;
            }
            return Ok(true);
        }
        self.heap.insert_prop(o, k, prop);
        Ok(true)
    }

    pub fn own_all_keys(&mut self, o: ObjRef) -> Result<Vec<Value>, Value> {
        if matches!(self.heap.get(o).kind, ObjectKind::Proxy(_)) {
            let (target, handler, trap) = self.proxy_trap(o, "ownKeys")?;
            if let Some(trap_fn) = trap {
                let list = self.call(&trap_fn, Value::Object(handler), &[Value::Object(target)])?;
                let Value::Object(lo) = list else {
                    return Err(self.type_error("'ownKeys' on proxy: trap returned non-object"));
                };
                let len_v = self.get(&Value::Object(lo), "length")?;
                let n = self.to_number(&len_v)?.max(0.0).trunc() as usize;
                let mut out = Vec::with_capacity(n);
                for i in 0..n {
                    let elem = self.get(&Value::Object(lo), &i.to_string())?;
                    if !matches!(elem, Value::String(_) | Value::Symbol(_)) {
                        return Err(self.type_error("'ownKeys' on proxy: trap result element is neither string nor symbol"));
                    }
                    out.push(elem);
                }
                return Ok(out);
            }
            return self.own_all_keys(target);
        }
        let mut out: Vec<Value> = self.own_keys(o, false).into_iter().map(Value::String).collect();
        for sym in self.heap.get(o).sym_keys() {
            out.push(Value::Symbol(sym));
        }
        Ok(out)
    }

    pub fn own_string_keys_trapped(&mut self, o: ObjRef, only_enumerable: bool) -> Result<Vec<Rc<str>>, Value> {
        if !matches!(self.heap.get(o).kind, ObjectKind::Proxy(_)) {
            return Ok(self.own_keys(o, only_enumerable));
        }
        let all = self.own_all_keys(o)?;
        let mut out = Vec::new();
        for k in all {
            let Value::String(s) = k else { continue };
            if only_enumerable {
                let d = self.get_own_property_descriptor_val(o, &Value::String(s.clone()))?;
                if d.is_undefined() || !self.get(&d, "enumerable")?.truthy() {
                    continue;
                }
            }
            out.push(s);
        }
        Ok(out)
    }

    /// Own string keys in spec order: integer indices ascending, then insertion order.
    pub fn own_keys(&mut self, o: ObjRef, only_enumerable: bool) -> Vec<Rc<str>> {
        let obj = self.heap.get(o);
        let mut out: Vec<Rc<str>> = Vec::new();
        match &obj.kind {
            ObjectKind::Array(el) => {
                for (i, v) in el.iter().enumerate() {
                    if !matches!(v, Value::Empty) {
                        out.push(Rc::from(i.to_string()));
                    }
                }
                if !only_enumerable {
                    out.push(Rc::from("length"));
                }
            }
            ObjectKind::StringBox(s) => {
                for i in 0..utf16_len(s) {
                    out.push(Rc::from(i.to_string()));
                }
            }
            ObjectKind::TypedArray { buffer, length, .. }
                if !matches!(self.heap.get(*buffer).kind, ObjectKind::ArrayBuffer { detached: true, .. }) => {
                    for i in 0..*length {
                        out.push(Rc::from(i.to_string()));
                    }
                }
            _ => {}
        }
        let mut indexed: Vec<(usize, Rc<str>)> = Vec::new();
        let mut named = Vec::new();
        for k in self.heap.own_prop_keys(o, only_enumerable) {
            match array_index(&k) {
                Some(i) => indexed.push((i, k)),
                None => named.push(k),
            }
        }
        indexed.sort_by_key(|(i, _)| *i);
        out.extend(indexed.into_iter().map(|(_, k)| k));
        out.extend(named);
        out
    }

    // -----------------------------------------------------------------------
    // Globals

    /// Fast path for `LoadGlobal`: a cached lexical slot or global data property.
    #[inline]
    fn global_ic_load(&self, code: &FunctionCode, n: u32) -> Option<Value> {
        let c = code.global_ic[n as usize].get();
        match c & IC_TAG {
            IC_LEX => {
                let v = &self.global_lex[(c & 0xFFFF_FFFF) as usize].value;
                (!matches!(v, Value::Empty)).then(|| v.clone())
            }
            IC_PROP if (c >> 32) & 0x3FFF_FFFF == self.lex_epoch & 0x3FFF_FFFF => {
                let Value::String(key) = &code.consts[n as usize] else { return None };
                self.heap.get_data_at_checked(self.global, (c & 0xFFFF_FFFF) as usize, key)
            }
            _ => None,
        }
    }

    /// Fast path for `StoreGlobal`; false means take the slow path.
    #[inline]
    fn global_ic_store(&mut self, code: &FunctionCode, n: u32, v: &Value) -> bool {
        let c = code.global_ic[n as usize].get();
        match c & IC_TAG {
            IC_LEX => {
                let slot = &mut self.global_lex[(c & 0xFFFF_FFFF) as usize];
                if slot.is_const || matches!(slot.value, Value::Empty) {
                    return false;
                }
                slot.value = v.clone();
                true
            }
            IC_PROP if (c >> 32) & 0x3FFF_FFFF == self.lex_epoch & 0x3FFF_FFFF => {
                let Value::String(key) = &code.consts[n as usize] else { return false };
                let g = self.global;
                self.heap.set_data_at_checked(g, (c & 0xFFFF_FFFF) as usize, key, v.clone())
            }
            _ => false,
        }
    }

    /// Records where a global name resolved, for the next execution of this instruction.
    fn global_ic_fill(&mut self, code: &FunctionCode, n: u32, key: &Rc<str>) {
        let cell = &code.global_ic[n as usize];
        if let Some(&i) = self.global_lex_index.get(key) {
            cell.set(IC_LEX | i as u64);
        } else if let Some(i) = self.heap.prop_position(self.global, key) {
            cell.set(IC_PROP | ((self.lex_epoch & 0x3FFF_FFFF) << 32) | i as u64);
        }
    }

    fn load_global(&mut self, key: &Rc<str>) -> Result<Value, Value> {
        if let Some(&i) = self.global_lex_index.get(key) {
            let v = &self.global_lex[i as usize].value;
            if matches!(v, Value::Empty) {
                return Err(self.reference_error(&format!("Cannot access '{key}' before initialization")));
            }
            return Ok(v.clone());
        }
        let g = self.global;
        if let Some((_, _, Slot::Data(v))) = self.heap.get_prop_slot(g, key) {
            return Ok(v.clone());
        }
        if self.has_property(g, key)? {
            return self.get(&Value::Object(g), key);
        }
        Err(self.reference_error(&format!("{key} is not defined")))
    }

    fn store_global(&mut self, key: Rc<str>, v: Value, strict: bool) -> Result<(), Value> {
        if let Some(&i) = self.global_lex_index.get(&key) {
            let slot = &self.global_lex[i as usize];
            if matches!(slot.value, Value::Empty) {
                return Err(self.reference_error(&format!("Cannot access '{key}' before initialization")));
            }
            if slot.is_const {
                return Err(self.type_error(&format!("Assignment to constant variable '{key}'.")));
            }
            self.global_lex[i as usize].value = v;
            return Ok(());
        }
        let g = self.global;
        if strict && !self.has_property(g, &key)? {
            return Err(self.reference_error(&format!("{key} is not defined")));
        }
        self.set(&Value::Object(g), key, v, strict)
    }

    // -----------------------------------------------------------------------
    // Conversions

    pub fn type_of(&self, v: &Value) -> &'static str {
        match v {
            Value::Undefined | Value::Empty => "undefined",
            Value::Null => "object",
            Value::Bool(_) => "boolean",
            Value::Number(_) => "number",
            Value::BigInt(_) => "bigint",
            Value::String(_) => "string",
            Value::Symbol(_) => "symbol",
            Value::Object(o) if self.heap.get(*o).is_callable() => "function",
            Value::Object(_) => "object",
        }
    }

    pub fn is_callable(&self, v: &Value) -> bool {
        matches!(v, Value::Object(o) if self.heap.get(*o).is_callable())
    }

    pub fn to_primitive(&mut self, v: &Value, hint: Hint) -> Result<Value, Value> {
        let Value::Object(o) = v else { return Ok(v.clone()) };
        let sym = self.realm.sym_to_primitive;
        let exotic = self.get_sym(v, sym)?;
        if !exotic.is_nullish() {
            if !self.is_callable(&exotic) {
                return Err(self.type_error("@@toPrimitive is not a function"));
            }
            let h = match hint {
                Hint::Default => "default",
                Hint::Number => "number",
                Hint::String => "string",
            };
            let res = self.call(&exotic, v.clone(), &[Value::str(h)])?;
            if matches!(res, Value::Object(_)) {
                return Err(self.type_error("Cannot convert object to primitive value"));
            }
            return Ok(res);
        }
        // Date objects default to String hint per ES spec.
        let eff_hint = if hint == Hint::Default && matches!(self.heap.get(*o).kind, ObjectKind::Date(_)) {
            Hint::String
        } else {
            hint
        };
        let order = if eff_hint == Hint::String { ["toString", "valueOf"] } else { ["valueOf", "toString"] };
        for m in order {
            let f = self.get(v, m)?;
            if self.is_callable(&f) {
                let r = self.call(&f, v.clone(), &[])?;
                if !matches!(r, Value::Object(_)) {
                    return Ok(r);
                }
            }
        }
        Err(self.type_error("Cannot convert object to primitive value"))
    }

    pub fn to_number(&mut self, v: &Value) -> Result<f64, Value> {
        Ok(match v {
            Value::Undefined | Value::Empty => f64::NAN,
            Value::Null => 0.0,
            Value::Bool(b) => *b as u8 as f64,
            Value::Number(n) => *n,
            Value::String(s) => string_to_number(s),
            Value::BigInt(_) => return Err(self.type_error("Cannot convert a BigInt value to a number")),
            Value::Symbol(_) => return Err(self.type_error("Cannot convert a Symbol value to a number")),
            Value::Object(_) => {
                let p = self.to_primitive(v, Hint::Number)?;
                self.to_number(&p)?
            }
        })
    }

    pub fn to_numeric(&mut self, v: &Value) -> Result<Value, Value> {
        let prim = self.to_primitive(v, Hint::Number)?;
        if matches!(prim, Value::BigInt(_)) {
            return Ok(prim);
        }
        Ok(Value::Number(self.to_number(&prim)?))
    }

    pub fn to_bigint(&mut self, v: &Value) -> Result<Rc<crate::bigint::BigInt>, Value> {
        let prim = self.to_primitive(v, Hint::Number)?;
        match prim {
            Value::BigInt(b) => Ok(b),
            Value::Bool(true) => Ok(Rc::new(crate::bigint::BigInt::one())),
            Value::Bool(false) => Ok(Rc::new(crate::bigint::BigInt::zero())),
            Value::String(s) => crate::bigint::BigInt::parse_js_string(&s)
                .map(Rc::new)
                .map_err(|m| self.syntax_error(m)),
            Value::Number(_) => Err(self.type_error("Cannot convert a Number to a BigInt")),
            Value::Undefined | Value::Null | Value::Empty => {
                Err(self.type_error("Cannot convert undefined or null to a BigInt"))
            }
            Value::Symbol(_) => Err(self.type_error("Cannot convert a Symbol value to a BigInt")),
            Value::Object(_) => unreachable!(),
        }
    }

    pub fn to_string(&mut self, v: &Value) -> Result<Rc<str>, Value> {
        Ok(match v {
            Value::String(s) => s.clone(),
            Value::Symbol(_) => return Err(self.type_error("Cannot convert a Symbol value to a string")),
            Value::Object(_) => {
                let p = self.to_primitive(v, Hint::String)?;
                self.to_string(&p)?
            }
            other => Rc::from(primitive_to_string(other)),
        })
    }

    pub fn to_property_key(&mut self, v: &Value) -> Result<Rc<str>, Value> {
        match v {
            Value::String(s) => Ok(s.clone()),
            Value::Number(n) if *n >= 0.0 && n.fract() == 0.0 && *n < 1e15 => Ok(Rc::from((*n as u64).to_string())),
            _ => self.to_string(v),
        }
    }

    pub fn to_object(&mut self, v: &Value) -> Result<ObjRef, Value> {
        let (proto, kind) = match v {
            Value::Object(o) => return Ok(*o),
            Value::String(s) => (self.realm.string_proto, ObjectKind::StringBox(s.clone())),
            Value::Number(n) => (self.realm.number_proto, ObjectKind::NumberBox(*n)),
            Value::BigInt(b) => (self.realm.bigint_proto, ObjectKind::BigIntBox(Rc::clone(b))),
            Value::Bool(b) => (self.realm.boolean_proto, ObjectKind::BooleanBox(*b)),
            Value::Symbol(s) => (self.realm.symbol_proto, ObjectKind::SymbolBox(*s)),
            _ => return Err(self.type_error("Cannot convert undefined or null to object")),
        };
        Ok(self.heap.alloc(Object::new(Some(proto), kind)))
    }

    /// A short human-readable rendering (error messages, console).
    pub fn display(&mut self, v: &Value) -> String {
        match v {
            Value::String(s) => s.to_string(),
            Value::BigInt(b) => format!("{b}n"),
            Value::Symbol(id) => self.symbol_to_string(*id),
            Value::Object(o) => {
                let o = *o;
                match &self.heap.get(o).kind {
                    ObjectKind::Closure { code, .. } => format!("function {}", code.name),
                    ObjectKind::Native { .. } | ObjectKind::HostFn { .. } | ObjectKind::Bound { .. } => "function".into(),
                    ObjectKind::Array(_) => {
                        let items = self.array_values(v);
                        let parts: Vec<String> = items.iter().map(|x| match x {
                            Value::String(s) => format!("'{s}'"),
                            Value::Object(_) => "…".into(),
                            other => primitive_to_string(other),
                        }).collect();
                        format!("[{}]", parts.join(", "))
                    }
                    ObjectKind::Error => {
                        let e = v.clone();
                        self.describe_error(&e)
                    }
                    _ => {
                        let keys = self.own_keys(o, true);
                        if keys.is_empty() {
                            return "{}".into();
                        }
                        let mut parts = Vec::new();
                        for k in keys.iter().take(8) {
                            let val = match self.heap.get_prop_slot(o, k) {
                                Some((_, _, Slot::Data(x))) => x.clone(),
                                _ => Value::Undefined,
                            };
                            let s = match &val {
                                Value::String(s) => format!("'{s}'"),
                                Value::Object(_) => "…".into(),
                                other => primitive_to_string(other),
                            };
                            parts.push(format!("{k}: {s}"));
                        }
                        format!("{{ {} }}", parts.join(", "))
                    }
                }
            }
            other => primitive_to_string(other),
        }
    }

    /// The elements of an array object (holes as undefined).
    pub fn array_values(&self, v: &Value) -> Vec<Value> {
        match v {
            Value::Object(o) => match &self.heap.get(*o).kind {
                ObjectKind::Array(el) => el.iter().map(|x| if matches!(x, Value::Empty) { Value::Undefined } else { x.clone() }).collect(),
                _ => Vec::new(),
            },
            _ => Vec::new(),
        }
    }

    // -----------------------------------------------------------------------
    // Operators

    fn add(&mut self, a: &Value, b: &Value) -> Result<Value, Value> {
        let pa = self.to_primitive(a, Hint::Default)?;
        let pb = self.to_primitive(b, Hint::Default)?;
        if matches!(pa, Value::String(_)) || matches!(pb, Value::String(_)) {
            let x = self.to_string(&pa)?;
            let y = self.to_string(&pb)?;
            let mut s = String::with_capacity(x.len() + y.len());
            s.push_str(&x);
            s.push_str(&y);
            return Ok(Value::String(Rc::from(s)));
        }
        let na = self.to_numeric(&pa)?;
        let nb = self.to_numeric(&pb)?;
        match (na, nb) {
            (Value::Number(x), Value::Number(y)) => Ok(Value::Number(x + y)),
            (Value::BigInt(x), Value::BigInt(y)) => Ok(Value::BigInt(Rc::new(x.add(&y)))),
            _ => Err(self.type_error("Cannot mix BigInt and other types, use explicit conversions")),
        }
    }

    pub fn loose_equals(&mut self, a: &Value, b: &Value) -> Result<bool, Value> {
        Ok(match (a, b) {
            (Value::Undefined | Value::Null, Value::Undefined | Value::Null) => true,
            (Value::Undefined | Value::Null, _) | (_, Value::Undefined | Value::Null) => false,
            (Value::Number(_), Value::String(s)) => strict_equals(a, &Value::Number(string_to_number(s))),
            (Value::String(s), Value::Number(_)) => strict_equals(&Value::Number(string_to_number(s)), b),
            (Value::BigInt(x), Value::String(s)) => {
                crate::bigint::BigInt::parse_js_string(s).is_ok_and(|y| **x == y)
            }
            (Value::String(s), Value::BigInt(y)) => {
                crate::bigint::BigInt::parse_js_string(s).is_ok_and(|x| x == **y)
            }
            (Value::BigInt(x), Value::Number(n)) => x.cmp_f64(*n) == Some(std::cmp::Ordering::Equal),
            (Value::Number(n), Value::BigInt(y)) => y.cmp_f64(*n) == Some(std::cmp::Ordering::Equal),
            (Value::Bool(x), _) => {
                let n = Value::Number(*x as u8 as f64);
                return self.loose_equals(&n, b);
            }
            (_, Value::Bool(y)) => {
                let n = Value::Number(*y as u8 as f64);
                return self.loose_equals(a, &n);
            }
            (Value::Object(_), Value::Number(_) | Value::String(_) | Value::BigInt(_) | Value::Symbol(_)) => {
                let p = self.to_primitive(a, Hint::Default)?;
                return self.loose_equals(&p, b);
            }
            (Value::Number(_) | Value::String(_) | Value::BigInt(_) | Value::Symbol(_), Value::Object(_)) => {
                let p = self.to_primitive(b, Hint::Default)?;
                return self.loose_equals(a, &p);
            }
            _ => strict_equals(a, b),
        })
    }

    fn op_loose_eq(&mut self, a: &Value, b: &Value) -> Result<Value, Value> {
        Ok(Value::Bool(self.loose_equals(a, b)?))
    }

    fn op_loose_neq(&mut self, a: &Value, b: &Value) -> Result<Value, Value> {
        Ok(Value::Bool(!self.loose_equals(a, b)?))
    }

    /// `IsLessThan(a, b)`: Some(true/false), or None when a NaN is involved.
    fn compare(&mut self, a: &Value, b: &Value, left_first: bool) -> Result<Option<bool>, Value> {
        let (pa, pb) = if left_first {
            let pa = self.to_primitive(a, Hint::Number)?;
            (pa, self.to_primitive(b, Hint::Number)?)
        } else {
            let pb = self.to_primitive(b, Hint::Number)?;
            (self.to_primitive(a, Hint::Number)?, pb)
        };
        if let (Value::String(x), Value::String(y)) = (&pa, &pb) {
            return Ok(Some(x.encode_utf16().lt(y.encode_utf16())));
        }
        if let (Value::BigInt(x), Value::String(s)) = (&pa, &pb) {
            let Ok(y) = crate::bigint::BigInt::parse_js_string(s) else {
                return Ok(None);
            };
            return Ok(Some(**x < y));
        }
        if let (Value::String(s), Value::BigInt(y)) = (&pa, &pb) {
            let Ok(x) = crate::bigint::BigInt::parse_js_string(s) else {
                return Ok(None);
            };
            return Ok(Some(x < **y));
        }
        let nx = self.to_numeric(&pa)?;
        let ny = self.to_numeric(&pb)?;
        match (nx, ny) {
            (Value::Number(x), Value::Number(y)) => {
                if x.is_nan() || y.is_nan() {
                    Ok(None)
                } else {
                    Ok(Some(x < y))
                }
            }
            (Value::BigInt(x), Value::BigInt(y)) => Ok(Some(x < y)),
            (Value::BigInt(x), Value::Number(y)) => Ok(x.cmp_f64(y).map(|o| o == std::cmp::Ordering::Less)),
            (Value::Number(x), Value::BigInt(y)) => Ok(y.cmp_f64(x).map(|o| o == std::cmp::Ordering::Greater)),
            _ => unreachable!(),
        }
    }

    fn op_in(&mut self, a: &Value, b: &Value) -> Result<Value, Value> {
        let Value::Object(o) = b else {
            let s = self.display(b);
            return Err(self.type_error(&format!("Cannot use 'in' operator to search for a key in {s}")));
        };
        if let Value::Symbol(sym) = a {
            return Ok(Value::Bool(self.has_sym_trapped(*o, *sym)?));
        }
        let key = self.to_property_key(a)?;
        Ok(Value::Bool(self.has_property(*o, &key)?))
    }

    fn op_instance_of(&mut self, a: &Value, b: &Value) -> Result<Value, Value> {
        if let Value::Object(_) = b {
            let sym = self.realm.sym_has_instance;
            let checker = self.get_sym(b, sym)?;
            if !checker.is_nullish() {
                let res = self.call(&checker, b.clone(), std::slice::from_ref(a))?;
                return Ok(Value::Bool(res.truthy()));
            }
        }
        if !self.is_callable(b) {
            return Err(self.type_error("Right-hand side of 'instanceof' is not callable"));
        }
        let mut target = b.as_object().expect("callable");
        while let ObjectKind::Bound { target: t, .. } = &self.heap.get(target).kind {
            target = *t;
        }
        let Value::Object(mut o) = a.clone() else { return Ok(Value::Bool(false)) };
        let Value::Object(proto) = self.get(&Value::Object(target), "prototype")? else {
            return Err(self.type_error("Function has non-object prototype in instanceof check"));
        };
        while let Some(p) = self.heap.get(o).proto {
            if p == proto {
                return Ok(Value::Bool(true));
            }
            o = p;
        }
        Ok(Value::Bool(false))
    }

    // -----------------------------------------------------------------------
    // Iteration

    pub fn new_iterator(&mut self, state: IterState) -> Value {
        Value::Object(self.heap.alloc(Object::new(Some(self.realm.iterator_proto), ObjectKind::Iterator(state))))
    }

    pub fn get_iterator(&mut self, v: &Value) -> Result<Value, Value> {
        match v {
            Value::String(s) => Ok(self.new_iterator(IterState::String { s: s.clone(), pos: 0 })),
            Value::Object(o) => {
                let o = *o;
                // Fast path for built-in unmodified Arrays (unless own `[Symbol.iterator]` overrides it).
                let sym_it = self.realm.sym_iterator;
                if matches!(self.heap.get(o).kind, ObjectKind::Array(_))
                    && self.heap.get(o).get_sym(sym_it).is_none()
                {
                    return Ok(self.new_iterator(IterState::Array { target: o, index: 0 }));
                }
                if matches!(self.heap.get(o).kind, ObjectKind::TypedArray { .. })
                    && self.heap.get(o).get_sym(sym_it).is_none()
                {
                    return Ok(self.new_iterator(IterState::TypedArray { target: o, index: 0 }));
                }
                if matches!(self.heap.get(o).kind, ObjectKind::Iterator(_) | ObjectKind::Generator(_))
                    && self.heap.get(o).get_sym(sym_it).is_none()
                {
                    return Ok(v.clone());
                }
                // ECMAScript standard iterator protocol: check `v[Symbol.iterator]()`.
                let iter_fn = self.get_sym(v, sym_it)?;
                if !iter_fn.is_nullish() {
                    if !self.is_callable(&iter_fn) {
                        return Err(self.type_error("@@iterator is not a function"));
                    }
                    let iter = self.call(&iter_fn, v.clone(), &[])?;
                    if let Value::Object(io) = iter {
                        if matches!(self.heap.get(io).kind, ObjectKind::Iterator(_) | ObjectKind::Generator(_)) {
                            return Ok(iter);
                        }
                        let next = self.get(&iter, "next")?;
                        if self.is_callable(&next) {
                            return Ok(self.new_iterator(IterState::Script { iterator: iter, next }));
                        }
                    }
                    return Err(self.type_error("Result of the Symbol.iterator method is not an object"));
                }
                let next = self.get(v, "next")?;
                if self.is_callable(&next) {
                    return Ok(self.new_iterator(IterState::Script { iterator: v.clone(), next }));
                }
                // Array-likes such as `arguments`.
                if self.has_property(o, "length")? && !self.is_callable(v) {
                    let len = self.get(v, "length")?;
                    let n = self.to_number(&len)? as usize;
                    let mut items = Vec::with_capacity(n);
                    for i in 0..n {
                        items.push(self.get(v, &i.to_string())?);
                    }
                    let arr = self.heap.alloc(Object::new(Some(self.realm.array_proto), ObjectKind::Array(items)));
                    return Ok(self.new_iterator(IterState::Array { target: arr, index: 0 }));
                }
                let s = self.display(v);
                Err(self.type_error(&format!("{s} is not iterable")))
            }
            _ => {
                let s = self.display(v);
                Err(self.type_error(&format!("{s} is not iterable")))
            }
        }
    }

    /// Obtains an async iterator via `[Symbol.asyncIterator]`, falling back to `[Symbol.iterator]`
    /// wrapped in `IterState::AsyncFromSync`.
    pub fn get_async_iterator(&mut self, v: &Value) -> Result<Value, Value> {
        let sym_async = self.realm.sym_async_iterator;
        if let Value::Object(o) = v {
            let o = *o;
            if let ObjectKind::Generator(gd) = &self.heap.get(o).kind
                && gd.is_async_gen
                && self.heap.get(o).get_sym(sym_async).is_none()
            {
                return Ok(v.clone());
            }
            let async_fn = self.get_sym(v, sym_async)?;
            if !async_fn.is_nullish() {
                if !self.is_callable(&async_fn) {
                    return Err(self.type_error("@@asyncIterator is not a function"));
                }
                let iter = self.call(&async_fn, v.clone(), &[])?;
                if matches!(iter, Value::Object(_)) {
                    return Ok(iter);
                }
                return Err(self.type_error("Result of Symbol.asyncIterator is not an object"));
            }
        }
        let sync_it = self.get_iterator(v)?;
        let Value::Object(sync_o) = sync_it else {
            return Err(self.type_error("Value is not async iterable"));
        };
        Ok(self.new_iterator(IterState::AsyncFromSync(sync_o)))
    }

    pub fn async_iter_next(&mut self, it: &Value) -> Result<Value, Value> {
        if let Value::Object(io) = it {
            let io = *io;
            if let ObjectKind::Generator(gd) = &self.heap.get(io).kind
                && gd.is_async_gen
            {
                let p = self.async_gen_enqueue(io, GenResume::Next, Value::Undefined);
                return Ok(Value::Object(p));
            }
            if let ObjectKind::Iterator(IterState::AsyncFromSync(sync_o)) = self.heap.get(io).kind {
                return match self.iter_next(&Value::Object(sync_o))? {
                    None => {
                        let done = self.make_iter_result(Value::Undefined, true);
                        Ok(Value::Object(self.promise_resolve_value(done)?))
                    }
                    Some(val) => {
                        let resolved = self.promise_resolve_value(val)?;
                        let wrap = self.heap.alloc(Object::new(
                            Some(self.realm.function_proto),
                            ObjectKind::PromiseHelper(PromiseHelperKind::WrapIterResult),
                        ));
                        let next_p = self.promise_then(resolved, Some(Value::Object(wrap)), None);
                        Ok(Value::Object(next_p))
                    }
                };
            }
        }
        let next_fn = self.get(it, "next")?;
        let res = self.call(&next_fn, it.clone(), &[])?;
        Ok(Value::Object(self.promise_resolve_value(res)?))
    }

    fn for_in_iterator(&mut self, v: &Value) -> Result<Value, Value> {
        if v.is_nullish() {
            return Ok(self.new_iterator(IterState::Keys { obj: None, keys: Vec::new(), index: 0 }));
        }
        let o = self.to_object(v)?;
        let mut keys: Vec<Rc<str>> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut cur = Some(o);
        while let Some(c) = cur {
            for k in self.own_keys(c, false) {
                if !seen.insert(k.clone()) {
                    continue;
                }
                let enumerable = match &self.heap.get(c).kind {
                    ObjectKind::Array(_) | ObjectKind::StringBox(_) | ObjectKind::TypedArray { .. }
                        if &*k != "length" && array_index(&k).is_some() =>
                    {
                        true
                    }
                    _ => self.heap.get_prop_slot(c, &k).is_some_and(|(_, a, _)| a.enumerable),
                };
                if enumerable {
                    keys.push(k);
                }
            }
            cur = self.heap.get(c).proto;
        }
        Ok(self.new_iterator(IterState::Keys { obj: Some(o), keys, index: 0 }))
    }

    /// Advances an engine iterator: Some(value), or None when done.
    pub fn iter_next(&mut self, it: &Value) -> Result<Option<Value>, Value> {
        let Value::Object(io) = it else { return Ok(None) };
        let io = *io;
        if matches!(self.heap.get(io).kind, ObjectKind::Generator(_)) {
            let res = self.resume_generator(io, GenResume::Next, Value::Undefined)?;
            let done = self.get(&res, "done")?.truthy();
            return (!done).then(|| self.get(&res, "value")).transpose();
        }
        let ObjectKind::Iterator(state) = &self.heap.get(io).kind else { return Ok(None) };
        match state.clone() {
            IterState::Array { target, index } => {
                let item = match &self.heap.get(target).kind {
                    ObjectKind::Array(el) => el.get(index).map(|v| if matches!(v, Value::Empty) { Value::Undefined } else { v.clone() }),
                    _ => None,
                };
                if item.is_some()
                    && let ObjectKind::Iterator(IterState::Array { index, .. }) = &mut self.heap.get_mut(io).kind
                {
                    *index += 1;
                }
                Ok(item)
            }
            IterState::TypedArray { target, index } => {
                let item = match self.heap.get(target).kind {
                    ObjectKind::TypedArray { kind, buffer, byte_offset, length } if index < length => {
                        Some(crate::typed_array::read_typed_element(self, kind, buffer, byte_offset, index))
                    }
                    _ => None,
                };
                if item.is_some()
                    && let ObjectKind::Iterator(IterState::TypedArray { index, .. }) = &mut self.heap.get_mut(io).kind
                {
                    *index += 1;
                }
                Ok(item)
            }
            IterState::String { s, pos } => {
                let Some(c) = s[pos..].chars().next() else { return Ok(None) };
                if let ObjectKind::Iterator(IterState::String { pos, .. }) = &mut self.heap.get_mut(io).kind {
                    *pos += c.len_utf8();
                }
                Ok(Some(Value::String(Rc::from(c.to_string()))))
            }
            IterState::Keys { obj, keys, index } => {
                let mut i = index;
                while i < keys.len() {
                    let k = keys[i].clone();
                    i += 1;
                    // Skip keys deleted during the loop.
                    let still = match obj {
                        Some(o) => self.has_property(o, &k)?,
                        None => false,
                    };
                    if still {
                        if let ObjectKind::Iterator(IterState::Keys { index, .. }) = &mut self.heap.get_mut(io).kind {
                            *index = i;
                        }
                        return Ok(Some(Value::String(k)));
                    }
                }
                if let ObjectKind::Iterator(IterState::Keys { index, .. }) = &mut self.heap.get_mut(io).kind {
                    *index = i;
                }
                Ok(None)
            }
            IterState::Script { iterator, next } => {
                let r = self.call(&next, iterator, &[])?;
                if !matches!(r, Value::Object(_)) {
                    let s = self.display(&r);
                    return Err(self.type_error(&format!("Iterator result {s} is not an object")));
                }
                if self.get(&r, "done")?.truthy() {
                    return Ok(None);
                }
                Ok(Some(self.get(&r, "value")?))
            }
            IterState::AsyncFromSync(sync_o) => self.iter_next(&Value::Object(sync_o)),
        }
    }

    pub fn iterate_to_vec(&mut self, v: &Value) -> Result<Vec<Value>, Value> {
        if let Value::Object(o) = v
            && matches!(self.heap.get(*o).kind, ObjectKind::Array(_))
        {
            return Ok(self.array_values(v));
        }
        let it = self.get_iterator(v)?;
        let mut out = Vec::new();
        while let Some(x) = self.iter_next(&it)? {
            out.push(x);
        }
        Ok(out)
    }

    // -----------------------------------------------------------------------
    // Host handles & Precise Mark-Sweep Garbage Collector

    pub fn new_host_object(&mut self, host_id: u32, proto: Option<ObjRef>) -> ObjRef {
        let p = proto.or(Some(self.realm.object_proto));
        self.heap.alloc(Object::new(p, ObjectKind::Host(host_id)))
    }

    pub fn host_id(&self, o: ObjRef) -> Option<u32> {
        match self.heap.get(o).kind {
            ObjectKind::Host(id) => Some(id),
            _ => None,
        }
    }

    pub fn add_host_root(&mut self, o: ObjRef) {
        self.host_roots.push(o);
    }

    pub fn remove_host_root(&mut self, o: ObjRef) {
        if let Some(pos) = self.host_roots.iter().rposition(|&x| x == o) {
            self.host_roots.swap_remove(pos);
        }
    }

    /// Runs a precise mark-sweep collection over all heap objects and closure contexts,
    /// including ephemeron tracing and dead-entry pruning for `WeakMap` / `WeakSet`.
    #[inline(never)]
    pub fn collect_garbage(&mut self) {
        let n_obj = self.heap.objects.len();
        let n_ctx = self.heap.contexts.len();
        let mut obj_marks = vec![false; n_obj];
        let mut ctx_marks = vec![false; n_ctx];
        let mut obj_work: Vec<ObjRef> = Vec::with_capacity(256);
        let mut ctx_work: Vec<CtxRef> = Vec::with_capacity(64);
        let mut weak_maps: Vec<ObjRef> = Vec::new();
        let mut weak_sets: Vec<ObjRef> = Vec::new();

        let mark_obj = |o: ObjRef, marks: &mut [bool], work: &mut Vec<ObjRef>| {
            let idx = o.0 as usize;
            if idx < marks.len() && !marks[idx] {
                marks[idx] = true;
                work.push(o);
            }
        };
        let mark_ctx = |c: CtxRef, marks: &mut [bool], work: &mut Vec<CtxRef>| {
            let idx = c.0 as usize;
            if idx < marks.len() && !marks[idx] {
                marks[idx] = true;
                work.push(c);
            }
        };
        let mark_val = |v: &Value, marks: &mut [bool], work: &mut Vec<ObjRef>| {
            if let Value::Object(o) = v {
                mark_obj(*o, marks, work);
            }
        };
        let mark_slot = |s: &Slot, marks: &mut [bool], work: &mut Vec<ObjRef>| match s {
            Slot::Data(v) => mark_val(v, marks, work),
            Slot::Accessor { get, set } => {
                if let Some(g) = get {
                    mark_obj(*g, marks, work);
                }
                if let Some(s) = set {
                    mark_obj(*s, marks, work);
                }
            }
        };

        // 1. Mark all roots.
        mark_obj(self.global, &mut obj_marks, &mut obj_work);
        let r = self.realm;
        for root in [
            r.object_proto,
            r.function_proto,
            r.array_proto,
            r.string_proto,
            r.number_proto,
            r.bigint_proto,
            r.boolean_proto,
            r.symbol_proto,
            r.error_proto,
            r.type_error_proto,
            r.range_error_proto,
            r.reference_error_proto,
            r.syntax_error_proto,
            r.uri_error_proto,
            r.regexp_proto,
            r.promise_proto,
            r.map_proto,
            r.set_proto,
            r.weak_map_proto,
            r.weak_set_proto,
            r.date_proto,
            r.array_buffer_proto,
            r.data_view_proto,
            r.typed_array_proto,
            r.iterator_proto,
            r.generator_proto,
            r.async_generator_proto,
        ] {
            mark_obj(root, &mut obj_marks, &mut obj_work);
        }
        for root in r.typed_array_protos {
            mark_obj(root, &mut obj_marks, &mut obj_work);
        }
        for &ns in self.module_cache.values() {
            mark_obj(ns, &mut obj_marks, &mut obj_work);
        }
        for &meta in self.module_meta_cache.values() {
            mark_obj(meta, &mut obj_marks, &mut obj_work);
        }
        for &hr in &self.host_roots {
            mark_obj(hr, &mut obj_marks, &mut obj_work);
        }
        if let Some(provider) = self.root_provider.clone() {
            let mut extra = Vec::new();
            provider(&mut extra);
            for o in extra {
                mark_obj(o, &mut obj_marks, &mut obj_work);
            }
        }
        for v in &self.stack {
            mark_val(v, &mut obj_marks, &mut obj_work);
        }
        for f in &self.frames {
            mark_val(&f.this, &mut obj_marks, &mut obj_work);
            if let Some(c) = f.ctx {
                mark_ctx(c, &mut ctx_marks, &mut ctx_work);
            }
            for a in &f.args {
                mark_val(a, &mut obj_marks, &mut obj_work);
            }
            if let Some(o) = f.callee {
                mark_obj(o, &mut obj_marks, &mut obj_work);
            }
            if let Some(o) = f.home {
                mark_obj(o, &mut obj_marks, &mut obj_work);
            }
            if let Some(o) = f.new_target {
                mark_obj(o, &mut obj_marks, &mut obj_work);
            }
            if let Some(o) = f.construct {
                mark_obj(o, &mut obj_marks, &mut obj_work);
            }
            if let Some(o) = f.generator {
                mark_obj(o, &mut obj_marks, &mut obj_work);
            }
            for h in &f.handlers {
                if let Some(c) = h.ctx {
                    mark_ctx(c, &mut ctx_marks, &mut ctx_work);
                }
            }
        }
        for gl in &self.global_lex {
            mark_val(&gl.value, &mut obj_marks, &mut obj_work);
        }
        for job in &self.jobs {
            match job {
                Job::Callback { func, this, args } => {
                    mark_val(func, &mut obj_marks, &mut obj_work);
                    mark_val(this, &mut obj_marks, &mut obj_work);
                    for a in args {
                        mark_val(a, &mut obj_marks, &mut obj_work);
                    }
                }
                Job::PromiseReaction { reaction, value, .. } => {
                    mark_val(value, &mut obj_marks, &mut obj_work);
                    if let Some(v) = &reaction.on_fulfilled {
                        mark_val(v, &mut obj_marks, &mut obj_work);
                    }
                    if let Some(v) = &reaction.on_rejected {
                        mark_val(v, &mut obj_marks, &mut obj_work);
                    }
                    if let Some(o) = reaction.next {
                        mark_obj(o, &mut obj_marks, &mut obj_work);
                    }
                    if let Some(o) = reaction.async_resume {
                        mark_obj(o, &mut obj_marks, &mut obj_work);
                    }
                }
            }
        }

        // 2. Drain worklists + WeakMap ephemeron fixpoint.
        loop {
            while !obj_work.is_empty() || !ctx_work.is_empty() {
                while let Some(c) = ctx_work.pop() {
                    let ctx = &self.heap.contexts[c.0 as usize];
                    if let Some(p) = ctx.parent {
                        mark_ctx(p, &mut ctx_marks, &mut ctx_work);
                    }
                    for v in &ctx.slots {
                        mark_val(v, &mut obj_marks, &mut obj_work);
                    }
                }
                while let Some(o) = obj_work.pop() {
                    let obj = &self.heap.objects[o.0 as usize];
                    if let Some(p) = obj.proto {
                        mark_obj(p, &mut obj_marks, &mut obj_work);
                    }
                    for s in &obj.slots {
                        mark_slot(s, &mut obj_marks, &mut obj_work);
                    }
                    if let Some(dict) = &obj.dict {
                        for (_, prop) in dict.iter() {
                            mark_slot(&prop.slot, &mut obj_marks, &mut obj_work);
                        }
                    }
                    if let Some(syms) = &obj.symbols {
                        for (_, prop) in syms {
                            mark_slot(&prop.slot, &mut obj_marks, &mut obj_work);
                        }
                    }
                    if let Some(privs) = &obj.private {
                        for slot in privs.values() {
                            mark_slot(slot, &mut obj_marks, &mut obj_work);
                        }
                    }
                    match &obj.kind {
                        ObjectKind::Array(el) => {
                            for v in el {
                                mark_val(v, &mut obj_marks, &mut obj_work);
                            }
                        }
                        ObjectKind::Closure { ctx, this, home, field_init, .. } => {
                            if let Some(c) = ctx {
                                mark_ctx(*c, &mut ctx_marks, &mut ctx_work);
                            }
                            if let Some(t) = this {
                                mark_val(t, &mut obj_marks, &mut obj_work);
                            }
                            if let Some(h) = home {
                                mark_obj(*h, &mut obj_marks, &mut obj_work);
                            }
                            if let Some(fi) = field_init {
                                mark_obj(*fi, &mut obj_marks, &mut obj_work);
                            }
                        }
                        ObjectKind::Bound { target, this, args } => {
                            mark_obj(*target, &mut obj_marks, &mut obj_work);
                            mark_val(this, &mut obj_marks, &mut obj_work);
                            for a in args {
                                mark_val(a, &mut obj_marks, &mut obj_work);
                            }
                        }
                        ObjectKind::Map(entries) => {
                            for (k, v) in entries.iter() {
                                mark_val(k, &mut obj_marks, &mut obj_work);
                                mark_val(v, &mut obj_marks, &mut obj_work);
                            }
                        }
                        ObjectKind::Set(items) => {
                            for v in items.iter() {
                                mark_val(v, &mut obj_marks, &mut obj_work);
                            }
                        }
                        ObjectKind::WeakMap(_) => weak_maps.push(o),
                        ObjectKind::WeakSet(_) => weak_sets.push(o),
                        ObjectKind::Iterator(st) => match st {
                            IterState::Array { target, .. }
                            | IterState::TypedArray { target, .. }
                            | IterState::AsyncFromSync(target) => {
                                mark_obj(*target, &mut obj_marks, &mut obj_work)
                            }
                            IterState::Keys { obj: Some(t), .. } => mark_obj(*t, &mut obj_marks, &mut obj_work),
                            IterState::Script { iterator, next } => {
                                mark_val(iterator, &mut obj_marks, &mut obj_work);
                                mark_val(next, &mut obj_marks, &mut obj_work);
                            }
                            _ => {}
                        },
                        ObjectKind::Promise(pd) => {
                            mark_val(&pd.value, &mut obj_marks, &mut obj_work);
                            for rx in &pd.reactions {
                                if let Some(v) = &rx.on_fulfilled {
                                    mark_val(v, &mut obj_marks, &mut obj_work);
                                }
                                if let Some(v) = &rx.on_rejected {
                                    mark_val(v, &mut obj_marks, &mut obj_work);
                                }
                                if let Some(n) = rx.next {
                                    mark_obj(n, &mut obj_marks, &mut obj_work);
                                }
                                if let Some(a) = rx.async_resume {
                                    mark_obj(a, &mut obj_marks, &mut obj_work);
                                }
                            }
                        }
                        ObjectKind::PromiseResolver { promise, .. } => {
                            mark_obj(*promise, &mut obj_marks, &mut obj_work);
                        }
                        ObjectKind::PromiseHelper(kind) => match kind {
                            PromiseHelperKind::Finally { on_finally, .. } => mark_val(on_finally, &mut obj_marks, &mut obj_work),
                            PromiseHelperKind::ReturnValue(v) | PromiseHelperKind::ThrowValue(v) => {
                                mark_val(v, &mut obj_marks, &mut obj_work);
                            }
                            PromiseHelperKind::AllElement { results, promise, .. }
                            | PromiseHelperKind::AllSettledElement { results, promise, .. } => {
                                mark_obj(*results, &mut obj_marks, &mut obj_work);
                                mark_obj(*promise, &mut obj_marks, &mut obj_work);
                            }
                            PromiseHelperKind::AnyReject { errors, promise, .. } => {
                                mark_obj(*errors, &mut obj_marks, &mut obj_work);
                                mark_obj(*promise, &mut obj_marks, &mut obj_work);
                            }
                            PromiseHelperKind::WrapIterResult => {}
                        },
                        ObjectKind::Generator(gd) => {
                            if let Some(p) = gd.async_promise {
                                mark_obj(p, &mut obj_marks, &mut obj_work);
                            }
                            if let Some(p) = gd.active_promise {
                                mark_obj(p, &mut obj_marks, &mut obj_work);
                            }
                            for req in &gd.async_queue {
                                mark_val(&req.arg, &mut obj_marks, &mut obj_work);
                                mark_obj(req.promise, &mut obj_marks, &mut obj_work);
                            }
                            if let Some(sf) = &gd.frame {
                                mark_val(&sf.this, &mut obj_marks, &mut obj_work);
                                if let Some(c) = sf.ctx {
                                    mark_ctx(c, &mut ctx_marks, &mut ctx_work);
                                }
                                for a in &sf.args {
                                    mark_val(a, &mut obj_marks, &mut obj_work);
                                }
                                if let Some(o) = sf.callee {
                                    mark_obj(o, &mut obj_marks, &mut obj_work);
                                }
                                if let Some(o) = sf.home {
                                    mark_obj(o, &mut obj_marks, &mut obj_work);
                                }
                                if let Some(o) = sf.new_target {
                                    mark_obj(o, &mut obj_marks, &mut obj_work);
                                }
                                for h in &sf.handlers {
                                    if let Some(c) = h.ctx {
                                        mark_ctx(c, &mut ctx_marks, &mut ctx_work);
                                    }
                                }
                                for v in &sf.saved_stack {
                                    mark_val(v, &mut obj_marks, &mut obj_work);
                                }
                            }
                        }
                        ObjectKind::DataView { buffer, .. } | ObjectKind::TypedArray { buffer, .. } => {
                            mark_obj(*buffer, &mut obj_marks, &mut obj_work);
                        }
                        ObjectKind::Proxy(pd) => {
                            mark_obj(pd.target, &mut obj_marks, &mut obj_work);
                            mark_obj(pd.handler, &mut obj_marks, &mut obj_work);
                        }
                        ObjectKind::Ordinary
                        | ObjectKind::Native { .. }
                        | ObjectKind::HostFn { .. }
                        | ObjectKind::Error
                        | ObjectKind::BooleanBox(_)
                        | ObjectKind::NumberBox(_)
                        | ObjectKind::BigIntBox(_)
                        | ObjectKind::StringBox(_)
                        | ObjectKind::SymbolBox(_)
                        | ObjectKind::RegExp(_)
                        | ObjectKind::Date(_)
                        | ObjectKind::ArrayBuffer { .. }
                        | ObjectKind::ProxyRevoker(_)
                        | ObjectKind::Host(_)
                        | ObjectKind::Free => {}
                    }
                }
            }
            // Ephemeron step: for every live WeakMap, if a key is marked, mark its value.
            let mut newly_marked = false;
            for &wm in &weak_maps {
                if let ObjectKind::WeakMap(map) = &self.heap.objects[wm.0 as usize].kind {
                    for (&k, v) in map {
                        if obj_marks.get(k.0 as usize).copied().unwrap_or(false)
                            && let Value::Object(vo) = v
                            && !obj_marks.get(vo.0 as usize).copied().unwrap_or(true)
                        {
                            mark_obj(*vo, &mut obj_marks, &mut obj_work);
                            newly_marked = true;
                        }
                    }
                }
            }
            if !newly_marked {
                break;
            }
        }

        // 3. Prune dead WeakMap / WeakSet entries and the stacks of dead errors.
        self.error_traces.retain(|k, _| obj_marks.get(k.0 as usize).copied().unwrap_or(false));
        for wm in weak_maps {
            if let ObjectKind::WeakMap(map) = &mut self.heap.objects[wm.0 as usize].kind {
                map.retain(|k, _| obj_marks.get(k.0 as usize).copied().unwrap_or(false));
            }
        }
        for ws in weak_sets {
            if let ObjectKind::WeakSet(set) = &mut self.heap.objects[ws.0 as usize].kind {
                set.retain(|k| obj_marks.get(k.0 as usize).copied().unwrap_or(false));
            }
        }

        // 4. Sweep unmarked objects and contexts back onto free lists.
        let mut freed = 0u64;
        let mut live = 0usize;
        for (i, marked) in obj_marks.into_iter().enumerate() {
            if marked {
                live += 1;
            } else if !matches!(self.heap.objects[i].kind, ObjectKind::Free) {
                self.heap.objects[i] = Object::free_slot();
                self.heap.free_objects.push(i as u32);
                freed += 1;
            }
        }
        for (i, marked) in ctx_marks.into_iter().enumerate() {
            if !marked && !self.heap.contexts[i].free {
                self.heap.contexts[i].slots.clear();
                self.heap.contexts[i].parent = None;
                self.heap.contexts[i].free = true;
                self.heap.free_contexts.push(i as u32);
            }
        }
        self.heap.live_objects = live;
        self.heap.allocs_since_gc = 0;
        self.heap.gc_threshold = (live * 2).max(16_384);
        self.heap.gc_collections += 1;
        self.heap.gc_freed_objects += freed;
        // Invalidate any prototype-chain ICs that might reference a swept ObjRef.
        self.heap.proto_epoch = self.heap.proto_epoch.wrapping_add(1);
    }
}

/// Formats captured frames as V8 does: one `\n    at name (url:line)` per frame.
fn format_frames(frames: &[(Rc<FunctionCode>, u32)]) -> String {
    let mut out = String::new();
    for (code, ip) in frames {
        let line = code.lines.get((*ip as usize).saturating_sub(1)).copied().unwrap_or(0);
        let url = code.module_url.as_deref().unwrap_or("<anonymous>");
        if code.name.is_empty() {
            out.push_str(&format!("\n    at {url}:{line}"));
        } else {
            out.push_str(&format!("\n    at {} ({url}:{line})", code.name));
        }
    }
    out
}

pub fn primitive_to_string(v: &Value) -> String {
    match v {
        Value::Undefined | Value::Empty => "undefined".into(),
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => number_to_string(*n),
        Value::BigInt(b) => b.to_string(),
        Value::String(s) => s.to_string(),
        Value::Symbol(_) => "Symbol()".into(),
        Value::Object(_) => "[object Object]".into(),
    }
}

/// `%` on numbers: the sign follows the dividend (Rust's `%` on f64 already does).
fn js_rem(x: f64, y: f64) -> f64 {
    x % y
}

/// `**`: like `powf`, except `(±1) ** ±Infinity` and `1 ** NaN` are NaN in JS.
pub(crate) fn js_pow(x: f64, y: f64) -> f64 {
    if y.is_nan() || (x.abs() == 1.0 && y.is_infinite()) {
        return f64::NAN;
    }
    x.powf(y)
}

/// Resolves relative ES module specifiers (`./foo.js`, `../bar.js`) against an optional referrer.
pub fn resolve_module_specifier(referrer: Option<&str>, spec: &str) -> Rc<str> {
    if !(spec.starts_with("./") || spec.starts_with("../")) {
        return Rc::from(spec);
    }
    let Some(base) = referrer else {
        return Rc::from(spec);
    };
    let (prefix, path) = if let Some(idx) = base.find("://") {
        let after = &base[idx + 3..];
        if let Some(slash) = after.find('/') {
            (&base[..idx + 3 + slash], &after[slash..])
        } else {
            (base, "/")
        }
    } else {
        ("", base)
    };
    let mut segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    // Drop filename of referrer
    if !path.ends_with('/') {
        segs.pop();
    }
    for part in spec.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                segs.pop();
            }
            other => segs.push(other),
        }
    }
    let joined = segs.join("/");
    if !prefix.is_empty() {
        Rc::from(format!("{prefix}/{joined}"))
    } else if path.starts_with('/') {
        Rc::from(format!("/{joined}"))
    } else if base.starts_with("./") {
        Rc::from(format!("./{joined}"))
    } else {
        Rc::from(joined)
    }
}
