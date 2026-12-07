//! The interpreter: runs bytecode, owns the heap and implements the language's
//! object model, conversions and operators.

use std::collections::HashMap;
use std::rc::Rc;
use std::time::Instant;

use crate::bytecode::{FunctionCode, Op};
use crate::heap::*;
use crate::numconv::*;
use crate::value::*;

const MAX_FRAMES: usize = 10_000;

/// A top-level `let`/`const`/`class` binding, shared by every script in the realm.
struct GlobalLex {
    name: Rc<str>,
    value: Value,
    is_const: bool,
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
    handlers: Vec<Handler>,
    construct: Option<ObjRef>,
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
    pub error_proto: ObjRef,
    pub type_error_proto: ObjRef,
    pub range_error_proto: ObjRef,
    pub reference_error_proto: ObjRef,
    pub syntax_error_proto: ObjRef,
    pub iterator_proto: ObjRef,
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
        let error_proto = proto(ObjectKind::Ordinary);
        let iterator_proto = proto(ObjectKind::Ordinary);
        let global = proto(ObjectKind::Ordinary);
        let mut sub = |p| heap.alloc(Object::new(Some(p), ObjectKind::Ordinary));
        let type_error_proto = sub(error_proto);
        let range_error_proto = sub(error_proto);
        let reference_error_proto = sub(error_proto);
        let syntax_error_proto = sub(error_proto);
        let realm = Realm {
            object_proto,
            function_proto,
            array_proto,
            string_proto,
            number_proto,
            boolean_proto,
            error_proto,
            type_error_proto,
            range_error_proto,
            reference_error_proto,
            syntax_error_proto,
            iterator_proto,
        };
        let mut vm = Vm {
            heap,
            stack: Vec::with_capacity(1024),
            frames: Vec::new(),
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
        self.push_frame(code, None, global, Vec::new(), None, None, true).map_err(|e| self.describe_error(&e))?;
        match self.run() {
            Ok(v) => Ok(v),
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
        construct: Option<ObjRef>,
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
        self.frames.push(Frame { code, ip: 0, base, this, ctx, args, callee, handlers: Vec::new(), construct, stop });
        Ok(())
    }

    /// Sets up a call. Script functions get a frame (returns None); natives run now.
    fn prepare_call(&mut self, callee: Value, this: Value, args: Vec<Value>, stop: bool) -> Result<Option<Value>, Value> {
        let Value::Object(f) = callee else {
            let s = self.display(&callee);
            return Err(self.type_error(&format!("{s} is not a function")));
        };
        match &self.heap.get(f).kind {
            ObjectKind::Closure { code, ctx, this: lexical_this } => {
                let code = code.clone();
                let ctx = *ctx;
                let this = match lexical_this {
                    Some(t) => t.clone(),
                    None if !code.strict && this.is_nullish() => Value::Object(self.global),
                    None => this,
                };
                self.push_frame(code, ctx, this, args, Some(f), None, stop)?;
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
            ObjectKind::Closure { code, ctx, .. } if code.is_constructor => {
                let code = code.clone();
                let ctx = *ctx;
                let proto = match self.get(&Value::Object(new_target), "prototype")? {
                    Value::Object(p) => p,
                    _ => self.realm.object_proto,
                };
                let this = self.heap.alloc(Object::new(Some(proto), ObjectKind::Ordinary));
                self.push_frame(code, ctx, Value::Object(this), args, Some(f), Some(this), stop)?;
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
        loop {
            let err = match self.step_loop() {
                Ok(v) => return Ok(v),
                Err(e) => e,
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
                let f = self.frames.pop().expect("frame");
                self.stack.truncate(f.base);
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

    #[allow(clippy::cognitive_complexity)]
    fn step_loop(&mut self) -> Result<Value, Value> {
        'outer: loop {
            let fi = self.frames.len() - 1;
            let code = self.frames[fi].code.clone();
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
            macro_rules! peek {
                () => {
                    self.stack.last().cloned().unwrap_or(Value::Undefined)
                };
            }
            macro_rules! binop {
                ($f:ident) => {{
                    let b = pop!();
                    let a = pop!();
                    let r = tri!(self.$f(&a, &b));
                    self.stack.push(r);
                }};
            }
            macro_rules! numop {
                ($f:expr) => {{
                    let b = pop!();
                    let a = pop!();
                    let r = match (&a, &b) {
                        (Value::Number(x), Value::Number(y)) => $f(*x, *y),
                        _ => {
                            let x = tri!(self.to_number(&a));
                            let y = tri!(self.to_number(&b));
                            $f(x, y)
                        }
                    };
                    self.stack.push(Value::Number(r));
                }};
            }
            // Budget and deadline are checked on backward jumps (every loop iteration
            // passes one) and on calls (recursion), not on every instruction.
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
            macro_rules! name {
                ($i:expr) => {
                    match &code.consts[$i as usize] {
                        Value::String(s) => s.clone(),
                        _ => Rc::from(""),
                    }
                };
            }

            loop {
                let op = code.code[ip];
                ip += 1;
                match op {
                    Op::Const(i) => self.stack.push(code.consts[i as usize].clone()),
                    Op::Undefined => self.stack.push(Value::Undefined),
                    Op::Null => self.stack.push(Value::Null),
                    Op::True => self.stack.push(Value::Bool(true)),
                    Op::False => self.stack.push(Value::Bool(false)),
                    Op::Empty => self.stack.push(Value::Empty),
                    Op::Pop => {
                        self.stack.pop();
                    }
                    Op::Dup => {
                        let v = peek!();
                        self.stack.push(v);
                    }
                    Op::Dup2 => {
                        let n = self.stack.len();
                        let a = self.stack[n - 2].clone();
                        let b = self.stack[n - 1].clone();
                        self.stack.push(a);
                        self.stack.push(b);
                    }
                    Op::Swap => {
                        let n = self.stack.len();
                        self.stack.swap(n - 1, n - 2);
                    }
                    Op::Rot3 => {
                        let v = pop!();
                        let n = self.stack.len();
                        self.stack.insert(n - 2, v);
                    }
                    Op::Rot4 => {
                        let v = pop!();
                        let n = self.stack.len();
                        self.stack.insert(n - 3, v);
                    }
                    Op::LoadLocal(i) => self.stack.push(self.stack[base + i as usize].clone()),
                    Op::StoreLocal(i) => self.stack[base + i as usize] = peek!(),
                    Op::UpdateLocal { slot, inc, prefix } => {
                        let at = base + slot as usize;
                        let old = match &self.stack[at] {
                            Value::Number(n) => *n,
                            other => {
                                let other = other.clone();
                                tri!(self.to_number(&other))
                            }
                        };
                        let new = if inc { old + 1.0 } else { old - 1.0 };
                        self.stack[at] = Value::Number(new);
                        self.stack.push(Value::Number(if prefix { new } else { old }));
                    }
                    Op::LoadLocalChecked(i, n) => {
                        let v = self.stack[base + i as usize].clone();
                        if matches!(v, Value::Empty) {
                            let msg = format!("Cannot access '{}' before initialization", name!(n));
                            let e = self.reference_error(&msg);
                            tri!(Err::<(), Value>(e));
                        }
                        self.stack.push(v);
                    }
                    Op::StoreLocalChecked(i, n) => {
                        if matches!(self.stack[base + i as usize], Value::Empty) {
                            let msg = format!("Cannot access '{}' before initialization", name!(n));
                            let e = self.reference_error(&msg);
                            tri!(Err::<(), Value>(e));
                        }
                        self.stack[base + i as usize] = peek!();
                    }
                    Op::LoadCtx(d, i) => {
                        let c = self.ctx_at(self.frames[fi].ctx, d);
                        self.stack.push(self.heap.ctx(c).slots[i as usize].clone());
                    }
                    Op::StoreCtx(d, i) => {
                        let c = self.ctx_at(self.frames[fi].ctx, d);
                        let v = peek!();
                        self.heap.ctx_mut(c).slots[i as usize] = v;
                    }
                    Op::LoadCtxChecked(d, i, n) => {
                        let c = self.ctx_at(self.frames[fi].ctx, d);
                        let v = self.heap.ctx(c).slots[i as usize].clone();
                        if matches!(v, Value::Empty) {
                            let msg = format!("Cannot access '{}' before initialization", name!(n));
                            let e = self.reference_error(&msg);
                            tri!(Err::<(), Value>(e));
                        }
                        self.stack.push(v);
                    }
                    Op::StoreCtxChecked(d, i, n) => {
                        let c = self.ctx_at(self.frames[fi].ctx, d);
                        if matches!(self.heap.ctx(c).slots[i as usize], Value::Empty) {
                            let msg = format!("Cannot access '{}' before initialization", name!(n));
                            let e = self.reference_error(&msg);
                            tri!(Err::<(), Value>(e));
                        }
                        let v = peek!();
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
                    Op::LoadGlobal(n) => {
                        if let Some(v) = self.global_ic_load(&code, n) {
                            self.stack.push(v);
                            continue;
                        }
                        let key = name!(n);
                        let v = tri!(self.load_global(&key));
                        self.global_ic_fill(&code, n, &key);
                        self.stack.push(v);
                    }
                    Op::StoreGlobal(n) => {
                        let v = peek!();
                        if self.global_ic_store(&code, n, &v) {
                            continue;
                        }
                        let key = name!(n);
                        tri!(self.store_global(key.clone(), v, code.strict));
                        self.global_ic_fill(&code, n, &key);
                    }
                    Op::TypeofGlobal(n) => {
                        let key = name!(n);
                        let lex = self.global_lex_index.get(&key).map(|&i| self.global_lex[i as usize].value.clone());
                        let v = match lex {
                            Some(Value::Empty) => {
                                let e = self.reference_error(&format!("Cannot access '{key}' before initialization"));
                                tri!(Err::<Value, Value>(e))
                            }
                            Some(v) => v,
                            None if tri!(self.has_property(self.global, &key)) => tri!(self.get(&Value::Object(self.global), &key)),
                            None => Value::Undefined,
                        };
                        let t = self.type_of(&v);
                        self.stack.push(Value::str(t));
                    }
                    Op::DeleteGlobal(n) => {
                        let key = name!(n);
                        let g = self.global;
                        let ok = self.delete_property(g, &key);
                        self.stack.push(Value::Bool(ok));
                    }
                    Op::DeclareVar(n) => {
                        let key = name!(n);
                        if self.heap.get(self.global).props.get(&key).is_none() {
                            let g = self.global;
                            self.heap.get_mut(g).props.insert(key, Property::data(Value::Undefined));
                        }
                    }
                    Op::DeclareLex(n, is_const) => {
                        let key = name!(n);
                        if self.global_lex_index.contains_key(&key) {
                            let e = self.syntax_error(&format!("Identifier '{key}' has already been declared"));
                            tri!(Err::<(), Value>(e));
                        }
                        self.global_lex_index.insert(key.clone(), self.global_lex.len() as u32);
                        self.global_lex.push(GlobalLex { name: key, value: Value::Empty, is_const });
                        self.lex_epoch += 1;
                    }
                    Op::InitGlobalLex(n) => {
                        let v = peek!();
                        if let Some(&i) = self.global_lex_index.get(&name!(n)) {
                            self.global_lex[i as usize].value = v;
                        }
                    }
                    Op::ThrowConstAssign(n) => {
                        let e = self.type_error(&format!("Assignment to constant variable '{}'.", name!(n)));
                        tri!(Err::<(), Value>(e));
                    }
                    Op::LoadArg(i) => {
                        let v = self.frames[fi].args.get(i as usize).cloned().unwrap_or(Value::Undefined);
                        self.stack.push(v);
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
                    Op::Callee => {
                        let c = self.frames[fi].callee.map(Value::Object).unwrap_or(Value::Undefined);
                        self.stack.push(c);
                    }
                    Op::This => {
                        let t = self.frames[fi].this.clone();
                        self.stack.push(t);
                    }
                    Op::GetProp(n) => {
                        let o = pop!();
                        let v = tri!(self.get(&o, &name!(n)));
                        self.stack.push(v);
                    }
                    Op::SetProp(n) => {
                        let v = pop!();
                        let o = pop!();
                        tri!(self.set(&o, name!(n), v.clone(), code.strict));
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
                    Op::DeleteProp(n) => {
                        let o = pop!();
                        let r = match o {
                            Value::Object(r) => self.delete_property(r, &name!(n)),
                            _ => true,
                        };
                        self.stack.push(Value::Bool(r));
                    }
                    Op::DeleteElem => {
                        let k = pop!();
                        let o = pop!();
                        let key = tri!(self.to_property_key(&k));
                        let r = match o {
                            Value::Object(r) => self.delete_property(r, &key),
                            _ => true,
                        };
                        self.stack.push(Value::Bool(r));
                    }
                    Op::RequireObjectCoercible => {
                        if self.stack.last().is_some_and(Value::is_nullish) {
                            let v = peek!();
                            let s = self.display(&v);
                            let e = self.type_error(&format!("Cannot destructure '{s}' as it is {s}."));
                            tri!(Err::<(), Value>(e));
                        }
                    }
                    Op::NewObject => {
                        let o = self.new_object();
                        self.stack.push(o);
                    }
                    Op::NewArray => {
                        let a = self.new_array(Vec::new());
                        self.stack.push(a);
                    }
                    Op::ArrayPush | Op::ArrayPushHole => {
                        let v = if op == Op::ArrayPush { pop!() } else { Value::Empty };
                        if let Some(Value::Object(a)) = self.stack.last()
                            && let ObjectKind::Array(el) = &mut self.heap.get_mut(*a).kind
                        {
                            el.push(v);
                        }
                    }
                    Op::ArrayPushSpread => {
                        let src = pop!();
                        let items = tri!(self.iterate_to_vec(&src));
                        if let Some(Value::Object(a)) = self.stack.last()
                            && let ObjectKind::Array(el) = &mut self.heap.get_mut(*a).kind
                        {
                            el.extend(items);
                        }
                    }
                    Op::DefineField(n) => {
                        let v = pop!();
                        let key = name!(n);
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
                        let v = pop!();
                        let k = pop!();
                        let key = tri!(self.to_property_key(&k));
                        if let Some(Value::Object(o)) = self.stack.last().cloned() {
                            self.define(o, key, v);
                        }
                    }
                    Op::DefineGetter(_) | Op::DefineSetter(_) | Op::DefineGetterComputed | Op::DefineSetterComputed => {
                        let f = pop!().as_object();
                        let key = match op {
                            Op::DefineGetter(n) | Op::DefineSetter(n) => name!(n),
                            _ => {
                                let k = pop!();
                                tri!(self.to_property_key(&k))
                            }
                        };
                        let is_get = matches!(op, Op::DefineGetter(_) | Op::DefineGetterComputed);
                        if let Some(Value::Object(o)) = self.stack.last().cloned() {
                            self.define_accessor(o, key, if is_get { f } else { None }, if is_get { None } else { f });
                        }
                    }
                    Op::CopyDataProps => {
                        let src = pop!();
                        if let Some(Value::Object(o)) = self.stack.last().cloned() {
                            tri!(self.copy_data_props(o, &src, &[]));
                        }
                    }
                    Op::ObjectRest(n) => {
                        let mut keys = Vec::with_capacity(n as usize);
                        for _ in 0..n {
                            let k = pop!();
                            keys.push(tri!(self.to_property_key(&k)));
                        }
                        let src = pop!();
                        let o = self.new_object();
                        if let Value::Object(r) = o {
                            tri!(self.copy_data_props(r, &src, &keys));
                        }
                        self.stack.push(o);
                    }
                    Op::Closure(i) => {
                        let fcode = code.functions[i as usize].clone();
                        let ctx = self.frames[fi].ctx;
                        let this = fcode.is_arrow.then(|| self.frames[fi].this.clone());
                        let f = self.make_closure(fcode, ctx, this);
                        self.stack.push(Value::Object(f));
                    }
                    Op::Call(_) | Op::CallSpread => {
                        let args = match op {
                            Op::Call(argc) => {
                                let at = self.stack.len() - argc as usize;
                                self.stack.split_off(at)
                            }
                            _ => {
                                let a = pop!();
                                self.array_values(&a)
                            }
                        };
                        let this = pop!();
                        let callee = pop!();
                        self.frames[fi].ip = ip;
                        match tri!(self.prepare_call(callee, this, args, false)) {
                            Some(v) => self.stack.push(v),
                            None => continue 'outer,
                        }
                    }
                    Op::New(_) | Op::NewSpread => {
                        let args = match op {
                            Op::New(argc) => {
                                let at = self.stack.len() - argc as usize;
                                self.stack.split_off(at)
                            }
                            _ => {
                                let a = pop!();
                                self.array_values(&a)
                            }
                        };
                        let callee = pop!();
                        self.frames[fi].ip = ip;
                        let nt = match callee.as_object() {
                            Some(o) => o,
                            None => {
                                let s = self.display(&callee);
                                let e = self.type_error(&format!("{s} is not a constructor"));
                                tri!(Err::<ObjRef, Value>(e))
                            }
                        };
                        match tri!(self.prepare_construct(callee, args, nt, false)) {
                            Some(v) => self.stack.push(v),
                            None => continue 'outer,
                        }
                    }
                    Op::Return => {
                        let result = pop!();
                        let frame = self.frames.pop().expect("frame");
                        self.stack.truncate(frame.base);
                        let result = match frame.construct {
                            Some(t) if !matches!(result, Value::Object(_)) => Value::Object(t),
                            _ => result,
                        };
                        if frame.stop {
                            return Ok(result);
                        }
                        self.stack.push(result);
                        continue 'outer;
                    }
                    Op::Neg => {
                        let v = pop!();
                        let n = tri!(self.to_number(&v));
                        self.stack.push(Value::Number(-n));
                    }
                    Op::Plus | Op::ToNumeric => {
                        let v = pop!();
                        let n = match v {
                            Value::Number(n) => n,
                            _ => tri!(self.to_number(&v)),
                        };
                        self.stack.push(Value::Number(n));
                    }
                    Op::Not => {
                        let v = pop!();
                        self.stack.push(Value::Bool(!v.truthy()));
                    }
                    Op::BitNot => {
                        let v = pop!();
                        let n = tri!(self.to_number(&v));
                        self.stack.push(Value::Number(!to_int32(n) as f64));
                    }
                    Op::TypeOf => {
                        let v = pop!();
                        let t = self.type_of(&v);
                        self.stack.push(Value::str(t));
                    }
                    Op::Inc | Op::Dec => {
                        let v = pop!();
                        let n = match v {
                            Value::Number(n) => n,
                            _ => tri!(self.to_number(&v)),
                        };
                        self.stack.push(Value::Number(if op == Op::Inc { n + 1.0 } else { n - 1.0 }));
                    }
                    Op::ConcatN(n) => {
                        let at = self.stack.len() - n as usize;
                        let parts = self.stack.split_off(at);
                        let mut s = String::new();
                        for p in &parts {
                            let t = tri!(self.to_string(p));
                            s.push_str(&t);
                        }
                        self.stack.push(Value::String(Rc::from(s)));
                    }
                    Op::Add => {
                        let b = pop!();
                        let a = pop!();
                        let r = match (&a, &b) {
                            (Value::Number(x), Value::Number(y)) => Value::Number(x + y),
                            (Value::String(x), Value::String(y)) => {
                                let mut s = String::with_capacity(x.len() + y.len());
                                s.push_str(x);
                                s.push_str(y);
                                Value::String(Rc::from(s))
                            }
                            _ => tri!(self.add(&a, &b)),
                        };
                        self.stack.push(r);
                    }
                    Op::Sub => numop!(|x: f64, y: f64| x - y),
                    Op::Mul => numop!(|x: f64, y: f64| x * y),
                    Op::Div => numop!(|x: f64, y: f64| x / y),
                    Op::Mod => numop!(js_rem),
                    Op::Exp => numop!(js_pow),
                    Op::Shl => numop!(|x: f64, y: f64| to_int32(x).wrapping_shl(to_uint32(y) & 31) as f64),
                    Op::Shr => numop!(|x: f64, y: f64| (to_int32(x) >> (to_uint32(y) & 31)) as f64),
                    Op::UShr => numop!(|x: f64, y: f64| (to_uint32(x) >> (to_uint32(y) & 31)) as f64),
                    Op::BitAnd => numop!(|x: f64, y: f64| (to_int32(x) & to_int32(y)) as f64),
                    Op::BitOr => numop!(|x: f64, y: f64| (to_int32(x) | to_int32(y)) as f64),
                    Op::BitXor => numop!(|x: f64, y: f64| (to_int32(x) ^ to_int32(y)) as f64),
                    Op::Eq => binop!(op_loose_eq),
                    Op::NotEq => binop!(op_loose_neq),
                    Op::StrictEq => {
                        let b = pop!();
                        let a = pop!();
                        self.stack.push(Value::Bool(strict_equals(&a, &b)));
                    }
                    Op::StrictNotEq => {
                        let b = pop!();
                        let a = pop!();
                        self.stack.push(Value::Bool(!strict_equals(&a, &b)));
                    }
                    Op::Lt => {
                        let b = pop!();
                        let a = pop!();
                        let r = match (&a, &b) {
                            (Value::Number(x), Value::Number(y)) => x < y,
                            _ => tri!(self.compare(&a, &b, true)) == Some(true),
                        };
                        self.stack.push(Value::Bool(r));
                    }
                    Op::Gt => {
                        let b = pop!();
                        let a = pop!();
                        let r = match (&a, &b) {
                            (Value::Number(x), Value::Number(y)) => x > y,
                            _ => tri!(self.compare(&b, &a, false)) == Some(true),
                        };
                        self.stack.push(Value::Bool(r));
                    }
                    Op::LtEq => {
                        let b = pop!();
                        let a = pop!();
                        let r = match (&a, &b) {
                            (Value::Number(x), Value::Number(y)) => x <= y,
                            _ => tri!(self.compare(&b, &a, false)) == Some(false),
                        };
                        self.stack.push(Value::Bool(r));
                    }
                    Op::GtEq => {
                        let b = pop!();
                        let a = pop!();
                        let r = match (&a, &b) {
                            (Value::Number(x), Value::Number(y)) => x >= y,
                            _ => tri!(self.compare(&a, &b, true)) == Some(false),
                        };
                        self.stack.push(Value::Bool(r));
                    }
                    Op::In => binop!(op_in),
                    Op::InstanceOf => binop!(op_instance_of),
                    Op::Jump(t) => {
                        backedge!(t);
                        ip = t as usize;
                    }
                    Op::JumpIfFalse(t) => {
                        if !pop!().truthy() {
                            backedge!(t);
                            ip = t as usize;
                        }
                    }
                    Op::JumpIfTrue(t) => {
                        if pop!().truthy() {
                            backedge!(t);
                            ip = t as usize;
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
                    Op::Throw => {
                        let v = pop!();
                        tri!(Err::<(), Value>(v));
                    }
                    Op::EnterTry(t) => {
                        let h = Handler { target: t as usize, stack_len: self.stack.len(), ctx: self.frames[fi].ctx };
                        self.frames[fi].handlers.push(h);
                    }
                    Op::ExitTry => {
                        self.frames[fi].handlers.pop();
                    }
                    Op::GetIterator => {
                        let v = pop!();
                        let it = tri!(self.get_iterator(&v));
                        self.stack.push(it);
                    }
                    Op::ForInPrepare => {
                        let v = pop!();
                        let it = tri!(self.for_in_iterator(&v));
                        self.stack.push(it);
                    }
                    Op::IterNext(t) => {
                        let it = peek!();
                        match tri!(self.iter_next(&it)) {
                            Some(v) => self.stack.push(v),
                            None => ip = t as usize,
                        }
                    }
                    Op::IterStep => {
                        let it = peek!();
                        let v = tri!(self.iter_next(&it)).unwrap_or(Value::Undefined);
                        self.stack.push(v);
                    }
                    Op::IterRest => {
                        let it = peek!();
                        let mut rest = Vec::new();
                        while let Some(v) = tri!(self.iter_next(&it)) {
                            rest.push(v);
                        }
                        let a = self.new_array(rest);
                        self.stack.push(a);
                    }
                    Op::Debugger => {}
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // Object creation

    pub fn new_object(&mut self) -> Value {
        Value::Object(self.heap.alloc(Object::new(Some(self.realm.object_proto), ObjectKind::Ordinary)))
    }

    pub fn new_array(&mut self, items: Vec<Value>) -> Value {
        Value::Object(self.heap.alloc(Object::new(Some(self.realm.array_proto), ObjectKind::Array(items))))
    }

    fn make_closure(&mut self, code: Rc<FunctionCode>, ctx: Option<CtxRef>, this: Option<Value>) -> ObjRef {
        let len = code.length as f64;
        let name = code.name.clone();
        let f = self.heap.alloc(Object::new(Some(self.realm.function_proto), ObjectKind::Closure { code, ctx, this }));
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
            _ => {
                let s = self.display(v);
                return Err(self.type_error(&format!("Cannot read properties of {s} (reading '{key}')")));
            }
        })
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
        if base.is_nullish() {
            let k = self.display(key);
            let s = self.display(base);
            return Err(self.type_error(&format!("Cannot read properties of {s} (reading '{k}')")));
        }
        let k = self.to_property_key(key)?;
        self.get(base, &k)
    }

    pub fn set_elem(&mut self, base: &Value, key: &Value, v: Value, strict: bool) -> Result<(), Value> {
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
            Value::Object(o) if self.heap.get(*o).is_callable() => "function",
            Value::Object(_) => "object",
        }
    }

    pub fn is_callable(&self, v: &Value) -> bool {
        matches!(v, Value::Object(o) if self.heap.get(*o).is_callable())
    }

    pub fn to_primitive(&mut self, v: &Value, hint: Hint) -> Result<Value, Value> {
        let Value::Object(_) = v else { return Ok(v.clone()) };
        let order = if hint == Hint::String { ["toString", "valueOf"] } else { ["valueOf", "toString"] };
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
            Value::Object(_) => {
                let p = self.to_primitive(v, Hint::Number)?;
                self.to_number(&p)?
            }
        })
    }

    pub fn to_string(&mut self, v: &Value) -> Result<Rc<str>, Value> {
        Ok(match v {
            Value::String(s) => s.clone(),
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
            _ => return Err(self.type_error("Cannot convert undefined or null to object")),
        };
        Ok(self.heap.alloc(Object::new(Some(proto), kind)))
    }

    /// A short human-readable rendering (error messages, console).
    pub fn display(&mut self, v: &Value) -> String {
        match v {
            Value::String(s) => s.to_string(),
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
        let key = self.to_property_key(a)?;
        Ok(Value::Bool(self.has_property(*o, &key)?))
    }

    fn op_instance_of(&mut self, a: &Value, b: &Value) -> Result<Value, Value> {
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
                if matches!(self.heap.get(o).kind, ObjectKind::Array(_)) {
                    return Ok(self.new_iterator(IterState::Array { target: o, index: 0 }));
                }
                if matches!(self.heap.get(o).kind, ObjectKind::Iterator(_)) {
                    return Ok(v.clone());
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
