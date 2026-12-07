//! The object heap: every object and closure context lives in an arena and is
//! addressed by index. This keeps the engine free of `unsafe` and lets the garbage
//! collector (next stage) walk every reference precisely.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use crate::bytecode::FunctionCode;
use crate::value::{SymId, Value};
use crate::vm::Vm;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ObjRef(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CtxRef(pub u32);

/// A native (Rust) function: `(vm, this, args, new_target)`.
pub type NativeFn = fn(&mut Vm, Value, &[Value], Option<ObjRef>) -> Result<Value, Value>;

#[derive(Clone, Debug)]
pub enum Slot {
    Data(Value),
    Accessor { get: Option<ObjRef>, set: Option<ObjRef> },
}

#[derive(Clone, Debug)]
pub struct Property {
    pub slot: Slot,
    pub enumerable: bool,
    pub writable: bool,
    pub configurable: bool,
}

impl Property {
    pub fn data(v: Value) -> Self {
        Self { slot: Slot::Data(v), enumerable: true, writable: true, configurable: true }
    }

    /// Writable and configurable but not enumerable: how built-in methods are installed.
    pub fn hidden(v: Value) -> Self {
        Self { slot: Slot::Data(v), enumerable: false, writable: true, configurable: true }
    }

    pub fn frozen(v: Value) -> Self {
        Self { slot: Slot::Data(v), enumerable: false, writable: false, configurable: false }
    }
}

/// Own properties in insertion order, with a hash index for string keys and
/// lazily-allocated symbol storage (zero overhead on objects without Symbol keys).
#[derive(Clone, Debug, Default)]
pub struct PropertyMap {
    entries: Vec<(Rc<str>, Property)>,
    index: HashMap<Rc<str>, usize>,
    symbols: Option<Vec<(SymId, Property)>>,
}

impl PropertyMap {
    pub fn get_sym(&self, sym: SymId) -> Option<&Property> {
        self.symbols.as_ref()?.iter().find(|(k, _)| *k == sym).map(|(_, p)| p)
    }

    pub fn get_sym_mut(&mut self, sym: SymId) -> Option<&mut Property> {
        self.symbols.as_mut()?.iter_mut().find(|(k, _)| *k == sym).map(|(_, p)| p)
    }

    pub fn insert_sym(&mut self, sym: SymId, prop: Property) {
        let vec = self.symbols.get_or_insert_with(Vec::new);
        if let Some((_, p)) = vec.iter_mut().find(|(k, _)| *k == sym) {
            *p = prop;
            return;
        }
        vec.push((sym, prop));
    }

    pub fn remove_sym(&mut self, sym: SymId) -> bool {
        let Some(vec) = &mut self.symbols else { return false };
        let Some(i) = vec.iter().position(|(k, _)| *k == sym) else { return false };
        vec.remove(i);
        true
    }

    pub fn sym_keys(&self) -> Vec<SymId> {
        self.symbols.as_ref().map(|v| v.iter().map(|(k, _)| *k).collect()).unwrap_or_default()
    }

    pub fn sym_iter(&self) -> impl Iterator<Item = &(SymId, Property)> {
        self.symbols.as_deref().unwrap_or(&[]).iter()
    }

    pub fn get(&self, key: &str) -> Option<&Property> {
        if self.entries.len() <= 8 {
            return self.entries.iter().find(|(k, _)| &**k == key).map(|(_, p)| p);
        }
        self.index.get(key).map(|&i| &self.entries[i].1)
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut Property> {
        if self.entries.len() <= 8 {
            return self.entries.iter_mut().find(|(k, _)| &**k == key).map(|(_, p)| p);
        }
        let i = *self.index.get(key)?;
        Some(&mut self.entries[i].1)
    }

    pub fn insert(&mut self, key: Rc<str>, prop: Property) {
        if let Some(p) = self.get_mut(&key) {
            *p = prop;
            return;
        }
        self.index.insert(key.clone(), self.entries.len());
        self.entries.push((key, prop));
    }

    pub fn remove(&mut self, key: &str) -> bool {
        let Some(i) = self.entries.iter().position(|(k, _)| &**k == key) else {
            return false;
        };
        self.entries.remove(i);
        self.index.clear();
        for (j, (k, _)) in self.entries.iter().enumerate() {
            self.index.insert(k.clone(), j);
        }
        true
    }

    pub fn position(&self, key: &str) -> Option<usize> {
        if self.entries.len() <= 8 {
            return self.entries.iter().position(|(k, _)| &**k == key);
        }
        self.index.get(key).copied()
    }

    pub fn entry_at(&self, i: usize) -> Option<&(Rc<str>, Property)> {
        self.entries.get(i)
    }

    pub fn entry_at_mut(&mut self, i: usize) -> Option<&mut (Rc<str>, Property)> {
        self.entries.get_mut(i)
    }

    pub fn iter(&self) -> impl Iterator<Item = &(Rc<str>, Property)> {
        self.entries.iter()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// State of an iterator the engine drives itself (`for-of`, `for-in`, spread, destructuring).
#[derive(Clone, Debug)]
pub enum IterState {
    Array { target: ObjRef, index: usize },
    String { s: Rc<str>, pos: usize },
    Keys { obj: Option<ObjRef>, keys: Vec<Rc<str>>, index: usize },
    /// A script iterator object with its `next` method.
    Script { iterator: Value, next: Value },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromiseState {
    Pending,
    Fulfilled,
    Rejected,
}

#[derive(Clone, Debug)]
pub struct PromiseReaction {
    pub on_fulfilled: Option<Value>,
    pub on_rejected: Option<Value>,
    pub next: Option<ObjRef>,
    /// Suspended async function generator resumed when this promise settles.
    pub async_resume: Option<ObjRef>,
}

#[derive(Clone, Debug)]
pub struct PromiseData {
    pub state: PromiseState,
    pub value: Value,
    pub reactions: Vec<PromiseReaction>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GenState {
    SuspendedStart,
    SuspendedYield,
    Executing,
    Completed,
}

#[derive(Clone, Debug)]
pub struct SavedHandler {
    pub target: usize,
    /// Offset relative to the generator frame's stack base.
    pub stack_offset: usize,
    pub ctx: Option<CtxRef>,
}

#[derive(Clone, Debug)]
pub struct SavedFrame {
    pub code: Rc<FunctionCode>,
    pub ip: usize,
    pub this: Value,
    pub ctx: Option<CtxRef>,
    pub args: Vec<Value>,
    pub callee: Option<ObjRef>,
    pub home: Option<ObjRef>,
    pub new_target: Option<ObjRef>,
    pub handlers: Vec<SavedHandler>,
    /// Frame locals + operand stack slice (`stack[base..]`).
    pub saved_stack: Vec<Value>,
}

#[derive(Clone, Debug)]
pub struct GeneratorData {
    pub state: GenState,
    pub frame: Option<SavedFrame>,
    /// When set, this generator backs an `async function` and settles this Promise.
    pub async_promise: Option<ObjRef>,
}

#[derive(Clone, Debug)]
pub enum ObjectKind {
    Ordinary,
    Array(Vec<Value>),
    Closure {
        code: Rc<FunctionCode>,
        ctx: Option<CtxRef>,
        this: Option<Value>,
        home: Option<ObjRef>,
        field_init: Option<ObjRef>,
    },
    Native { f: NativeFn, ctor: bool },
    Bound { target: ObjRef, this: Value, args: Vec<Value> },
    Error,
    BooleanBox(bool),
    NumberBox(f64),
    StringBox(Rc<str>),
    SymbolBox(SymId),
    RegExp(Rc<crate::regexp::CompiledRegExp>),
    Map(Vec<(Value, Value)>),
    Set(Vec<Value>),
    WeakMap(HashMap<ObjRef, Value>),
    WeakSet(HashSet<ObjRef>),
    Date(f64),
    Iterator(IterState),
    Promise(PromiseData),
    /// Built-in `resolve` / `reject` function for a Promise.
    PromiseResolver { promise: ObjRef, reject: bool, settled: Rc<Cell<bool>> },
    /// Built-in callback used by `Promise.prototype.finally`, `Promise.all`, etc.
    PromiseHelper(PromiseHelperKind),
    Generator(GeneratorData),
}

#[derive(Clone, Debug)]
pub enum PromiseHelperKind {
    Finally { on_finally: Value, is_reject: bool },
    ReturnValue(Value),
    ThrowValue(Value),
    AllElement {
        index: usize,
        results: ObjRef,
        remaining: Rc<Cell<usize>>,
        promise: ObjRef,
        settled: Rc<Cell<bool>>,
    },
    AllSettledElement {
        index: usize,
        results: ObjRef,
        remaining: Rc<Cell<usize>>,
        promise: ObjRef,
        is_reject: bool,
    },
    AnyReject {
        index: usize,
        errors: ObjRef,
        remaining: Rc<Cell<usize>>,
        promise: ObjRef,
        settled: Rc<Cell<bool>>,
    },
}

#[derive(Clone, Debug)]
pub struct Object {
    pub proto: Option<ObjRef>,
    pub props: PropertyMap,
    pub kind: ObjectKind,
    pub extensible: bool,
    /// Class private fields / methods / accessors keyed by `(class_brand_id, "#name")`.
    /// Stays `None` on all objects that never receive private elements (zero overhead).
    pub private: Option<HashMap<(u64, Rc<str>), Slot>>,
}

impl Object {
    pub fn new(proto: Option<ObjRef>, kind: ObjectKind) -> Self {
        Self { proto, props: PropertyMap::default(), kind, extensible: true, private: None }
    }

    pub fn is_callable(&self) -> bool {
        matches!(
            self.kind,
            ObjectKind::Closure { .. }
                | ObjectKind::Native { .. }
                | ObjectKind::Bound { .. }
                | ObjectKind::PromiseResolver { .. }
                | ObjectKind::PromiseHelper(_)
        )
    }
}

/// The slots of a scope whose variables are captured by inner functions.
#[derive(Clone, Debug)]
pub struct Context {
    pub slots: Vec<Value>,
    pub parent: Option<CtxRef>,
}

#[derive(Default)]
pub struct Heap {
    pub objects: Vec<Object>,
    pub contexts: Vec<Context>,
}

impl Heap {
    pub fn alloc(&mut self, obj: Object) -> ObjRef {
        self.objects.push(obj);
        ObjRef(self.objects.len() as u32 - 1)
    }

    #[inline]
    pub fn get(&self, r: ObjRef) -> &Object {
        &self.objects[r.0 as usize]
    }

    #[inline]
    pub fn get_mut(&mut self, r: ObjRef) -> &mut Object {
        &mut self.objects[r.0 as usize]
    }

    pub fn alloc_context(&mut self, slots: usize, parent: Option<CtxRef>) -> CtxRef {
        self.contexts.push(Context { slots: vec![Value::Empty; slots], parent });
        CtxRef(self.contexts.len() as u32 - 1)
    }

    #[inline]
    pub fn ctx(&self, r: CtxRef) -> &Context {
        &self.contexts[r.0 as usize]
    }

    #[inline]
    pub fn ctx_mut(&mut self, r: CtxRef) -> &mut Context {
        &mut self.contexts[r.0 as usize]
    }
}
