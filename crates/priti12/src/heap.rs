//! The object heap: every object and closure context lives in an arena and is
//! addressed by index. This keeps the engine free of `unsafe` and lets the garbage
//! collector (next stage) walk every reference precisely.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{BuildHasher, Hash, Hasher};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_HEAP_ID: AtomicU64 = AtomicU64::new(1);

const FX_SEED: u64 = 0x517c_c1b7_2722_0a95;

#[derive(Clone, Copy, Debug, Default)]
pub struct FxBuildHasher;

pub struct FxHasher(u64);

impl BuildHasher for FxBuildHasher {
    type Hasher = FxHasher;
    #[inline]
    fn build_hasher(&self) -> Self::Hasher {
        FxHasher(0)
    }
}

impl Hasher for FxHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
    #[inline]
    fn write(&mut self, mut bytes: &[u8]) {
        let mut h = self.0;
        while bytes.len() >= 8 {
            let w = u64::from_le_bytes([
                bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
            ]);
            h = (h.rotate_left(5) ^ w).wrapping_mul(FX_SEED);
            bytes = &bytes[8..];
        }
        for &b in bytes {
            h = (h.rotate_left(5) ^ (b as u64)).wrapping_mul(FX_SEED);
        }
        self.0 = h;
    }
    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.0 = (self.0.rotate_left(5) ^ (i as u64)).wrapping_mul(FX_SEED);
    }
    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(FX_SEED);
    }
    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.0 = (self.0.rotate_left(5) ^ (i as u64)).wrapping_mul(FX_SEED);
    }
}

pub type FxHashMap<K, V> = HashMap<K, V, FxBuildHasher>;

use crate::bytecode::FunctionCode;
use crate::value::{SymId, Val, Value};
use crate::vm::Vm;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ObjRef(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CtxRef(pub u32);

/// A native (Rust) function: `(vm, this, args, new_target)`.
pub(crate) type NativeFn = fn(&mut Vm, Val, &[Val], Option<ObjRef>) -> Result<Val, Val>;

/// Signature of a dynamically registered Rust host callback.
pub type HostClosureFn = dyn Fn(&mut Vm, Value, &[Value], Option<ObjRef>) -> Result<Value, Value>;

/// A closure-capturing host function (`nirvana_js` DOM, timers, fetch, storage bindings).
#[derive(Clone)]
pub struct HostClosure(pub Rc<HostClosureFn>);

impl std::fmt::Debug for HostClosure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HostClosure(..)")
    }
}

#[derive(Clone, Debug)]
pub(crate) enum Slot {
    Data(Val),
    Accessor { get: Option<ObjRef>, set: Option<ObjRef> },
}

#[derive(Clone, Debug)]
pub(crate) struct Property {
    pub slot: Slot,
    pub enumerable: bool,
    pub writable: bool,
    pub configurable: bool,
}

impl Property {
    pub fn data(v: Val) -> Self {
        Self { slot: Slot::Data(v), enumerable: true, writable: true, configurable: true }
    }

    /// Writable and configurable but not enumerable: how built-in methods are installed.
    pub fn hidden(v: Val) -> Self {
        Self { slot: Slot::Data(v), enumerable: false, writable: true, configurable: true }
    }

