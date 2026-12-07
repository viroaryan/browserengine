//! Engine-agnostic JavaScript runtime seam.
//!
//! Puts core realm operations (`eval`, budgeted execution, microtask job queue,
//! object/host-object creation, property access, function calls, and GC) behind
//! one Rust trait. [`Priti12Engine`] (Nirvana's own engine) implements it; Boa, the
//! engine Nirvana started on, has been removed.

use std::rc::Rc;
use std::time::{Duration, Instant};

use priti12::heap::ObjRef;
use priti12::value::Value as PritiValue;
use priti12::Vm as PritiVm;

/// Selects which JavaScript engine backs a realm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineKind {
    Priti12,
}

impl EngineKind {
    /// The engine to use. priti12 is the only one.
    pub fn from_env() -> Self {
        Self::Priti12
    }
}

/// Engine-agnostic object handle.
#[derive(Clone, Debug)]
pub enum EngineObj {
    Priti12(ObjRef),
}

/// Engine-agnostic JavaScript value.
#[derive(Clone, Debug)]
pub enum EngineValue {
    Undefined,
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Object(EngineObj),
}

impl EngineValue {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Number(n) => Some(*n),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_object(&self) -> Option<&EngineObj> {
        match self {
            Self::Object(o) => Some(o),
            _ => None,
        }
    }
}

/// Unified JavaScript engine seam.
pub trait JsEngine {
    fn kind(&self) -> EngineKind;

    /// Evaluates a classic script and drains microtasks, returning a stringified result.
    fn eval(&mut self, code: &str) -> Result<String, String>;

    /// Evaluates a classic script under an explicit iteration budget and wall-clock timeout.
    fn eval_with_budget(
        &mut self,
        code: &str,
        max_iterations: u64,
        timeout: Option<Duration>,
    ) -> Result<String, String>;

    /// Drains all queued microtasks (Promise reactions, `async`/`await`, `queueMicrotask`).
    fn run_jobs(&mut self) -> Result<(), String>;

    /// Returns the realm's global object (`globalThis`).
    fn global_object(&self) -> EngineObj;

    /// Allocates a plain JS object (`{}`).
    fn new_object(&mut self) -> EngineObj;

    /// Allocates a host object tagged with an opaque host ID (e.g., DOM `NodeId`).
    fn new_host_object(&mut self, host_id: u32) -> EngineObj;

    /// Extracts the host ID from a host object created by [`Self::new_host_object`].
    fn host_id(&self, obj: &EngineObj) -> Option<u32>;

    /// Reads `obj[key]`.
    fn get_prop(&mut self, obj: &EngineObj, key: &str) -> Result<EngineValue, String>;

    /// Writes `obj[key] = val`.
    fn set_prop(&mut self, obj: &EngineObj, key: &str, val: EngineValue) -> Result<(), String>;

    /// Invokes `callee` with `this` and `args`.
    fn call(
        &mut self,
        callee: &EngineObj,
        this: EngineValue,
        args: &[EngineValue],
    ) -> Result<EngineValue, String>;

    /// Pins a host object as a GC root.
    fn pin_root(&mut self, obj: &EngineObj);

    /// Unpins a previously pinned host object.
    fn unpin_root(&mut self, obj: &EngineObj);

    /// Triggers garbage collection (no-op if engine handles GC automatically).
    fn collect_garbage(&mut self);
}

// ---------------------------------------------------------------------------
// Priti12Engine implementation

pub struct Priti12Engine {
    vm: PritiVm,
}

impl Default for Priti12Engine {
    fn default() -> Self {
        Self::new()
    }
}

impl Priti12Engine {
    pub fn new() -> Self {
        Self { vm: PritiVm::new() }
    }

    pub fn vm(&self) -> &PritiVm {
        &self.vm
    }

    pub fn vm_mut(&mut self) -> &mut PritiVm {
        &mut self.vm
    }

    fn to_priti(v: EngineValue) -> PritiValue {
        match v {
            EngineValue::Undefined => PritiValue::Undefined,
            EngineValue::Null => PritiValue::Null,
            EngineValue::Bool(b) => PritiValue::Bool(b),
            EngineValue::Number(n) => PritiValue::Number(n),
            EngineValue::String(s) => PritiValue::String(Rc::from(s)),
            EngineValue::Object(EngineObj::Priti12(o)) => PritiValue::Object(o),
        }
    }

