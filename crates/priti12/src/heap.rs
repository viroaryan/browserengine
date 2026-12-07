//! The object heap: every object and closure context lives in an arena and is
//! addressed by index. This keeps the engine free of `unsafe` and lets the garbage
//! collector (next stage) walk every reference precisely.

use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};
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

/// A closure-capturing host function (`nirvana_js` DOM, timers, fetch, storage bindings).
#[derive(Clone)]
pub struct HostClosure(pub Rc<dyn Fn(&mut Vm, Value, &[Value], Option<ObjRef>) -> Result<Value, Value>>);

impl std::fmt::Debug for HostClosure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HostClosure(..)")
    }
}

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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ShapeId(pub u32);

/// Dictionary-mode shape (used after `delete` or >128 own properties).
pub const DICT_SHAPE: ShapeId = ShapeId(0);
/// Empty root shape (0 own properties).
pub const ROOT_SHAPE: ShapeId = ShapeId(1);
/// Max properties before an object switches to dictionary mode (prevents shape explosion).
const MAX_SHAPE_PROPS: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PropAttrs {
    pub enumerable: bool,
    pub writable: bool,
    pub configurable: bool,
    pub is_accessor: bool,
}

impl PropAttrs {
    pub fn from_prop(p: &Property) -> Self {
        Self {
            enumerable: p.enumerable,
            writable: p.writable,
            configurable: p.configurable,
            is_accessor: matches!(p.slot, Slot::Accessor { .. }),
        }
    }

    pub fn data() -> Self {
        Self { enumerable: true, writable: true, configurable: true, is_accessor: false }
    }
}

/// Shared hidden class describing the property names, attributes, and slot offsets
/// of all objects with the same layout.
#[derive(Clone, Debug, Default)]
pub struct Shape {
    pub entries: Vec<(Rc<str>, PropAttrs)>,
    pub index: HashMap<Rc<str>, u32>,
    pub transitions: HashMap<(Rc<str>, PropAttrs), ShapeId>,
}

impl Shape {
    #[inline]
    pub fn lookup(&self, key: &str) -> Option<(u32, PropAttrs)> {
        if self.entries.len() <= 8 {
            return self
                .entries
                .iter()
                .enumerate()
                .find(|(_, (k, _))| &**k == key)
                .map(|(i, (_, a))| (i as u32, *a));
        }
        let i = *self.index.get(key)?;
        Some((i, self.entries[i as usize].1))
    }
}

/// Dictionary-mode property map (fallback after `delete` or >128 properties).
#[derive(Clone, Debug, Default)]
pub struct PropertyMap {
    entries: Vec<(Rc<str>, Property)>,
    index: HashMap<Rc<str>, usize>,
}

impl PropertyMap {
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
    TypedArray { target: ObjRef, index: usize },
    String { s: Rc<str>, pos: usize },
    Keys { obj: Option<ObjRef>, keys: Vec<Rc<str>>, index: usize },
    /// A script iterator object with its `next` method.
    Script { iterator: Value, next: Value },
    /// Sync iterator adapted for `for await (... of ...)`.
    AsyncFromSync(ObjRef),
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
pub struct AsyncGenRequest {
    /// 0 = Next, 1 = Throw, 2 = Return
    pub kind: u8,
    pub arg: Value,
    pub promise: ObjRef,
}

#[derive(Clone, Debug)]
pub struct GeneratorData {
    pub state: GenState,
    pub frame: Option<SavedFrame>,
    /// When set, this generator backs an `async function` and settles this Promise.
    pub async_promise: Option<ObjRef>,
    /// True when this generator backs an `async function*` (AsyncGenerator).
    pub is_async_gen: bool,
    /// The currently active `.next()` / `.return()` / `.throw()` Promise for an AsyncGenerator.
    pub active_promise: Option<ObjRef>,
    /// Queued requests waiting on an AsyncGenerator.
    pub async_queue: VecDeque<AsyncGenRequest>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum TypedArrayKind {
    Int8 = 0,
    Uint8 = 1,
    Uint8Clamped = 2,
    Int16 = 3,
    Uint16 = 4,
    Int32 = 5,
    Uint32 = 6,
    Float32 = 7,
    Float64 = 8,
    BigInt64 = 9,
    BigUint64 = 10,
}

impl TypedArrayKind {
    pub const COUNT: usize = 11;