    pub fn frozen(v: Val) -> Self {
        Self { slot: Slot::Data(v), enumerable: false, writable: false, configurable: false }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ShapeId(pub u32);

/// Dictionary-mode shape (used after `delete` or too many own properties).
pub const DICT_SHAPE: ShapeId = ShapeId(0);
/// Empty root shape (0 own properties).
pub const ROOT_SHAPE: ShapeId = ShapeId(1);
/// Properties an object can always hold before it switches to dictionary mode.
pub(crate) const MAX_SHAPE_PROPS: usize = 128;
/// Upper limit for objects with many properties (big option bags, module namespaces).
/// Shapes past `MAX_SHAPE_PROPS` copy their whole key table, so they are only made while
/// the entries held by such shapes stay under `BIG_SHAPE_ENTRY_BUDGET`.
pub(crate) const MAX_BIG_SHAPE_PROPS: usize = 256;
const BIG_SHAPE_ENTRY_BUDGET: usize = 1 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PropAttrs {
    pub enumerable: bool,
    pub writable: bool,
    pub configurable: bool,
    pub is_accessor: bool,
}

impl PropAttrs {
    pub(crate) fn from_prop(p: &Property) -> Self {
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
    /// Key -> slot for shapes with more than 8 entries, built on the first lookup and
    /// handed on to the next shape at a transition: cloning a growing map at every step
    /// made building a big prototype quadratic (about 10% of a page's script realm set-up).
    index: std::cell::OnceCell<FxHashMap<Rc<str>, u32>>,
    pub transitions: FxHashMap<(Rc<str>, PropAttrs), ShapeId>,
    /// Some key starts with a digit (an array-index-like key): cached so the array fast
    /// paths can ask "does this prototype carry indexed properties?" in O(1).
    pub has_index: bool,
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
        let index = self
            .index
            .get_or_init(|| self.entries.iter().enumerate().map(|(i, (k, _))| (Rc::clone(k), i as u32)).collect());
        let i = *index.get(key)?;
        Some((i, self.entries[i as usize].1))
    }
}

/// Private elements (`#x` fields, methods and accessors) of one object, keyed by the
/// class brand and the private name. Objects carry a handful, so a flat list beats hashing.
#[derive(Clone, Debug, Default)]
pub(crate) struct PrivateMap {
    entries: Vec<(u64, Rc<str>, Slot)>,
    /// Indices into `entries` that hold private methods, which cannot be assigned.
    methods: Vec<u32>,
}

impl PrivateMap {
    #[inline]
    fn find(&self, brand: u64, key: &str) -> Option<usize> {
        self.entries.iter().position(|(b, k, _)| *b == brand && (Rc::as_ptr(k) as *const u8 == key.as_ptr() || &**k == key))
    }

    #[inline]
    pub fn get(&self, brand: u64, key: &str) -> Option<&Slot> {
        self.find(brand, key).map(|i| &self.entries[i].2)
    }

    /// The element for `brand` and `key` unless it is a private method.
    #[inline]
    pub fn get_mut(&mut self, brand: u64, key: &str) -> Option<&mut Slot> {
        let i = self.find(brand, key)?;
        if !self.methods.is_empty() && self.methods.contains(&(i as u32)) {
            return None;
        }
        Some(&mut self.entries[i].2)
    }

    /// Whether the element for `brand` and `key` is a private method.
    pub fn is_method(&self, brand: u64, key: &str) -> bool {
        self.find(brand, key).is_some_and(|i| self.methods.contains(&(i as u32)))
    }

    /// Adds a private method (the caller has checked that the name is not present).
    pub fn insert_method(&mut self, brand: u64, key: Rc<str>, f: Slot) {
        self.methods.push(self.entries.len() as u32);
        self.entries.push((brand, key, f));
    }

    #[inline]
    pub fn contains(&self, brand: u64, key: &str) -> bool {
        self.find(brand, key).is_some()
    }

    /// Adds or replaces the element for `brand` and `key`.
    pub fn insert(&mut self, brand: u64, key: Rc<str>, slot: Slot) {
        match self.find(brand, &key) {
            Some(i) => self.entries[i].2 = slot,
            None => self.entries.push((brand, key, slot)),
        }
    }

    pub fn values(&self) -> impl Iterator<Item = &Slot> {
        self.entries.iter().map(|(_, _, s)| s)
    }
}

/// Dictionary-mode property map (fallback after `delete` or too many properties).
#[derive(Clone, Debug, Default)]
pub(crate) struct PropertyMap {
    entries: Vec<(Rc<str>, Property)>,
    index: FxHashMap<Rc<str>, usize>,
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
}

/// State of an iterator the engine drives itself (`for-of`, `for-in`, spread, destructuring).
#[derive(Clone, Debug)]
pub(crate) enum IterState {
    Array { target: ObjRef, index: usize },
    /// %ArrayIteratorPrototype% over a typed array or a generic array-like (§23.1.5.1):
    /// re-reads the length on every step, as the spec does.
    Indexed { target: ObjRef, index: usize, mode: IndexedMode },
    String { s: Rc<str>, pos: usize },
    Keys { obj: Option<ObjRef>, keys: Vec<Rc<str>>, index: usize },
    /// A script iterator object with its `next` method.
    Script { iterator: Val, next: Val },
    /// Sync iterator adapted for `for await (... of ...)`.
    AsyncFromSync(ObjRef),
    /// %RegExpStringIterator% from `matchAll`.
    RegExpString { matcher: Val, s: Rc<str>, global: bool, unicode: bool, done: bool },
    /// %MapIteratorPrototype% / %SetIteratorPrototype% (§24.1.5, §24.2.6): a live cursor
    /// into the collection by sequence number (see [`OrderedMap::cursor`]).
    Collection { target: ObjRef, seq: u64, hint: usize, mode: IndexedMode },
}

/// What an [`IterState::Indexed`] iterator yields; `Done` once it has finished.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IndexedMode {
    Keys,
    Values,
    Entries,
    Done,
}

/// An Iterator Record (§7.4.1): the iterator and the `next` method read from it once.
#[derive(Clone, Debug)]
pub(crate) struct IterRec {
    pub iter: Val,
    pub next: Val,
}

/// [[GeneratorState]] of an iterator helper.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HelperState {
    SuspendedStart,
    SuspendedYield,
    Executing,
    Completed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ZipMode {
    Shortest,
    Longest,
    Strict,
}

/// The closure state of one iterator helper (see `iterator_helpers.rs`).
#[derive(Clone, Debug)]
pub(crate) enum HelperKind {
    Map { f: Val },
    Filter { f: Val },
    Take { remaining: f64 },
    Drop { remaining: f64 },
    FlatMap { f: Val, inner: Option<IterRec> },
    Chunks { size: usize, buf: Vec<Val> },
    Windows { size: usize, partial: bool, buf: std::collections::VecDeque<Val> },
    Concat { items: Vec<(Val, Val)>, idx: usize, inner: Option<IterRec> },
    Zip { iters: Vec<Option<IterRec>>, open: Vec<usize>, mode: ZipMode, padding: Vec<Val>, keys: Option<Vec<Val>> },
}

#[derive(Clone, Debug)]
pub(crate) struct HelperData {
    pub underlying: Option<IterRec>,
    pub counter: f64,
    /// Set once the underlying iterator is exhausted and a last partial chunk or window
    /// has been yielded: the next resumption completes without closing anything.
    pub finishing: bool,
    pub kind: HelperKind,
}

impl HelperData {
    pub fn for_each_val(&self, mut f: impl FnMut(&Val)) {
        let rec = |r: &IterRec, f: &mut dyn FnMut(&Val)| {
            f(&r.iter);
            f(&r.next);
        };
        if let Some(u) = &self.underlying {
            rec(u, &mut f);
        }
        match &self.kind {
            HelperKind::Map { f: g } | HelperKind::Filter { f: g } => f(g),
            HelperKind::Take { .. } | HelperKind::Drop { .. } => {}
            HelperKind::FlatMap { f: g, inner } => {
                f(g);
                if let Some(i) = inner {
                    rec(i, &mut f);
                }
            }
            HelperKind::Chunks { buf, .. } => buf.iter().for_each(&mut f),
            HelperKind::Windows { buf, .. } => buf.iter().for_each(&mut f),
            HelperKind::Concat { items, inner, .. } => {
                for (m, it) in items {
                    f(m);
                    f(it);
                }
                if let Some(i) = inner {
                    rec(i, &mut f);
                }
            }
            HelperKind::Zip { iters, padding, keys, .. } => {
                for r in iters.iter().flatten() {
                    rec(r, &mut f);
                }
                padding.iter().for_each(&mut f);
                if let Some(k) = keys {
                    k.iter().for_each(&mut f);
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromiseState {
    Pending,
    Fulfilled,
    Rejected,
}

#[derive(Clone, Debug)]
pub(crate) struct PromiseReaction {
    pub on_fulfilled: Option<Val>,
    pub on_rejected: Option<Val>,
    pub next: Option<Capability>,
    /// Suspended async function generator resumed when this promise settles.
    pub async_resume: Option<ObjRef>,
}

/// A PromiseCapability record (§27.2.1.1).
#[derive(Clone, Debug)]
pub(crate) enum Capability {
    /// A promise made by the intrinsic %Promise%, settled directly.
    Native(ObjRef),
    /// A capability from `NewPromiseCapability(C)` for any other constructor.
    Custom(Box<CustomCap>),
}

/// The three values of a non-intrinsic PromiseCapability, boxed to keep `Capability` small.
#[derive(Clone, Debug)]
pub(crate) struct CustomCap {
    pub promise: Val,
    pub resolve: Val,
    pub reject: Val,
}

impl Capability {
    pub fn custom(promise: Val, resolve: Val, reject: Val) -> Self {
        Capability::Custom(Box::new(CustomCap { promise, resolve, reject }))
    }

    pub fn promise_val(&self) -> Val {
        match self {
            Capability::Native(p) => Val::Object(*p),
            Capability::Custom(c) => c.promise.clone(),
        }
    }

    pub fn for_each_val(&self, mut f: impl FnMut(&Val)) {
        match self {
            Capability::Native(p) => f(&Val::Object(*p)),
            Capability::Custom(c) => {
                f(&c.promise);
                f(&c.resolve);
                f(&c.reject);
            }
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct PromiseData {
    /// A reaction was ever attached (HostPromiseRejectionTracker's [[PromiseIsHandled]]).
    pub handled: bool,
    pub state: PromiseState,
    pub value: Val,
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
pub(crate) struct SavedFrame {
    pub code: Rc<FunctionCode>,
    pub ip: usize,
    pub this: Val,
    pub ctx: Option<CtxRef>,
    pub args: Vec<Val>,
    pub callee: Option<ObjRef>,
    pub home: Option<ObjRef>,
    pub new_target: Option<ObjRef>,
    pub this_cell: Option<ObjRef>,
    pub handlers: Vec<SavedHandler>,
    /// Frame locals + operand stack slice (`stack[base..]`).
    pub saved_stack: Vec<Val>,
}

#[derive(Clone, Debug)]
pub(crate) struct AsyncGenRequest {
    /// 0 = Next, 1 = Throw, 2 = Return
    pub kind: u8,
    pub arg: Val,
    pub promise: ObjRef,
}

#[derive(Clone, Debug)]
pub(crate) struct GeneratorData {
    pub state: GenState,
    pub frame: Option<SavedFrame>,
    /// Reusable stack buffer preserved across suspend/resume to avoid per-yield Vec allocs.
    pub stack_buf: Vec<Val>,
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
    Float16 = 11,
}

impl TypedArrayKind {
    pub const COUNT: usize = 12;

    pub const fn bytes_per_element(self) -> usize {
        match self {
            Self::Int8 | Self::Uint8 | Self::Uint8Clamped => 1,
            Self::Int16 | Self::Uint16 | Self::Float16 => 2,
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
            Self::Float16 => "Float16Array",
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
pub(crate) enum ObjectKind {
    Ordinary,
    Array(Vec<Val>),
    /// An Array exotic object too large or too sparse for dense storage: every element
    /// is an ordinary own property and only the `length` (at most 2^32 - 1) is kept here.
    SparseArray(u32),
    Closure {
        code: Rc<FunctionCode>,
        ctx: Option<CtxRef>,
        this: Option<Val>,
        home: Option<ObjRef>,
        field_init: Option<ObjRef>,
        /// Arrow functions only: the enclosing function's environment. In a derived
        /// constructor it is the shared `[this, constructor, new.target]` cell (an
        /// `Array`, see `Vm::this_cell`); otherwise it is the `new.target` function itself.
        arrow_env: Option<ObjRef>,
    },
    Native { f: NativeFn, ctor: bool },
    HostFn { f: HostClosure, ctor: bool },
    Bound { target: ObjRef, this: Val, args: Vec<Val> },
    Error,
    BooleanBox(bool),
    /// An object made by `JSON.rawJSON` (it has [[IsRawJSON]]): `JSON.stringify` emits
    /// its frozen `rawJSON` text as is.
    RawJson,
    NumberBox(f64),
    BigIntBox(Rc<crate::bigint::BigInt>),
    StringBox(Rc<str>),
    SymbolBox(SymId),
    RegExp(Rc<crate::regexp::CompiledRegExp>),
    Map(Box<OrderedMap>),
    Set(Box<OrderedSet>),
    WeakMap(HashMap<WeakKey, Val>),
    WeakSet(HashSet<WeakKey>),
    /// A `WeakRef`: its target, or `None` once the target has been collected.
    WeakRef(Option<WeakKey>),
    FinalizationRegistry(Box<FinRegistry>),
    /// A Temporal object (`Temporal.PlainDate` and friends): its internal slots.
    Temporal(Box<crate::temporal::Slot>),
    Date(f64),
    Iterator(IterState),
    Promise(PromiseData),
    /// Built-in `resolve` / `reject` function for a Promise.
    PromiseResolver { promise: ObjRef, reject: bool, settled: Rc<Cell<bool>> },
    /// Built-in callback used by `Promise.prototype.finally`, `Promise.all`, etc.
    PromiseHelper(PromiseHelperKind),
    Generator(Box<GeneratorData>),
    /// `immutable`: created by transferToImmutable or sliceToImmutable; its bytes never change.
    ArrayBuffer { data: crate::shared_memory::BufData, detached: bool, max_byte_length: Option<usize>, shared: bool, immutable: bool },
    DataView { buffer: ObjRef, byte_offset: usize, byte_length: Option<usize> },
    TypedArray { kind: TypedArrayKind, buffer: ObjRef, byte_offset: usize, length: Option<usize> },
    Proxy(ProxyData),
    /// An object of %IteratorHelperPrototype%. `data` is `None` while a step runs and
    /// once the helper has completed.
    IterHelper { state: HelperState, data: Option<Box<HelperData>> },
    /// An object of %WrapForValidIteratorPrototype% (from `Iterator.from`).
    WrapForValidIter(IterRec),
    /// A DisposeCapability (Explicit Resource Management): the resources of one `using`
    /// scope, or of one `AsyncDisposableStack.prototype.disposeAsync` run.
    DisposeCapability(Box<DisposeCap>),
    /// A `DisposableStack` or `AsyncDisposableStack`.
    DisposableStack { disposed: bool, is_async: bool, resources: Vec<DisposableResource> },
    ProxyRevoker(Rc<Cell<bool>>),
    /// A `ShadowRealm` instance: the id of its realm.
    ShadowRealm(u16),
    /// A wrapped function exotic object (ShadowRealm boundary): calls `target` in its
    /// realm, wrapping arguments in and the result out.
    WrappedFunction(ObjRef),
    /// Host-owned object carrying an opaque host ID (e.g., Nirvana DOM NodeId).
    Host(u32),
    /// Swept free-list tombstone slot (never reachable from JS).
    Free,
}

#[derive(Clone, Debug)]
pub(crate) enum PromiseHelperKind {
    /// thenFinally / catchFinally of `Promise.prototype.finally` (§27.2.5.3).
    Finally { on_finally: Val, ctor: Val, is_reject: bool },
    ReturnValue(Val),
    ThrowValue(Val),
    /// GetCapabilitiesExecutor (§27.2.1.5.1): records `resolve` and `reject`.
    CapabilityExecutor(Rc<RefCell<(Val, Val)>>),
    /// Promise.all resolve element (§27.2.4.1.3) and its keyed variant.
    AllElement { index: usize, values: ObjRef, remaining: Rc<Cell<usize>>, cap: Capability, called: Rc<Cell<bool>>, keys: Option<ObjRef> },
    /// Promise.allSettled resolve / reject element (§27.2.4.2.2-3) and its keyed variant.
    AllSettledElement {
        index: usize,
        values: ObjRef,
        remaining: Rc<Cell<usize>>,
        cap: Capability,
        called: Rc<Cell<bool>>,
        is_reject: bool,
        keys: Option<ObjRef>,
    },
    /// Promise.any reject element (§27.2.4.3.2).
    AnyReject { index: usize, errors: ObjRef, remaining: Rc<Cell<usize>>, cap: Capability, called: Rc<Cell<bool>> },
    WrapIterResult(bool),
    /// Settles one awaited disposal of an async DisposeCapability and runs the next step.
    AsyncDisposeStep { cap: ObjRef, rejected: bool },
    /// AsyncFromSyncIteratorContinuation's onRejected (§27.1.6.4 step 13): closes the
    /// sync iterator, then rethrows the rejection reason.
    CloseSyncIterator(Val),
    /// AsyncGeneratorUnwrapYieldResumption (§27.6.3.7): the awaited value of a
    /// `return(value)` request settled; resume the generator with it.
    AsyncGenReturn { generator: ObjRef, rejected: bool },
    /// Settles the async evaluation of module record `module` (ExecuteAsyncModule's
    /// onFulfilled / onRejected, ECMA-262 §16.2.1.5.3.2).
    ModuleAsync { module: usize, rejected: bool },
    /// Resumes an `Array.fromAsync` run at one of its `Await` points.
    FromAsync { st: Rc<RefCell<crate::builtins::FromAsyncSt>>, step: crate::builtins::FaStep, rejected: bool },
}

/// How a disposable resource is released (DisposableResource Record, plus the closures
/// that `adopt`, `defer` and `await using` of a sync disposable create).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DisposeCall {
    /// `method.call(value)`.
    Method,
    /// `await using` of an object with only `[Symbol.dispose]`: `method.call(value)`, result ignored.
    SyncInAsync,
    /// `stack.adopt(value, onDispose)`: `onDispose(value)`.
    Adopt,
    /// `stack.defer(onDispose)`: `onDispose()`.
    Defer,
    /// `await using x = null`: nothing to call, but disposal still awaits once.
    Null,
}

#[derive(Clone, Debug)]
pub(crate) struct DisposableResource {
    pub value: Val,
    pub method: Val,
    pub call: DisposeCall,
    /// The resource's hint is async-dispose.
    pub is_async: bool,
}

/// The state of DisposeResources (§9.4.?) while it runs, possibly across awaits.
#[derive(Clone, Debug)]
pub(crate) struct DisposeCap {
    pub resources: Vec<DisposableResource>,
    /// The completion so far: `Some` once the scope body or a disposal threw.
    pub error: Option<Val>,
    pub needs_await: bool,
    pub has_awaited: bool,
    /// The value the next await is for.
    pub pending: Val,
    /// Settled when an `AsyncDisposableStack.prototype.disposeAsync` run finishes.
    pub promise: Option<ObjRef>,
}

impl Default for DisposeCap {
    fn default() -> Self {
        Self { resources: Vec::new(), error: None, needs_await: false, has_awaited: false, pending: Val::Undefined, promise: None }
    }
}

impl DisposeCap {
    pub(crate) fn for_each_val(&self, mut f: impl FnMut(&Val)) {
        for r in &self.resources {
            f(&r.value);
            f(&r.method);
        }
        if let Some(e) = &self.error {
            f(e);
        }
        f(&self.pending);
        if let Some(p) = self.promise {
            f(&Val::Object(p));
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Object {
    pub proto: Option<ObjRef>,
    /// Shared hidden class describing own string-keyed property names/attributes/slot indices.
    pub shape: ShapeId,
    /// Contiguous property value storage indexed by `shape` slot offset.
    pub slots: Vec<Slot>,
    /// Dictionary-mode fallback (only allocated when `shape == DICT_SHAPE`).
    pub dict: Option<Box<PropertyMap>>,
    /// Lazily-allocated symbol-keyed properties. Boxed so that the common case (none)
    /// costs one pointer in every object instead of a three-word `Vec`.
    #[allow(clippy::box_collection)]
    pub symbols: Option<Box<Vec<(SymId, Property)>>>,
    pub kind: ObjectKind,
    pub extensible: bool,
    /// True once this object has been used as another object's prototype.
    pub is_proto: bool,
    /// An arguments exotic object (`Object.prototype.toString` reports `[object Arguments]`).
    pub is_arguments: bool,
    /// A module namespace exotic object (§10.4.6): its exports read as non-configurable
    /// writable data properties, sorted, and it can never gain properties.
    pub is_module_ns: bool,
    /// A deferred module namespace (`import defer`) whose module has not evaluated yet:
    /// reading or listing a string key first evaluates the module (and fills in its
    /// exports), see `Vm::ensure_deferred_ns`.
    pub deferred_ns: bool,
    /// Class private fields / methods / accessors keyed by `(class_brand_id, "#name")`.
    /// Stays `None` on all objects that never receive private elements (zero overhead).
    pub private: Option<Box<PrivateMap>>,
    /// A mapped arguments object (sloppy function, simple parameters): which indices
    /// still alias a parameter, and where that parameter lives.
    pub arg_map: Option<Box<ArgMap>>,
    /// The realm that was current when the object was allocated. For a function this is
    /// its [[Realm]]: calling it runs in that realm.
    pub realm: u16,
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
            is_arguments: false,
            is_module_ns: false,
            deferred_ns: false,
            private: None,
            arg_map: None,
            realm: 0,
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
            | ObjectKind::ProxyRevoker(_)
            | ObjectKind::WrappedFunction(_) => true,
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
        let vec = self.symbols.get_or_insert_with(Box::default);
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

/// The slots of a scope whose variables are captured by inner functions (or `with` object).
#[derive(Clone, Debug)]
pub(crate) struct EvalScopeMeta {
    /// Binding `(name, BindKind tag)` parallel to `Context::slots`.
    /// Tags: 0=Var, 1=Let, 2=Const, 3=Function, 4=Param, 5=Class, 6=Catch, 7=Callee, 8=Import
    pub names: Vec<(Rc<str>, u8)>,
    pub is_var_env: bool,
    pub is_param_env: bool,
    pub has_implicit_arguments: bool,
    /// For a class scope: the private brand binding and the private names it covers,
    /// so a direct eval inside the class body can use `#names` (§19.2.1.1 step 8).
    pub privates: Option<(Rc<str>, Vec<Rc<str>>)>,
}

/// Parameter aliasing of a mapped arguments object (§10.4.4). While index `i` is
/// mapped, the parameter's value is the object's own data property `i`; the context
/// slot `slots[i]` (`u32::MAX` once unmapped) takes it back when the link breaks.
#[derive(Clone, Debug)]
pub struct ArgMap {
    pub ctx: CtxRef,
    pub slots: Vec<u32>,
    /// The object's shape when it was made, whose slot `i` is index `i` (`u32::MAX` for
    /// none): while the shape is unchanged, element `i` is read and written in place.
    pub shape: u32,
}

impl ArgMap {
    pub fn index_of(&self, slot: u32) -> Option<usize> {
        self.slots.iter().position(|&s| s == slot)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Context {
    pub slots: Vec<Val>,
    pub parent: Option<CtxRef>,
    pub with_obj: Option<ObjRef>,
    pub dyn_obj: Option<ObjRef>,
    pub meta: Option<Rc<EvalScopeMeta>>,
    pub free: bool,
}

const INITIAL_GC_THRESHOLD: usize = 16_384;

pub struct Heap {
    pub(crate) id: u64,
    pub(crate) objects: Vec<Object>,
    pub(crate) contexts: Vec<Context>,
    pub(crate) free_objects: Vec<u32>,
    pub(crate) free_contexts: Vec<u32>,
    pub live_objects: usize,
    pub(crate) allocs_since_gc: usize,
    pub(crate) gc_threshold: usize,
    pub gc_collections: u64,
    pub gc_freed_objects: u64,
    /// Shared hidden classes: index 0 = DICT_SHAPE, index 1 = ROOT_SHAPE (empty).
    pub(crate) shapes: Vec<Shape>,
    /// Bumped whenever any prototype object's shape or properties change (invalidates prototype ICs).
    pub(crate) proto_epoch: u32,
    /// Key entries held by shapes past `MAX_SHAPE_PROPS` (bounded by `BIG_SHAPE_ENTRY_BUDGET`).
    big_shape_entries: usize,
    /// The id of the realm whose code is running; stamped on every new object.
    pub(crate) cur_realm: u16,
    /// True while an incremental tri-color GC cycle is active; records allocations/writes for remark.
    pub(crate) gc_barrier_active: bool,
    pub(crate) gc_dirty_objs: Vec<ObjRef>,
    pub(crate) gc_dirty_ctxs: Vec<CtxRef>,
    /// One bit per object/context already in the dirty lists, so a hot loop that keeps
    /// writing the same object during a cycle records it once.
    pub(crate) gc_dirty_obj_bits: Vec<u64>,
    pub(crate) gc_dirty_ctx_bits: Vec<u64>,
}

impl Default for Heap {
    fn default() -> Self {
        Self {
            id: NEXT_HEAP_ID.fetch_add(1, Ordering::Relaxed),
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
            big_shape_entries: 0,
            cur_realm: 0,
            gc_barrier_active: false,
            gc_dirty_objs: Vec::new(),
            gc_dirty_ctxs: Vec::new(),
            gc_dirty_obj_bits: Vec::new(),
            gc_dirty_ctx_bits: Vec::new(),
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

    #[inline]
    pub(crate) fn alloc(&mut self, mut obj: Object) -> ObjRef {
        obj.realm = self.cur_realm;
        if let Some(p) = obj.proto {
            self.objects[p.0 as usize].is_proto = true;
        }
        self.live_objects += 1;
        self.allocs_since_gc += 1;
        let obj_ref = if let Some(idx) = self.free_objects.pop() {
            let slot = &mut self.objects[idx as usize];
            if matches!(obj.kind, ObjectKind::Ordinary) && obj.slots.is_empty() && slot.slots.capacity() > 0 {
                let reused = std::mem::take(&mut slot.slots);
                *slot = obj;
                slot.slots = reused;
            } else {
                *slot = obj;
            }
            ObjRef(idx)
        } else {
            self.objects.push(obj);
            ObjRef(self.objects.len() as u32 - 1)
        };
        self.gc_note_obj(obj_ref);
        obj_ref
    }

    /// Allocates an ordinary object with a fixed `shape` and initial slots drained directly from `vals`.
    #[inline]
    pub(crate) fn alloc_template_object(
        &mut self,
        proto: Option<ObjRef>,
        shape: ShapeId,
        stack: &mut Vec<Val>,
        count: usize,
    ) -> ObjRef {
        if let Some(p) = proto
            && !self.objects[p.0 as usize].is_proto
        {
            self.objects[p.0 as usize].is_proto = true;
        }
        self.live_objects += 1;
        self.allocs_since_gc += 1;
        let start = stack.len() - count;
        let obj_ref = if let Some(idx) = self.free_objects.pop() {
            let slot = &mut self.objects[idx as usize];
            slot.proto = proto;
            slot.shape = shape;
            slot.dict = None;
            slot.symbols = None;
            slot.kind = ObjectKind::Ordinary;
            slot.extensible = true;
            slot.is_proto = false;
            slot.is_arguments = false;
            slot.private = None;
            slot.arg_map = None;
            slot.slots.clear();
            slot.slots.extend(stack.drain(start..).map(Slot::Data));
            ObjRef(idx)
        } else {
            let mut slots = Vec::with_capacity(count);
            slots.extend(stack.drain(start..).map(Slot::Data));
            self.objects.push(Object {
                proto,
                shape,
                slots,
                dict: None,
                symbols: None,
                kind: ObjectKind::Ordinary,
                extensible: true,
                is_proto: false,
                is_arguments: false,
                is_module_ns: false,
                deferred_ns: false,
                private: None,
                arg_map: None,
                realm: self.cur_realm,
            });
            ObjRef(self.objects.len() as u32 - 1)
        };
        self.gc_note_obj(obj_ref);
        obj_ref
    }

    /// GetFunctionRealm (§7.3.24): the realm of a function, looking through bound
    /// functions and proxies to their targets.
    pub(crate) fn function_realm(&self, f: ObjRef) -> u16 {
        let mut cur = f;
        for _ in 0..100_000 {
            match &self.get(cur).kind {
                ObjectKind::Bound { target, .. } => cur = *target,
                ObjectKind::Proxy(pd) if !pd.revoked.get() => cur = pd.target,
                _ => return self.get(cur).realm,
            }
        }
        self.get(cur).realm
    }

    #[inline]
    pub(crate) fn get(&self, r: ObjRef) -> &Object {
        &self.objects[r.0 as usize]
    }

    #[inline]
    pub(crate) fn get_mut(&mut self, r: ObjRef) -> &mut Object {
        self.gc_note_obj(r);
        &mut self.objects[r.0 as usize]
    }

    pub fn set_proto(&mut self, o: ObjRef, proto: Option<ObjRef>) {
        self.gc_note_obj(o);
        if let Some(p) = proto {
            self.objects[p.0 as usize].is_proto = true;
        }
        self.objects[o.0 as usize].proto = proto;
        if self.objects[o.0 as usize].is_proto {
            self.proto_epoch = self.proto_epoch.wrapping_add(1);
        }
    }

    /// Allocates an ordinary object with a known `shape` and slots drained from `stack[base..]`,
    /// reusing `free_objects` slot storage capacity with zero heap allocation when available.
    #[inline]
    pub(crate) fn alloc_object_from_slice_drain(
        &mut self,
        proto: Option<ObjRef>,
        shape: ShapeId,
        slot_stack: &mut Vec<Slot>,
        base: usize,
    ) -> ObjRef {
        if let Some(p) = proto
            && !self.objects[p.0 as usize].is_proto
        {
            self.objects[p.0 as usize].is_proto = true;
        }
        self.live_objects += 1;
        self.allocs_since_gc += 1;
        if let Some(idx) = self.free_objects.pop() {
            let slot = &mut self.objects[idx as usize];
            slot.proto = proto;
            slot.shape = shape;
            slot.slots.clear();
            slot.slots.extend(slot_stack.drain(base..));
            slot.dict = None;
            slot.symbols = None;
            slot.kind = ObjectKind::Ordinary;
            slot.extensible = true;
            slot.is_proto = false;
            slot.is_arguments = false;
            slot.private = None;
            slot.arg_map = None;
            self.gc_note_obj(ObjRef(idx));
            return ObjRef(idx);
        }
        let slots: Vec<Slot> = slot_stack.drain(base..).collect();
        self.objects.push(Object {
            proto,
            shape,
            slots,
            dict: None,
            symbols: None,
            kind: ObjectKind::Ordinary,
            extensible: true,
            is_proto: false,
            is_arguments: false,
            is_module_ns: false,
            deferred_ns: false,
            private: None,
            arg_map: None,
            realm: self.cur_realm,
        });
        let r = ObjRef(self.objects.len() as u32 - 1);
        self.gc_note_obj(r);
        r
    }

    #[inline]
    pub fn shape(&self, id: ShapeId) -> &Shape {
        &self.shapes[id.0 as usize]
    }

    #[inline]
    pub(crate) fn transition_data_shape(&mut self, from: ShapeId, key: &Rc<str>) -> ShapeId {
        let attrs = PropAttrs::data();
        if from != DICT_SHAPE {
            let s = &self.shapes[from.0 as usize];
            if s.entries.len() < MAX_BIG_SHAPE_PROPS
                && let Some(&next) = s.transitions.get(&(Rc::clone(key), attrs))
            {
                return next;
            }
        }
        self.transition_shape(from, Rc::clone(key), attrs)
    }

    pub(crate) fn transition_shape(&mut self, from: ShapeId, key: Rc<str>, attrs: PropAttrs) -> ShapeId {
        if from == DICT_SHAPE {
            return DICT_SHAPE;
        }
        let s = &self.shapes[from.0 as usize];
        let n = s.entries.len();
        if n >= MAX_BIG_SHAPE_PROPS {
            return DICT_SHAPE;
        }
        if let Some(&next) = s.transitions.get(&(key.clone(), attrs)) {
            return next;
        }
        if n >= MAX_SHAPE_PROPS {
            if self.big_shape_entries >= BIG_SHAPE_ENTRY_BUDGET {
                return DICT_SHAPE;
            }
            self.big_shape_entries += n + 1;
        }
        let s = &self.shapes[from.0 as usize];
        let has_index = s.has_index || key.as_bytes().first().is_some_and(|b| b.is_ascii_digit());
        let mut entries = Vec::with_capacity(n + 1);
        entries.extend_from_slice(&s.entries);
        entries.push((key.clone(), attrs));
        // The new shape takes over the old one's key index (the old shape rebuilds its own
        // if it is looked up again), so an object gaining property after property moves one
        // map along instead of copying it at every step.
        let index = std::cell::OnceCell::new();
        if let Some(mut map) = self.shapes[from.0 as usize].index.take() {
            map.insert(key.clone(), n as u32);
            let _ = index.set(map);
        }
        let next = ShapeId(self.shapes.len() as u32);
        self.shapes.push(Shape { entries, index, transitions: FxHashMap::default(), has_index });
        self.shapes[from.0 as usize].transitions.insert((key, attrs), next);
        next
    }

    pub(crate) fn convert_to_dict(&mut self, o: ObjRef) {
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
    pub(crate) fn get_prop_slot(&self, o: ObjRef, key: &str) -> Option<(u32, PropAttrs, &Slot)> {
        let obj = &self.objects[o.0 as usize];
        if obj.shape == DICT_SHAPE {
            let p = obj.dict.as_ref()?.get(key)?;
            return Some((u32::MAX, PropAttrs::from_prop(p), &p.slot));
        }
        let (idx, attrs) = self.shapes[obj.shape.0 as usize].lookup(key)?;
        Some((idx, attrs, &obj.slots[idx as usize]))
    }

    pub(crate) fn get_prop(&self, o: ObjRef, key: &str) -> Option<Property> {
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
    pub(crate) fn insert_prop(&mut self, o: ObjRef, key: Rc<str>, prop: Property) -> Option<(ShapeId, u32)> {
        self.gc_note_obj(o);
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

    pub(crate) fn get_data_at_checked(&self, o: ObjRef, i: usize, key: &Rc<str>) -> Option<Val> {
        let obj = &self.objects[o.0 as usize];
        if obj.shape == DICT_SHAPE {
            let (k, p) = obj.dict.as_ref()?.entry_at(i)?;
            return match &p.slot {
                Slot::Data(v) if Rc::ptr_eq(k, key) || k == key => Some(v.clone()),
                _ => None,
            };
        }
        let (k, attrs) = self.shapes[obj.shape.0 as usize].entries.get(i)?;
        if (Rc::ptr_eq(k, key) || k == key) && !attrs.is_accessor
            && let Some(Slot::Data(v)) = obj.slots.get(i) {
                return Some(v.clone());
            }
        None
    }

    pub(crate) fn set_data_at_checked(&mut self, o: ObjRef, i: usize, key: &Rc<str>, val: Val) -> bool {
        self.gc_note_obj(o);
        let obj = &mut self.objects[o.0 as usize];
        if obj.shape == DICT_SHAPE {
            if let Some((k, p)) = obj.dict.as_mut().and_then(|d| d.entry_at_mut(i))
                && (Rc::ptr_eq(k, key) || k == key)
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
            && (Rc::ptr_eq(k, key) || k == key)
            && attrs.writable
            && !attrs.is_accessor
            && i < obj.slots.len()
        {
            obj.slots[i] = Slot::Data(val);
            return true;
        }
        false
    }

    /// Whether `o` has an own string-keyed property that is an array index. Arrays keep
    /// accessor and non-default elements in their property map, so a dense-element fast
    /// path is only safe when this is false.
    pub fn has_index_props(&self, o: ObjRef) -> bool {
        let is_idx = |k: &str| k.as_bytes().first().is_some_and(|b| b.is_ascii_digit());
        let obj = &self.objects[o.0 as usize];
        if obj.shape == DICT_SHAPE {
            return obj.dict.as_ref().is_some_and(|d| d.iter().any(|(k, _)| is_idx(k)));
        }
        self.shapes[obj.shape.0 as usize].has_index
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
        // Symbol-keyed properties are frozen too.
        if let Some(syms) = &mut obj.symbols {
            for (_, p) in syms.iter_mut() {
                p.configurable = false;
                if matches!(p.slot, Slot::Data(_)) {
                    p.writable = false;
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
        if obj
            .symbols
            .as_ref()
            .is_some_and(|v| v.iter().any(|(_, p)| p.configurable || (p.writable && matches!(p.slot, Slot::Data(_)))))
        {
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
        let ctx = Context {
            slots: vec![Val::Empty; slots],
            parent,
            with_obj: None,
            dyn_obj: None,
            meta: None,
            free: false,
        };
        let r = if let Some(idx) = self.free_contexts.pop() {
            self.contexts[idx as usize] = ctx;
            CtxRef(idx)
        } else {
            self.contexts.push(ctx);
            CtxRef(self.contexts.len() as u32 - 1)
        };
        self.gc_note_ctx(r);
        r
    }

    pub fn alloc_with_context(&mut self, obj: ObjRef, parent: Option<CtxRef>) -> CtxRef {
        self.allocs_since_gc += 1;
        let ctx = Context {
            slots: Vec::new(),
            parent,
            with_obj: Some(obj),
            dyn_obj: None,
            meta: None,
            free: false,
        };
        let r = if let Some(idx) = self.free_contexts.pop() {
            self.contexts[idx as usize] = ctx;
            CtxRef(idx)
        } else {
            self.contexts.push(ctx);
            CtxRef(self.contexts.len() as u32 - 1)
        };
        self.gc_note_ctx(r);
        r
    }

    pub fn clone_context(&mut self, src: CtxRef) -> CtxRef {
        let mut copy = self.contexts[src.0 as usize].clone();
        copy.free = false;
        self.allocs_since_gc += 1;
        let r = if let Some(idx) = self.free_contexts.pop() {
            self.contexts[idx as usize] = copy;
            CtxRef(idx)
        } else {
            self.contexts.push(copy);
            CtxRef(self.contexts.len() as u32 - 1)
        };
        self.gc_note_ctx(r);
        r
    }

    /// Incremental GC barrier: while a cycle is running, every object that is allocated or
    /// written is recorded once, and the collector scans it again before it frees anything.
    /// Without this, a script that moves the only reference to an unscanned object into an
    /// already scanned one between two GC slices would get that object freed under it.
    #[inline]
    pub(crate) fn gc_note_obj(&mut self, r: ObjRef) {
        if self.gc_barrier_active {
            self.gc_note_obj_slow(r);
        }
    }

    #[cold]
    #[inline(never)]
    fn gc_note_obj_slow(&mut self, r: ObjRef) {
        let i = r.0 as usize;
        let (w, b) = (i / 64, 1u64 << (i % 64));
        if w >= self.gc_dirty_obj_bits.len() {
            self.gc_dirty_obj_bits.resize(w + 1, 0);
        }
        if self.gc_dirty_obj_bits[w] & b == 0 {
            self.gc_dirty_obj_bits[w] |= b;
            self.gc_dirty_objs.push(r);
        }
    }

    /// Context version of [`Self::gc_note_obj`] (closure variables live in contexts).
    #[inline]
    pub(crate) fn gc_note_ctx(&mut self, r: CtxRef) {
        if self.gc_barrier_active {
            self.gc_note_ctx_slow(r);
        }
    }

    #[cold]
    #[inline(never)]
    fn gc_note_ctx_slow(&mut self, r: CtxRef) {
        let i = r.0 as usize;
        let (w, b) = (i / 64, 1u64 << (i % 64));
        if w >= self.gc_dirty_ctx_bits.len() {
            self.gc_dirty_ctx_bits.resize(w + 1, 0);
        }
        if self.gc_dirty_ctx_bits[w] & b == 0 {
            self.gc_dirty_ctx_bits[w] |= b;
            self.gc_dirty_ctxs.push(r);
        }
    }

    /// Takes the recorded objects and contexts and clears their bits.
    pub(crate) fn take_gc_dirty(&mut self) -> (Vec<ObjRef>, Vec<CtxRef>) {
        let objs = std::mem::take(&mut self.gc_dirty_objs);
        let ctxs = std::mem::take(&mut self.gc_dirty_ctxs);
        for o in &objs {
            let i = o.0 as usize;
            if let Some(w) = self.gc_dirty_obj_bits.get_mut(i / 64) {
                *w &= !(1u64 << (i % 64));
            }
        }
        for c in &ctxs {
            let i = c.0 as usize;
            if let Some(w) = self.gc_dirty_ctx_bits.get_mut(i / 64) {
                *w &= !(1u64 << (i % 64));
            }
        }
        (objs, ctxs)
    }

    /// Forgets every recorded write (start or end of a cycle).
    pub(crate) fn clear_gc_dirty(&mut self) {
        self.gc_dirty_objs.clear();
        self.gc_dirty_ctxs.clear();
        self.gc_dirty_obj_bits.iter_mut().for_each(|w| *w = 0);
        self.gc_dirty_ctx_bits.iter_mut().for_each(|w| *w = 0);
    }

    #[inline]
    pub(crate) fn ctx(&self, r: CtxRef) -> &Context {
        &self.contexts[r.0 as usize]
    }

    #[inline]
    pub(crate) fn ctx_mut(&mut self, r: CtxRef) -> &mut Context {
        self.gc_note_ctx(r);
        &mut self.contexts[r.0 as usize]
    }
}


// ---------------------------------------------------------------------------
// Map and Set storage: insertion-ordered with a hash index (O(1) get/set/delete).

const EMPTY_BUCKET: u32 = u32::MAX;
const TOMB_BUCKET: u32 = u32::MAX - 1;

#[inline]
fn fx_mix64(mut h: u64) -> u64 {
    h ^= h >> 30;
    h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h ^= h >> 27;
    h = h.wrapping_mul(0x94d0_49bb_1331_11eb);
    h ^ (h >> 31)
}

#[inline]
fn fx_hash_u64(v: u64) -> u64 {
    fx_mix64(v)
}

#[inline]
fn fx_hash_bytes(bytes: &[u8]) -> u64 {
    let mut h = FxHasher(0);
    h.write(bytes);
    fx_mix64(h.finish())
}

#[inline]
fn fx_val_hash(v: &Val) -> u64 {
    match v {
        Val::Undefined | Val::Empty => 0x1001_u64.wrapping_mul(FX_SEED),
        Val::Null => 0x2002_u64.wrapping_mul(FX_SEED),
        Val::Bool(b) => (0x3000_u64 | (*b as u64)).wrapping_mul(FX_SEED),
        Val::Number(n) if n.is_nan() => fx_hash_u64(f64::NAN.to_bits()),
        Val::Number(n) if *n == 0.0 => fx_hash_u64(0),
        Val::Number(n) => fx_hash_u64(n.to_bits()),
        Val::String(s) => fx_hash_bytes(s.as_bytes()),
        Val::Rope(r) => fx_hash_bytes(r.flatten().as_bytes()),
        Val::Symbol(s) => fx_hash_u64((s.0 as u64) ^ 0x5555_0000_0000_0000),
        Val::Object(o) => fx_hash_u64((o.0 as u64) ^ 0x6666_0000_0000_0000),
        Val::SmallBigInt(n) => fx_hash_u64((*n as u64) ^ 0x7777_0000_0000_0000),
        Val::BigInt(b) => {
            let mut h = FxHasher(0x8888);
            b.hash(&mut h);
            h.finish()
        }
    }
}

/// Entries in insertion order with an open-addressing hash index (zero `Rc` cloning on lookup).
///
/// Every entry carries a sequence number, increasing in insertion order and never reused
/// (not even after `clear`). Compaction moves entries but keeps their order, so a live
/// iterator holds the sequence number of the next entry it wants, not a position: it
/// sees entries added later, skips ones deleted, and survives compaction and `clear`
/// exactly as the spec's index into [[MapData]] does.
#[derive(Clone, Debug, Default)]
pub(crate) struct OrderedMap {
    entries: Vec<Option<(Val, Val)>>,
    hashes: Vec<u64>,
    seqs: Vec<u64>,
    next_seq: u64,
    buckets: Vec<u32>,
    live: usize,
    occupied: usize,
}

impl OrderedMap {
    #[inline]
    fn find_bucket(&self, hash: u64, k: &Val) -> Option<usize> {
        let len = self.buckets.len();
        if len == 0 {
            return None;
        }
        let mask = len - 1;
        let mut b = (hash as usize) & mask;
        for _ in 0..len {
            let slot = self.buckets[b];
            if slot == EMPTY_BUCKET {
                return None;
            }
            if slot != TOMB_BUCKET
                && self.hashes[slot as usize] == hash
                && let Some((ek, _)) = &self.entries[slot as usize]
                && crate::value::val_same_value_zero(ek, k)
            {
                return Some(b);
            }
            b = (b + 1) & mask;
        }
        None
    }

    fn rehash_buckets(&mut self, new_cap: usize) {
        let cap = new_cap.next_power_of_two().max(16);
        self.buckets.clear();
        self.buckets.resize(cap, EMPTY_BUCKET);
        let mask = cap - 1;
        let mut occ = 0usize;
        for (idx, (entry, &h)) in self.entries.iter().zip(self.hashes.iter()).enumerate() {
            if entry.is_some() {
                let mut b = (h as usize) & mask;
                while self.buckets[b] != EMPTY_BUCKET {
                    b = (b + 1) & mask;
                }
                self.buckets[b] = idx as u32;
                occ += 1;
            }
        }
        self.occupied = occ;
    }

    #[inline]
    pub fn get(&self, k: &Val) -> Option<&Val> {
        let hash = fx_val_hash(k);
        let b = self.find_bucket(hash, k)?;
        let idx = self.buckets[b] as usize;
        self.entries[idx].as_ref().map(|(_, v)| v)
    }

    #[inline]
    pub fn contains(&self, k: &Val) -> bool {
        let hash = fx_val_hash(k);
        self.find_bucket(hash, k).is_some()
    }

    pub fn insert(&mut self, k: Val, v: Val) {
        let k = if matches!(k, Val::Empty) { Val::Undefined } else { k };
        let hash = fx_val_hash(&k);
        let len = self.buckets.len();
        let mut first_tomb: Option<usize> = None;
        if len > 0 {
            let mask = len - 1;
            let mut b = (hash as usize) & mask;
            for _ in 0..len {
                let slot = self.buckets[b];
                if slot == EMPTY_BUCKET {
                    if (self.occupied + 1) * 4 < len * 3 || first_tomb.is_some() {
                        let target_b = first_tomb.unwrap_or(b);
                        if first_tomb.is_none() {
                            self.occupied += 1;
                        }
                        let entry_idx = self.entries.len() as u32;
                        self.buckets[target_b] = entry_idx;
                        self.entries.push(Some((k, v)));
                        self.hashes.push(hash);
                        self.seqs.push(self.next_seq);
                        self.next_seq += 1;
                        self.live += 1;
                        return;
                    }
                    break;
                }
                if slot == TOMB_BUCKET {
                    if first_tomb.is_none() {
                        first_tomb = Some(b);
                    }
                } else if self.hashes[slot as usize] == hash
                    && let Some((ek, ev)) = &mut self.entries[slot as usize]
                    && crate::value::val_same_value_zero(ek, &k)
                {
                    *ev = v;
                    return;
                }
                b = (b + 1) & mask;
            }
        }
        let next_cap = (len * 2).max(16);
        self.rehash_buckets(next_cap);
        let mask = self.buckets.len() - 1;
        let mut b = (hash as usize) & mask;
        while self.buckets[b] != EMPTY_BUCKET {
            b = (b + 1) & mask;
        }
        let entry_idx = self.entries.len() as u32;
        self.buckets[b] = entry_idx;
        self.occupied += 1;
        self.entries.push(Some((k, v)));
        self.hashes.push(hash);
        self.seqs.push(self.next_seq);
        self.next_seq += 1;
        self.live += 1;
    }

    pub fn remove(&mut self, k: &Val) -> bool {
        let hash = fx_val_hash(k);
        let Some(b) = self.find_bucket(hash, k) else {
            return false;
        };
        let i = self.buckets[b] as usize;
        self.buckets[b] = TOMB_BUCKET;
        self.entries[i] = None;
        self.live -= 1;
        if self.entries.len() > 16 && self.live * 2 < self.entries.len() {
            self.compact();
        }
        true
    }

    fn compact(&mut self) {
        let mut w = 0usize;
        for r in 0..self.entries.len() {
            if self.entries[r].is_some() {
                if w != r {
                    self.entries[w] = self.entries[r].take();
                    self.hashes[w] = self.hashes[r];
                    self.seqs[w] = self.seqs[r];
                }
                w += 1;
            }
        }
        self.entries.truncate(w);
        self.hashes.truncate(w);
        self.seqs.truncate(w);
        self.rehash_buckets((self.live * 2).max(16));
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.hashes.clear();
        self.seqs.clear();
        self.buckets.clear();
        self.live = 0;
        self.occupied = 0;
    }

    pub fn len(&self) -> usize {
        self.live
    }

    pub fn iter(&self) -> impl Iterator<Item = &(Val, Val)> {
        self.entries.iter().flatten()
    }

    /// The first live entry whose sequence number is at least `seq`: its position and
    /// sequence number. `hint` is where the caller last saw that entry (checked, then
    /// ignored if stale).
    pub fn cursor(&self, seq: u64, hint: usize) -> Option<(usize, u64)> {
        let mut i = if self.seqs.get(hint) == Some(&seq) { hint } else { self.seqs.partition_point(|s| *s < seq) };
        while i < self.entries.len() {
            if self.entries[i].is_some() {
                return Some((i, self.seqs[i]));
            }
            i += 1;
        }
        None
    }

    /// The live entry at position `i`.
    pub fn entry_at(&self, i: usize) -> Option<&(Val, Val)> {
        self.entries.get(i).and_then(Option::as_ref)
    }
}

/// A key of a `WeakMap` / member of a `WeakSet`: anything for which CanBeHeldWeakly is true
/// (an object, or a symbol that is not in the global registry). Symbols are never
/// collected, so a symbol key keeps its entry alive.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum WeakKey {
    Obj(ObjRef),
    Sym(SymId),
}

impl WeakKey {
    pub(crate) fn to_val(self) -> Val {
        match self {
            WeakKey::Obj(o) => Val::Object(o),
            WeakKey::Sym(s) => Val::Symbol(s),
        }
    }
}

/// The state of a `FinalizationRegistry`: its cleanup callback and [[Cells]].
#[derive(Clone, Debug)]
pub(crate) struct FinRegistry {
    pub cleanup: Val,
    pub cells: Vec<FinCell>,
}

/// One registration: the target and unregister token are held weakly, the held value
/// strongly.
#[derive(Clone, Debug)]
pub(crate) struct FinCell {
    pub target: WeakKey,
    pub held: Val,
    pub token: Option<WeakKey>,
}

/// A `Set`: an [`OrderedMap`] whose values are unused.
#[derive(Clone, Debug, Default)]
pub(crate) struct OrderedSet(OrderedMap);

impl OrderedSet {
    pub fn contains(&self, v: &Val) -> bool {
        self.0.contains(v)
    }

    /// Adds `v` unless present.
    pub fn insert(&mut self, v: Val) {
        self.0.insert(v, Val::Undefined);
    }

    pub fn remove(&mut self, v: &Val) -> bool {
        self.0.remove(v)
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Val> {
        self.0.iter().map(|(k, _)| k)
    }

    pub fn to_vec(&self) -> Vec<Val> {
        self.iter().cloned().collect()
    }

    /// See [`OrderedMap::cursor`].
    pub fn cursor(&self, seq: u64, hint: usize) -> Option<(usize, u64)> {
        self.0.cursor(seq, hint)
    }

    /// The live element at position `i`.
    pub fn value_at(&self, i: usize) -> Option<&Val> {
        self.0.entry_at(i).map(|(k, _)| k)
    }
}
#[cfg(test)]
mod size_guard {
    use super::*;

    /// Every allocation copies an `Object` into the heap and every property access walks
    /// them, so the struct must stay small: box any big new `ObjectKind` payload.
    #[test]
    fn object_stays_small() {
        assert!(std::mem::size_of::<ObjectKind>() <= 64, "ObjectKind is {} bytes", std::mem::size_of::<ObjectKind>());
        assert!(std::mem::size_of::<Object>() <= 144, "Object is {} bytes", std::mem::size_of::<Object>());
        assert!(std::mem::size_of::<Capability>() <= 16, "Capability is {} bytes", std::mem::size_of::<Capability>());
    }
}
