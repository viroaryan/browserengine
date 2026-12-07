//! The interpreter: runs bytecode, owns the heap and implements the language's
//! object model, conversions and operators.

use std::cell::Cell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::time::Instant;

use crate::bytecode::{FunctionCode, Op};
use crate::heap::*;
use crate::numconv::*;
use crate::value::*;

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
    pub boolean_proto: ObjRef,
    pub symbol_proto: ObjRef,
    pub error_proto: ObjRef,
    pub type_error_proto: ObjRef,
    pub range_error_proto: ObjRef,
    pub reference_error_proto: ObjRef,
    pub syntax_error_proto: ObjRef,
    pub regexp_proto: ObjRef,
    pub promise_proto: ObjRef,
    pub map_proto: ObjRef,
    pub set_proto: ObjRef,
    pub weak_map_proto: ObjRef,
    pub weak_set_proto: ObjRef,
    pub date_proto: ObjRef,
    pub iterator_proto: ObjRef,
    pub generator_proto: ObjRef,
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
        let iterator_proto = proto(ObjectKind::Ordinary);
        let global = proto(ObjectKind::Ordinary);
        let mut sub = |p| heap.alloc(Object::new(Some(p), ObjectKind::Ordinary));
        let generator_proto = sub(iterator_proto);
        let type_error_proto = sub(error_proto);
        let range_error_proto = sub(error_proto);
        let reference_error_proto = sub(error_proto);
        let syntax_error_proto = sub(error_proto);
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
            boolean_proto,
            symbol_proto,
            error_proto,
            type_error_proto,
            range_error_proto,
            reference_error_proto,
            syntax_error_proto,
            regexp_proto,
            promise_proto,
            map_proto,
            set_proto,
            weak_map_proto,
            weak_set_proto,
            date_proto,
            iterator_proto,
            generator_proto,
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
            deadline: None,
            terminating: false,
            ticks: 0,
            next_brand: 1,
            jobs: VecDeque::new(),
            symbols,
            sym_registry: HashMap::new(),
        };
        crate::builtins::install(&mut vm);
        vm
    }

    /// Parses, compiles and runs a classic script. Returns its completion value, or the
    /// uncaught exception rendered as `Name: message`.
    pub fn eval(&mut self, src: &str) -> Result<Value, String> {
        let program = crate::parser::parse_script(src).map_err(|e| e.to_string())?;
        let code = crate::compiler::compile_script(&program).map_err(|e| format!("SyntaxError: {e}"))?;
        self.terminating = false;
        let global = Value::Object(self.global);
        self.push_frame(code, None, global, Vec::new(), None, None, None, None, None, true).map_err(|e| self.describe_error(&e))?;
        match self.run() {
            Ok(v) => {
                if let Err(e) = self.run_jobs() {
                    self.terminating = false;
                    return Err(self.describe_error(&e));
                }
                Ok(v)
            }
            Err(e) => {
                self.terminating = false;
                Err(self.describe_error(&e))
            }
        }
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

    pub fn make_error(&mut self, proto: ObjRef, msg: &str) -> Value {
        let o = self.heap.alloc(Object::new(Some(proto), ObjectKind::Error));
        self.heap.get_mut(o).props.insert(Rc::from("message"), Property::hidden(Value::str(msg)));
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

    fn check_budget(&mut self) -> Result<(), Value> {
        self.budget = self.budget.saturating_sub(256);
        let out_of_time = self.deadline.is_some_and(|d| Instant::now() >= d);
        if self.budget == 0 || out_of_time {
            self.terminating = true;
            return Err(self.range_error("script terminated: it ran too long"));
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
            _ => {
                let s = self.display(&callee);
                Err(self.type_error(&format!("{s} is not a function")))
            }
        }
    }

    /// Calls a function from Rust (natives, callbacks).
    pub fn call(&mut self, callee: &Value, this: Value, args: &[Value]) -> Result<Value, Value> {
        match self.prepare_call(callee.clone(), this, args.to_vec(), true)? {
            Some(v) => Ok(v),
            None => self.run(),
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
            ObjectKind::Bound { target, args: bound_args, .. } => {
                let target = *target;
                let mut all = bound_args.clone();
                all.extend(args);
                let nt = if new_target == f { target } else { new_target };
                self.prepare_construct(Value::Object(target), all, nt, stop)
            }
            _ => not_ctor(self, &callee),
        }
    }

    pub fn construct(&mut self, callee: &Value, args: &[Value]) -> Result<Value, Value> {
        let Some(nt) = callee.as_object() else {
            let s = self.display(callee);
            return Err(self.type_error(&format!("{s} is not a constructor")));
        };
        match self.prepare_construct(callee.clone(), args.to_vec(), nt, true)? {
            Some(v) => Ok(v),
            None => self.run(),
        }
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
                    let async_p = self.complete_generator(gen_obj);
                    if let Some(p) = async_p {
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
                    self.suspend_current_frame();
                    return Ok(self.make_iter_result(val, false));
                }
                StepOutcome::Await(val) => {
                    let (gen_obj, async_promise) = self.suspend_current_frame();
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
                    return Ok(async_promise.map(Value::Object).unwrap_or(Value::Undefined));
                }
            }
        }
    }

    fn suspend_current_frame(&mut self) -> (Option<ObjRef>, Option<ObjRef>) {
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
        if let Some(g) = gen_obj
            && let ObjectKind::Generator(gd) = &mut self.heap.get_mut(g).kind
        {
            gd.state = GenState::SuspendedYield;
            gd.frame = Some(saved);
            async_promise = gd.async_promise;
        }
        (gen_obj, async_promise)
    }

    fn complete_generator(&mut self, gen_obj: ObjRef) -> Option<ObjRef> {
        if let ObjectKind::Generator(gd) = &mut self.heap.get_mut(gen_obj).kind {
            gd.state = GenState::Completed;
            gd.frame = None;
            return gd.async_promise;
        }
        None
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
                    let v = tri!(self.get_const_prop(&o, consts, name));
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
                    let v = tri!(self.get_const_prop(&o, consts, n));
                    self.stack.push(v);
                }
                Op::SetProp(n) => {
                    let v = pop!();
                    let o = pop!();
                    tri!(self.set_const_prop(&o, consts, n, v.clone(), code.strict));
                    self.stack.push(v);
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
                        if let Some(async_p) = self.complete_generator(gen_obj) {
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
                Op::Plus | Op::ToNumeric => {
                    if !matches!(self.stack.last(), Some(Value::Number(_))) {
                        tri!(self.op_unary_num_slow(UnaryNumOp::Plus));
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

    #[inline(always)]
    fn get_const_prop(&mut self, obj: &Value, consts: &[Value], idx: u32) -> Result<Value, Value> {
        let key: &str = match &consts[idx as usize] {
            Value::String(s) => s,
            _ => "",
        };
        self.get(obj, key)
    }

    #[inline(always)]
    fn set_const_prop(&mut self, obj: &Value, consts: &[Value], idx: u32, val: Value, strict: bool) -> Result<(), Value> {
        let key = match &consts[idx as usize] {
            Value::String(s) => Rc::clone(s),
            _ => Rc::from(""),
        };
        self.set(obj, key, val, strict)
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
        if let Some(Property { slot: Slot::Accessor { get, set }, .. }) = self.heap.get(o).props.get(&key) {
            g = *get;
            s = *set;
        }
        let slot = Slot::Accessor { get: get.or(g), set: set.or(s) };
        self.heap.get_mut(o).props.insert(key, Property { slot, enumerable: false, writable: true, configurable: true });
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
        let n = self.to_number(&cur)?;
        self.stack[at] = Value::Number(n + delta);
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn op_update_local_slow(&mut self, at: usize, inc: bool, prefix: bool) -> Result<(), Value> {
        let cur = self.stack[at].clone();
        let old = self.to_number(&cur)?;
        let new = if inc { old + 1.0 } else { old - 1.0 };
        self.stack[at] = Value::Number(new);
        self.stack.push(Value::Number(if prefix { new } else { old }));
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
        let x = self.to_number(&a)?;
        let y = self.to_number(&b)?;
        self.stack.push(Value::Number(kind.apply(x, y)));
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn op_unary_num_slow(&mut self, kind: UnaryNumOp) -> Result<(), Value> {
        let v = self.stack.pop().unwrap_or(Value::Undefined);
        let n = self.to_number(&v)?;
        let r = match kind {
            UnaryNumOp::Neg => -n,
            UnaryNumOp::Plus => n,
            UnaryNumOp::BitNot => !to_int32(n) as f64,
            UnaryNumOp::Inc => n + 1.0,
            UnaryNumOp::Dec => n - 1.0,
        };
        self.stack.push(Value::Number(r));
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
                    let copy = self.heap.ctx(c).clone();
                    self.heap.contexts.push(copy);
                    self.frames[fi].ctx = Some(CtxRef(self.heap.contexts.len() as u32 - 1));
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
                if self.heap.get(self.global).props.get(&key).is_none() {
                    let g = self.global;
                    self.heap.get_mut(g).props.insert(key, Property::data(Value::Undefined));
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
                    self.heap.get_mut(o).props.insert(Rc::from(i.to_string()), Property::data(a));
                }
                self.heap.get_mut(o).props.insert(Rc::from("length"), Property::hidden(Value::Number(len as f64)));
                self.stack.push(Value::Object(o));
            }
            Op::DeleteProp(n) => {
                let o = pop(&mut self.stack);
                let r = match o {
                    Value::Object(r) => self.delete_property(r, &const_name(n)),
                    _ => true,
                };
                self.stack.push(Value::Bool(r));
            }
            Op::DeleteElem => {
                let k = pop(&mut self.stack);
                let o = pop(&mut self.stack);
                let r = if let Value::Symbol(sym) = k {
                    match o {
                        Value::Object(r) => self.heap.get_mut(r).props.remove_sym(sym),
                        _ => true,
                    }
                } else {
                    let key = self.to_property_key(&k)?;
                    match o {
                        Value::Object(r) => self.delete_property(r, &key),
                        _ => true,
                    }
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
            Op::DefineField(n) => {
                let v = pop(&mut self.stack);
                let key = const_name(n);
                if let Some(Value::Object(o)) = self.stack.last().cloned() {
                    if &*key == "__proto__" {
                        match v {
                            Value::Object(p) => self.heap.get_mut(o).proto = Some(p),
                            Value::Null => self.heap.get_mut(o).proto = None,
                            _ => {}
                        }
                    } else {
                        self.define(o, key, v);
                    }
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
                self.heap.get_mut(cls).proto = Some(ctor_proto);
                self.heap.get_mut(proto).props.insert(Rc::from("constructor"), Property::hidden(Value::Object(cls)));
                self.heap.get_mut(cls).props.insert(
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
                    self.heap.get_mut(o).props.insert(key, Property::hidden(f));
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
                        self.heap.get_mut(o).props.insert(key, Property::hidden(f));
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
        self.heap.get_mut(o).props.insert(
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
        let props = &mut self.heap.get_mut(f).props;
        props.insert(Rc::from("length"), Property { slot: Slot::Data(Value::Number(len)), enumerable: false, writable: false, configurable: true });
        props.insert(Rc::from("name"), Property { slot: Slot::Data(Value::String(name)), enumerable: false, writable: false, configurable: true });
        f
    }

    /// Creates a constructor's `prototype` object the first time it is needed.
    fn ensure_prototype(&mut self, f: ObjRef) {
        let needs = match &self.heap.get(f).kind {
            ObjectKind::Closure { code, .. } => code.is_constructor && self.heap.get(f).props.get("prototype").is_none(),
            _ => false,
        };
        if needs {
            let p = self.heap.alloc(Object::new(Some(self.realm.object_proto), ObjectKind::Ordinary));
            self.heap.get_mut(p).props.insert(Rc::from("constructor"), Property::hidden(Value::Object(f)));
            self.heap.get_mut(f).props.insert(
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
        self.heap.get_mut(o).props.insert(key, Property::data(v));
    }

    pub fn define_hidden(&mut self, o: ObjRef, key: &str, v: Value) {
        self.heap.get_mut(o).props.insert(Rc::from(key), Property::hidden(v));
    }

    fn define_accessor(&mut self, o: ObjRef, key: Rc<str>, get: Option<ObjRef>, set: Option<ObjRef>) {
        let (mut g, mut s) = (None, None);
        if let Some(Property { slot: Slot::Accessor { get, set }, .. }) = self.heap.get(o).props.get(&key) {
            g = *get;
            s = *set;
        }
        let slot = Slot::Accessor { get: get.or(g), set: set.or(s) };
        self.heap.get_mut(o).props.insert(key, Property { slot, enumerable: true, writable: true, configurable: true });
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
            _ => {}
        }
        obj.props.get(key).map(|p| p.slot.clone())
    }

    pub fn get_own_property(&mut self, o: ObjRef, key: &str) -> Option<Property> {
        if key == "prototype" {
            self.ensure_prototype(o);
        }
        let obj = self.heap.get(o);
        if let Some(p) = obj.props.get(key) {
            return Some(p.clone());
        }
        let slot = self.own_slot(o, key)?;
        let length_like = key == "length";
        Some(Property { slot, enumerable: !length_like, writable: true, configurable: !length_like })
    }

    pub fn has_property(&mut self, mut o: ObjRef, key: &str) -> Result<bool, Value> {
        if key == "prototype" {
            self.ensure_prototype(o);
        }
        loop {
            if self.own_slot(o, key).is_some() {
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
        self.heap.get_mut(o).props.insert_sym(sym, Property::data(v));
    }

    pub fn define_sym_hidden(&mut self, o: ObjRef, sym: SymId, v: Value) {
        self.heap.get_mut(o).props.insert_sym(sym, Property::hidden(v));
    }

    pub fn define_sym_accessor(&mut self, o: ObjRef, sym: SymId, get: Option<ObjRef>, set: Option<ObjRef>, enumerable: bool) {
        let (mut g, mut s) = (None, None);
        if let Some(Property { slot: Slot::Accessor { get, set }, .. }) = self.heap.get(o).props.get_sym(sym) {
            g = *get;
            s = *set;
        }
        let slot = Slot::Accessor { get: get.or(g), set: set.or(s) };
        self.heap.get_mut(o).props.insert_sym(sym, Property { slot, enumerable, writable: true, configurable: true });
    }

    pub fn has_sym(&self, mut o: ObjRef, sym: SymId) -> bool {
        loop {
            if self.heap.get(o).props.get_sym(sym).is_some() {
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
            if let Some(p) = self.heap.get(o).props.get_sym(sym) {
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
        let mut cur = Some(o);
        while let Some(c) = cur {
            if let Some(p) = self.heap.get(c).props.get_sym(sym).cloned() {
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
                            if let Some(prop) = self.heap.get_mut(o).props.get_sym_mut(sym) {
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
        if key == "prototype" {
            self.ensure_prototype(o);
        }
        loop {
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
        if let (Value::Object(o), Value::Number(n)) = (base, key)
            && let ObjectKind::Array(el) = &self.heap.get(*o).kind
            && *n >= 0.0
            && n.fract() == 0.0
            && let Some(v) = el.get(*n as usize)
            && !matches!(v, Value::Empty)
        {
            return Ok(v.clone());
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
        if let (Value::Object(o), Value::Number(n)) = (base, key)
            && *n >= 0.0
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
        if let Some(p) = self.heap.get_mut(o).props.get_mut(&key) {
            match &mut p.slot {
                Slot::Data(slot) if p.writable => {
                    *slot = v;
                    return Ok(());
                }
                Slot::Data(_) => return self.readonly(strict, &key),
                Slot::Accessor { set, .. } => {
                    let set = *set;
                    return self.call_setter(set, base, v, strict, &key);
                }
            }
        }
        // Inherited setters and read-only properties.
        let mut p = self.heap.get(o).proto;
        while let Some(pr) = p {
            if let Some(prop) = self.heap.get(pr).props.get(&key) {
                match &prop.slot {
                    Slot::Accessor { set, .. } => {
                        let set = *set;
                        return self.call_setter(set, base, v, strict, &key);
                    }
                    Slot::Data(_) if !prop.writable => return self.readonly(strict, &key),
                    Slot::Data(_) => break,
                }
            }
            p = self.heap.get(pr).proto;
        }
        if !self.heap.get(o).extensible {
            return if strict { Err(self.type_error(&format!("Cannot add property {key}, object is not extensible"))) } else { Ok(()) };
        }
        self.heap.get_mut(o).props.insert(key, Property::data(v));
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
        if let ObjectKind::Array(el) = &mut self.heap.get_mut(o).kind
            && let Some(i) = array_index(key)
        {
            if i < el.len() {
                el[i] = Value::Empty;
            }
            return true;
        }
        let obj = self.heap.get_mut(o);
        match obj.props.get(key) {
            Some(p) if !p.configurable => false,
            Some(_) => obj.props.remove(key),
            None => true,
        }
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
            _ => {}
        }
        let mut indexed: Vec<(usize, Rc<str>)> = Vec::new();
        let mut named = Vec::new();
        for (k, p) in obj.props.iter() {
            if only_enumerable && !p.enumerable {
                continue;
            }
            match array_index(k) {
                Some(i) => indexed.push((i, k.clone())),
                None => named.push(k.clone()),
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
                let (k, p) = self.heap.get(self.global).props.entry_at((c & 0xFFFF_FFFF) as usize)?;
                match &p.slot {
                    Slot::Data(v) if k == key => Some(v.clone()),
                    _ => None,
                }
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
                match self.heap.get_mut(g).props.entry_at_mut((c & 0xFFFF_FFFF) as usize) {
                    Some((k, p)) if k == key && p.writable && matches!(p.slot, Slot::Data(_)) => {
                        p.slot = Slot::Data(v.clone());
                        true
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    }

    /// Records where a global name resolved, for the next execution of this instruction.
    fn global_ic_fill(&mut self, code: &FunctionCode, n: u32, key: &Rc<str>) {
        let cell = &code.global_ic[n as usize];
        if let Some(&i) = self.global_lex_index.get(key) {
            cell.set(IC_LEX | i as u64);
        } else if let Some(i) = self.heap.get(self.global).props.position(key) {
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
        if let Some(Property { slot: Slot::Data(v), .. }) = self.heap.get(g).props.get(key) {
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
            Value::Symbol(_) => return Err(self.type_error("Cannot convert a Symbol value to a number")),
            Value::Object(_) => {
                let p = self.to_primitive(v, Hint::Number)?;
                self.to_number(&p)?
            }
        })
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
            Value::Symbol(id) => self.symbol_to_string(*id),
            Value::Object(o) => {
                let o = *o;
                match &self.heap.get(o).kind {
                    ObjectKind::Closure { code, .. } => format!("function {}", code.name),
                    ObjectKind::Native { .. } | ObjectKind::Bound { .. } => "function".into(),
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
                            let val = match self.heap.get(o).props.get(k) {
                                Some(Property { slot: Slot::Data(x), .. }) => x.clone(),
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
        Ok(Value::Number(self.to_number(&pa)? + self.to_number(&pb)?))
    }

    pub fn loose_equals(&mut self, a: &Value, b: &Value) -> Result<bool, Value> {
        Ok(match (a, b) {
            (Value::Undefined | Value::Null, Value::Undefined | Value::Null) => true,
            (Value::Undefined | Value::Null, _) | (_, Value::Undefined | Value::Null) => false,
            (Value::Number(_), Value::String(s)) => strict_equals(a, &Value::Number(string_to_number(s))),
            (Value::String(s), Value::Number(_)) => strict_equals(&Value::Number(string_to_number(s)), b),
            (Value::Bool(x), _) => {
                let n = Value::Number(*x as u8 as f64);
                return self.loose_equals(&n, b);
            }
            (_, Value::Bool(y)) => {
                let n = Value::Number(*y as u8 as f64);
                return self.loose_equals(a, &n);
            }
            (Value::Object(_), Value::Number(_) | Value::String(_)) => {
                let p = self.to_primitive(a, Hint::Default)?;
                return self.loose_equals(&p, b);
            }
            (Value::Number(_) | Value::String(_), Value::Object(_)) => {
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
        let x = self.to_number(&pa)?;
        let y = self.to_number(&pb)?;
        if x.is_nan() || y.is_nan() {
            return Ok(None);
        }
        Ok(Some(x < y))
    }

    fn op_in(&mut self, a: &Value, b: &Value) -> Result<Value, Value> {
        let Value::Object(o) = b else {
            let s = self.display(b);
            return Err(self.type_error(&format!("Cannot use 'in' operator to search for a key in {s}")));
        };
        if let Value::Symbol(sym) = a {
            return Ok(Value::Bool(self.has_sym(*o, *sym)));
        }
        let key = self.to_property_key(a)?;
        Ok(Value::Bool(self.has_property(*o, &key)?))
    }

    fn op_instance_of(&mut self, a: &Value, b: &Value) -> Result<Value, Value> {
        if let Value::Object(_) = b {
            let sym = self.realm.sym_has_instance;
            let checker = self.get_sym(b, sym)?;
            if !checker.is_nullish() {
                let res = self.call(&checker, b.clone(), &[a.clone()])?;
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
                    && self.heap.get(o).props.get_sym(sym_it).is_none()
                {
                    return Ok(self.new_iterator(IterState::Array { target: o, index: 0 }));
                }
                if matches!(self.heap.get(o).kind, ObjectKind::Iterator(_) | ObjectKind::Generator(_))
                    && self.heap.get(o).props.get_sym(sym_it).is_none()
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
                    ObjectKind::Array(_) | ObjectKind::StringBox(_) if &*k != "length" && array_index(&k).is_some() => true,
                    _ => self.heap.get(c).props.get(&k).is_some_and(|p| p.enumerable),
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
            return Ok((!done).then(|| self.get(&res, "value")).transpose()?);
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
}

pub fn primitive_to_string(v: &Value) -> String {
    match v {
        Value::Undefined | Value::Empty => "undefined".into(),
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => number_to_string(*n),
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