    pub const fn bytes_per_element(self) -> usize {
        match self {
            Self::Int8 | Self::Uint8 | Self::Uint8Clamped => 1,
            Self::Int16 | Self::Uint16 => 2,
            Self::Int32 | Self::Uint32 | Self::Float32 => 4,
            Self::Float64 | Self::BigInt64 | Self::BigUint64 => 8,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Int8 => "Int8Array",
            Self::Uint8 => "Uint8Array",
            Self::Uint8Clamped => "Uint8ClampedArray",
            Self::Int16 => "Int16Array",
            Self::Uint16 => "Uint16Array",
            Self::Int32 => "Int32Array",
            Self::Uint32 => "Uint32Array",
            Self::Float32 => "Float32Array",
            Self::Float64 => "Float64Array",
            Self::BigInt64 => "BigInt64Array",
            Self::BigUint64 => "BigUint64Array",
        }
    }

    pub const fn is_bigint(self) -> bool {
        matches!(self, Self::BigInt64 | Self::BigUint64)
    }
}

#[derive(Clone, Debug)]
pub struct ProxyData {
    pub target: ObjRef,
    pub handler: ObjRef,
    pub revoked: Rc<Cell<bool>>,
    pub callable: bool,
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
    HostFn { f: HostClosure, ctor: bool },
    Bound { target: ObjRef, this: Value, args: Vec<Value> },
    Error,
    BooleanBox(bool),
    NumberBox(f64),
    BigIntBox(Rc<crate::bigint::BigInt>),
    StringBox(Rc<str>),
    SymbolBox(SymId),
    RegExp(Rc<crate::regexp::CompiledRegExp>),
    Map(OrderedMap),
    Set(OrderedSet),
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
    ArrayBuffer { data: Vec<u8>, detached: bool },
    DataView { buffer: ObjRef, byte_offset: usize, byte_length: usize },
    TypedArray { kind: TypedArrayKind, buffer: ObjRef, byte_offset: usize, length: usize },
    Proxy(ProxyData),
    ProxyRevoker(Rc<Cell<bool>>),
    /// Host-owned object carrying an opaque host ID (e.g., Nirvana DOM NodeId).
    Host(u32),
    /// Swept free-list tombstone slot (never reachable from JS).
    Free,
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
    /// Maps a resolved value `v` to `{ value: v, done: false }`.
    WrapIterResult,
}

#[derive(Clone, Debug)]
pub struct Object {
    pub proto: Option<ObjRef>,
    /// Shared hidden class describing own string-keyed property names/attributes/slot indices.
    pub shape: ShapeId,
    /// Contiguous property value storage indexed by `shape` slot offset.
    pub slots: Vec<Slot>,
    /// Dictionary-mode fallback (only allocated when `shape == DICT_SHAPE`).
    pub dict: Option<Box<PropertyMap>>,
    /// Lazily-allocated symbol-keyed properties.
    pub symbols: Option<Vec<(SymId, Property)>>,
    pub kind: ObjectKind,
    pub extensible: bool,
    /// True once this object has been used as another object's prototype.
    pub is_proto: bool,
    /// Class private fields / methods / accessors keyed by `(class_brand_id, "#name")`.
    /// Stays `None` on all objects that never receive private elements (zero overhead).
    pub private: Option<HashMap<(u64, Rc<str>), Slot>>,
}

impl Object {
    pub fn new(proto: Option<ObjRef>, kind: ObjectKind) -> Self {
        Self {
            proto,
            shape: ROOT_SHAPE,
            slots: Vec::new(),
            dict: None,
            symbols: None,
            kind,
            extensible: true,
            is_proto: false,
            private: None,
        }
    }