    fn from_priti(v: PritiValue) -> EngineValue {
        match v {
            PritiValue::Undefined | PritiValue::Empty => EngineValue::Undefined,
            PritiValue::Null => EngineValue::Null,
            PritiValue::Bool(b) => EngineValue::Bool(b),
            PritiValue::Number(n) => EngineValue::Number(n),
            PritiValue::BigInt(b) => EngineValue::Number(b.to_f64()),
            PritiValue::String(s) => EngineValue::String(s.to_string()),
            PritiValue::Symbol(_) => EngineValue::Undefined,
            PritiValue::Object(o) => EngineValue::Object(EngineObj::Priti12(o)),
        }
    }
}

impl JsEngine for Priti12Engine {
    fn kind(&self) -> EngineKind {
        EngineKind::Priti12
    }

    fn eval(&mut self, code: &str) -> Result<String, String> {
        let v = self.vm.eval(code)?;
        Ok(self.vm.display(&v))
    }

    fn eval_with_budget(
        &mut self,
        code: &str,
        max_iterations: u64,
        timeout: Option<Duration>,
    ) -> Result<String, String> {
        let prev_budget = self.vm.budget;
        let prev_deadline = self.vm.deadline;
        self.vm.budget = max_iterations;
        self.vm.deadline = timeout.map(|d| Instant::now() + d);
        let res = self.eval(code);
        self.vm.budget = prev_budget;
        self.vm.deadline = prev_deadline;
        res
    }

    fn run_jobs(&mut self) -> Result<(), String> {
        self.vm.run_jobs().map_err(|e| self.vm.describe_error(&e))
    }

    fn global_object(&self) -> EngineObj {
        EngineObj::Priti12(self.vm.global)
    }

    fn new_object(&mut self) -> EngineObj {
        let PritiValue::Object(o) = self.vm.new_object() else { unreachable!() };
        EngineObj::Priti12(o)
    }

    fn new_host_object(&mut self, host_id: u32) -> EngineObj {
        EngineObj::Priti12(self.vm.new_host_object(host_id, None))
    }

    fn host_id(&self, obj: &EngineObj) -> Option<u32> {
        let EngineObj::Priti12(o) = obj;
        self.vm.host_id(*o)
    }

    fn get_prop(&mut self, obj: &EngineObj, key: &str) -> Result<EngineValue, String> {
        let EngineObj::Priti12(o) = obj;
        let v = self
            .vm
            .get(&PritiValue::Object(*o), key)
            .map_err(|e| self.vm.describe_error(&e))?;
        Ok(Self::from_priti(v))
    }

    fn set_prop(&mut self, obj: &EngineObj, key: &str, val: EngineValue) -> Result<(), String> {
        let EngineObj::Priti12(o) = obj;
        self.vm
            .set(&PritiValue::Object(*o), Rc::from(key), Self::to_priti(val), false)
            .map_err(|e| self.vm.describe_error(&e))
    }

    fn call(
        &mut self,
        callee: &EngineObj,
        this: EngineValue,
        args: &[EngineValue],
    ) -> Result<EngineValue, String> {
        let EngineObj::Priti12(f) = callee;
        let pargs: Vec<PritiValue> = args.iter().cloned().map(Self::to_priti).collect();
        let res = self
            .vm
            .call(&PritiValue::Object(*f), Self::to_priti(this), &pargs)
            .map_err(|e| self.vm.describe_error(&e))?;
        Ok(Self::from_priti(res))
    }

    fn pin_root(&mut self, obj: &EngineObj) {
        let EngineObj::Priti12(o) = obj;
        self.vm.add_host_root(*o);
    }

    fn unpin_root(&mut self, obj: &EngineObj) {
        let EngineObj::Priti12(o) = obj;
        self.vm.remove_host_root(*o);
    }

    fn collect_garbage(&mut self) {
        self.vm.collect_garbage();
    }
}

/// Dynamic engine selector built from [`EngineKind`].
pub fn create_engine(kind: EngineKind) -> Box<dyn JsEngine> {
    match kind {
        EngineKind::Priti12 => Box::new(Priti12Engine::new()),
    }
}