    pub fn free_slot() -> Self {
        Self {
            proto: None,
            shape: DICT_SHAPE,
            slots: Vec::new(),
            dict: None,
            symbols: None,
            kind: ObjectKind::Free,
            extensible: false,
            is_proto: false,
            private: None,
        }
    }

    pub fn is_callable(&self) -> bool {
        match &self.kind {
            ObjectKind::Closure { .. }
            | ObjectKind::Native { .. }
            | ObjectKind::HostFn { .. }
            | ObjectKind::Bound { .. }
            | ObjectKind::PromiseResolver { .. }
            | ObjectKind::PromiseHelper(_)
            | ObjectKind::ProxyRevoker(_) => true,
            ObjectKind::Proxy(pd) => pd.callable,
            _ => false,
        }
    }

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
}

/// The slots of a scope whose variables are captured by inner functions.
#[derive(Clone, Debug)]
pub struct Context {
    pub slots: Vec<Value>,
    pub parent: Option<CtxRef>,
    pub free: bool,
}

const INITIAL_GC_THRESHOLD: usize = 16_384;

pub struct Heap {
    pub objects: Vec<Object>,
    pub contexts: Vec<Context>,
    pub free_objects: Vec<u32>,
    pub free_contexts: Vec<u32>,
    pub live_objects: usize,
    pub allocs_since_gc: usize,
    pub gc_threshold: usize,
    pub gc_collections: u64,
    pub gc_freed_objects: u64,
    /// Shared hidden classes: index 0 = DICT_SHAPE, index 1 = ROOT_SHAPE (empty).
    pub shapes: Vec<Shape>,
    /// Bumped whenever any prototype object's shape or properties change (invalidates prototype ICs).
    pub proto_epoch: u32,
}

impl Default for Heap {
    fn default() -> Self {
        Self {
            objects: Vec::with_capacity(256),
            contexts: Vec::with_capacity(64),
            free_objects: Vec::new(),
            free_contexts: Vec::new(),
            live_objects: 0,
            allocs_since_gc: 0,
            gc_threshold: INITIAL_GC_THRESHOLD,
            gc_collections: 0,
            gc_freed_objects: 0,
            shapes: vec![Shape::default(), Shape::default()],
            proto_epoch: 1,
        }
    }
}

impl Heap {
    #[inline]
    pub fn should_gc(&self) -> bool {
        self.allocs_since_gc >= self.gc_threshold
    }

    #[inline]
    pub fn is_live(&self, r: ObjRef) -> bool {
        self.objects
            .get(r.0 as usize)
            .is_some_and(|o| !matches!(o.kind, ObjectKind::Free))
    }

    pub fn alloc(&mut self, obj: Object) -> ObjRef {
        if let Some(p) = obj.proto {
            self.objects[p.0 as usize].is_proto = true;
        }
        self.live_objects += 1;
        self.allocs_since_gc += 1;
        if let Some(idx) = self.free_objects.pop() {
            self.objects[idx as usize] = obj;
            return ObjRef(idx);
        }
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

    pub fn set_proto(&mut self, o: ObjRef, proto: Option<ObjRef>) {
        if let Some(p) = proto {
            self.objects[p.0 as usize].is_proto = true;
        }
        self.objects[o.0 as usize].proto = proto;
        if self.objects[o.0 as usize].is_proto {
            self.proto_epoch = self.proto_epoch.wrapping_add(1);
        }
    }

    #[inline]
    pub fn shape(&self, id: ShapeId) -> &Shape {
        &self.shapes[id.0 as usize]
    }

    fn transition_shape(&mut self, from: ShapeId, key: Rc<str>, attrs: PropAttrs) -> ShapeId {
        if from == DICT_SHAPE {
            return DICT_SHAPE;
        }
        let s = &self.shapes[from.0 as usize];
        if s.entries.len() >= MAX_SHAPE_PROPS {
            return DICT_SHAPE;
        }
        if let Some(&next) = s.transitions.get(&(key.clone(), attrs)) {
            return next;
        }
        let mut entries = s.entries.clone();
        let mut index = s.index.clone();
        let slot = entries.len() as u32;
        index.insert(key.clone(), slot);
        entries.push((key.clone(), attrs));
        let next = ShapeId(self.shapes.len() as u32);
        self.shapes.push(Shape { entries, index, transitions: HashMap::new() });
        self.shapes[from.0 as usize].transitions.insert((key, attrs), next);
        next
    }

    fn convert_to_dict(&mut self, o: ObjRef) {
        let obj = &mut self.objects[o.0 as usize];
        if obj.shape == DICT_SHAPE {
            if obj.dict.is_none() {
                obj.dict = Some(Box::default());
            }
            return;
        }
        let shape_id = obj.shape;
        let slots = std::mem::take(&mut obj.slots);
        let mut map = PropertyMap::default();
        for ((k, attrs), slot) in self.shapes[shape_id.0 as usize].entries.iter().zip(slots) {
            map.insert(
                Rc::clone(k),
                Property {
                    slot,
                    enumerable: attrs.enumerable,
                    writable: attrs.writable,
                    configurable: attrs.configurable,
                },
            );
        }
        let obj = &mut self.objects[o.0 as usize];
        obj.shape = DICT_SHAPE;
        obj.dict = Some(Box::new(map));
    }

    /// Fast lookup of an own string-keyed property without allocating a `Property`.
    #[inline]
    pub fn get_prop_slot(&self, o: ObjRef, key: &str) -> Option<(u32, PropAttrs, &Slot)> {
        let obj = &self.objects[o.0 as usize];
        if obj.shape == DICT_SHAPE {
            let p = obj.dict.as_ref()?.get(key)?;
            return Some((u32::MAX, PropAttrs::from_prop(p), &p.slot));
        }
        let (idx, attrs) = self.shapes[obj.shape.0 as usize].lookup(key)?;
        Some((idx, attrs, &obj.slots[idx as usize]))
    }

    pub fn get_prop(&self, o: ObjRef, key: &str) -> Option<Property> {
        let obj = &self.objects[o.0 as usize];
        if obj.shape == DICT_SHAPE {
            return obj.dict.as_ref()?.get(key).cloned();
        }
        let (idx, attrs) = self.shapes[obj.shape.0 as usize].lookup(key)?;
        Some(Property {
            slot: obj.slots[idx as usize].clone(),
            enumerable: attrs.enumerable,
            writable: attrs.writable,
            configurable: attrs.configurable,
        })
    }

    /// Inserts or updates an own string-keyed property, transitioning the object's Shape
    /// if possible. Returns `Some((new_shape, slot_idx))` when shape-backed.
    pub fn insert_prop(&mut self, o: ObjRef, key: Rc<str>, prop: Property) -> Option<(ShapeId, u32)> {
        let is_proto = self.objects[o.0 as usize].is_proto;
        let cur_shape = self.objects[o.0 as usize].shape;
        let attrs = PropAttrs::from_prop(&prop);

        if cur_shape == DICT_SHAPE {
            let obj = &mut self.objects[o.0 as usize];
            obj.dict.get_or_insert_with(Box::default).insert(key, prop);
            if is_proto {
                self.proto_epoch = self.proto_epoch.wrapping_add(1);
            }
            return None;
        }

        if let Some((idx, existing_attrs)) = self.shapes[cur_shape.0 as usize].lookup(&key) {
            if existing_attrs == attrs {
                self.objects[o.0 as usize].slots[idx as usize] = prop.slot;
                if is_proto && attrs.is_accessor {
                    self.proto_epoch = self.proto_epoch.wrapping_add(1);
                }
                return Some((cur_shape, idx));
            }
            // Attributes changed on an existing property (e.g. Object.defineProperty): switch to dict.
            self.convert_to_dict(o);
            self.objects[o.0 as usize].dict.as_mut().expect("dict").insert(key, prop);
            if is_proto {
                self.proto_epoch = self.proto_epoch.wrapping_add(1);
            }
            return None;
        }

        let next_shape = self.transition_shape(cur_shape, key.clone(), attrs);
        if next_shape == DICT_SHAPE {
            self.convert_to_dict(o);
            self.objects[o.0 as usize].dict.as_mut().expect("dict").insert(key, prop);
            if is_proto {
                self.proto_epoch = self.proto_epoch.wrapping_add(1);
            }
            return None;
        }

        let obj = &mut self.objects[o.0 as usize];
        let slot_idx = obj.slots.len() as u32;
        obj.slots.push(prop.slot);
        obj.shape = next_shape;
        if is_proto {
            self.proto_epoch = self.proto_epoch.wrapping_add(1);
        }
        Some((next_shape, slot_idx))
    }

    pub fn remove_prop(&mut self, o: ObjRef, key: &str) -> bool {
        let is_proto = self.objects[o.0 as usize].is_proto;
        if self.objects[o.0 as usize].shape != DICT_SHAPE {
            if self.shapes[self.objects[o.0 as usize].shape.0 as usize].lookup(key).is_none() {
                return false;
            }
            self.convert_to_dict(o);
        }
        let removed = self.objects[o.0 as usize]
            .dict
            .as_mut()
            .is_some_and(|d| d.remove(key));
        if removed && is_proto {
            self.proto_epoch = self.proto_epoch.wrapping_add(1);
        }
        removed
    }

    pub fn prop_position(&self, o: ObjRef, key: &str) -> Option<usize> {
        let obj = &self.objects[o.0 as usize];
        if obj.shape == DICT_SHAPE {
            return obj.dict.as_ref()?.position(key);
        }
        self.shapes[obj.shape.0 as usize].lookup(key).map(|(i, _)| i as usize)
    }

    pub fn prop_at(&self, o: ObjRef, i: usize) -> Option<Property> {
        let obj = &self.objects[o.0 as usize];
        if obj.shape == DICT_SHAPE {
            return obj.dict.as_ref()?.entry_at(i).map(|(_, p)| p.clone());
        }
        let (_, attrs) = self.shapes[obj.shape.0 as usize].entries.get(i)?;
        let slot = obj.slots.get(i)?;
        Some(Property {
            slot: slot.clone(),
            enumerable: attrs.enumerable,
            writable: attrs.writable,
            configurable: attrs.configurable,
        })
    }

    pub fn set_data_at(&mut self, o: ObjRef, i: usize, val: Value) -> bool {
        let obj = &mut self.objects[o.0 as usize];
        if obj.shape == DICT_SHAPE {
            if let Some((_, p)) = obj.dict.as_mut().and_then(|d| d.entry_at_mut(i))
                && p.writable
                && matches!(p.slot, Slot::Data(_))
            {
                p.slot = Slot::Data(val);
                return true;
            }
            return false;
        }
        let shape_id = obj.shape;
        if let Some((_, attrs)) = self.shapes[shape_id.0 as usize].entries.get(i)
            && attrs.writable
            && !attrs.is_accessor
            && i < obj.slots.len()
        {
            obj.slots[i] = Slot::Data(val);
            return true;
        }
        false
    }

    pub fn get_data_at_checked(&self, o: ObjRef, i: usize, key: &Rc<str>) -> Option<Value> {
        let obj = &self.objects[o.0 as usize];
        if obj.shape == DICT_SHAPE {
            let (k, p) = obj.dict.as_ref()?.entry_at(i)?;
            return match &p.slot {
                Slot::Data(v) if k == key => Some(v.clone()),
                _ => None,
            };
        }
        let (k, attrs) = self.shapes[obj.shape.0 as usize].entries.get(i)?;
        if k == key && !attrs.is_accessor
            && let Some(Slot::Data(v)) = obj.slots.get(i) {
                return Some(v.clone());
            }
        None
    }

    pub fn set_data_at_checked(&mut self, o: ObjRef, i: usize, key: &Rc<str>, val: Value) -> bool {
        let obj = &mut self.objects[o.0 as usize];
        if obj.shape == DICT_SHAPE {
            if let Some((k, p)) = obj.dict.as_mut().and_then(|d| d.entry_at_mut(i))
                && k == key
                && p.writable
                && matches!(p.slot, Slot::Data(_))
            {
                p.slot = Slot::Data(val);
                return true;
            }
            return false;
        }
        let shape_id = obj.shape;
        if let Some((k, attrs)) = self.shapes[shape_id.0 as usize].entries.get(i)
            && k == key
            && attrs.writable
            && !attrs.is_accessor
            && i < obj.slots.len()
        {
            obj.slots[i] = Slot::Data(val);
            return true;
        }
        false
    }

    pub fn own_prop_keys(&self, o: ObjRef, enum_only: bool) -> Vec<Rc<str>> {
        let obj = &self.objects[o.0 as usize];
        if obj.shape == DICT_SHAPE {
            return obj
                .dict
                .as_ref()
                .map(|d| d.iter().filter(|(_, p)| !enum_only || p.enumerable).map(|(k, _)| Rc::clone(k)).collect())
                .unwrap_or_default();
        }
        self.shapes[obj.shape.0 as usize]
            .entries
            .iter()
            .filter(|(_, a)| !enum_only || a.enumerable)
            .map(|(k, _)| Rc::clone(k))
            .collect()
    }

    pub fn freeze_props(&mut self, o: ObjRef) {
        self.convert_to_dict(o);
        let is_proto = self.objects[o.0 as usize].is_proto;
        let obj = &mut self.objects[o.0 as usize];
        obj.extensible = false;
        if let Some(dict) = &mut obj.dict {
            let keys: Vec<Rc<str>> = dict.iter().map(|(k, _)| Rc::clone(k)).collect();
            for k in keys {
                if let Some(p) = dict.get_mut(&k) {
                    p.configurable = false;
                    if matches!(p.slot, Slot::Data(_)) {
                        p.writable = false;
                    }
                }
            }
        }
        if is_proto {
            self.proto_epoch = self.proto_epoch.wrapping_add(1);
        }
    }

    pub fn all_props_frozen(&self, o: ObjRef) -> bool {
        let obj = &self.objects[o.0 as usize];
        if obj.extensible {
            return false;
        }
        if obj.shape == DICT_SHAPE {
            return obj
                .dict
                .as_ref()
                .is_none_or(|d| d.iter().all(|(_, p)| !p.configurable && (!p.writable || matches!(p.slot, Slot::Accessor { .. }))));
        }
        self.shapes[obj.shape.0 as usize]
            .entries
            .iter()
            .all(|(_, a)| !a.configurable && (!a.writable || a.is_accessor))
    }

    pub fn alloc_context(&mut self, slots: usize, parent: Option<CtxRef>) -> CtxRef {
        self.allocs_since_gc += 1;
        let ctx = Context { slots: vec![Value::Empty; slots], parent, free: false };
        if let Some(idx) = self.free_contexts.pop() {
            self.contexts[idx as usize] = ctx;
            return CtxRef(idx);
        }
        self.contexts.push(ctx);
        CtxRef(self.contexts.len() as u32 - 1)
    }

    pub fn clone_context(&mut self, src: CtxRef) -> CtxRef {
        let mut copy = self.contexts[src.0 as usize].clone();
        copy.free = false;
        self.allocs_since_gc += 1;
        if let Some(idx) = self.free_contexts.pop() {
            self.contexts[idx as usize] = copy;
            return CtxRef(idx);
        }
        self.contexts.push(copy);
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


// ---------------------------------------------------------------------------
// Map and Set storage: insertion-ordered with a hash index (O(1) get/set/delete).

/// A `SameValueZero` hash key: -0 and +0 are one key, every NaN is one key.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum MapKey {
    Undefined,
    Null,
    Bool(bool),
    Num(u64),
    Str(Rc<str>),
    Sym(u32),
    Obj(u32),
    BigInt(Rc<crate::bigint::BigInt>),
}

fn map_key(v: &Value) -> MapKey {
    match v {
        Value::Undefined | Value::Empty => MapKey::Undefined,
        Value::Null => MapKey::Null,
        Value::Bool(b) => MapKey::Bool(*b),
        Value::Number(n) if n.is_nan() => MapKey::Num(f64::NAN.to_bits()),
        Value::Number(n) if *n == 0.0 => MapKey::Num(0),
        Value::Number(n) => MapKey::Num(n.to_bits()),
        Value::String(s) => MapKey::Str(s.clone()),
        Value::Symbol(s) => MapKey::Sym(s.0),
        Value::Object(o) => MapKey::Obj(o.0),
        Value::BigInt(b) => MapKey::BigInt(b.clone()),
    }
}

/// Entries in insertion order. Deleted entries leave a tombstone, so positions stay
/// stable; the table compacts itself when more than half of it is tombstones.
#[derive(Clone, Debug, Default)]
pub struct OrderedMap {
    entries: Vec<Option<(Value, Value)>>,
    index: HashMap<MapKey, usize>,
    live: usize,
}

impl OrderedMap {
    pub fn get(&self, k: &Value) -> Option<&Value> {
        let i = *self.index.get(&map_key(k))?;
        self.entries[i].as_ref().map(|(_, v)| v)
    }

    pub fn contains(&self, k: &Value) -> bool {
        self.index.contains_key(&map_key(k))
    }

    pub fn insert(&mut self, k: Value, v: Value) {
        let key = map_key(&k);
        if let Some(&i) = self.index.get(&key) {
            if let Some((_, slot)) = &mut self.entries[i] {
                *slot = v;
            }
            return;
        }
        self.index.insert(key, self.entries.len());
        self.entries.push(Some((k, v)));
        self.live += 1;
    }

    pub fn remove(&mut self, k: &Value) -> bool {
        let Some(i) = self.index.remove(&map_key(k)) else { return false };
        self.entries[i] = None;
        self.live -= 1;
        if self.entries.len() > 16 && self.live * 2 < self.entries.len() {
            self.compact();
        }
        true
    }

    fn compact(&mut self) {
        self.entries.retain(Option::is_some);
        self.index.clear();
        for (i, e) in self.entries.iter().enumerate() {
            if let Some((k, _)) = e {
                self.index.insert(map_key(k), i);
            }
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.index.clear();
        self.live = 0;
    }

    pub fn len(&self) -> usize {
        self.live
    }

    pub fn is_empty(&self) -> bool {
        self.live == 0
    }

    pub fn iter(&self) -> impl Iterator<Item = &(Value, Value)> {
        self.entries.iter().flatten()
    }

    pub fn to_vec(&self) -> Vec<(Value, Value)> {
        self.iter().cloned().collect()
    }
}

/// A `Set`: an [`OrderedMap`] whose values are unused.
#[derive(Clone, Debug, Default)]
pub struct OrderedSet(OrderedMap);

impl OrderedSet {
    pub fn contains(&self, v: &Value) -> bool {
        self.0.contains(v)
    }

    /// Adds `v` unless present.
    pub fn insert(&mut self, v: Value) {
        if !self.0.contains(&v) {
            self.0.insert(v, Value::Undefined);
        }
    }

    pub fn remove(&mut self, v: &Value) -> bool {
        self.0.remove(v)
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Value> {
        self.0.iter().map(|(k, _)| k)
    }

    pub fn to_vec(&self) -> Vec<Value> {
        self.iter().cloned().collect()
    }
}
