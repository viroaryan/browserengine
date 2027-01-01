//! The interpreter: runs bytecode, owns the heap and implements the language's
//! object model, conversions and operators.

use crate::shared_memory::{BufData, SharedMemory};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::time::Instant;

use crate::bigint::BigInt;
use crate::bytecode::{
    FunctionCode, Op, PROP_IC_ABSENT, PROP_IC_CAP, PROP_IC_OWN_READONLY, PROP_IC_OWN_WRITABLE, PROP_IC_PROTO, PROP_IC_PROTO_DICT, PROP_IC_TRANSITION,
    PropIcEntry,
};
use crate::heap::*;
use crate::numconv::*;
use crate::value::*;

/// Built-ins written in JavaScript, run once per realm after the native ones.
const PRELUDE: &str = concat!(include_str!("prelude.js"), "\n", include_str!("intl/intl_boot.js"));
/// The bulk of `Intl`, compiled on first use by `__pritiIntlLoad` (see `intl/intl.js`).
const INTL_BODY: &str = include_str!("intl/intl.js");
const MAX_FRAMES: usize = 10_000;
/// Cap re-entrant Rust-stack VM entries (`native_depth`) so adversarial or cyclic
/// getters/proxies/callbacks throw `RangeError` cleanly instead of overflowing the OS stack.
pub(crate) const MAX_NATIVE_DEPTH: u32 = 10_000;
/// Proxies a single property lookup may pass through: a proxy without a `get` trap
/// forwards to its target, so a target whose prototype chain contains the proxy would
/// otherwise be looked up forever (V8 reports such cycles as a RangeError too).
const MAX_PROXY_HOPS: u32 = 100_000;
/// Rust stack that nested native re-entries (getters, callbacks, module loads) may use.
/// Each re-entry runs the interpreter loop again on the Rust stack, so a getter cycle can
/// exhaust a 1 MiB thread (the Windows main-thread default) well before MAX_NATIVE_DEPTH;
/// past this budget the engine throws a RangeError instead of crashing the process.
/// Embedders running on bigger stacks can raise it with `Vm::set_native_stack_limit`.
const DEFAULT_NATIVE_STACK_LIMIT: usize = 640 * 1024;

/// Address of a local on the current stack. Only compared, never dereferenced.
#[inline(never)]
fn stack_marker() -> usize {
    let marker = 0u8;
    std::hint::black_box(&marker) as *const u8 as usize
}

/// A top-level `let`/`const`/`class` binding, shared by every script in the realm.
struct GlobalLex {
    value: Val,
    is_const: bool,
}

/// The state of a realm that is not the current one. The current realm's state lives
/// in the `Vm` fields themselves; switching realms swaps the two.
struct RealmStash {
    realm: Realm,
    global: ObjRef,
    global_lex: Vec<GlobalLex>,
    global_lex_index: HashMap<Rc<str>, u32>,
    template_cache: HashMap<u32, ObjRef>,
    module_meta_cache: HashMap<Rc<str>, ObjRef>,
}

enum StepOutcome {
    SwitchFrame,
    Return(Val),
    Yield(Val),
    Await(Val),
}

enum ColdAction {
    Continue,
    SwitchFrame,
    Return(Val),
    Yield(Val),
    Await(Val),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum GenResume {
    Next,
    Throw,
    Return,
}

#[derive(Clone, Debug)]
pub(crate) enum Job {
    PromiseReaction { reaction: PromiseReaction, fulfilled: bool, value: Val },
    /// NewPromiseResolveThenableJob (§27.2.2.2): calls `then` on a thenable that a
    /// promise was resolved with.
    ResolveThenable { promise: ObjRef, thenable: Val, then: Val },
    Callback { func: Val, this: Val, args: Vec<Val> },
    /// The deferred part of `import()` (HostLoadImportedModule completing later, as in
    /// browsers): loads, links and evaluates `specifier` in `realm`, then settles
    /// `promise` with the namespace once the graph has evaluated.
    DynamicImport {
        realm: u16,
        referrer: Option<Rc<str>>,
        specifier: Rc<str>,
        promise: ObjRef,
        defer: bool,
        /// The `type` its `with` option asked for.
        ty: crate::module_graph::ModuleType,
    },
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

/// Where a JIT call finds its arguments.
enum JitArgs<'a> {
    Slice(&'a [Val]),
    /// `stack[lo..lo + n]`.
    Stack(usize, usize),
}

struct Frame {
    code: Rc<FunctionCode>,
    ip: usize,
    base: usize,
    this: Val,
    ctx: Option<CtxRef>,
    /// The call's arguments, unless `stack_argc` says they sit on the operand stack.
    args: Vec<Val>,
    /// When set, the arguments are `stack[base - argc..base]`, left where the caller
    /// pushed them (`args` is empty), and the callee and `this` the caller pushed sit just
    /// below them: returning truncates the stack to `base - argc - 2`.
    stack_argc: Option<u32>,
    callee: Option<ObjRef>,
    home: Option<ObjRef>,
    new_target: Option<ObjRef>,
    /// Shared `[this, constructor, new.target]` of a derived constructor whose `this` an
    /// arrow (or eval) captured before `super()` ran; see `Vm::this_cell`.
    this_cell: Option<ObjRef>,
    handlers: Vec<Handler>,
    construct: Option<ObjRef>,
    /// Set when this frame is executing a generator or async function body.
    generator: Option<ObjRef>,
    /// Returning from this frame ends the current `run` (a call from Rust).
    stop: bool,
    /// The realm that was current before this frame was pushed; restored when it pops.
    saved_realm: u16,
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
    pub eval_error_proto: ObjRef,
    pub aggregate_error_proto: ObjRef,
    pub suppressed_error_proto: ObjRef,
    pub regexp_proto: ObjRef,
    pub promise_proto: ObjRef,
    pub map_proto: ObjRef,
    pub set_proto: ObjRef,
    pub weak_map_proto: ObjRef,
    pub weak_set_proto: ObjRef,
    pub weak_ref_proto: ObjRef,
    pub finalization_registry_proto: ObjRef,
    pub date_proto: ObjRef,
    pub array_buffer_proto: ObjRef,
    pub data_view_proto: ObjRef,
    pub typed_array_proto: ObjRef,
    pub typed_array_protos: [ObjRef; TypedArrayKind::COUNT],
    /// Prototypes of the Temporal classes, indexed by `temporal::Class`.
    pub temporal_protos: [ObjRef; crate::temporal::CLASS_COUNT],
    pub iterator_proto: ObjRef,
    /// Shared prototype of the built-in iterators (%ArrayIteratorPrototype% and friends):
    /// holds `next`, inherits from %IteratorPrototype%.
    pub builtin_iterator_proto: ObjRef,
    /// %StringIteratorPrototype% (§22.1.5.1).
    pub string_iterator_proto: ObjRef,
    /// %RegExpStringIteratorPrototype% (results of `RegExp.prototype[Symbol.matchAll]`).
    pub regexp_string_iterator_proto: ObjRef,
    /// %IteratorHelperPrototype% and %WrapForValidIteratorPrototype%.
    pub iterator_helper_proto: ObjRef,
    pub wrap_for_valid_iter_proto: ObjRef,
    /// %DisposableStack.prototype% and %AsyncDisposableStack.prototype%.
    pub disposable_stack_proto: ObjRef,
    pub async_disposable_stack_proto: ObjRef,
    pub shared_array_buffer_proto: ObjRef,
    /// %ShadowRealm.prototype%.
    pub shadow_realm_proto: ObjRef,
    pub array_iterator_proto: ObjRef,
    /// %MapIteratorPrototype% and %SetIteratorPrototype%.
    pub map_iterator_proto: ObjRef,
    pub set_iterator_proto: ObjRef,
    /// The original `%ArrayIteratorPrototype%.next` and `%TypedArray%.prototype.values`,
    /// for the fast iteration paths' "not modified by script" checks.
    pub array_iterator_next: ObjRef,
    pub typed_array_values: ObjRef,
    /// Original `Math` object and its 12 Tier-2 intrinsic methods (guarded against monkey-patching).
    pub math_obj: ObjRef,
    pub math_fns: [ObjRef; 12],
    pub typed_array_ctors: [ObjRef; TypedArrayKind::COUNT],
    /// The intrinsic %Iterator% constructor.
    pub iterator_ctor: ObjRef,
    pub array_buffer_ctor: ObjRef,
    pub shared_array_buffer_ctor: ObjRef,
    /// The intrinsic %RegExp% constructor (set when the built-ins are installed).
    pub regexp_ctor: ObjRef,
    /// The intrinsic %Array% constructor.
    pub array_ctor: ObjRef,
    /// The intrinsic %Promise% constructor.
    pub promise_ctor: ObjRef,
    /// The intrinsic %AggregateError% constructor.
    pub aggregate_error_ctor: ObjRef,
    /// %Array.prototype.values%, also `Array.prototype[Symbol.iterator]` and the
    /// `Symbol.iterator` of arguments objects.
    pub array_values: ObjRef,
    /// %ThrowTypeError% (the `callee` accessor of strict arguments objects).
    pub throw_type_error: ObjRef,
    /// %AbstractModuleSource% (source phase imports): not a global; hosts expose it.
    pub abstract_module_source: ObjRef,
    pub generator_proto: ObjRef,
    pub async_generator_proto: ObjRef,
    pub async_function_proto: ObjRef,
    pub generator_function_proto: ObjRef,
    pub async_generator_function_proto: ObjRef,
    pub eval_fn: ObjRef,
    pub iter_result_shape: ShapeId,
    pub match_array_shape: ShapeId,
    pub regexp_shape: ShapeId,
    pub closure_shape: ShapeId,
    pub sym_iterator: SymId,
    pub sym_async_iterator: SymId,
    pub sym_to_primitive: SymId,
    pub sym_has_instance: SymId,
    pub sym_to_string_tag: SymId,
    pub sym_species: SymId,
    pub sym_unscopables: SymId,
    pub sym_match: SymId,
    pub sym_match_all: SymId,
    pub sym_replace: SymId,
    pub sym_search: SymId,
    pub sym_split: SymId,
    pub sym_is_concat_spreadable: SymId,
    pub sym_dispose: SymId,
    pub sym_async_dispose: SymId,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Hint {
    Default,
    Number,
    String,
}

/// Longest arguments object whose shape `Vm::args_shapes` remembers.
const ARGS_SHAPE_MAX: usize = 16;

pub struct Vm {
    pub heap: Heap,
    /// Incremental tri-color mark-sweep garbage collector state (bounded <4ms slices).
    pub gc: crate::gc::IncrementalGc,
    stack: Vec<Val>,
    frames: Vec<Frame>,
    /// Recycled `Frame::args` vectors to avoid per-call heap allocations on hot recursion.
    args_pool: Vec<Vec<Val>>,
    /// Final shape of an unmodified arguments object, by kind (0 strict, 1 sloppy with
    /// `callee`, 2 sloppy without) and length (`0` = not seen yet). Shapes never move or
    /// die, so `CreateArguments` can build later ones in one step, and `apply` can read an
    /// unmodified one's elements straight from its slots.
    args_shapes: [[u32; ARGS_SHAPE_MAX]; 3],
    /// Shapes of [`Vm::new_host_object_with`] templates: the template name, the property
    /// names and attributes it was built for, and the shape at its end.
    host_shapes: Vec<(&'static str, HostLayout, ShapeId)>,
    /// Shape of a fresh built-in function object (`length`, then `name`, both read-only,
    /// configurable), or `0` before the first one is made.
    builtin_fn_shape: u32,
    /// The last `constructor` (index 0) and `then` (index 1) lookups by the promise and
    /// species machinery that missed the receiver and hit its prototype: (receiver shape,
    /// prototype, prototype shape, slot). Shapes fix both the miss and the slot, so a
    /// match reads the prototype's slot directly.
    inherited_lookup: [(u32, u32, u32, u32); 2],
    /// The shared empty string, for anonymous built-in function names.
    empty_str: Rc<str>,
    /// Single-character ASCII strings cached for `String.fromCharCode` fast path.
    pub(crate) ascii_chars: [Rc<str>; 128],
    pub global: ObjRef,
    global_lex: Vec<GlobalLex>,
    global_lex_index: HashMap<Rc<str>, u32>,
    /// Bumped whenever a global lexical is declared: it may shadow a cached global property.
    lex_epoch: u64,
    pub realm: Realm,
    /// Every realm but the current one, by id (the current realm's entry is `None`).
    realms: Vec<Option<RealmStash>>,
    /// Lines written with `console.log` and friends.
    pub console: Vec<String>,
    /// `console.count` counters and `console.time` start times, by label.
    pub(crate) console_counts: std::collections::HashMap<String, u64>,
    pub(crate) console_timers: std::collections::HashMap<String, std::time::Instant>,
    /// Loop iterations plus calls left before the script is terminated (`u64::MAX`: unlimited).
    pub budget: u64,
    /// Calls to [`Vm::native_tick`] since the budget was last checked.
    native_ticks: u32,
    /// The local time zone `Date` uses; the host's (`TZ` or `/etc/localtime`) until
    /// set with [`Vm::set_time_zone`].
    pub(crate) date_tz: Option<Rc<crate::temporal::tz::TimeZone>>,
    /// Maximum live heap objects allowed after GC before terminating with `RangeError`.
    pub max_live_objects: usize,
    /// The last string a regex searched, encoded (see `builtins::rx`).
    pub(crate) regex_input: Option<(Rc<str>, Rc<crate::regexp::Encoded>)>,
    /// The legacy static match properties of `RegExp` (`RegExp.lastMatch`, `$1`...).
    pub(crate) legacy_regexp: crate::builtins::regexp_builtins::LegacyRegExp,
    /// Set while the job queue is drained from a top level where every live value is in
    /// a GC root, so the drain may collect between jobs.
    jobs_gc_safe: bool,
    /// Compiled patterns by `(source, flags)`, so a literal or `new RegExp` in a loop
    /// compiles once. Bounded; cleared when full.
    pub(crate) regexp_cache: HashMap<(Rc<str>, Rc<str>), Rc<crate::regexp::CompiledRegExp>>,
    /// The last string split into UTF-16 units for regex results.
    pub(crate) utf16_units: Option<(Rc<str>, Rc<[u16]>)>,
    /// Small direct-mapped cache of UTF-16 facts about long strings, so `s.length`,
    /// `s[i]` and `s.charCodeAt(i)` in loops stay O(1) instead of rescanning the string.
    str_info: [Option<(Rc<str>, StrInfo)>; STR_INFO_SLOTS],
    /// Wall-clock time after which the script is terminated.
    pub deadline: Option<Instant>,
    pub(crate) terminating: bool,
    ticks: u64,
    next_brand: u64,
    /// FIFO microtask queue (Promise reactions, `async`/`await` resumptions, `queueMicrotask`).
    pub(crate) jobs: VecDeque<Job>,
    /// [[KeptAlive]] (§9.10): WeakRef targets read during the current job, held strongly
    /// until the job queue drains (ClearKeptObjects).
    pub(crate) kept_objects: Vec<ObjRef>,
    /// Promises rejected with no handler yet; reported when the job queue drains.
    pub(crate) pending_rejections: Vec<ObjRef>,
    /// Whether `Atomics.wait` may block this agent (false on a browser main thread).
    pub(crate) can_block: bool,
    /// While set, [`Vm::run_jobs_for`] stops taking jobs at this time.
    jobs_slice_end: Option<Instant>,
    /// Raised by the host to end a blocked `Atomics.wait` (a terminated worker).
    pub(crate) interrupt: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// `Atomics.waitAsync` waiters that no `Atomics.notify` has woken yet.
    pub(crate) async_waiters: Vec<crate::atomics::AsyncWaiter>,
    /// Tagged-template strings objects by call-site id (see `Op::TemplateObject`).
    pub(crate) template_cache: HashMap<u32, ObjRef>,
    /// Reasons of rejections nobody handled, for the embedder's console ("Uncaught (in promise)").
    pub unhandled_rejections: Vec<Value>,
    /// Symbol descriptions indexed by `SymId`.
    symbols: Vec<Option<Rc<str>>>,
    /// Global symbol registry (`Symbol.for` / `Symbol.keyFor`).
    sym_registry: HashMap<Rc<str>, SymId>,
    /// Host-pinned objects kept alive across GC (e.g., Nirvana DOM wrappers).
    host_roots: Vec<ObjRef>,
    /// Nesting depth of Rust native `call`/`construct` frames; auto-GC defers while > 0.
    pub(crate) native_depth: u32,
    /// Set while a generator resumes by `return(value)` until its GenReturnCheck runs.
    gen_return_pending: bool,
    /// Set by `YieldRaw`: the sync generator hands the yielded object to its caller as
    /// the iterator result itself (`yield*`'s GeneratorYield(innerResult)).
    pub(crate) yield_raw: bool,
    /// How a generator suspended at a `YieldStarResume` was resumed: 0 next, 1 throw,
    /// 2 return (`yield*` forwards each to the inner iterator).
    pub(crate) yield_star_kind: u8,
    /// Stack address at the outermost native re-entry; see `native_stack_exhausted`.
    native_stack_base: usize,
    /// Stack address where the outermost interpreter entry started, so recursion that
    /// never re-enters the interpreter (a proxy forwarding to an object whose prototype
    /// chain leads back to the proxy) can still be stopped with a RangeError.
    outer_stack_base: usize,
    /// Bytes of Rust stack nested native re-entries may use before a RangeError.
    native_stack_limit: usize,
    /// Registered ES module source texts keyed by normalized specifier/URL.
    pub(crate) module_sources: HashMap<Rc<str>, Rc<str>>,
    /// Evaluated ES module namespace objects keyed by normalized specifier/URL.
    /// Every module record of every realm (ECMA-262 §16.2.1.5).
    pub(crate) modules: crate::module_graph::ModuleGraph,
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
    error_traces: HashMap<ObjRef, ErrorTrace>,
}

type ErrorFrame = (Rc<FunctionCode>, u32);

/// The stack trace of an Error object: the frames captured when it was created or
/// thrown, formatted into its `stack` string on first read.
enum ErrorTrace {
    Frames(Box<[ErrorFrame]>),
    Text(Rc<str>),
}

/// Pushes every object the embedder holds into the given list, so the collector keeps it.
pub type RootProvider = Rc<dyn Fn(&mut Vec<ObjRef>)>;

/// Resolves and loads ES module sources for an embedder (a browser fetches them).
pub trait ModuleHost {
    /// Turns `specifier`, imported from `referrer`, into a canonical URL.
    fn resolve(&self, referrer: Option<&str>, specifier: &str) -> Option<String>;
    /// Returns the source text of the module at `url`.
    fn fetch(&self, url: &str) -> Result<String, String>;
    /// Returns the bytes of the resource at `url`, for `import x from url with { type:
    /// 'bytes' }`. The default reads it as text; a host that can fetch any file should
    /// return the raw bytes.
    fn fetch_bytes(&self, url: &str) -> Result<Vec<u8>, String> {
        self.fetch(url).map(String::into_bytes)
    }
    /// Told when `import()` asks for the module at `url`, before the job that loads it
    /// runs: a host can start the download so that several `import()` calls made together
    /// fetch in parallel. The default does nothing.
    fn prefetch(&self, _url: &str) {}
}

/// The parts of a realm that every realm shares: well-known symbols and hidden classes.
#[derive(Clone, Copy)]
struct RealmShared {
    iter_result_shape: ShapeId,
    match_array_shape: ShapeId,
    regexp_shape: ShapeId,
    closure_shape: ShapeId,
    sym_iterator: SymId,
    sym_async_iterator: SymId,
    sym_to_primitive: SymId,
    sym_has_instance: SymId,
    sym_to_string_tag: SymId,
    sym_species: SymId,
    sym_unscopables: SymId,
    sym_match: SymId,
    sym_match_all: SymId,
    sym_replace: SymId,
    sym_search: SymId,
    sym_split: SymId,
    sym_is_concat_spreadable: SymId,
    sym_dispose: SymId,
    sym_async_dispose: SymId,
}

impl Realm {
    /// Every intrinsic object of the realm, in a fixed order: the GC marks them, and
    /// the same index names the same intrinsic in every realm.
    pub(crate) fn objects(&self) -> Vec<ObjRef> {
        let mut v = vec![
            self.object_proto,
            self.function_proto,
            self.array_proto,
            self.string_proto,
            self.number_proto,
            self.bigint_proto,
            self.boolean_proto,
            self.symbol_proto,
            self.error_proto,
            self.type_error_proto,
            self.range_error_proto,
            self.reference_error_proto,
            self.syntax_error_proto,
            self.uri_error_proto,
            self.eval_error_proto,
            self.aggregate_error_proto,
            self.suppressed_error_proto,
            self.regexp_proto,
            self.promise_proto,
            self.map_proto,
            self.set_proto,
            self.weak_map_proto,
            self.weak_set_proto,
            self.weak_ref_proto,
            self.finalization_registry_proto,
            self.date_proto,
            self.array_buffer_proto,
            self.data_view_proto,
            self.typed_array_proto,
            self.iterator_proto,
            self.builtin_iterator_proto,
            self.string_iterator_proto,
            self.regexp_string_iterator_proto,
            self.iterator_helper_proto,
            self.wrap_for_valid_iter_proto,
            self.disposable_stack_proto,
            self.async_disposable_stack_proto,
            self.shared_array_buffer_proto,
            self.array_iterator_proto,
            self.map_iterator_proto,
            self.set_iterator_proto,
            self.array_iterator_next,
            self.typed_array_values,
            self.iterator_ctor,
            self.array_buffer_ctor,
            self.shared_array_buffer_ctor,
            self.regexp_ctor,
            self.array_ctor,
            self.promise_ctor,
            self.aggregate_error_ctor,
            self.array_values,
            self.throw_type_error,
            self.abstract_module_source,
            self.generator_proto,
            self.async_generator_proto,
            self.async_function_proto,
            self.generator_function_proto,
            self.async_generator_function_proto,
            self.eval_fn,
            self.math_obj,
        ];
        v.extend(self.math_fns);
        v.extend(self.typed_array_protos);
        v.extend(self.temporal_protos);
        v.extend(self.typed_array_ctors);
        v
    }

    fn shared(&self) -> RealmShared {
        RealmShared {
            iter_result_shape: self.iter_result_shape,
            match_array_shape: self.match_array_shape,
            regexp_shape: self.regexp_shape,
            closure_shape: self.closure_shape,
            sym_iterator: self.sym_iterator,
            sym_async_iterator: self.sym_async_iterator,
            sym_to_primitive: self.sym_to_primitive,
            sym_has_instance: self.sym_has_instance,
            sym_to_string_tag: self.sym_to_string_tag,
            sym_species: self.sym_species,
            sym_unscopables: self.sym_unscopables,
            sym_match: self.sym_match,
            sym_match_all: self.sym_match_all,
            sym_replace: self.sym_replace,
            sym_search: self.sym_search,
            sym_split: self.sym_split,
            sym_is_concat_spreadable: self.sym_is_concat_spreadable,
            sym_dispose: self.sym_dispose,
            sym_async_dispose: self.sym_async_dispose,
        }
    }
}

/// Allocates the intrinsic objects of a new realm (unpopulated: `builtins::install` fills
/// them in) and its global object.
fn alloc_realm(heap: &mut Heap, sh: RealmShared) -> (Realm, ObjRef) {
        let object_proto = heap.alloc(Object::new(None, ObjectKind::Ordinary));
        let mut proto = |kind| heap.alloc(Object::new(Some(object_proto), kind));
        let function_proto = proto(ObjectKind::Native { f: |_, _, _, _| Ok(Val::Undefined), ctor: false });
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
        let weak_ref_proto = proto(ObjectKind::Ordinary);
        let finalization_registry_proto = proto(ObjectKind::Ordinary);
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
            sub(typed_array_proto),
        ];
        let temporal_protos = std::array::from_fn(|_| sub(object_proto));
        let async_iterator_proto = sub(object_proto);
        let generator_proto = sub(iterator_proto);
        let builtin_iterator_proto = sub(iterator_proto);
        let string_iterator_proto = sub(iterator_proto);
        let regexp_string_iterator_proto = sub(iterator_proto);
        let iterator_helper_proto = sub(iterator_proto);
        let wrap_for_valid_iter_proto = sub(iterator_proto);
        let disposable_stack_proto = sub(object_proto);
        let async_disposable_stack_proto = sub(object_proto);
        let shared_array_buffer_proto = sub(object_proto);
        let shadow_realm_proto = sub(object_proto);
        let array_iterator_proto = sub(iterator_proto);
        let map_iterator_proto = sub(iterator_proto);
        let set_iterator_proto = sub(iterator_proto);
        let async_generator_proto = sub(async_iterator_proto);
        let async_function_proto = sub(function_proto);
        let generator_function_proto = sub(function_proto);
        let async_generator_function_proto = sub(function_proto);
        let eval_fn = sub(function_proto);
        let type_error_proto = sub(error_proto);
        let range_error_proto = sub(error_proto);
        let reference_error_proto = sub(error_proto);
        let syntax_error_proto = sub(error_proto);
        let uri_error_proto = sub(error_proto);
        let eval_error_proto = sub(error_proto);
        let aggregate_error_proto = sub(error_proto);
        let suppressed_error_proto = sub(error_proto);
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
            eval_error_proto,
            aggregate_error_proto,
            suppressed_error_proto,
            regexp_proto,
            promise_proto,
            map_proto,
            set_proto,
            weak_map_proto,
            weak_set_proto,
            weak_ref_proto,
            finalization_registry_proto,
            date_proto,
            array_buffer_proto,
            data_view_proto,
            typed_array_proto,
            typed_array_protos,
            temporal_protos,
            iterator_proto,
            builtin_iterator_proto,
            string_iterator_proto,
            regexp_string_iterator_proto,
            iterator_helper_proto,
            wrap_for_valid_iter_proto,
            disposable_stack_proto,
            async_disposable_stack_proto,
            shared_array_buffer_proto,
            shadow_realm_proto,
            array_iterator_proto,
            map_iterator_proto,
            set_iterator_proto,
            array_iterator_next: function_proto,
            typed_array_values: function_proto,
            math_obj: object_proto,
            math_fns: [function_proto; 12],
            typed_array_ctors: [function_proto; TypedArrayKind::COUNT],
            iterator_ctor: function_proto,
            array_buffer_ctor: function_proto,
            shared_array_buffer_ctor: function_proto,
            regexp_ctor: regexp_proto,
            array_values: array_proto,
            array_ctor: array_proto,
            promise_ctor: function_proto,
            aggregate_error_ctor: function_proto,
            throw_type_error: function_proto,
            abstract_module_source: function_proto,
            generator_proto,
            async_generator_proto,
            async_function_proto,
            generator_function_proto,
            async_generator_function_proto,
            eval_fn,
            iter_result_shape: sh.iter_result_shape,
            match_array_shape: sh.match_array_shape,
            regexp_shape: sh.regexp_shape,
            closure_shape: sh.closure_shape,
            sym_iterator: sh.sym_iterator,
            sym_async_iterator: sh.sym_async_iterator,
            sym_to_primitive: sh.sym_to_primitive,
            sym_has_instance: sh.sym_has_instance,
            sym_to_string_tag: sh.sym_to_string_tag,
            sym_species: sh.sym_species,
            sym_unscopables: sh.sym_unscopables,
            sym_match: sh.sym_match,
            sym_match_all: sh.sym_match_all,
            sym_replace: sh.sym_replace,
            sym_search: sh.sym_search,
            sym_split: sh.sym_split,
            sym_is_concat_spreadable: sh.sym_is_concat_spreadable,
            sym_dispose: sh.sym_dispose,
            sym_async_dispose: sh.sym_async_dispose,
        };
        (realm, global)
}

impl Default for Vm {
    fn default() -> Self {
        Self::new()
    }
}

impl Vm {
    pub fn new() -> Self {
        let mut heap = Heap::default();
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
        let sym_unscopables = wk("Symbol.unscopables");
        let sym_match = wk("Symbol.match");
        let sym_match_all = wk("Symbol.matchAll");
        let sym_replace = wk("Symbol.replace");
        let sym_search = wk("Symbol.search");
        let sym_split = wk("Symbol.split");
        let sym_is_concat_spreadable = wk("Symbol.isConcatSpreadable");
        let sym_dispose = wk("Symbol.dispose");
        let sym_async_dispose = wk("Symbol.asyncDispose");
        let iter_val_shape = heap.transition_shape(ROOT_SHAPE, Rc::from("value"), PropAttrs::data());
        let iter_result_shape = heap.transition_shape(iter_val_shape, Rc::from("done"), PropAttrs::data());
        let m_idx_shape = heap.transition_shape(ROOT_SHAPE, Rc::from("index"), PropAttrs::data());
        let m_inp_shape = heap.transition_shape(m_idx_shape, Rc::from("input"), PropAttrs::data());
        let match_array_shape = heap.transition_shape(m_inp_shape, Rc::from("groups"), PropAttrs::data());
        let regexp_shape = heap.transition_shape(
            ROOT_SHAPE,
            Rc::from("lastIndex"),
            PropAttrs { enumerable: false, writable: true, configurable: false, is_accessor: false },
        );
        let closure_len_shape = heap.transition_shape(
            ROOT_SHAPE,
            Rc::from("length"),
            PropAttrs { enumerable: false, writable: false, configurable: true, is_accessor: false },
        );
        let closure_shape = heap.transition_shape(
            closure_len_shape,
            Rc::from("name"),
            PropAttrs { enumerable: false, writable: false, configurable: true, is_accessor: false },
        );
        let sh = RealmShared {
            iter_result_shape,
            match_array_shape,
            regexp_shape,
            closure_shape,
            sym_iterator,
            sym_async_iterator,
            sym_to_primitive,
            sym_has_instance,
            sym_to_string_tag,
            sym_species,
            sym_unscopables,
            sym_match,
            sym_match_all,
            sym_replace,
            sym_search,
            sym_split,
            sym_is_concat_spreadable,
            sym_dispose,
            sym_async_dispose,
        };
        let (realm, global) = alloc_realm(&mut heap, sh);
        let mut vm = Vm {
            heap,
            gc: crate::gc::IncrementalGc::new(),
            stack: Vec::with_capacity(1024),
            frames: Vec::new(),
            args_pool: Vec::with_capacity(32),
            args_shapes: [[0; ARGS_SHAPE_MAX]; 3],
            host_shapes: Vec::new(),
            builtin_fn_shape: 0,
            inherited_lookup: [(0, 0, 0, 0); 2],
            empty_str: Rc::from(""),
            ascii_chars: std::array::from_fn(|i| Rc::from(std::str::from_utf8(&[i as u8]).expect("ascii"))),
            global,
            global_lex: Vec::new(),
            global_lex_index: HashMap::new(),
            lex_epoch: 0,
            realm,
            realms: vec![None],
            console: Vec::new(),
            console_counts: std::collections::HashMap::new(),
            console_timers: std::collections::HashMap::new(),
            budget: u64::MAX,
            native_ticks: 0,
            date_tz: None,
            max_live_objects: 2_000_000,
            regex_input: None,
            legacy_regexp: Default::default(),
            jobs_gc_safe: false,
            regexp_cache: HashMap::new(),
            utf16_units: None,
            str_info: Default::default(),
            deadline: None,
            terminating: false,
            ticks: 0,
            next_brand: 1,
            jobs: VecDeque::new(),
            kept_objects: Vec::new(),
            pending_rejections: Vec::new(),
            can_block: false,
            jobs_slice_end: None,
            interrupt: None,
            async_waiters: Vec::new(),
            template_cache: HashMap::new(),
            unhandled_rejections: Vec::new(),
            symbols,
            sym_registry: HashMap::new(),
            host_roots: Vec::new(),
            native_depth: 0,
            native_stack_base: 0,
            outer_stack_base: 0,
            native_stack_limit: DEFAULT_NATIVE_STACK_LIMIT,
            gen_return_pending: false,
            yield_raw: false,
            yield_star_kind: 0,
            module_sources: HashMap::new(),
            modules: crate::module_graph::ModuleGraph::default(),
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
                .and_then(|p| crate::compiler::compile_script(&p).map_err(|e| e.to_string()))
                .map(|mut c| {
                    mark_prelude_methods(&mut c);
                    c
                });
        }
        let code = COMPILED.with(|c| c.as_ref().map(|c| c.fresh_copy()).map_err(Clone::clone))?;
        let global = Val::Object(self.global);
        self.push_frame(code, None, global, Vec::new(), None, None, None, None, None, true).map_err(|e| self.describe_error_v(&e))?;
        let r = self.run().map(|_| ()).map_err(|e| self.describe_error_v(&e));
        self.terminating = false;
        r
    }

    /// Runs the lazily compiled part of `Intl` in the current realm and returns its completion
    /// value (the function that `intl_boot.js` calls with the captured intrinsics). Like the
    /// prelude, it is parsed and compiled once per thread and marked as built-in code.
    pub(crate) fn load_intl_body_v(&mut self) -> Result<Val, Val> {
        thread_local! {
            static COMPILED: Result<Rc<FunctionCode>, String> = crate::parser::parse_script(INTL_BODY)
                .map_err(|e| e.to_string())
                .and_then(|p| crate::compiler::compile_script(&p).map_err(|e| e.to_string()))
                .map(|mut c| {
                    mark_prelude_methods(&mut c);
                    c
                });
        }
        let code = match COMPILED.with(|c| c.as_ref().map(|c| c.fresh_copy()).map_err(Clone::clone)) {
            Ok(c) => c,
            Err(e) => return Err(self.syntax_error_v(&format!("Intl failed to compile: {e}"))),
        };
        self.run_global_code_v(code)
    }

    /// Parses and compiles `src` into cacheable bytecode (use `.fresh_copy()` per realm).
    pub fn precompile_script(src: &str, name: Option<&str>) -> Result<Rc<FunctionCode>, String> {
        let program = crate::parser::parse_script(src).map_err(|e| e.to_string())?;
        crate::compiler::compile_script_with_source(&program, name, Rc::from(src)).map_err(|e| format!("SyntaxError: {e}"))
    }

    /// [`Self::precompile_script`] for the embedder's own built-in scripts, which are known to
    /// be valid: the bodies of functions that are not called at once are not parsed until
    /// they are first called (`parser::parse_script_skipping`), which is most of the
    /// parsing work of a large prelude. Falls back to a full parse if the fast one fails.
    pub fn precompile_builtin_script(src: &str, name: Option<&str>) -> Result<Rc<FunctionCode>, String> {
        let source: Rc<str> = Rc::from(src);
        let fast = crate::parser::parse_script_skipping(src)
            .map_err(|e| e.to_string())
            .and_then(|p| crate::compiler::compile_script_with_source(&p, name, Rc::clone(&source)).map_err(|e| format!("SyntaxError: {e}")));
        fast.or_else(|e| {
            if std::env::var_os("PRITI12_DEBUG_BUILTIN").is_some() {
                eprintln!("builtin fast parse failed for {name:?}: {e}");
            }
            Self::precompile_script(src, name)
        })
    }

    pub(crate) fn eval_v(&mut self, src: &str) -> Result<Val, String> {
        let code = compile_script_cached(src, self.script_name.as_deref())?;
        self.eval_code_v(code)
    }

    /// Runs pre-compiled top-level bytecode (typically a `fresh_copy()` from a cached prelude)
    /// and drains microtasks.
    pub(crate) fn eval_code_v(&mut self, code: Rc<FunctionCode>) -> Result<Val, String> {
        self.terminating = false;
        let global = Val::Object(self.global);
        self.push_frame(code, None, global, Vec::new(), None, None, None, None, None, true).map_err(|e| self.describe_error_v(&e))?;
        match self.run() {
            Ok(v) => {
                // The completion value lives only in this Rust local: root it while the jobs
                // run, as they may collect.
                let rooted = if let Val::Object(o) = v { self.host_roots.push(o); true } else { false };
                let r = self.run_jobs_gc_safe();
                if rooted {
                    self.host_roots.pop();
                }
                if let Err(e) = r {
                    self.terminating = false;
                    self.last_error_stack = self.error_stack_v(&e);
                    return Err(self.describe_error_v(&e));
                }
                if self.native_depth == 0 && self.heap.should_gc() {
                    // The result is only on the Rust stack here; keep it alive.
                    if let Val::Object(o) = v {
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
                self.last_error_stack = self.error_stack_v(&e);
                Err(self.describe_error_v(&e))
            }
        }
    }

    /// Parses, compiles and runs a classic script, returning a JS exception value on error.
    /// Used by JS `eval()` and `new Function(...)`.
    pub(crate) fn eval_script_v(&mut self, src: &str) -> Result<Val, Val> {
        let program = match crate::parser::parse_script(src) {
            Ok(p) => p,
            Err(e) => return Err(self.syntax_error_v(&e.to_string())),
        };
        let code = match crate::compiler::compile_script_with_source(&program, None, Rc::from(src)) {
            Ok(c) => c,
            Err(e) => return Err(self.syntax_error_v(&e.to_string())),
        };
        let global = Val::Object(self.global);
        self.push_frame(code, None, global, Vec::new(), None, None, None, None, None, true)?;
        self.run()
    }

    /// Indirect `eval(src)` (PerformEval with direct = false): global eval code, whose
    /// `var`s and functions are configurable globals and whose `let`/`const` stay local.
    pub(crate) fn indirect_eval_v(&mut self, src: &str) -> Result<Val, Val> {
        let program = match crate::parser::parse_eval(src, false, false, false, false) {
            Ok(p) => p,
            Err(e) => return Err(self.syntax_error_v(&e.to_string())),
        };
        let code = match crate::compiler::compile_eval_with_source(&program, &[], false, Rc::from(src)) {
            Ok(c) => c,
            Err(e) => return Err(self.syntax_error_v(&e.message)),
        };
        let global = Val::Object(self.global);
        self.push_frame(code, None, global, Vec::new(), None, None, None, None, None, true)?;
        self.run()
    }

    /// Runs compiled script code as global code of the current realm.
    pub(crate) fn run_global_code_v(&mut self, code: Rc<FunctionCode>) -> Result<Val, Val> {
        let global = Val::Object(self.global);
        self.push_frame(code, None, global, Vec::new(), None, None, None, None, None, true)?;
        self.run()
    }

    /// Keeps `o` alive across a GC until [`Vm::host_roots_pop`].
    pub(crate) fn host_roots_push(&mut self, o: ObjRef) {
        self.host_roots.push(o);
    }

    pub(crate) fn host_roots_pop(&mut self, o: ObjRef) {
        if let Some(i) = self.host_roots.iter().rposition(|&r| r == o) {
            self.host_roots.remove(i);
        }
    }

    /// Registers an ES module's source code under `specifier` (e.g. `"./math.js"` or `"https://..."`).
    pub fn register_module(&mut self, specifier: &str, src: &str) {
        let key = resolve_module_specifier(None, specifier);
        self.module_sources.insert(key, Rc::from(src));
    }

    /// Parses, compiles, links and evaluates an ES module, returning its namespace object.
    ///
    /// Static imports are loaded, linked and evaluated first (ECMA-262 §16.2.1.5). A
    /// module graph that uses top-level `await` is driven to completion by running the
    /// job queue; an evaluation error (also an async one) is returned as the error.
    pub fn eval_module(&mut self, specifier: &str, src: &str) -> Result<ObjRef, String> {
        let key = resolve_module_specifier(None, specifier);
        self.module_sources.insert(Rc::clone(&key), Rc::from(src));
        self.terminating = false;
        let res = self.import_resolved_module(Rc::clone(&key), &key, crate::module_graph::ModuleType::JavaScript).and_then(|(m, ev)| {
            self.host_roots.push(ev);
            let r = self.run_jobs_gc_safe();
            self.host_roots.pop();
            r?;
            match self.promise_settlement(ev) {
                Some((false, e)) => Err(e),
                _ => self.module_namespace(m),
            }
        });
        match res {
            Ok(ns) => {
                if self.native_depth == 0 && self.heap.should_gc() {
                    self.host_roots.push(ns);
                    self.collect_garbage();
                    self.host_roots.pop();
                }
                Ok(ns)
            }
            Err(e) => {
                self.terminating = false;
                self.last_error_stack = self.error_stack_v(&e);
                Err(self.describe_error_v(&e))
            }
        }
    }

    fn module_meta_object(&mut self, url: &str) -> ObjRef {
        let key: Rc<str> = Rc::from(url);
        if let Some(&o) = self.module_meta_cache.get(&key) {
            return o;
        }
        let o = self.heap.alloc(Object::new(None, ObjectKind::Ordinary));
        self.define_v(o, Rc::from("url"), Val::String(Rc::clone(&key)));
        self.module_meta_cache.insert(key, o);
        o
    }

    /// `Name: message` for an exception value.
    pub(crate) fn describe_error_v(&mut self, e: &Val) -> String {
        if let Val::Object(o) = e
            && matches!(self.heap.get(*o).kind, ObjectKind::Error)
        {
            let name = self.get_v(e, "name").ok().map(|v| self.display_v(&v)).unwrap_or_default();
            let msg = self.get_v(e, "message").ok().map(|v| self.display_v(&v)).unwrap_or_default();
            return if msg.is_empty() { name } else { format!("{name}: {msg}") };
        }
        format!("Uncaught {}", self.display_v(e))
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
        self.error_traces.insert(o, ErrorTrace::Frames(frames));
    }

    /// The stack string of an Error object (what `Error.prototype.stack` returns):
    /// `Name: message` plus the frames captured at creation or throw. It is formatted
    /// once, on first read, and kept; it is never an own property of the error.
    pub(crate) fn materialize_stack(&mut self, o: ObjRef) -> Option<Val> {
        if !matches!(self.heap.get(o).kind, ObjectKind::Error) {
            return None;
        }
        if let Some(ErrorTrace::Text(t)) = self.error_traces.get(&o) {
            return Some(Val::String(Rc::clone(t)));
        }
        let frames = match self.error_traces.remove(&o) {
            Some(ErrorTrace::Frames(f)) => f,
            _ => Box::default(),
        };
        let header = self.describe_error_v(&Val::Object(o));
        let text: Rc<str> = Rc::from(header + &format_frames(&frames));
        self.error_traces.insert(o, ErrorTrace::Text(Rc::clone(&text)));
        Some(Val::String(text))
    }

    /// The `stack` string of an error value, if it is an object that has one: an own
    /// `stack` data property a script set, else the captured trace.
    pub(crate) fn error_stack_v(&mut self, e: &Val) -> Option<String> {
        let Val::Object(o) = e else { return None };
        if let Some(p) = self.heap.get_prop(*o, "stack") {
            return match &p.slot {
                Slot::Data(v) => v.flatten_str().map(|s| s.to_string()),
                _ => None,
            };
        }
        self.materialize_stack(*o).and_then(|v| v.flatten_str().map(|s| s.to_string()))
    }

    pub(crate) fn make_error_v(&mut self, proto: ObjRef, msg: &str) -> Val {
        let o = self.heap.alloc(Object::new(Some(proto), ObjectKind::Error));
        self.heap.insert_prop(o, Rc::from("message"), Property::hidden(Val::str(msg)));
        Val::Object(o)
    }

    #[inline(never)]
    pub(crate) fn type_error_v(&mut self, msg: &str) -> Val {
        let p = self.realm.type_error_proto;
        self.make_error_v(p, msg)
    }

    pub(crate) fn range_error_v(&mut self, msg: &str) -> Val {
        let p = self.realm.range_error_proto;
        self.make_error_v(p, msg)
    }

    pub(crate) fn reference_error_v(&mut self, msg: &str) -> Val {
        let p = self.realm.reference_error_proto;
        self.make_error_v(p, msg)
    }

    pub(crate) fn syntax_error_v(&mut self, msg: &str) -> Val {
        let p = self.realm.syntax_error_proto;
        self.make_error_v(p, msg)
    }

    pub(crate) fn uri_error_v(&mut self, msg: &str) -> Val {
        let p = self.realm.uri_error_proto;
        self.make_error_v(p, msg)
    }

    /// Charges one step of a native loop (built-ins walking an array-like `length`).
    /// Every 1024 steps it checks the budget and deadline like the interpreter does, so
    /// `Array.prototype.indexOf.call({length: 2**53}, x)` can still be stopped.
    #[inline]
    pub(crate) fn native_tick(&mut self) -> Result<(), Val> {
        self.native_ticks = self.native_ticks.wrapping_add(1);
        if self.native_ticks & 1023 == 0 {
            return self.check_budget_v();
        }
        Ok(())
    }

    fn check_budget_v(&mut self) -> Result<(), Val> {
        self.check_budget_at(false)
    }

    /// Budget/deadline/memory check. Only an interpreter safe point (`gc_safe`, a loop
    /// backedge with the frame's ip saved) may run the emergency collection: elsewhere —
    /// a native loop, or `push_frame` before the new frame exists — live values sit in
    /// Rust locals the collector cannot see, so the check only fails once the heap is far
    /// past the limit and leaves the collection to the next safe point.
    #[inline(never)]
    fn check_budget_at(&mut self, gc_safe: bool) -> Result<(), Val> {
        self.budget = self.budget.saturating_sub(256);
        let out_of_time = self.deadline.is_some_and(|d| Instant::now() >= d);
        if self.budget == 0 || out_of_time {
            self.terminating = true;
            if std::env::var_os("NIRVANA_DEBUG_JS").is_some() {
                eprintln!("priti12: script terminated (budget={}, out_of_time={out_of_time}) at:
{}", self.budget, self.stack_trace());
            }
            return Err(self.range_error_v("script terminated: it ran too long"));
        }
        if self.heap.live_objects > self.max_live_objects {
            if gc_safe && self.native_depth == 0 {
                self.collect_garbage();
            }
            let hard_cap = if gc_safe && self.native_depth == 0 { self.max_live_objects } else { self.max_live_objects.saturating_mul(2) };
            if self.heap.live_objects > hard_cap {
                self.terminating = true;
                return Err(self.range_error_v("Memory limit exceeded"));
            }
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Frames and calls

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn push_frame(
        &mut self,
        code: Rc<FunctionCode>,
        ctx: Option<CtxRef>,
        this: Val,
        args: Vec<Val>,
        callee: Option<ObjRef>,
        home: Option<ObjRef>,
        new_target: Option<ObjRef>,
        construct: Option<ObjRef>,
        generator: Option<ObjRef>,
        stop: bool,
    ) -> Result<(), Val> {
        if self.frames.len() >= MAX_FRAMES {
            return Err(self.range_error_v("Maximum call stack size exceeded"));
        }
        self.ticks += 1;
        if self.ticks & 255 == 0 {
            self.check_budget_v()?;
        }
        // Every call path compiles a lazy body before it gets here; this is the backstop.
        let code = if code.lazy.is_some() { self.compiled_code(code)? } else { code };
        let base = self.stack.len();
        self.stack.resize(base + code.nlocals as usize, Val::Undefined);
        let saved_realm = self.heap.cur_realm;
        if let Some(f) = callee {
            let r = self.heap.get(f).realm;
            if r != saved_realm {
                self.enter_realm(r);
            }
        }
        self.frames.push(Frame {
            code,
            ip: 0,
            base,
            this,
            ctx,
            args,
            stack_argc: None,
            callee,
            home,
            new_target,
            this_cell: None,
            handlers: Vec::new(),
            construct,
            generator,
            stop,
            saved_realm,
        });
        Ok(())
    }

    /// Compiles the body of closure `f` if it was left for its first call
    /// (`compiler::LazyFn`), and stores the compiled code in the closure.
    #[cold]
    fn ensure_compiled(&mut self, f: ObjRef) -> Result<(), Val> {
        let code = match &self.heap.get(f).kind {
            ObjectKind::Closure { code, .. } if code.lazy.is_some() => Rc::clone(code),
            _ => return Ok(()),
        };
        match crate::compiler::materialize(&code) {
            Ok(c) => {
                if let ObjectKind::Closure { code, .. } = &mut self.heap.get_mut(f).kind {
                    *code = c;
                }
                Ok(())
            }
            Err(msg) => {
                let msg = msg.strip_prefix("SyntaxError: ").unwrap_or(&msg).to_string();
                Err(self.syntax_error_v(&msg))
            }
        }
    }

    /// `code` itself, or its compiled form when its body was left for the first call.
    #[cold]
    fn compiled_code(&mut self, code: Rc<FunctionCode>) -> Result<Rc<FunctionCode>, Val> {
        match crate::compiler::materialize(&code) {
            Ok(c) => Ok(c),
            Err(msg) => {
                let msg = msg.strip_prefix("SyntaxError: ").unwrap_or(&msg).to_string();
                Err(self.syntax_error_v(&msg))
            }
        }
    }

    /// A frame for a plain script function called by `Op::Call`, whose `argc` arguments
    /// stay on the operand stack where the caller pushed them (above the callee and
    /// `this`), so the call moves no values.
    #[allow(clippy::too_many_arguments)]
    fn push_frame_stack_args(
        &mut self,
        code: Rc<FunctionCode>,
        ctx: Option<CtxRef>,
        this: Val,
        argc: u32,
        callee: ObjRef,
        home: Option<ObjRef>,
        new_target: Option<ObjRef>,
    ) -> Result<(), Val> {
        if self.frames.len() >= MAX_FRAMES {
            return Err(self.range_error_v("Maximum call stack size exceeded"));
        }
        self.ticks += 1;
        if self.ticks & 255 == 0 {
            self.check_budget_v()?;
        }
        let code = if code.lazy.is_some() { self.compiled_code(code)? } else { code };
        let base = self.stack.len();
        self.stack.resize(base + code.nlocals as usize, Val::Undefined);
        let saved_realm = self.heap.cur_realm;
        let r = self.heap.get(callee).realm;
        if r != saved_realm {
            self.enter_realm(r);
        }
        self.frames.push(Frame {
            code,
            ip: 0,
            base,
            this,
            ctx,
            args: Vec::new(),
            stack_argc: Some(argc),
            callee: Some(callee),
            home,
            new_target,
            this_cell: None,
            handlers: Vec::new(),
            construct: None,
            generator: None,
            stop: false,
            saved_realm,
        });
        Ok(())
    }

    /// The arguments frame `fi` was called with.
    #[inline]
    fn frame_args(&self, fi: usize) -> &[Val] {
        let f = &self.frames[fi];
        match f.stack_argc {
            None => &f.args,
            Some(n) => &self.stack[f.base - n as usize..f.base],
        }
    }

    /// Whether the op at `ip` returns the value on top of the stack unchanged: a `Return`,
    /// or a `Jump` to one (the branches of `return c ? f() : g()` and `a && f()`).
    #[inline]
    fn returns_next(ops: &[Op], ip: usize) -> bool {
        match ops.get(ip) {
            Some(Op::Return) => true,
            Some(Op::Jump(t)) => matches!(ops.get(*t as usize), Some(Op::Return)),
            _ => false,
        }
    }

    /// Whether frame `fi` (the top one) can be dropped before a call in tail position: a
    /// function's frame (not script, eval or module code) called from bytecode, not a
    /// constructor, generator or async body, with no `try` handler active and no `this`
    /// shared with arrows. Returning from it would do nothing but hand on the value.
    #[inline]
    fn tail_call_ok(&self, fi: usize) -> bool {
        let f = &self.frames[fi];
        f.callee.is_some()
            && !f.stop
            && f.construct.is_none()
            && f.generator.is_none()
            && f.handlers.is_empty()
            && f.this_cell.is_none()
            && !f.code.is_derived_constructor
            && !f.code.is_class_constructor
    }

    /// Drops frame `fi` for a tail call whose callee, `this` and arguments start at stack
    /// index `call_at`: the frame's own values below them go, the call's values move down
    /// to where the frame's caller left them, and the frame's realm is restored.
    #[cold]
    fn drop_frame_for_tail_call(&mut self, fi: usize, call_at: usize) {
        let frame = &mut self.frames[fi];
        let saved_realm = frame.saved_realm;
        let pop_to = Self::frame_pop_to(frame);
        let args = std::mem::take(&mut frame.args);
        self.frames.truncate(fi);
        self.restore_realm(saved_realm);
        self.stack.drain(pop_to..call_at);
        if args.capacity() > 0 {
            self.recycle_args(args);
        }
    }

    /// Where the operand stack goes back to when frame `f` leaves.
    #[inline]
    fn frame_pop_to(f: &Frame) -> usize {
        match f.stack_argc {
            None => f.base,
            Some(n) => f.base - n as usize - 2,
        }
    }

    /// Makes realm `id` the current realm: its intrinsics, global object and global
    /// lexical bindings become the ones `self` uses.
    pub(crate) fn enter_realm(&mut self, id: u16) {
        let cur = self.heap.cur_realm;
        if id == cur {
            return;
        }
        let Some(mut st) = self.realms.get_mut(id as usize).and_then(Option::take) else {
            debug_assert!(false, "enter_realm: unknown realm {id}");
            return;
        };
        std::mem::swap(&mut self.realm, &mut st.realm);
        std::mem::swap(&mut self.global, &mut st.global);
        std::mem::swap(&mut self.global_lex, &mut st.global_lex);
        std::mem::swap(&mut self.global_lex_index, &mut st.global_lex_index);
        std::mem::swap(&mut self.template_cache, &mut st.template_cache);
        std::mem::swap(&mut self.module_meta_cache, &mut st.module_meta_cache);
        self.realms[cur as usize] = Some(st);
        self.heap.cur_realm = id;
        // Cached global property positions belong to the other realm's global object.
        self.lex_epoch += 1;
    }

    #[inline]
    fn restore_realm(&mut self, id: u16) {
        if id != self.heap.cur_realm {
            self.enter_realm(id);
        }
    }

    /// The id of the current realm.
    pub fn current_realm(&self) -> u16 {
        self.heap.cur_realm
    }

    /// The number of realms created so far (realm ids are `0..realm_count()`).
    pub fn realm_count(&self) -> usize {
        self.realms.len()
    }

    /// CreateRealm + SetDefaultGlobalBindings (§9.3): a new realm with its own intrinsics
    /// and global object, fully populated. The current realm stays current.
    /// The current realm's %AbstractModuleSource% intrinsic, for hosts that expose it
    /// (test262's `$262.AbstractModuleSource`).
    pub fn abstract_module_source(&self) -> Value {
        Value::Object(self.realm.abstract_module_source)
    }

    pub fn create_realm(&mut self) -> Result<u16, String> {
        if self.realms.len() >= u16::MAX as usize {
            return Err("RangeError: too many realms".into());
        }
        let id = self.realms.len() as u16;
        let sh = self.realm.shared();
        let (realm, global) = alloc_realm(&mut self.heap, sh);
        // Fix the new objects' realm stamps: `alloc_realm` ran in the current realm.
        for o in realm.objects().into_iter().chain([global]) {
            self.heap.get_mut(o).realm = id;
        }
        self.realms.push(Some(RealmStash {
            realm,
            global,
            global_lex: Vec::new(),
            global_lex_index: HashMap::new(),
            template_cache: HashMap::new(),
            module_meta_cache: HashMap::new(),
        }));
        let prev = self.heap.cur_realm;
        self.enter_realm(id);
        crate::builtins::install(self);
        let r = self.run_prelude();
        self.enter_realm(prev);
        r.map(|_| id)
    }

    /// Runs `f` with realm `id` current, then switches back.
    pub fn with_realm<T>(&mut self, id: u16, f: impl FnOnce(&mut Self) -> T) -> T {
        let prev = self.heap.cur_realm;
        self.enter_realm(id);
        let r = f(self);
        self.enter_realm(prev);
        r
    }

    /// The global object of realm `id`.
    pub fn realm_global(&self, id: u16) -> Option<ObjRef> {
        if id == self.heap.cur_realm {
            return Some(self.global);
        }
        self.realms.get(id as usize)?.as_ref().map(|st| st.global)
    }

    /// The intrinsics of realm `id`.
    pub(crate) fn realm_record(&self, id: u16) -> Option<&Realm> {
        if id == self.heap.cur_realm {
            return Some(&self.realm);
        }
        self.realms.get(id as usize)?.as_ref().map(|st| &st.realm)
    }

    /// The intrinsic in the realm of `f` that corresponds to `intrinsic` of the current
    /// realm (GetPrototypeFromConstructor's fallback, §10.1.14 step 4).
    pub(crate) fn intrinsic_in_realm_of(&mut self, f: ObjRef, intrinsic: ObjRef) -> Result<ObjRef, Val> {
        if let ObjectKind::Proxy(pd) = &self.heap.get(f).kind
            && pd.revoked.get()
        {
            return Err(self.type_error_v("Cannot perform operation on a revoked proxy"));
        }
        let r = self.heap.function_realm(f);
        if r == self.heap.cur_realm {
            return Ok(intrinsic);
        }
        let Some(other) = self.realm_record(r) else { return Ok(intrinsic) };
        let Some(i) = self.realm.objects().iter().position(|&o| o == intrinsic) else { return Ok(intrinsic) };
        Ok(other.objects()[i])
    }

    /// Calls a host embedder closure using a fixed stack buffer for up to 8 arguments.
    fn invoke_host_fn(
        &mut self,
        host_fn: Rc<HostClosureFn>,
        this: Val,
        mut args: Vec<Val>,
        new_target: Option<ObjRef>,
    ) -> Result<Val, Val> {
        const UNDEF_VAL: Value = Value::Undefined;
        let ext_this = this.into_value();
        let res = if args.len() <= 8 {
            let mut buf: [Value; 8] = [UNDEF_VAL; 8];
            let n = args.len();
            for (slot, v) in buf.iter_mut().zip(args.drain(..)) {
                *slot = v.into_value();
            }
            self.recycle_args(args);
            host_fn(self, ext_this, &buf[..n], new_target)
        } else {
            let ext_args: Vec<Value> = args.drain(..).map(Val::into_value).collect();
            self.recycle_args(args);
            host_fn(self, ext_this, &ext_args, new_target)
        };
        match res {
            Ok(_) if self.terminating => Err(self.range_error_v("script terminated: it ran too long")),
            Ok(v) => Ok(Val::from_value(v)),
            Err(e) => Err(Val::from_value(e)),
        }
    }

    /// Sets up a call. Script functions get a frame (returns None); natives run now.
    /// Follows a chain of bound functions to its final target: returns that target,
    /// the innermost bound `this`, and the bound arguments of every layer (innermost
    /// first) followed by `args`.
    fn unwrap_bound_chain(&mut self, f: ObjRef, args: Vec<Val>) -> (ObjRef, Val, Vec<Val>) {
        let mut this = Val::Undefined;
        let mut cur = f;
        let mut depth = 0usize;
        let mut extra = 0usize;
        while let ObjectKind::Bound { target, this: t, args: a } = &self.heap.get(cur).kind {
            extra += a.len();
            this = t.clone();
            cur = *target;
            depth += 1;
        }
        // `fn.bind(obj)` with no bound arguments: the call's own argument list stands.
        if extra == 0 {
            return (cur, this, args);
        }
        let mut all = self.take_args_buf(extra + args.len());
        if depth > 4 {
            // A long chain: gather the layers once (a walk per layer would be quadratic).
            let mut layers: Vec<ObjRef> = Vec::with_capacity(depth);
            let mut layer = f;
            while let ObjectKind::Bound { target, .. } = &self.heap.get(layer).kind {
                layers.push(layer);
                layer = *target;
            }
            for &l in layers.iter().rev() {
                if let ObjectKind::Bound { args: a, .. } = &self.heap.get(l).kind {
                    all.extend_from_slice(a);
                }
            }
            let mut args = args;
            all.append(&mut args);
            self.recycle_args(args);
            return (cur, this, all);
        }
        // The innermost layer's arguments come first: walk from the outside `d` steps in.
        for d in (0..depth).rev() {
            let mut layer = f;
            for _ in 0..d {
                if let ObjectKind::Bound { target, .. } = &self.heap.get(layer).kind {
                    layer = *target;
                }
            }
            if let ObjectKind::Bound { args: a, .. } = &self.heap.get(layer).kind {
                all.extend_from_slice(a);
            }
        }
        let mut args = args;
        all.append(&mut args);
        self.recycle_args(args);
        (cur, this, all)
    }

    /// `true` if `x` is `f` or any bound function `f` (transitively) wraps.
    fn bound_chain_contains(&self, f: ObjRef, x: ObjRef) -> bool {
        let mut cur = f;
        loop {
            if cur == x {
                return true;
            }
            match &self.heap.get(cur).kind {
                ObjectKind::Bound { target, .. } => cur = *target,
                _ => return false,
            }
        }
    }

    fn prepare_call(&mut self, callee: Val, this: Val, args: Vec<Val>, stop: bool) -> Result<Option<Val>, Val> {
        let Val::Object(f) = callee else {
            let s = self.display_v(&callee);
            return Err(self.type_error_v(&format!("{s} is not a function")));
        };
        if let ObjectKind::Closure { code, .. } = &self.heap.get(f).kind
            && code.lazy.is_some()
        {
            self.ensure_compiled(f)?;
        }
        match &self.heap.get(f).kind {
            ObjectKind::Closure { code, ctx, this: lexical_this, home, arrow_env, .. } => {
                let (arrow_nt, arrow_cell) = self.split_arrow_env(*arrow_env);
                if code.is_class_constructor {
                    let name = code.name.clone();
                    let msg = format!("Class constructor {name} cannot be invoked without 'new'");
                    let realm = self.heap.get(f).realm;
                    return Err(self.with_realm(realm, |vm| vm.type_error_v(&msg)));
                }
                let code = code.clone();
                let ctx = *ctx;
                let home = *home;
                let this = match lexical_this {
                    Some(t) => t.clone(),
                    None if !code.strict && !matches!(this, Val::Object(_)) && code.reads_this() => self.sloppy_this(f, this)?,
                    None => this,
                };
                if !code.jit.rejected()
                    && !code.is_async
                    && !code.is_generator
                    && crate::jit::enabled()
                    && let Some(v) = self.try_jit(&code, f, &args)?
                {
                    self.recycle_args(args);
                    return Ok(Some(v));
                }
                if code.elem_leaf
                    && let Some(v) = self.try_elem_leaf(&code, &this, &args)
                {
                    self.recycle_args(args);
                    return Ok(Some(v));
                }
                if code.is_async && !code.is_generator {
                    let p = self.new_promise(None);
                    let g = self.heap.alloc(Object::new(
                        Some(self.realm.generator_proto),
                        ObjectKind::Generator(Box::new(GeneratorData {
                            state: GenState::Executing,
                            frame: None,
                            stack_buf: Vec::new(),
                            async_promise: Some(p),
                            is_async_gen: false,
                            active_promise: None,
                            async_queue: VecDeque::new(),
                        })),
                    ));
                    self.push_frame(code, ctx, this, args, Some(f), home, arrow_nt, None, Some(g), true)?;
                    if let Some(fr) = self.frames.last_mut() {
                        fr.this_cell = arrow_cell;
                    }
                    let res = self.run()?;
                    return Ok(Some(res));
                }
                self.push_frame(code, ctx, this, args, Some(f), home, arrow_nt, None, None, stop)?;
                if arrow_cell.is_some()
                    && let Some(fr) = self.frames.last_mut()
                {
                    fr.this_cell = arrow_cell;
                }
                Ok(None)
            }
            ObjectKind::Native { f: native, .. } => {
                let native = *native;
                // `f.call(...)`, `f.apply(...)` and `Reflect.apply(f, ...)` call `f` from this
                // same interpreter loop instead of re-entering it from a native frame, so
                // recursion through them goes as deep as plain recursion.
                let addr = native as usize;
                if addr == crate::builtins::function_call as NativeFn as usize
                    || addr == crate::builtins::function_apply as NativeFn as usize
                    || addr == crate::proxy::reflect_apply as NativeFn as usize
                {
                    return self.redirect_call(f, addr, this, args, stop);
                }
                let realm = self.heap.get(f).realm;
                let prev = self.heap.cur_realm;
                if realm != prev {
                    self.enter_realm(realm);
                }
                let res = native(self, this, &args, None);
                if realm != prev {
                    self.enter_realm(prev);
                }
                self.recycle_args(args);
                if self.terminating {
                    return Err(self.range_error_v("script terminated: it ran too long"));
                }
                Ok(Some(res?))
            }
            ObjectKind::HostFn { f: host_fn, .. } => {
                let host_fn = host_fn.0.clone();
                let realm = self.heap.get(f).realm;
                let prev = self.heap.cur_realm;
                self.restore_realm(realm);
                let res = self.invoke_host_fn(host_fn, this, args, None);
                self.restore_realm(prev);
                Ok(Some(res?))
            }
            ObjectKind::WrappedFunction(_) => {
                let r = crate::shadow_realm::call_wrapped(self, f, this, &args);
                self.recycle_args(args);
                Ok(Some(r?))
            }
            ObjectKind::Bound { .. } => {
                // Unwrap the whole bound chain in a loop: `f.bind().bind()...` nested
                // 10^5 deep must not recurse natively.
                let (target, this, all) = self.unwrap_bound_chain(f, args);
                self.prepare_call(Val::Object(target), this, all, stop)
            }
            ObjectKind::PromiseResolver { promise, reject, settled } => {
                let promise = *promise;
                let reject = *reject;
                let settled = Rc::clone(settled);
                if !settled.get() {
                    settled.set(true);
                    let val = args.into_iter().next().unwrap_or(Val::Undefined);
                    if reject {
                        self.reject_promise_v(promise, val);
                    } else {
                        self.resolve_promise_v(promise, val)?;
                    }
                }
                Ok(Some(Val::Undefined))
            }
            ObjectKind::PromiseHelper(kind) => {
                let kind = kind.clone();
                Ok(Some(self.run_promise_helper(kind, &args)?))
            }
            ObjectKind::ProxyRevoker(flag) => {
                flag.set(true);
                Ok(Some(Val::Undefined))
            }
            ObjectKind::Proxy(_) => {
                let (target, handler, trap) = self.proxy_trap_v(f, "apply")?;
                if let Some(trap_fn) = trap {
                    let args_arr = self.new_array_v(args);
                    let res = self.call_v(&trap_fn, Val::Object(handler), &[Val::Object(target), this, args_arr])?;
                    Ok(Some(res))
                } else {
                    self.prepare_call(Val::Object(target), this, args, stop)
                }
            }
            _ => {
                let s = self.display_v(&callee);
                Err(self.type_error_v(&format!("{s} is not a function")))
            }
        }
    }

    /// The calling half of `Function.prototype.call` / `apply` and `Reflect.apply`, run by
    /// `prepare_call` so that the target gets a frame in the caller's interpreter loop.
    #[inline(never)]
    fn redirect_call(&mut self, native: ObjRef, which: usize, this: Val, args: Vec<Val>, stop: bool) -> Result<Option<Val>, Val> {
        // The argument checks run in the realm of `call` / `apply` itself, so their
        // errors come from that realm.
        let realm = self.heap.get(native).realm;
        let prev = self.heap.cur_realm;
        self.restore_realm(realm);
        let r = self.redirect_args(which, this, args);
        self.restore_realm(prev);
        let (func, this_arg, list) = r?;
        self.prepare_call(func, this_arg, list, stop)
    }

    fn redirect_args(&mut self, which: usize, this: Val, mut args: Vec<Val>) -> Result<(Val, Val, Vec<Val>), Val> {
        let arg = |args: &[Val], i: usize| args.get(i).cloned().unwrap_or(Val::Undefined);
        let (func, this_arg, list) = if which == crate::builtins::function_call as NativeFn as usize {
            if !self.is_callable_v(&this) {
                let s = self.display_v(&this);
                return Err(self.type_error_v(&format!("Function.prototype.call called on {s}, which is not a function")));
            }
            let this_arg = if args.is_empty() { Val::Undefined } else { args.remove(0) };
            (this, this_arg, args)
        } else if which == crate::builtins::function_apply as NativeFn as usize {
            if !self.is_callable_v(&this) {
                let s = self.display_v(&this);
                return Err(self.type_error_v(&format!("Function.prototype.apply called on {s}, which is not a function")));
            }
            let list = crate::builtins::list_from_array_like(self, &arg(&args, 1))?;
            (this, arg(&args, 0), list)
        } else {
            let target = arg(&args, 0);
            if !self.is_callable_v(&target) {
                return Err(self.type_error_v("Reflect.apply target is not callable"));
            }
            let list = crate::proxy::array_like_args(self, &arg(&args, 2))?;
            (target, arg(&args, 1), list)
        };
        Ok((func, this_arg, list))
    }

    #[cold]
    #[inline(never)]
    fn not_callable_error(&mut self, fi: usize, ip: usize, callee: &Val) -> Val {
        let shown = self.display_v(callee);
        let msg = match self.frames[fi].code.call_name(ip - 1) {
            Some(name) => format!("{name} is not a function (it is {shown})"),
            None => format!("{shown} is not a function"),
        };
        self.type_error_v(&msg)
    }

    /// `return` from a generator or async function body: completes the generator and
    /// settles its promise. Kept out of the interpreter loop to keep its frame small.
    #[inline(never)]
    fn op_generator_return(&mut self, gen_obj: ObjRef, result: Val) -> Result<Val, Val> {
        let (async_p, active_p, is_async_gen) = self.complete_generator(gen_obj);
        Ok(if is_async_gen {
            let iter_res = self.make_iter_result_v(result, true);
            if let Some(p) = active_p {
                self.resolve_promise_v(p, iter_res)?;
                self.async_gen_drain_done(gen_obj);
                Val::Object(p)
            } else {
                iter_res
            }
        } else if let Some(async_p) = async_p {
            self.resolve_promise_v(async_p, result)?;
            Val::Object(async_p)
        } else {
            self.make_iter_result_v(result, true)
        })
    }

    /// `true` once nested native re-entries have used more than `native_stack_limit`
    /// bytes of Rust stack. The base is taken at the outermost re-entry (depth 0).
    pub(crate) fn native_stack_exhausted(&mut self) -> bool {
        let here = stack_marker();
        if self.native_depth == 0 {
            self.native_stack_base = here;
            return false;
        }
        // Stacks grow down on every target Rust supports; abs_diff keeps it direction-safe.
        self.native_stack_base.abs_diff(here) > self.native_stack_limit
    }

    /// Sets how much Rust stack nested native re-entries may use before a RangeError
    /// (default 640 KiB). Raise it when the VM runs on a thread with a larger stack.
    pub fn set_native_stack_limit(&mut self, bytes: usize) {
        self.native_stack_limit = bytes.max(64 * 1024);
    }

    fn with_native_depth(
        &mut self,
        setup: impl FnOnce(&mut Self) -> Result<Option<Val>, Val>,
    ) -> Result<Val, Val> {
        if self.native_depth >= MAX_NATIVE_DEPTH || self.native_stack_exhausted() {
            return Err(self.range_error_v("Maximum call stack size exceeded"));
        }
        self.native_depth += 1;
        let res = match setup(self) {
            Ok(Some(v)) => Ok(v),
            Ok(None) => self.run(),
            Err(e) => Err(e),
        };
        self.native_depth -= 1;
        res
    }

    /// Calls a function from Rust (natives, callbacks).
    pub(crate) fn call_v(&mut self, callee: &Val, this: Val, args: &[Val]) -> Result<Val, Val> {
        let callee = callee.clone();
        let args = args.to_vec();
        self.with_native_depth(|vm| vm.prepare_call(callee, this, args, true))
    }

    /// Calls a function from the embedder's top level, outside any native frame. Unlike
    /// [`Vm::call`] the collector may run during the call, so every object the embedder
    /// keeps across it must be reachable from a host root or the [`Vm::root_provider`].
    pub(crate) fn call_toplevel_v(&mut self, callee: &Val, this: Val, args: &[Val]) -> Result<Val, Val> {
        if self.native_depth > 0 {
            return self.call_v(callee, this, args);
        }
        let res = match self.prepare_call(callee.clone(), this, args.to_vec(), true) {
            Ok(Some(v)) => Ok(v),
            Ok(None) => self.run(),
            Err(e) => Err(e),
        };
        self.terminating = false;
        res
    }

    /// Runs a collection (or advances an active incremental tri-color GC slice) if enough
    /// has been allocated. Embedders call this between top-level tasks where no unrooted
    /// handles are live.
    pub fn gc_if_needed(&mut self) {
        if self.native_depth == 0 && (self.gc.is_active() || self.heap.should_gc()) {
            self.gc_step(crate::gc::DEFAULT_MARK_SLICE, crate::gc::DEFAULT_SWEEP_SLICE);
        }
    }

    /// Shades all VM roots into `self.gc` (used at incremental cycle start and final remark).
    fn shade_vm_roots_into_gc(&mut self) {
        self.gc.shade_obj(self.global);
        for root in self.realm.objects() {
            self.gc.shade_obj(root);
        }
        for st in self.realms.iter().flatten() {
            self.gc.shade_obj(st.global);
            for root in st.realm.objects() {
                self.gc.shade_obj(root);
            }
            for gl in &st.global_lex {
                self.gc.shade_val(&gl.value);
            }
            for &t in st.template_cache.values().chain(st.module_meta_cache.values()) {
                self.gc.shade_obj(t);
            }
        }
        for gl in &self.global_lex {
            self.gc.shade_val(&gl.value);
        }
        self.modules.for_each_root(|v| self.gc.shade_val(v));
        for &meta in self.module_meta_cache.values() {
            self.gc.shade_obj(meta);
        }
        for &hr in self.host_roots.iter().chain(&self.kept_objects) {
            self.gc.shade_obj(hr);
        }
        for &pr in &self.pending_rejections {
            self.gc.shade_obj(pr);
        }
        for w in &self.async_waiters {
            self.gc.shade_obj(w.buffer);
            self.gc.shade_obj(w.promise);
        }
        for &t in self.template_cache.values() {
            self.gc.shade_obj(t);
        }
        if let Some(provider) = self.root_provider.clone() {
            let mut extra = Vec::new();
            provider(&mut extra);
            for o in extra {
                self.gc.shade_obj(o);
            }
        }
        for v in &self.stack {
            self.gc.shade_val(v);
        }
        for f in &self.frames {
            self.gc.shade_val(&f.this);
            if let Some(c) = f.ctx {
                self.gc.shade_ctx(c);
            }
            for a in &f.args {
                self.gc.shade_val(a);
            }
            for o in [f.callee, f.home, f.new_target, f.construct, f.generator, f.this_cell].into_iter().flatten() {
                self.gc.shade_obj(o);
            }
        }
        for job in &self.jobs {
            match job {
                Job::PromiseReaction { reaction, value, .. } => {
                    self.gc.shade_val(value);
                    if let Some(cb) = &reaction.on_fulfilled {
                        self.gc.shade_val(cb);
                    }
                    if let Some(cb) = &reaction.on_rejected {
                        self.gc.shade_val(cb);
                    }
                    if let Some(n) = &reaction.next {
                        n.for_each_val(|v| self.gc.shade_val(v));
                    }
                    if let Some(a) = reaction.async_resume {
                        self.gc.shade_obj(a);
                    }
                }
                Job::ResolveThenable { promise, thenable, then } => {
                    self.gc.shade_obj(*promise);
                    self.gc.shade_val(thenable);
                    self.gc.shade_val(then);
                }
                Job::DynamicImport { promise, .. } => self.gc.shade_obj(*promise),
                Job::Callback { func, this, args } => {
                    self.gc.shade_val(func);
                    self.gc.shade_val(this);
                    for a in args {
                        self.gc.shade_val(a);
                    }
                }
            }
        }
    }

    /// Advances the incremental tri-color GC by one bounded slice (`mark_budget` objects or
    /// `sweep_budget` arena slots). Returns `true` when a full GC cycle finishes.
    pub fn gc_step(&mut self, mark_budget: usize, sweep_budget: usize) -> bool {
        use crate::gc::GcPhase;
        self.gc.absorb_dirty(&mut self.heap);
        match self.gc.phase {
            GcPhase::Idle => {
                self.gc.begin_cycle(&mut self.heap);
                self.shade_vm_roots_into_gc();
                self.gc.step_mark(&self.heap, mark_budget);
                false
            }
            GcPhase::Marking => {
                self.gc.step_mark(&self.heap, mark_budget);
                false
            }
            GcPhase::Remark => {
                // Re-shade live roots (covers any mutator root changes since cycle start)
                // and resolve ephemerons (WeakMap / WeakSet / WeakRef / FinalizationRegistry).
                self.shade_vm_roots_into_gc();
                let cleanups = self.gc.finalize_remark(&mut self.heap);
                for (cleanup, held) in cleanups {
                    self.jobs.push_back(Job::Callback {
                        func: cleanup,
                        this: Val::Undefined,
                        args: vec![held],
                    });
                }
                self.gc.step_sweep(&mut self.heap, sweep_budget)
            }
            GcPhase::Sweeping => self.gc.step_sweep(&mut self.heap, sweep_budget),
        }
    }

    /// Returns cumulative incremental GC statistics (cycles, slices, write barriers, max pause).
    pub fn gc_stats(&self) -> crate::gc::GcStats {
        self.gc.stats
    }

    /// OrdinaryCallBindThis for a non-strict function (§10.2.1.2): `undefined` and `null`
    /// become the function's global object, other primitives are boxed in its realm.
    fn sloppy_this(&mut self, f: ObjRef, this: Val) -> Result<Val, Val> {
        let realm = self.heap.get(f).realm;
        if this.is_nullish() {
            return Ok(Val::Object(self.realm_global(realm).unwrap_or(self.global)));
        }
        if realm == self.heap.cur_realm {
            return self.to_object_v(&this).map(Val::Object);
        }
        self.with_realm(realm, |vm| vm.to_object_v(&this).map(Val::Object))
    }

    pub(crate) fn closure_parts(
        &self,
        f: &Val,
        this_arg: &Val,
    ) -> Option<(ObjRef, Rc<FunctionCode>, Option<CtxRef>, Val)> {
        let Val::Object(f_obj) = *f else { return None };
        let ObjectKind::Closure { code, ctx, this: lexical_this, home, .. } = &self.heap.get(f_obj).kind else {
            return None;
        };
        if code.is_class_constructor || code.is_generator || code.is_async || home.is_some() || code.lazy.is_some() {
            return None;
        }
        let eff_this = match lexical_this {
            Some(t) => t.clone(),
            None if !code.strict && !matches!(this_arg, Val::Object(_)) && code.reads_this() => {
                // Primitives need boxing and other realms their own global: slow path.
                if !this_arg.is_nullish() || self.heap.get(f_obj).realm != self.heap.cur_realm {
                    return None;
                }
                Val::Object(self.global)
            }
            None => this_arg.clone(),
        };
        Some((f_obj, Rc::clone(code), *ctx, eff_this))
    }

    pub(crate) fn take_args_buf(&mut self, cap: usize) -> Vec<Val> {
        let mut buf = self.args_pool.pop().unwrap_or_else(|| Vec::with_capacity(cap));
        buf.clear();
        if buf.capacity() < cap {
            buf.reserve(cap - buf.len());
        }
        buf
    }

    pub(crate) fn call_closure_fast(
        &mut self,
        f_obj: ObjRef,
        code: Rc<FunctionCode>,
        ctx: Option<CtxRef>,
        eff_this: Val,
        args: Vec<Val>,
    ) -> Result<Val, Val> {
        if !code.jit.rejected()
            && !code.is_async
            && !code.is_generator
            && crate::jit::enabled()
            && let Some(v) = self.try_jit(&code, f_obj, &args)?
        {
            self.recycle_args(args);
            return Ok(v);
        }
        self.with_native_depth(|vm| {
            let (nt, cell) = match &vm.heap.get(f_obj).kind {
                ObjectKind::Closure { arrow_env, .. } => vm.split_arrow_env(*arrow_env),
                _ => (None, None),
            };
            vm.push_frame(code, ctx, eff_this, args, Some(f_obj), None, nt, None, None, true)?;
            if cell.is_some()
                && let Some(fr) = vm.frames.last_mut()
            {
                fr.this_cell = cell;
            }
            Ok(None)
        })
    }

    /// True when the global binding `name` resolves directly to `callee` without getters
    /// or lexical shadowing (so a self-recursive JIT function can call itself directly).
    fn is_self_global(&self, name: &Rc<str>, callee: ObjRef) -> bool {
        if let Some(&i) = self.global_lex_index.get(name) {
            return matches!(self.global_lex[i as usize].value, Val::Object(o) if o == callee);
        }
        matches!(
            self.heap.get_prop_slot(self.global, name),
            Some((_, _, Slot::Data(Val::Object(o)))) if *o == callee
        )
    }

    /// True when `globalThis.Math` and all Tier-2 `Math.*` intrinsic methods in `guards`
    /// are unmodified built-ins (no lexical shadowing, no monkey-patching).
    fn math_intrinsics_intact(&self, guards: &[&str]) -> bool {
        if self.global_lex_index.contains_key("Math") {
            return false;
        }
        let Some((_, _, Slot::Data(Val::Object(m)))) = self.heap.get_prop_slot(self.global, "Math")
        else {
            return false;
        };
        if *m != self.realm.math_obj {
            return false;
        }
        for &name in guards {
            let idx = match name {
                "sqrt" => 0,
                "abs" => 1,
                "floor" => 2,
                "ceil" => 3,
                "trunc" => 4,
                "round" => 5,
                "clz32" => 6,
                "fround" => 7,
                "min" => 8,
                "max" => 9,
                "pow" => 10,
                "imul" => 11,
                _ => return false,
            };
            match self.heap.get_prop_slot(*m, name) {
                Some((_, _, Slot::Data(Val::Object(o)))) if *o == self.realm.math_fns[idx] => {}
                _ => return false,
            }
        }
        true
    }

    /// Runs `code` as native code (preferring Tier-2 Optimizing SSA JIT, falling back to
    /// Tier-1 baseline JIT) when compiled and `args` suit it; `Ok(None)` runs the interpreter.
    fn try_jit(&mut self, code: &FunctionCode, callee: ObjRef, args: &[Val]) -> Result<Option<Val>, Val> {
        self.try_jit_args(code, callee, &JitArgs::Slice(args))
    }

    /// `try_jit` for a call whose `argc` arguments sit on the operand stack from `lo`.
    fn try_jit_stack(&mut self, code: &FunctionCode, callee: ObjRef, lo: usize, argc: usize) -> Result<Option<Val>, Val> {
        self.try_jit_args(code, callee, &JitArgs::Stack(lo, argc))
    }

    #[inline]
    fn jit_args<'s>(&'s self, a: &'s JitArgs<'_>) -> &'s [Val] {
        match *a {
            JitArgs::Slice(s) => s,
            JitArgs::Stack(lo, n) => &self.stack[lo..lo + n],
        }
    }

    fn try_jit_args(&mut self, code: &FunctionCode, callee: ObjRef, a: &JitArgs<'_>) -> Result<Option<Val>, Val> {
        if crate::jit::tier2::tier2_enabled()
            && !code.jit.tier2.rejected()
            && let Some(t2) = code.jit.tier2.get_or_compile(code)
            && crate::jit::tier2::runtime::accepts(&t2, self.jit_args(a))
            && (!t2.checks_self_global || self.is_self_global(&code.name, callee))
            && (!t2.uses_math_intrinsics || self.math_intrinsics_intact(&t2.math_guards))
        {
            self.ticks += 1;
            if self.ticks & 255 == 0 {
                self.check_budget_v()?;
            }
            let rec_cap = if self.deadline.is_some() { 500_000 } else { 50_000_000 };
            let rec_budget = self.budget.saturating_sub(self.ticks).min(rec_cap);
            let mut resume = 0;
            loop {
                match crate::jit::tier2::runtime::run_fn(&t2, self.jit_args(a), resume, rec_budget) {
                    crate::jit::Exit::Done(v) => return Ok(Some(v)),
                    crate::jit::Exit::Budget(r) => {
                        self.ticks += crate::jit::BUDGET_STEP;
                        self.check_budget_v()?;
                        resume = r;
                    }
                    crate::jit::Exit::Deopt => return Ok(None),
                }
            }
        }

        let Some(c) = crate::jit::get(code) else { return Ok(None) };
        if !crate::jit::accepts(&c, self.jit_args(a)) {
            return Ok(None);
        }
        if c.checks_self_global && !self.is_self_global(&code.name, callee) {
            return Ok(None);
        }
        // The same accounting as `push_frame` and the interpreter's loop back-edges.
        self.ticks += 1;
        if self.ticks & 255 == 0 {
            self.check_budget_v()?;
        }
        let rec_cap = if self.deadline.is_some() { 500_000 } else { 50_000_000 };
        let rec_budget = self.budget.saturating_sub(self.ticks).min(rec_cap);
        let mut resume = 0;
        loop {
            match crate::jit::run(&c, self.jit_args(a), resume, rec_budget) {
                crate::jit::Exit::Done(v) => return Ok(Some(v)),
                crate::jit::Exit::Budget(r) => {
                    self.ticks += crate::jit::BUDGET_STEP;
                    self.check_budget_v()?;
                    resume = r;
                }
                crate::jit::Exit::Deopt => return Ok(None),
            }
        }
    }

    #[inline(never)]
    #[cold]
    fn try_run_osr(&mut self, code: &FunctionCode, base: usize, loop_head: u32) -> Result<Option<usize>, Val> {
        let nlocals = code.nlocals as usize;
        if self.stack.len() != base + nlocals {
            return Ok(None);
        }
        if crate::jit::tier2::tier2_enabled()
            && let Some(t2osr) =
                code.jit.tier2.osr.get_or_compile(code, loop_head, &self.stack[base..base + nlocals], &self.heap)
            && (!t2osr.uses_math_intrinsics || self.math_intrinsics_intact(&t2osr.math_guards))
            && crate::jit::tier2::runtime::prepare_osr_entry(&t2osr, &self.stack, base, &mut self.heap)
        {
            let mut resume = 0;
            loop {
                match crate::jit::tier2::runtime::step_osr(&t2osr, &mut self.stack, base, resume) {
                    crate::jit::osr::OsrOutcome::Exit(target_ip) => return Ok(Some(target_ip as usize)),
                    crate::jit::osr::OsrOutcome::Deopt(deopt_ip) => return Ok(Some(deopt_ip as usize)),
                    crate::jit::osr::OsrOutcome::GuardFailed => break,
                    crate::jit::osr::OsrOutcome::Budget(r) => {
                        self.ticks += crate::jit::BUDGET_STEP;
                        self.check_budget_at(true)?;
                        resume = r;
                    }
                }
            }
        }

        let Some(osr) = code.jit.osr.get_or_compile(code, loop_head, &self.stack[base..base + nlocals], &self.heap)
        else {
            return Ok(None);
        };
        if !crate::jit::osr::prepare_entry(&osr, &self.stack, base, &mut self.heap) {
            return Ok(None);
        }
        let mut resume = 0;
        loop {
            match crate::jit::osr::step(&osr, &mut self.stack, base, resume) {
                crate::jit::osr::OsrOutcome::Exit(target_ip) => return Ok(Some(target_ip as usize)),
                crate::jit::osr::OsrOutcome::Deopt(deopt_ip) => return Ok(Some(deopt_ip as usize)),
                crate::jit::osr::OsrOutcome::GuardFailed => return Ok(None),
                crate::jit::osr::OsrOutcome::Budget(r) => {
                    self.ticks += crate::jit::BUDGET_STEP;
                    self.check_budget_at(true)?;
                    resume = r;
                }
            }
        }
    }

    /// Runs an `elem_leaf` body (see `compute_elem_leaf`) without a frame. Returns `None`,
    /// having done nothing visible, when an element read is anything but an in-range,
    /// non-hole read of a plain array with a non-negative integer index; the caller then
    /// makes the ordinary call, which handles getters, proxies, strings and so on.
    #[inline(never)]
    #[cold]
    fn try_elem_leaf(&mut self, code: &FunctionCode, this: &Val, args: &[Val]) -> Option<Val> {
        let out = Self::eval_elem_leaf(&self.heap, code, this, args)?;
        self.ticks += 1;
        if self.ticks & 255 == 0 && self.check_budget_v().is_err() {
            // Let the ordinary call path raise the budget error from a real frame.
            self.ticks -= 1;
            return None;
        }
        Some(out)
    }

    /// The effect-free part of `try_elem_leaf`: runs the body against `heap` and returns
    /// the value it would return, or `None` to make the ordinary call.
    fn eval_elem_leaf(heap: &crate::heap::Heap, code: &FunctionCode, this: &Val, args: &[Val]) -> Option<Val> {
        // Nothing runs between the loads and the final `Return`, so the stack holds only
        // `Copy` descriptions of where each value lives; the one value returned is cloned
        // at the end. That keeps the run free of reference-count traffic and drops.
        #[derive(Clone, Copy)]
        enum Cell {
            Undef,
            This,
            Arg(u8),
            Const(u16),
            Elem(ObjRef, u32),
        }
        fn val_of<'a>(heap: &'a crate::heap::Heap, code: &'a FunctionCode, this: &'a Val, args: &'a [Val], c: Cell) -> Option<&'a Val> {
            match c {
                Cell::Undef => None,
                Cell::This => Some(this),
                Cell::Arg(i) => args.get(i as usize),
                Cell::Const(i) => code.consts.get(i as usize),
                Cell::Elem(o, i) => match &heap.get(o).kind {
                    ObjectKind::Array(el) => el.get(i as usize),
                    _ => None,
                },
            }
        }
        let read = |base: Cell, key: Cell| -> Option<Cell> {
            let Some(Val::Object(obj)) = val_of(heap, code, this, args, base) else { return None };
            let Some(Val::Number(n)) = val_of(heap, code, this, args, key) else { return None };
            let n = *n;
            // An integer index without a `trunc` call: NaN and out-of-range values fail the
            // round trip, and -0 reads index 0 like its key "0".
            let i = n as u32;
            if !(n >= 0.0 && i as f64 == n) {
                return None;
            }
            match &heap.get(*obj).kind {
                ObjectKind::Array(el) => match el.get(i as usize) {
                    Some(Val::Empty) | None => None,
                    Some(_) => Some(Cell::Elem(*obj, i)),
                },
                _ => None,
            }
        };
        let mut locals = [Cell::Undef; 4];
        let mut st = [Cell::Undef; 8];
        let mut sp = 0usize;
        for op in code.code.iter() {
            match *op {
                Op::ArgToLocal { arg, slot } => {
                    locals[slot as usize] = if (arg as usize) < args.len() { Cell::Arg(arg as u8) } else { Cell::Undef };
                }
                Op::LoadArg(i) => {
                    st[sp] = if (i as usize) < args.len() { Cell::Arg(i as u8) } else { Cell::Undef };
                    sp += 1;
                }
                Op::LoadLocal(i) => {
                    st[sp] = locals[i as usize];
                    sp += 1;
                }
                Op::This => {
                    if matches!(this, Val::Empty) {
                        return None;
                    }
                    st[sp] = Cell::This;
                    sp += 1;
                }
                Op::Const(i) => {
                    st[sp] = Cell::Const(u16::try_from(i).ok()?);
                    sp += 1;
                }
                Op::GetElem => {
                    let c = read(st[sp - 2], st[sp - 1])?;
                    sp -= 1;
                    st[sp - 1] = c;
                }
                Op::GetElemLocal { arr, idx } => {
                    st[sp] = read(locals[arr as usize], locals[idx as usize])?;
                    sp += 1;
                }
                Op::Return => {
                    return match st[sp - 1] {
                        Cell::Undef => Some(Val::Undefined),
                        c => val_of(heap, code, this, args, c).cloned(),
                    };
                }
                _ => return None,
            }
        }
        None
    }

    /// Executes an acyclic `pure_leaf` function body directly on fixed stack arrays without
    /// pushing a VM frame or allocating an argument `Vec`.
    pub(crate) fn eval_pure_leaf(&mut self, code: &FunctionCode, args: &[Val]) -> Result<Val, Val> {
        self.ticks += 1;
        if self.ticks & 255 == 0 {
            self.check_budget_v()?;
        }
        let ops = &code.code;
        let consts = &code.consts;
        macro_rules! run_leaf_vm {
            ($nloc:expr, $nst:expr) => {{
                let mut locals = [const { Val::Undefined }; $nloc];
                let mut st = [const { Val::Undefined }; $nst];
                let mut sp: usize = 0;
                let mut ip: usize = 0;

                macro_rules! leaf_pop {
                    () => {{
                        if sp > 0 {
                            sp -= 1;
                            std::mem::replace(&mut st[sp], Val::Undefined)
                        } else {
                            Val::Undefined
                        }
                    }};
                }
                macro_rules! leaf_binop {
                    ($f:expr, $kind:expr) => {{
                        let b = leaf_pop!();
                        if sp > 0 {
                            let top = &mut st[sp - 1];
                            if let (Val::Number(x), Val::Number(y)) = (&mut *top, &b) {
                                *x = $f(*x, *y);
                            } else {
                                let a = std::mem::replace(top, Val::Undefined);
                                let na = self.to_numeric_v(&a)?;
                                let nb = self.to_numeric_v(&b)?;
                                *top = match (&na, &nb) {
                                    (Val::Number(x), Val::Number(y)) => Val::Number($kind.apply(*x, *y)),
                                    (Val::SmallBigInt(_) | Val::BigInt(_), Val::SmallBigInt(_) | Val::BigInt(_)) => {
                                        self.bigint_binop(&na, &nb, $kind)?
                                    }
                                    _ => return Err(self.type_error_v("Cannot mix BigInt and other types, use explicit conversions")),
                                };
                            }
                        }
                    }};
                }
                macro_rules! leaf_cmp {
                    ($op:tt, $cmp_kind:expr) => {{
                        let b = leaf_pop!();
                        if sp > 0 {
                            let top = &mut st[sp - 1];
                            if let (Val::Number(x), Val::Number(y)) = (&*top, &b) {
                                *top = Val::Bool(*x $op *y);
                            } else {
                                let a = std::mem::replace(top, Val::Undefined);
                                let res = match $cmp_kind {
                                    CmpOp::Lt => self.compare(&a, &b, true)? == Some(true),
                                    CmpOp::Gt => self.compare(&b, &a, false)? == Some(true),
                                    CmpOp::LtEq => self.compare(&b, &a, false)? == Some(false),
                                    CmpOp::GtEq => self.compare(&a, &b, true)? == Some(false),
                                };
                                *top = Val::Bool(res);
                            }
                        }
                    }};
                }

                while ip < ops.len() {
                    let op = ops[ip];
                    ip += 1;
                    match op {
                        Op::Const(i) => {
                            st[sp] = consts[i as usize].clone();
                            sp += 1;
                        }
                        Op::Undefined => {
                            st[sp] = Val::Undefined;
                            sp += 1;
                        }
                        Op::Null => {
                            st[sp] = Val::Null;
                            sp += 1;
                        }
                        Op::True => {
                            st[sp] = Val::Bool(true);
                            sp += 1;
                        }
                        Op::False => {
                            st[sp] = Val::Bool(false);
                            sp += 1;
                        }
                        Op::Pop => {
                            if sp > 0 {
                                sp -= 1;
                                st[sp] = Val::Undefined;
                            }
                        }
                        Op::Dup => {
                            let v = if sp > 0 { st[sp - 1].clone() } else { Val::Undefined };
                            st[sp] = v;
                            sp += 1;
                        }
                        Op::Swap => {
                            if sp >= 2 {
                                st.swap(sp - 1, sp - 2);
                            }
                        }
                        Op::LoadArg(i) => {
                            st[sp] = args.get(i as usize).cloned().unwrap_or(Val::Undefined);
                            sp += 1;
                        }
                        Op::ArgToLocal { arg, slot } => {
                            locals[slot as usize] = args.get(arg as usize).cloned().unwrap_or(Val::Undefined);
                        }
                        Op::StrictEqNull | Op::StrictNotEqNull => {
                            if sp > 0 {
                                let is_null = matches!(st[sp - 1], Val::Null);
                                st[sp - 1] = Val::Bool(is_null == matches!(op, Op::StrictEqNull));
                            }
                        }
                        Op::EqNull | Op::NotEqNull => {
                            if sp > 0 {
                                let a = std::mem::replace(&mut st[sp - 1], Val::Undefined);
                                let eq = self.loose_equals_v(&a, &Val::Null)?;
                                st[sp - 1] = Val::Bool(if matches!(op, Op::EqNull) { eq } else { !eq });
                            }
                        }
                        Op::LoadLocal(i) => {
                            st[sp] = locals[i as usize].clone();
                            sp += 1;
                        }
                        Op::StoreLocal(i) => {
                            let v = if sp > 0 { st[sp - 1].clone() } else { Val::Undefined };
                            locals[i as usize] = v;
                        }
                        Op::StorePopLocal(i) => {
                            locals[i as usize] = leaf_pop!();
                        }
                        Op::ReturnUndefined => return Ok(Val::Undefined),
                        Op::Return => {
                            return Ok(if sp > 0 {
                                std::mem::replace(&mut st[sp - 1], Val::Undefined)
                            } else {
                                Val::Undefined
                            });
                        }
                        Op::Add => {
                            let b = leaf_pop!();
                            if sp > 0 {
                                let top = &mut st[sp - 1];
                                if let (Val::Number(x), Val::Number(y)) = (&mut *top, &b) {
                                    *x += *y;
                                } else {
                                    let a = std::mem::replace(top, Val::Undefined);
                                    *top = self.add(&a, &b)?;
                                }
                            }
                        }
                        Op::Sub => leaf_binop!(|x: f64, y: f64| x - y, NumBinOp::Sub),
                        Op::Mul => leaf_binop!(|x: f64, y: f64| x * y, NumBinOp::Mul),
                        Op::Div => leaf_binop!(|x: f64, y: f64| x / y, NumBinOp::Div),
                        Op::Mod => leaf_binop!(js_rem, NumBinOp::Mod),
                        Op::Exp => leaf_binop!(js_pow, NumBinOp::Exp),
                        Op::Shl => leaf_binop!(|x: f64, y: f64| to_int32(x).wrapping_shl(to_uint32(y) & 31) as f64, NumBinOp::Shl),
                        Op::Shr => leaf_binop!(|x: f64, y: f64| (to_int32(x) >> (to_uint32(y) & 31)) as f64, NumBinOp::Shr),
                        Op::UShr => leaf_binop!(|x: f64, y: f64| (to_uint32(x) >> (to_uint32(y) & 31)) as f64, NumBinOp::UShr),
                        Op::BitAnd => leaf_binop!(|x: f64, y: f64| (to_int32(x) & to_int32(y)) as f64, NumBinOp::BitAnd),
                        Op::BitOr => leaf_binop!(|x: f64, y: f64| (to_int32(x) | to_int32(y)) as f64, NumBinOp::BitOr),
                        Op::BitXor => leaf_binop!(|x: f64, y: f64| (to_int32(x) ^ to_int32(y)) as f64, NumBinOp::BitXor),
                        Op::AddConst(k) => {
                            if sp > 0 {
                                let top = &mut st[sp - 1];
                                if let (Val::Number(x), Val::Number(y)) = (&mut *top, &consts[k as usize]) {
                                    *x += *y;
                                } else {
                                    let a = std::mem::replace(top, Val::Undefined);
                                    *top = self.add(&a, &consts[k as usize])?;
                                }
                            }
                        }
                        Op::SubConst(k) | Op::MulConst(k) | Op::ModConst(k) | Op::BitAndConst(k) => {
                            let kind = match op {
                                Op::SubConst(_) => NumBinOp::Sub,
                                Op::MulConst(_) => NumBinOp::Mul,
                                Op::ModConst(_) => NumBinOp::Mod,
                                _ => NumBinOp::BitAnd,
                            };
                            if sp > 0 {
                                let top = &mut st[sp - 1];
                                if let (Val::Number(x), Val::Number(y)) = (&mut *top, &consts[k as usize]) {
                                    *x = kind.apply(*x, *y);
                                } else {
                                    let a = std::mem::replace(top, Val::Undefined);
                                    let na = self.to_numeric_v(&a)?;
                                    let nb = self.to_numeric_v(&consts[k as usize])?;
                                    *top = match (&na, &nb) {
                                        (Val::Number(x), Val::Number(y)) => Val::Number(kind.apply(*x, *y)),
                                        (Val::SmallBigInt(_) | Val::BigInt(_), Val::SmallBigInt(_) | Val::BigInt(_)) => {
                                            self.bigint_binop(&na, &nb, kind)?
                                        }
                                        _ => return Err(self.type_error_v("Cannot mix BigInt and other types, use explicit conversions")),
                                    };
                                }
                            }
                        }
                        Op::AddLocal(slot) => {
                            if sp > 0 {
                                let top = &mut st[sp - 1];
                                if let (Val::Number(x), Val::Number(y)) = (&mut *top, &locals[slot as usize]) {
                                    *x += *y;
                                } else {
                                    let a = std::mem::replace(top, Val::Undefined);
                                    *top = self.add(&a, &locals[slot as usize])?;
                                }
                            }
                        }
                        Op::SubLocal(slot) | Op::MulLocal(slot) => {
                            let kind = if matches!(op, Op::SubLocal(_)) { NumBinOp::Sub } else { NumBinOp::Mul };
                            if sp > 0 {
                                let top = &mut st[sp - 1];
                                if let (Val::Number(x), Val::Number(y)) = (&mut *top, &locals[slot as usize]) {
                                    *x = kind.apply(*x, *y);
                                } else {
                                    let a = std::mem::replace(top, Val::Undefined);
                                    let na = self.to_numeric_v(&a)?;
                                    let nb = self.to_numeric_v(&locals[slot as usize])?;
                                    *top = match (&na, &nb) {
                                        (Val::Number(x), Val::Number(y)) => Val::Number(kind.apply(*x, *y)),
                                        (Val::SmallBigInt(_) | Val::BigInt(_), Val::SmallBigInt(_) | Val::BigInt(_)) => {
                                            self.bigint_binop(&na, &nb, kind)?
                                        }
                                        _ => return Err(self.type_error_v("Cannot mix BigInt and other types, use explicit conversions")),
                                    };
                                }
                            }
                        }
                        Op::Neg | Op::Plus | Op::ToNumeric | Op::BitNot | Op::Inc | Op::Dec => {
                            if sp > 0 {
                                let top = &mut st[sp - 1];
                                if let Val::Number(n) = top {
                                    match op {
                                        Op::Neg => *n = -*n,
                                        Op::Plus | Op::ToNumeric => {}
                                        Op::BitNot => *n = !to_int32(*n) as f64,
                                        Op::Inc => *n += 1.0,
                                        Op::Dec => *n -= 1.0,
                                        _ => unreachable!(),
                                    }
                                } else {
                                    let v = std::mem::replace(top, Val::Undefined);
                                    *top = if matches!(op, Op::Plus) {
                                        Val::Number(self.to_number_v(&v)?)
                                    } else {
                                        let nv = self.to_numeric_v(&v)?;
                                        match nv {
                                            Val::Number(n) => Val::Number(match op {
                                                Op::Neg => -n,
                                                Op::ToNumeric => n,
                                                Op::BitNot => !to_int32(n) as f64,
                                                Op::Inc => n + 1.0,
                                                Op::Dec => n - 1.0,
                                                _ => unreachable!(),
                                            }),
                                            _ => {
                                                let kind = match op {
                                                    Op::Neg => UnaryNumOp::Neg,
                                                    Op::ToNumeric => UnaryNumOp::ToNumeric,
                                                    Op::BitNot => UnaryNumOp::BitNot,
                                                    Op::Inc => UnaryNumOp::Inc,
                                                    Op::Dec => UnaryNumOp::Dec,
                                                    _ => unreachable!(),
                                                };
                                                self.stack.push(nv);
                                                self.op_unary_num_slow(kind)?;
                                                self.stack.pop().unwrap_or(Val::Undefined)
                                            }
                                        }
                                    };
                                }
                            }
                        }
                        Op::Not => {
                            if sp > 0 {
                                st[sp - 1] = Val::Bool(!st[sp - 1].truthy());
                            }
                        }
                        Op::StrictEq | Op::StrictNotEq => {
                            let b = leaf_pop!();
                            if sp > 0 {
                                let eq = val_strict_equals(&st[sp - 1], &b);
                                st[sp - 1] = Val::Bool(if matches!(op, Op::StrictEq) { eq } else { !eq });
                            }
                        }
                        Op::Eq | Op::NotEq => {
                            let b = leaf_pop!();
                            if sp > 0 {
                                let a = std::mem::replace(&mut st[sp - 1], Val::Undefined);
                                let eq = self.loose_equals_v(&a, &b)?;
                                st[sp - 1] = Val::Bool(if matches!(op, Op::Eq) { eq } else { !eq });
                            }
                        }
                        Op::Lt => leaf_cmp!(<, CmpOp::Lt),
                        Op::Gt => leaf_cmp!(>, CmpOp::Gt),
                        Op::LtEq => leaf_cmp!(<=, CmpOp::LtEq),
                        Op::GtEq => leaf_cmp!(>=, CmpOp::GtEq),
                        Op::Jump(t) => ip = t as usize,
                        Op::JumpIfFalse(t) => {
                            if !leaf_pop!().truthy() {
                                ip = t as usize;
                            }
                        }
                        Op::JumpIfTrue(t) => {
                            if leaf_pop!().truthy() {
                                ip = t as usize;
                            }
                        }
                        Op::JumpIfFalseKeep(t) => {
                            if sp == 0 || !st[sp - 1].truthy() {
                                ip = t as usize;
                            } else {
                                sp -= 1;
                                st[sp] = Val::Undefined;
                            }
                        }
                        Op::JumpIfTrueKeep(t) => {
                            if sp > 0 && st[sp - 1].truthy() {
                                ip = t as usize;
                            } else if sp > 0 {
                                sp -= 1;
                                st[sp] = Val::Undefined;
                            }
                        }
                        Op::JumpIfNotNullishKeep(t) => {
                            if sp > 0 && !st[sp - 1].is_nullish() {
                                ip = t as usize;
                            } else if sp > 0 {
                                sp -= 1;
                                st[sp] = Val::Undefined;
                            }
                        }
                        Op::JumpIfNotNullish(t) => {
                            if sp > 0 && !st[sp - 1].is_nullish() {
                                ip = t as usize;
                            }
                        }
                        Op::JumpIfNotNullishPop(t) => {
                            if !leaf_pop!().is_nullish() {
                                ip = t as usize;
                            }
                        }
                        Op::JumpIfNullishPop(t) => {
                            if leaf_pop!().is_nullish() {
                                ip = t as usize;
                            }
                        }
                        Op::JumpIfNotUndefinedKeep(t) => {
                            if sp > 0 && !st[sp - 1].is_undefined() {
                                ip = t as usize;
                            } else if sp > 0 {
                                sp -= 1;
                                st[sp] = Val::Undefined;
                            }
                        }
                        Op::JumpIfLocalNotLtConst { slot, k, target } => {
                            let jump = if let (Val::Number(x), Val::Number(y)) = (&locals[slot as usize], &consts[k as usize]) {
                                *x >= *y || x.is_nan() || y.is_nan()
                            } else {
                                self.compare(&locals[slot as usize].clone(), &consts[k as usize].clone(), true)? != Some(true)
                            };
                            if jump {
                                ip = target as usize;
                            }
                        }
                        Op::JumpIfLocalNotLtLocal { a, b, target } => {
                            let jump = if let (Val::Number(x), Val::Number(y)) = (&locals[a as usize], &locals[b as usize]) {
                                *x >= *y || x.is_nan() || y.is_nan()
                            } else {
                                self.compare(&locals[a as usize].clone(), &locals[b as usize].clone(), true)? != Some(true)
                            };
                            if jump {
                                ip = target as usize;
                            }
                        }
                        Op::JumpIfLocalNotLtEqConst { slot, k, target } => {
                            let jump = if let (Val::Number(x), Val::Number(y)) = (&locals[slot as usize], &consts[k as usize]) {
                                *x > *y || x.is_nan() || y.is_nan()
                            } else {
                                self.compare(&consts[k as usize].clone(), &locals[slot as usize].clone(), false)? != Some(false)
                            };
                            if jump {
                                ip = target as usize;
                            }
                        }
                        Op::JumpIfLocalNotLtEqLocal { a, b, target } => {
                            let jump = if let (Val::Number(x), Val::Number(y)) = (&locals[a as usize], &locals[b as usize]) {
                                *x > *y || x.is_nan() || y.is_nan()
                            } else {
                                self.compare(&locals[b as usize].clone(), &locals[a as usize].clone(), false)? != Some(false)
                            };
                            if jump {
                                ip = target as usize;
                            }
                        }
                        _ => unreachable!("non-pure op in pure_leaf"),
                    }
                }
            }};
        }
        if code.nlocals <= 4 && code.leaf_max_stack <= 8 {
            run_leaf_vm!(4, 8);
        } else {
            run_leaf_vm!(16, 32);
        }
        Ok(Val::Undefined)
    }

    /// Stackless zero-`Drop` `f64` fast-path for pure numeric/boolean arrow functions
    /// (e.g. `x => x * 2`, `x => x % 3 === 0`, `(p, x) => p + x`). Returns
    /// `Some(Val::Number(v) | Val::Bool(b))` on pure scalar execution, or `None` for fallback.
    #[inline]
    pub(crate) fn eval_pure_leaf_num(code: &FunctionCode, a0: f64, a1: f64) -> Option<Val> {
        if code.nlocals > 4 || code.leaf_max_stack > 8 || code.leaf_max_arg > 2 {
            return None;
        }
        let ops = &code.code;
        let consts = &code.consts;
        let mut locals = [0.0f64; 4];
        let mut st = [0.0f64; 8];
        let mut is_bool = 0u8;
        let mut sp: usize = 0;
        let mut ip: usize = 0;
        while ip < ops.len() {
            let op = ops[ip];
            ip += 1;
            match op {
                Op::Const(i) => {
                    let Val::Number(n) = consts[i as usize] else { return None };
                    st[sp] = n;
                    is_bool &= !(1 << sp);
                    sp += 1;
                }
                Op::LoadArg(i) => {
                    st[sp] = if i == 0 { a0 } else if i == 1 { a1 } else { return None };
                    is_bool &= !(1 << sp);
                    sp += 1;
                }
                Op::ArgToLocal { arg, slot } => {
                    locals[slot as usize] = if arg == 0 { a0 } else if arg == 1 { a1 } else { return None };
                }
                Op::LoadLocal(i) => {
                    st[sp] = locals[i as usize];
                    is_bool &= !(1 << sp);
                    sp += 1;
                }
                Op::StoreLocal(i) => {
                    if sp == 0 || (is_bool & (1 << (sp - 1))) != 0 { return None; }
                    locals[i as usize] = st[sp - 1];
                }
                Op::StorePopLocal(i) => {
                    if sp == 0 { return None; }
                    sp -= 1;
                    if (is_bool & (1 << sp)) != 0 { return None; }
                    locals[i as usize] = st[sp];
                }
                Op::Pop => {
                    sp = sp.saturating_sub(1);
                }
                Op::ReturnUndefined => return Some(Val::Undefined),
                Op::Return => {
                    if sp == 0 { return Some(Val::Undefined); }
                    let idx = sp - 1;
                    return Some(if (is_bool & (1 << idx)) != 0 {
                        Val::Bool(st[idx] != 0.0)
                    } else {
                        Val::Number(st[idx])
                    });
                }
                Op::Add => {
                    if sp < 2 || (is_bool & ((1 << (sp - 1)) | (1 << (sp - 2)))) != 0 { return None; }
                    sp -= 1;
                    st[sp - 1] += st[sp];
                }
                Op::Sub => {
                    if sp < 2 || (is_bool & ((1 << (sp - 1)) | (1 << (sp - 2)))) != 0 { return None; }
                    sp -= 1;
                    st[sp - 1] -= st[sp];
                }
                Op::Mul => {
                    if sp < 2 || (is_bool & ((1 << (sp - 1)) | (1 << (sp - 2)))) != 0 { return None; }
                    sp -= 1;
                    st[sp - 1] *= st[sp];
                }
                Op::Div => {
                    if sp < 2 || (is_bool & ((1 << (sp - 1)) | (1 << (sp - 2)))) != 0 { return None; }
                    sp -= 1;
                    st[sp - 1] /= st[sp];
                }
                Op::Mod => {
                    if sp < 2 || (is_bool & ((1 << (sp - 1)) | (1 << (sp - 2)))) != 0 { return None; }
                    sp -= 1;
                    st[sp - 1] = js_rem(st[sp - 1], st[sp]);
                }
                Op::AddConst(k) => {
                    if sp == 0 || (is_bool & (1 << (sp - 1))) != 0 { return None; }
                    let Val::Number(y) = consts[k as usize] else { return None };
                    st[sp - 1] += y;
                }
                Op::SubConst(k) => {
                    if sp == 0 || (is_bool & (1 << (sp - 1))) != 0 { return None; }
                    let Val::Number(y) = consts[k as usize] else { return None };
                    st[sp - 1] -= y;
                }
                Op::MulConst(k) => {
                    if sp == 0 || (is_bool & (1 << (sp - 1))) != 0 { return None; }
                    let Val::Number(y) = consts[k as usize] else { return None };
                    st[sp - 1] *= y;
                }
                Op::ModConst(k) => {
                    if sp == 0 || (is_bool & (1 << (sp - 1))) != 0 { return None; }
                    let Val::Number(y) = consts[k as usize] else { return None };
                    st[sp - 1] = js_rem(st[sp - 1], y);
                }
                Op::AddLocal(s) => {
                    if sp == 0 || (is_bool & (1 << (sp - 1))) != 0 { return None; }
                    st[sp - 1] += locals[s as usize];
                }
                Op::SubLocal(s) => {
                    if sp == 0 || (is_bool & (1 << (sp - 1))) != 0 { return None; }
                    st[sp - 1] -= locals[s as usize];
                }
                Op::MulLocal(s) => {
                    if sp == 0 || (is_bool & (1 << (sp - 1))) != 0 { return None; }
                    st[sp - 1] *= locals[s as usize];
                }
                Op::StrictEq => {
                    if sp < 2 || (is_bool & ((1 << (sp - 1)) | (1 << (sp - 2)))) != 0 { return None; }
                    sp -= 1;
                    st[sp - 1] = if st[sp - 1] == st[sp] { 1.0 } else { 0.0 };
                    is_bool |= 1 << (sp - 1);
                }
                Op::StrictNotEq => {
                    if sp < 2 || (is_bool & ((1 << (sp - 1)) | (1 << (sp - 2)))) != 0 { return None; }
                    sp -= 1;
                    st[sp - 1] = if st[sp - 1] != st[sp] { 1.0 } else { 0.0 };
                    is_bool |= 1 << (sp - 1);
                }
                Op::Lt => {
                    if sp < 2 || (is_bool & ((1 << (sp - 1)) | (1 << (sp - 2)))) != 0 { return None; }
                    sp -= 1;
                    st[sp - 1] = if st[sp - 1] < st[sp] { 1.0 } else { 0.0 };
                    is_bool |= 1 << (sp - 1);
                }
                Op::Gt => {
                    if sp < 2 || (is_bool & ((1 << (sp - 1)) | (1 << (sp - 2)))) != 0 { return None; }
                    sp -= 1;
                    st[sp - 1] = if st[sp - 1] > st[sp] { 1.0 } else { 0.0 };
                    is_bool |= 1 << (sp - 1);
                }
                Op::LtEq => {
                    if sp < 2 || (is_bool & ((1 << (sp - 1)) | (1 << (sp - 2)))) != 0 { return None; }
                    sp -= 1;
                    st[sp - 1] = if st[sp - 1] <= st[sp] { 1.0 } else { 0.0 };
                    is_bool |= 1 << (sp - 1);
                }
                Op::GtEq => {
                    if sp < 2 || (is_bool & ((1 << (sp - 1)) | (1 << (sp - 2)))) != 0 { return None; }
                    sp -= 1;
                    st[sp - 1] = if st[sp - 1] >= st[sp] { 1.0 } else { 0.0 };
                    is_bool |= 1 << (sp - 1);
                }
                Op::Neg => {
                    if sp == 0 || (is_bool & (1 << (sp - 1))) != 0 { return None; }
                    st[sp - 1] = -st[sp - 1];
                }
                Op::Not => {
                    if sp == 0 { return None; }
                    let idx = sp - 1;
                    let falsy = if (is_bool & (1 << idx)) != 0 {
                        st[idx] == 0.0
                    } else {
                        st[idx] == 0.0 || st[idx].is_nan()
                    };
                    st[idx] = if falsy { 1.0 } else { 0.0 };
                    is_bool |= 1 << idx;
                }
                _ => return None,
            }
        }
        Some(Val::Undefined)
    }

    /// Runs a pure numeric/boolean leaf callback without borrowing `&mut self` (only `&code`,
    /// `&consts`, and scalar args). Returns `Some(val)` on success or `None` if a slow/general
    /// coercion path is needed so the caller can fall back cleanly to `eval_pure_leaf`.
    #[inline(never)]
    pub(crate) fn eval_pure_leaf_stateless(code: &FunctionCode, args: &[Val]) -> Option<Val> {
        if code.nlocals > 4 || code.leaf_max_stack > 8 {
            return None;
        }
        let ops = &code.code;
        let consts = &code.consts;
        let mut locals = [const { Val::Undefined }; 4];
        let mut st = [const { Val::Undefined }; 8];
        let mut sp: usize = 0;
        let mut ip: usize = 0;
        while ip < ops.len() {
            let op = ops[ip];
            ip += 1;
            match op {
                Op::Const(i) => {
                    match &consts[i as usize] {
                        Val::Number(n) => st[sp] = Val::Number(*n),
                        Val::Bool(b) => st[sp] = Val::Bool(*b),
                        Val::Undefined => st[sp] = Val::Undefined,
                        Val::Null => st[sp] = Val::Null,
                        _ => return None,
                    }
                    sp += 1;
                }
                Op::Undefined => { st[sp] = Val::Undefined; sp += 1; }
                Op::Null => { st[sp] = Val::Null; sp += 1; }
                Op::True => { st[sp] = Val::Bool(true); sp += 1; }
                Op::False => { st[sp] = Val::Bool(false); sp += 1; }
                Op::Pop => {
                    if sp > 0 {
                        sp -= 1;
                        st[sp] = Val::Undefined;
                    }
                }
                Op::Dup => {
                    st[sp] = if sp > 0 {
                        match st[sp - 1] {
                            Val::Number(n) => Val::Number(n),
                            Val::Bool(b) => Val::Bool(b),
                            Val::Undefined => Val::Undefined,
                            Val::Null => Val::Null,
                            _ => return None,
                        }
                    } else {
                        Val::Undefined
                    };
                    sp += 1;
                }
                Op::LoadArg(i) => {
                    st[sp] = match args.get(i as usize) {
                        Some(Val::Number(n)) => Val::Number(*n),
                        Some(Val::Bool(b)) => Val::Bool(*b),
                        Some(Val::Undefined) | None => Val::Undefined,
                        Some(Val::Null) => Val::Null,
                        _ => return None,
                    };
                    sp += 1;
                }
                Op::ArgToLocal { arg, slot } => {
                    locals[slot as usize] = match args.get(arg as usize) {
                        Some(Val::Number(n)) => Val::Number(*n),
                        Some(Val::Bool(b)) => Val::Bool(*b),
                        Some(Val::Undefined) | None => Val::Undefined,
                        Some(Val::Null) => Val::Null,
                        _ => return None,
                    };
                }
                Op::StrictEqNull | Op::StrictNotEqNull => {
                    if sp == 0 {
                        return None;
                    }
                    let is_null = matches!(st[sp - 1], Val::Null);
                    st[sp - 1] = Val::Bool(is_null == matches!(op, Op::StrictEqNull));
                }
                Op::EqNull | Op::NotEqNull => {
                    if sp == 0 {
                        return None;
                    }
                    let eq = match st[sp - 1] {
                        Val::Undefined | Val::Null => true,
                        Val::Number(_) | Val::Bool(_) => false,
                        _ => return None,
                    };
                    st[sp - 1] = Val::Bool(if matches!(op, Op::EqNull) { eq } else { !eq });
                }
                Op::LoadLocal(i) => {
                    st[sp] = match locals[i as usize] {
                        Val::Number(n) => Val::Number(n),
                        Val::Bool(b) => Val::Bool(b),
                        Val::Undefined => Val::Undefined,
                        Val::Null => Val::Null,
                        _ => return None,
                    };
                    sp += 1;
                }
                Op::StoreLocal(i) => {
                    if sp > 0 {
                        locals[i as usize] = match st[sp - 1] {
                            Val::Number(n) => Val::Number(n),
                            Val::Bool(b) => Val::Bool(b),
                            Val::Undefined => Val::Undefined,
                            Val::Null => Val::Null,
                            _ => return None,
                        };
                    }
                }
                Op::StorePopLocal(i) => {
                    if sp > 0 {
                        sp -= 1;
                        locals[i as usize] = std::mem::replace(&mut st[sp], Val::Undefined);
                    }
                }
                Op::ReturnUndefined => return Some(Val::Undefined),
                Op::Return => {
                    return Some(if sp > 0 {
                        std::mem::replace(&mut st[sp - 1], Val::Undefined)
                    } else {
                        Val::Undefined
                    });
                }
                Op::Add => {
                    if sp < 2 { return None; }
                    sp -= 1;
                    let Val::Number(y) = st[sp] else { return None; };
                    let Val::Number(x) = &mut st[sp - 1] else { return None; };
                    *x += y;
                }
                Op::Sub => {
                    if sp < 2 { return None; }
                    sp -= 1;
                    let Val::Number(y) = st[sp] else { return None; };
                    let Val::Number(x) = &mut st[sp - 1] else { return None; };
                    *x -= y;
                }
                Op::Mul => {
                    if sp < 2 { return None; }
                    sp -= 1;
                    let Val::Number(y) = st[sp] else { return None; };
                    let Val::Number(x) = &mut st[sp - 1] else { return None; };
                    *x *= y;
                }
                Op::Div => {
                    if sp < 2 { return None; }
                    sp -= 1;
                    let Val::Number(y) = st[sp] else { return None; };
                    let Val::Number(x) = &mut st[sp - 1] else { return None; };
                    *x /= y;
                }
                Op::Mod => {
                    if sp < 2 { return None; }
                    sp -= 1;
                    let Val::Number(y) = st[sp] else { return None; };
                    let Val::Number(x) = &mut st[sp - 1] else { return None; };
                    *x = js_rem(*x, y);
                }
                Op::AddConst(k) => {
                    let (Some(Val::Number(x)), Val::Number(y)) = (st[..sp].last_mut(), &consts[k as usize]) else { return None; };
                    *x += *y;
                }
                Op::SubConst(k) => {
                    let (Some(Val::Number(x)), Val::Number(y)) = (st[..sp].last_mut(), &consts[k as usize]) else { return None; };
                    *x -= *y;
                }
                Op::MulConst(k) => {
                    let (Some(Val::Number(x)), Val::Number(y)) = (st[..sp].last_mut(), &consts[k as usize]) else { return None; };
                    *x *= *y;
                }
                Op::ModConst(k) => {
                    let (Some(Val::Number(x)), Val::Number(y)) = (st[..sp].last_mut(), &consts[k as usize]) else { return None; };
                    *x = js_rem(*x, *y);
                }
                Op::BitAndConst(k) => {
                    let (Some(Val::Number(x)), Val::Number(y)) = (st[..sp].last_mut(), &consts[k as usize]) else { return None; };
                    *x = (to_int32(*x) & to_int32(*y)) as f64;
                }
                Op::AddLocal(s) => {
                    let (Some(Val::Number(x)), Val::Number(y)) = (st[..sp].last_mut(), &locals[s as usize]) else { return None; };
                    *x += *y;
                }
                Op::SubLocal(s) => {
                    let (Some(Val::Number(x)), Val::Number(y)) = (st[..sp].last_mut(), &locals[s as usize]) else { return None; };
                    *x -= *y;
                }
                Op::MulLocal(s) => {
                    let (Some(Val::Number(x)), Val::Number(y)) = (st[..sp].last_mut(), &locals[s as usize]) else { return None; };
                    *x *= *y;
                }
                Op::StrictEq => {
                    if sp < 2 { return None; }
                    sp -= 1;
                    let eq = match (&st[sp - 1], &st[sp]) {
                        (Val::Number(x), Val::Number(y)) => *x == *y,
                        (Val::Bool(x), Val::Bool(y)) => *x == *y,
                        (Val::Undefined, Val::Undefined) | (Val::Null, Val::Null) => true,
                        (Val::Number(_) | Val::Bool(_) | Val::Undefined | Val::Null, _) => false,
                        _ => return None,
                    };
                    st[sp - 1] = Val::Bool(eq);
                }
                Op::StrictNotEq => {
                    if sp < 2 { return None; }
                    sp -= 1;
                    let eq = match (&st[sp - 1], &st[sp]) {
                        (Val::Number(x), Val::Number(y)) => *x == *y,
                        (Val::Bool(x), Val::Bool(y)) => *x == *y,
                        (Val::Undefined, Val::Undefined) | (Val::Null, Val::Null) => true,
                        (Val::Number(_) | Val::Bool(_) | Val::Undefined | Val::Null, _) => false,
                        _ => return None,
                    };
                    st[sp - 1] = Val::Bool(!eq);
                }
                Op::Lt => {
                    if sp < 2 { return None; }
                    sp -= 1;
                    let (Val::Number(x), Val::Number(y)) = (&st[sp - 1], &st[sp]) else { return None; };
                    st[sp - 1] = Val::Bool(*x < *y);
                }
                Op::Gt => {
                    if sp < 2 { return None; }
                    sp -= 1;
                    let (Val::Number(x), Val::Number(y)) = (&st[sp - 1], &st[sp]) else { return None; };
                    st[sp - 1] = Val::Bool(*x > *y);
                }
                Op::LtEq => {
                    if sp < 2 { return None; }
                    sp -= 1;
                    let (Val::Number(x), Val::Number(y)) = (&st[sp - 1], &st[sp]) else { return None; };
                    st[sp - 1] = Val::Bool(*x <= *y);
                }
                Op::GtEq => {
                    if sp < 2 { return None; }
                    sp -= 1;
                    let (Val::Number(x), Val::Number(y)) = (&st[sp - 1], &st[sp]) else { return None; };
                    st[sp - 1] = Val::Bool(*x >= *y);
                }
                Op::Neg => {
                    let Some(Val::Number(n)) = st[..sp].last_mut() else { return None; };
                    *n = -*n;
                }
                Op::Not => {
                    if sp > 0 { st[sp - 1] = Val::Bool(!st[sp - 1].truthy()); }
                }
                Op::Jump(t) => ip = t as usize,
                Op::JumpIfFalse(t) => {
                    if sp == 0 { return None; }
                    sp -= 1;
                    if !st[sp].truthy() { ip = t as usize; }
                }
                Op::JumpIfTrue(t) => {
                    if sp == 0 { return None; }
                    sp -= 1;
                    if st[sp].truthy() { ip = t as usize; }
                }
                _ => return None,
            }
        }
        Some(Val::Undefined)
    }

    pub(crate) fn call_with_buf_v(&mut self, callee: &Val, this: Val, args: Vec<Val>) -> Result<Val, Val> {
        let callee = callee.clone();
        self.with_native_depth(|vm| vm.prepare_call(callee, this, args, true))
    }

    /// Sets up `new callee(...args)`. Script constructors get a frame (returns None).
    fn prepare_construct(&mut self, callee: Val, args: Vec<Val>, new_target: ObjRef, stop: bool) -> Result<Option<Val>, Val> {
        let not_ctor = |vm: &mut Vm, v: &Val| {
            let s = vm.display_v(v);
            Err(vm.type_error_v(&format!("{s} is not a constructor")))
        };
        let Val::Object(f) = callee else {
            return not_ctor(self, &callee);
        };
        if let ObjectKind::Closure { code, .. } = &self.heap.get(f).kind
            && code.lazy.is_some()
        {
            self.ensure_compiled(f)?;
        }
        match &self.heap.get(f).kind {
            ObjectKind::Closure { code, ctx, home, field_init, .. } if code.is_constructor => {
                let code = code.clone();
                let ctx = *ctx;
                let home = *home;
                let field_init = *field_init;
                if code.is_derived_constructor {
                    self.push_frame(code, ctx, Val::Empty, args, Some(f), home, Some(new_target), None, None, stop)?;
                } else {
                    let proto = match self.heap.get_prop_slot(new_target, "prototype") {
                        Some((_, a, Slot::Data(Val::Object(p)))) if !a.is_accessor => *p,
                        Some((_, a, Slot::Data(_))) if !a.is_accessor => {
                            let op = self.realm.object_proto;
                            self.intrinsic_in_realm_of(new_target, op)?
                        }
                        _ => match self.get_v(&Val::Object(new_target), "prototype")? {
                            Val::Object(p) => p,
                            _ => {
                                let op = self.realm.object_proto;
                                self.intrinsic_in_realm_of(new_target, op)?
                            }
                        },
                    };
                    let this = self.heap.alloc(Object::new(Some(proto), ObjectKind::Ordinary));
                    if let Some(init_fn) = field_init {
                        self.call_v(&Val::Object(init_fn), Val::Object(this), &[])?;
                    }
                    self.push_frame(code, ctx, Val::Object(this), args, Some(f), home, Some(new_target), Some(this), None, stop)?;
                }
                Ok(None)
            }
            ObjectKind::Native { f: native, ctor: true } => {
                let native = *native;
                let realm = self.heap.get(f).realm;
                let prev = self.heap.cur_realm;
                if realm != prev {
                    self.enter_realm(realm);
                }
                let res = native(self, Val::Undefined, &args, Some(new_target));
                if realm != prev {
                    self.enter_realm(prev);
                }
                self.recycle_args(args);
                Ok(Some(res?))
            }
            ObjectKind::HostFn { f: host_fn, ctor: true } => {
                let host_fn = host_fn.0.clone();
                let realm = self.heap.get(f).realm;
                let prev = self.heap.cur_realm;
                self.restore_realm(realm);
                let res = self.invoke_host_fn(host_fn, Val::Undefined, args, Some(new_target));
                self.restore_realm(prev);
                Ok(Some(res?))
            }
            ObjectKind::Bound { .. } => {
                let (target, _, all) = self.unwrap_bound_chain(f, args);
                // new.target pointing at any function of the chain becomes the final target.
                let nt = if self.bound_chain_contains(f, new_target) { target } else { new_target };
                self.prepare_construct(Val::Object(target), all, nt, stop)
            }
            ObjectKind::Proxy(_) => {
                let (target, handler, trap) = self.proxy_trap_v(f, "construct")?;
                if let Some(trap_fn) = trap {
                    let args_arr = self.new_array_v(args);
                    let res = self.call_v(
                        &trap_fn,
                        Val::Object(handler),
                        &[Val::Object(target), args_arr, Val::Object(new_target)],
                    )?;
                    if !matches!(res, Val::Object(_)) {
                        return Err(self.type_error_v("'construct' on proxy: trap returned non-object"));
                    }
                    Ok(Some(res))
                } else {
                    // Construct(target, args, newTarget): newTarget stays the proxy, so the
                    // new object's prototype is read through the proxy's `get` trap.
                    self.prepare_construct(Val::Object(target), args, new_target, stop)
                }
            }
            _ => not_ctor(self, &callee),
        }
    }

    /// IsConstructor(v): whether `v` has a [[Construct]] internal method.
    pub(crate) fn is_constructor_v(&self, v: &Val) -> bool {
        let Val::Object(mut o) = *v else { return false };
        for _ in 0..10_000 {
            match &self.heap.get(o).kind {
                ObjectKind::Closure { code, .. } => return code.is_constructor,
                ObjectKind::Native { ctor, .. } => return *ctor,
                ObjectKind::HostFn { ctor, .. } => return *ctor,
                ObjectKind::Bound { target, .. } => o = *target,
                ObjectKind::Proxy(pd) => o = pd.target,
                _ => return false,
            }
        }
        false
    }

    /// IsArray(v): true for Array exotic objects, looking through (non-revoked) proxies.
    pub(crate) fn is_array_v(&mut self, v: &Val) -> Result<bool, Val> {
        let Val::Object(mut o) = *v else { return Ok(false) };
        loop {
            match &self.heap.get(o).kind {
                ObjectKind::Array(_) | ObjectKind::SparseArray(_) => return Ok(true),
                ObjectKind::Proxy(pd) => {
                    if pd.revoked.get() {
                        return Err(self.type_error_v("Cannot perform 'IsArray' on a proxy that has been revoked"));
                    }
                    o = pd.target;
                }
                _ => return Ok(false),
            }
        }
    }

    pub(crate) fn construct_v(&mut self, callee: &Val, args: &[Val]) -> Result<Val, Val> {
        self.construct_with_new_target_v(callee, args, None)
    }

    pub(crate) fn construct_with_new_target_v(
        &mut self,
        callee: &Val,
        args: &[Val],
        new_target: Option<ObjRef>,
    ) -> Result<Val, Val> {
        let Some(callee_obj) = callee.as_object() else {
            let s = self.display_v(callee);
            return Err(self.type_error_v(&format!("{s} is not a constructor")));
        };
        let nt = new_target.unwrap_or(callee_obj);
        let callee = callee.clone();
        let args = args.to_vec();
        self.with_native_depth(|vm| vm.prepare_construct(callee, args, nt, true))
    }

    /// Runs until the frame that started this run returns, unwinding exceptions.
    pub(crate) fn run(&mut self) -> Result<Val, Val> {
        self.run_inner(None)
    }

    fn run_with_throw(&mut self, initial_err: Val) -> Result<Val, Val> {
        self.run_inner(Some(initial_err))
    }

    fn run_inner(&mut self, mut pending_err: Option<Val>) -> Result<Val, Val> {
        if self.native_depth == 0 {
            self.outer_stack_base = stack_marker();
        }
        loop {
            let err = match pending_err.take() {
                Some(e) => e,
                None => match self.step_loop() {
                    Ok(v) => return Ok(v),
                    Err(e) => e,
                },
            };
            if !self.terminating
                && let Val::Object(o) = err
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
                self.restore_realm(f.saved_realm);
                self.stack.truncate(Self::frame_pop_to(&f));
                if f.args.capacity() > 0 && self.args_pool.len() < 64 {
                    f.args.clear();
                    self.args_pool.push(f.args);
                }
                if let Some(gen_obj) = f.generator {
                    let (async_p, active_p, is_async_gen) = self.complete_generator(gen_obj);
                    if is_async_gen {
                        if let Some(p) = active_p {
                            self.reject_promise_v(p, err);
                            self.async_gen_drain_done(gen_obj);
                            return Ok(Val::Object(p));
                        }
                    } else if let Some(p) = async_p {
                        self.reject_promise_v(p, err);
                        return Ok(Val::Object(p));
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

    fn take_call_args(&mut self, argc: usize) -> Vec<Val> {
        let at = self.stack.len() - argc;
        if argc == 0 {
            return Vec::new();
        }
        let mut args = self.args_pool.pop().unwrap_or_else(|| Vec::with_capacity(argc));
        args.extend(self.stack.drain(at..));
        args
    }

    /// Returns a buffer from [`Vm::take_args_buf`] to the pool.
    pub(crate) fn recycle_buf(&mut self, buf: Vec<Val>) {
        self.recycle_args(buf);
    }

    fn recycle_args(&mut self, mut args: Vec<Val>) {
        if args.capacity() > 0 && self.args_pool.len() < 64 {
            args.clear();
            self.args_pool.push(args);
        }
    }

    fn step_loop(&mut self) -> Result<Val, Val> {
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
                                let iter_res = self.make_iter_result_v(val, false);
                                self.resolve_promise_v(p, iter_res)?;
                                self.async_gen_pump(g);
                                return Ok(Val::Object(p));
                            }
                        }
                        return Ok(Val::Undefined);
                    }
                    if std::mem::take(&mut self.yield_raw) {
                        return Ok(val);
                    }
                    return Ok(self.make_iter_result_v(val, false));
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
                    return Ok(ret_p.map(Val::Object).unwrap_or(Val::Undefined));
                }
            }
        }
    }

    fn suspend_current_frame(&mut self) -> (Option<ObjRef>, Option<ObjRef>, Option<ObjRef>, bool) {
        let frame = self.frames.pop().expect("frame");
        // Generator and async bodies always own their arguments.
        debug_assert!(frame.stack_argc.is_none());
        self.restore_realm(frame.saved_realm);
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
            this_cell: frame.this_cell,
            handlers,
            saved_stack: Vec::new(),
        };
        let gen_obj = frame.generator;
        let mut async_promise = None;
        let mut active_promise = None;
        let mut is_async_gen = false;
        if let Some(g) = gen_obj
            && let ObjectKind::Generator(gd) = &mut self.heap.get_mut(g).kind
        {
            let mut stack_buf = std::mem::take(&mut gd.stack_buf);
            stack_buf.clear();
            stack_buf.extend(self.stack.drain(frame.base..));
            gd.state = GenState::SuspendedYield;
            let mut saved = saved;
            saved.saved_stack = stack_buf;
            gd.frame = Some(saved);
            async_promise = gd.async_promise;
            active_promise = gd.active_promise;
            is_async_gen = gd.is_async_gen;
        } else {
            self.stack.truncate(frame.base);
            let _ = saved;
        }
        (gen_obj, async_promise, active_promise, is_async_gen)
    }

    #[inline(never)]
    fn complete_generator(&mut self, gen_obj: ObjRef) -> (Option<ObjRef>, Option<ObjRef>, bool) {
        if let ObjectKind::Generator(gd) = &mut self.heap.get_mut(gen_obj).kind {
            gd.state = GenState::Completed;
            gd.frame = None;
            let active = gd.active_promise.take();
            return (gd.async_promise, active, gd.is_async_gen);
        }
        (None, None, false)
    }

    pub(crate) fn async_gen_enqueue_v(&mut self, gen_obj: ObjRef, kind: GenResume, arg: Val) -> ObjRef {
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

    #[inline(never)]
    pub(crate) fn async_gen_drain_done(&mut self, gen_obj: ObjRef) {
        let queued: Vec<AsyncGenRequest> = match &mut self.heap.get_mut(gen_obj).kind {
            ObjectKind::Generator(gd) => gd.async_queue.drain(..).collect(),
            _ => return,
        };
        for req in queued {
            match req.kind {
                1 => self.reject_promise_v(req.promise, req.arg),
                2 => {
                    let r = self.make_iter_result_v(req.arg, true);
                    let _ = self.resolve_promise_v(req.promise, r);
                }
                _ => {
                    let r = self.make_iter_result_v(Val::Undefined, true);
                    let _ = self.resolve_promise_v(req.promise, r);
                }
            }
        }
    }

    pub(crate) fn async_gen_pump(&mut self, gen_obj: ObjRef) {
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
                    1 => self.reject_promise_v(req.promise, req.arg),
                    2 => {
                        if let Ok(resolved) = self.promise_resolve_value(req.arg) {
                            let wrap = self.heap.alloc(Object::new(
                                Some(self.realm.function_proto),
                                ObjectKind::PromiseHelper(PromiseHelperKind::WrapIterResult(true)),
                            ));
                            self.attach_promise_reaction(
                                resolved,
                                PromiseReaction {
                                    on_fulfilled: Some(Val::Object(wrap)),
                                    on_rejected: None,
                                    next: Some(Capability::Native(req.promise)),
                                    async_resume: None,
                                },
                            );
                        }
                    }
                    _ => {
                        let r = self.make_iter_result_v(Val::Undefined, true);
                        let _ = self.resolve_promise_v(req.promise, r);
                    }
                }
                continue;
            }
            if req.kind == 2
                && state == GenState::SuspendedYield
                && let ObjectKind::Generator(gd) = &self.heap.get(gen_obj).kind
                && gd.frame.as_ref().is_some_and(|f| {
                    matches!(f.code.code.get(f.ip), Some(Op::GenReturnCheck(_) | Op::YieldStarResume { .. }))
                })
            {
                // A `finally` (or a delegated iterator) is in the way: await the value,
                // then resume the body with the return completion.
                if let ObjectKind::Generator(gd) = &mut self.heap.get_mut(gen_obj).kind {
                    gd.active_promise = Some(req.promise);
                }
                self.async_gen_return_at_yield(gen_obj, req.arg);
                return;
            }
            if req.kind == 2 {
                self.complete_generator(gen_obj);
                if let Ok(resolved) = self.promise_resolve_value(req.arg) {
                    let wrap = self.heap.alloc(Object::new(
                        Some(self.realm.function_proto),
                        ObjectKind::PromiseHelper(PromiseHelperKind::WrapIterResult(true)),
                    ));
                    self.attach_promise_reaction(
                        resolved,
                        PromiseReaction {
                            on_fulfilled: Some(Val::Object(wrap)),
                            on_rejected: None,
                            next: Some(Capability::Native(req.promise)),
                            async_resume: None,
                        },
                    );
                }
                continue;
            }
            if let ObjectKind::Generator(gd) = &mut self.heap.get_mut(gen_obj).kind {
                gd.active_promise = Some(req.promise);
            }
            let resume_kind = if req.kind == 1 { GenResume::Throw } else { GenResume::Next };
            if let Err(e) = self.resume_generator_v(gen_obj, resume_kind, req.arg) {
                if let ObjectKind::Generator(gd) = &mut self.heap.get_mut(gen_obj).kind {
                    gd.active_promise = None;
                }
                self.reject_promise_v(req.promise, e);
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

    #[inline]
    pub(crate) fn make_iter_result_v(&mut self, value: Val, done: bool) -> Val {
        let mut o = Object::new(Some(self.realm.object_proto), ObjectKind::Ordinary);
        o.shape = self.realm.iter_result_shape;
        o.slots = vec![Slot::Data(value), Slot::Data(Val::Bool(done))];
        Val::Object(self.heap.alloc(o))
    }

    pub(crate) fn resume_generator_v(&mut self, gen_obj: ObjRef, kind: GenResume, arg: Val) -> Result<Val, Val> {
        // Resuming re-enters the interpreter on the Rust stack (`yield*` delegation nests
        // one level per generator), so it shares the native re-entry budget.
        if self.native_depth >= MAX_NATIVE_DEPTH || self.native_stack_exhausted() {
            return Err(self.range_error_v("Maximum call stack size exceeded"));
        }
        self.native_depth += 1;
        let res = self.resume_generator_inner(gen_obj, kind, arg);
        self.native_depth -= 1;
        res
    }

    fn resume_generator_inner(&mut self, gen_obj: ObjRef, kind: GenResume, arg: Val) -> Result<Val, Val> {
        let (state, saved_frame, async_promise) = match &mut self.heap.get_mut(gen_obj).kind {
            ObjectKind::Generator(gd) => {
                let s = gd.state;
                let ap = gd.async_promise;
                if s == GenState::Executing {
                    return Err(self.type_error_v("Generator is already running"));
                }
                if s == GenState::Completed {
                    return match kind {
                        GenResume::Next => Ok(self.make_iter_result_v(Val::Undefined, true)),
                        GenResume::Return => Ok(self.make_iter_result_v(arg, true)),
                        GenResume::Throw => Err(arg),
                    };
                }
                if s == GenState::SuspendedStart && kind != GenResume::Next {
                    gd.state = GenState::Completed;
                    gd.frame = None;
                    return match kind {
                        GenResume::Return => Ok(self.make_iter_result_v(arg, true)),
                        GenResume::Throw => Err(arg),
                        GenResume::Next => unreachable!(),
                    };
                }
                if s == GenState::SuspendedYield
                    && kind == GenResume::Return
                    && !gd.frame.as_ref().is_some_and(|f| {
                        matches!(f.code.code.get(f.ip), Some(Op::GenReturnCheck(_) | Op::YieldStarResume { .. }))
                    })
                {
                    // Not inside a try statement: nothing runs before completing.
                    gd.state = GenState::Completed;
                    gd.frame = None;
                    return Ok(self.make_iter_result_v(arg, true));
                }
                gd.state = GenState::Executing;
                (s, gd.frame.take(), ap)
            }
            _ => return Err(self.type_error_v("Method Generator.prototype called on incompatible receiver")),
        };
        let Some(mut sf) = saved_frame else {
            return Ok(self.make_iter_result_v(Val::Undefined, true));
        };
        let _ = async_promise;
        let base = self.stack.len();
        self.stack.append(&mut sf.saved_stack);
        if let ObjectKind::Generator(gd) = &mut self.heap.get_mut(gen_obj).kind {
            gd.stack_buf = sf.saved_stack;
        }
        let handlers = sf
            .handlers
            .into_iter()
            .map(|h| Handler { target: h.target, stack_len: base + h.stack_offset, ctx: h.ctx })
            .collect();
        let saved_realm = self.heap.cur_realm;
        let own_realm = self.heap.get(sf.callee.unwrap_or(gen_obj)).realm;
        if own_realm != saved_realm {
            self.enter_realm(own_realm);
        }
        self.frames.push(Frame {
            code: sf.code,
            ip: sf.ip,
            base,
            this: sf.this,
            ctx: sf.ctx,
            args: sf.args,
            stack_argc: None,
            callee: sf.callee,
            home: sf.home,
            new_target: sf.new_target,
            this_cell: sf.this_cell,
            handlers,
            construct: None,
            generator: Some(gen_obj),
            stop: true,
            saved_realm,
        });
        if state == GenState::SuspendedYield
            && let Some(f) = self.frames.last()
            && matches!(f.code.code.get(f.ip), Some(Op::YieldStarResume { .. }))
        {
            // Suspended inside `yield*`: every resumption, throw and return included,
            // is handed to the delegation loop, which forwards it to the inner iterator.
            self.yield_star_kind = match kind {
                GenResume::Next => 0,
                GenResume::Throw => 1,
                GenResume::Return => 2,
            };
            self.stack.push(arg);
            return self.run();
        }
        match kind {
            GenResume::Next => {
                if state == GenState::SuspendedYield {
                    self.stack.push(arg);
                }
                self.run()
            }
            GenResume::Throw => self.run_with_throw(arg),
            GenResume::Return => {
                // Resume at the yield's GenReturnCheck, which takes the return path.
                self.gen_return_pending = true;
                self.stack.push(arg);
                self.run()
            }
        }
    }

    // -----------------------------------------------------------------------
    // Promises and Microtask Job Queue

    pub fn new_promise(&mut self, proto: Option<ObjRef>) -> ObjRef {
        let p = proto.unwrap_or(self.realm.promise_proto);
        self.heap.alloc(Object::new(
            Some(p),
            ObjectKind::Promise(PromiseData {
                handled: false,
                state: PromiseState::Pending,
                value: Val::Undefined,
                reactions: Vec::new(),
            }),
        ))
    }

    /// Allocates an anonymous built-in function object (`length` = `len`, `name` = "").
    pub(crate) fn alloc_builtin_fn(&mut self, kind: ObjectKind, len: u32) -> ObjRef {
        let name = Val::String(Rc::clone(&self.empty_str));
        if self.builtin_fn_shape != 0 {
            let mut obj = Object::new(Some(self.realm.function_proto), kind);
            obj.shape = crate::heap::ShapeId(self.builtin_fn_shape);
            obj.slots = vec![Slot::Data(Val::Number(f64::from(len))), Slot::Data(name)];
            return self.heap.alloc(obj);
        }
        let o = self.heap.alloc(Object::new(Some(self.realm.function_proto), kind));
        let ro = |v| Property { slot: Slot::Data(v), enumerable: false, writable: false, configurable: true };
        self.heap.insert_prop(o, Rc::from("length"), ro(Val::Number(f64::from(len))));
        self.heap.insert_prop(o, Rc::from("name"), ro(name));
        let shape = self.heap.get(o).shape;
        if shape != crate::heap::DICT_SHAPE && self.heap.get(o).slots.len() == 2 {
            self.builtin_fn_shape = shape.0;
        }
        o
    }

    /// CreateResolvingFunctions (§27.2.1.3).
    pub(crate) fn make_promise_resolvers(&mut self, promise: ObjRef) -> (Val, Val) {
        let settled = Rc::new(Cell::new(false));
        let res = self.alloc_builtin_fn(ObjectKind::PromiseResolver { promise, reject: false, settled: Rc::clone(&settled) }, 1);
        let rej = self.alloc_builtin_fn(ObjectKind::PromiseResolver { promise, reject: true, settled }, 1);
        (Val::Object(res), Val::Object(rej))
    }

    /// The promise resolve functions' steps after the already-resolved check (§27.2.1.3.2).
    #[inline(never)]
    pub(crate) fn resolve_promise_v(&mut self, promise: ObjRef, val: Val) -> Result<(), Val> {
        if let Val::Object(o) = val {
            if o == promise {
                let e = self.type_error_v("Chaining cycle detected for promise");
                self.reject_promise_v(promise, e);
                return Ok(());
            }
            let thenable = Val::Object(o);
            let then = match self.inherited_data(&thenable, "then", 1) {
                Some(t) => Ok(t),
                None => self.get_v(&thenable, "then"),
            };
            match then {
                Ok(then) if self.is_callable_v(&then) => {
                    self.jobs.push_back(Job::ResolveThenable { promise, thenable, then });
                    return Ok(());
                }
                Err(e) => {
                    if self.terminating {
                        return Err(e);
                    }
                    self.reject_promise_v(promise, e);
                    return Ok(());
                }
                _ => {}
            }
        }
        self.fulfill_promise_v(promise, val);
        Ok(())
    }

    /// FulfillPromise (§27.2.1.4).
    fn fulfill_promise_v(&mut self, promise: ObjRef, val: Val) {
        let reactions = match &mut self.heap.get_mut(promise).kind {
            ObjectKind::Promise(pd) if pd.state == PromiseState::Pending => {
                pd.state = PromiseState::Fulfilled;
                pd.value = val.clone();
                std::mem::take(&mut pd.reactions)
            }
            _ => return,
        };
        for r in reactions {
            self.jobs.push_back(Job::PromiseReaction { reaction: r, fulfilled: true, value: val.clone() });
        }
    }

    /// RejectPromise (§27.2.1.7).
    pub(crate) fn reject_promise_v(&mut self, promise: ObjRef, err: Val) {
        let reactions = match &mut self.heap.get_mut(promise).kind {
            ObjectKind::Promise(pd) if pd.state == PromiseState::Pending => {
                pd.state = PromiseState::Rejected;
                pd.value = err.clone();
                if !pd.handled && self.pending_rejections.len() < 256 {
                    self.pending_rejections.push(promise);
                }
                std::mem::take(&mut pd.reactions)
            }
            _ => return,
        };
        for r in reactions {
            self.jobs.push_back(Job::PromiseReaction { reaction: r, fulfilled: false, value: err.clone() });
        }
    }

    pub(crate) fn attach_promise_reaction(&mut self, promise: ObjRef, reaction: PromiseReaction) {
        let settled = match &mut self.heap.get_mut(promise).kind {
            ObjectKind::Promise(pd) => {
                pd.handled = true;
                match pd.state {
                    PromiseState::Pending => {
                        pd.reactions.push(reaction);
                        return;
                    }
                    PromiseState::Fulfilled => (true, pd.value.clone()),
                    PromiseState::Rejected => (false, pd.value.clone()),
                }
            }
            _ => return,
        };
        self.jobs.push_back(Job::PromiseReaction { reaction, fulfilled: settled.0, value: settled.1 });
    }

    /// PromiseResolve(%Promise%, x) (§27.2.4.7.1).
    pub(crate) fn promise_resolve_value(&mut self, val: Val) -> Result<ObjRef, Val> {
        if let Val::Object(o) = val
            && matches!(self.heap.get(o).kind, ObjectKind::Promise(_))
        {
            let c = match self.inherited_data(&val, "constructor", 0) {
                Some(c) => c,
                None => self.get_v(&val, "constructor")?,
            };
            if matches!(c, Val::Object(co) if co == self.realm.promise_ctor) {
                return Ok(o);
            }
        }
        let p = self.new_promise(None);
        self.resolve_promise_v(p, val)?;
        Ok(p)
    }

    /// PromiseResolve(C, x) (§27.2.4.7.1) for any constructor `C`.
    pub(crate) fn promise_resolve_with(&mut self, c: &Val, x: Val) -> Result<Val, Val> {
        if let Val::Object(o) = x
            && matches!(self.heap.get(o).kind, ObjectKind::Promise(_))
        {
            let xc = match self.inherited_data(&x, "constructor", 0) {
                Some(c) => c,
                None => self.get_v(&x, "constructor")?,
            };
            if val_same_value(&xc, c) {
                return Ok(x);
            }
        }
        let cap = self.new_promise_capability(c)?;
        self.cap_resolve(&cap, x)?;
        Ok(cap.promise_val())
    }

    /// PerformPromiseThen (§27.2.5.4.1).
    pub(crate) fn perform_promise_then(&mut self, promise: ObjRef, on_fulfilled: Option<Val>, on_rejected: Option<Val>, cap: Option<Capability>) {
        self.attach_promise_reaction(promise, PromiseReaction { on_fulfilled, on_rejected, next: cap, async_resume: None });
    }

    /// `o[key]` without a generic lookup, when `o` is a promise, array, regexp or ordinary object
    /// without its own `key` and its prototype holds `key` as a data property. `which`
    /// picks the cache entry, one per key.
    pub(crate) fn inherited_data(&mut self, o: &Val, key: &str, which: usize) -> Option<Val> {
        let Val::Object(r) = *o else { return None };
        let obj = self.heap.get(r);
        if obj.shape == DICT_SHAPE || !matches!(obj.kind, ObjectKind::Promise(_) | ObjectKind::Ordinary | ObjectKind::Array(_) | ObjectKind::RegExp(_)) {
            return None;
        }
        let proto = obj.proto?;
        let own = obj.shape.0;
        let p = self.heap.get(proto);
        let pshape = p.shape.0;
        let (cs, cp, cps, slot) = self.inherited_lookup[which];
        if cs == own && cp == proto.0 && cps == pshape {
            return match &p.slots[slot as usize] {
                Slot::Data(v) => Some(v.clone()),
                Slot::Accessor { .. } => None,
            };
        }
        if pshape == DICT_SHAPE.0 || !matches!(p.kind, ObjectKind::Ordinary) {
            return None;
        }
        if self.heap.shapes[own as usize].lookup(key).is_some() {
            return None;
        }
        let (i, _) = self.heap.shapes[pshape as usize].lookup(key)?;
        let Slot::Data(v) = &p.slots[i as usize] else { return None };
        let v = v.clone();
        self.inherited_lookup[which] = (own, proto.0, pshape, i);
        Some(v)
    }

    /// SpeciesConstructor(o, default) (§7.3.22).
    pub(crate) fn species_constructor_v(&mut self, o: &Val, default: Val) -> Result<Val, Val> {
        let c = match self.inherited_data(o, "constructor", 0) {
            Some(c) => c,
            None => self.get_v(o, "constructor")?,
        };
        if c.is_undefined() {
            return Ok(default);
        }
        let Val::Object(co) = c else {
            return Err(self.type_error_v("object.constructor is not an object"));
        };
        // A built-in constructor whose @@species is still the original `return this` getter.
        let sp = if let Some(Property { slot: Slot::Accessor { get: Some(g), .. }, .. }) =
            self.heap.get(co).get_sym(self.realm.sym_species)
            && crate::builtins::is_species_identity(self, *g)
        {
            c
        } else {
            self.get_sym_v(&c, self.realm.sym_species)?
        };
        if sp.is_nullish() {
            return Ok(default);
        }
        if self.is_constructor_v(&sp) {
            return Ok(sp);
        }
        Err(self.type_error_v("object.constructor[Symbol.species] is not a constructor"))
    }

    /// NewPromiseCapability(C) (§27.2.1.5).
    pub(crate) fn new_promise_capability(&mut self, c: &Val) -> Result<Capability, Val> {
        if matches!(c, Val::Object(o) if *o == self.realm.promise_ctor) {
            return Ok(Capability::Native(self.new_promise(None)));
        }
        if !self.is_constructor_v(c) {
            return Err(self.type_error_v("Promise capability constructor is not a constructor"));
        }
        let slot = Rc::new(RefCell::new((Val::Undefined, Val::Undefined)));
        let executor = self.alloc_builtin_fn(ObjectKind::PromiseHelper(PromiseHelperKind::CapabilityExecutor(Rc::clone(&slot))), 2);
        let promise = self.construct_v(c, &[Val::Object(executor)])?;
        let (resolve, reject) = slot.borrow().clone();
        if !self.is_callable_v(&resolve) {
            return Err(self.type_error_v("Promise resolve function is not callable"));
        }
        if !self.is_callable_v(&reject) {
            return Err(self.type_error_v("Promise reject function is not callable"));
        }
        Ok(Capability::custom(promise, resolve, reject))
    }

    /// `(promise, resolve, reject)` of a capability, creating resolving functions for a
    /// native one.
    pub(crate) fn capability_fns(&mut self, cap: &Capability) -> (Val, Val, Val) {
        match cap {
            Capability::Native(p) => {
                let (res, rej) = self.make_promise_resolvers(*p);
                (Val::Object(*p), res, rej)
            }
            Capability::Custom(c) => (c.promise.clone(), c.resolve.clone(), c.reject.clone()),
        }
    }

    /// `Call(capability.[[Resolve]], undefined, « v »)`.
    pub(crate) fn cap_resolve(&mut self, cap: &Capability, v: Val) -> Result<(), Val> {
        match cap {
            Capability::Native(p) => self.resolve_promise_v(*p, v),
            Capability::Custom(c) => {
                let f = c.resolve.clone();
                self.call_v(&f, Val::Undefined, &[v]).map(|_| ())
            }
        }
    }

    /// `Call(capability.[[Reject]], undefined, « e »)`.
    pub(crate) fn cap_reject(&mut self, cap: &Capability, e: Val) -> Result<(), Val> {
        match cap {
            Capability::Native(p) => {
                self.reject_promise_v(*p, e);
                Ok(())
            }
            Capability::Custom(c) => {
                let f = c.reject.clone();
                self.call_v(&f, Val::Undefined, &[e]).map(|_| ())
            }
        }
    }

    /// Drains all queued microtasks (Promise reactions, `async`/`await`, `queueMicrotask`).
    /// Drains the job queue from the embedder's top level. A job that runs out of budget
    /// ends the drain, and the VM is left ready for the next script.
    pub fn run_jobs_toplevel(&mut self) -> Result<(), Value> {
        let r = self.run_jobs_gc_safe().map_err(Val::into_value);
        self.terminating = false;
        if self.jobs.is_empty() {
            self.flush_unhandled_rejections();
        }
        r
    }

    /// Moves rejections that are still unhandled once the microtask queue is empty into
    /// [`Vm::unhandled_rejections`], as browsers report "Uncaught (in promise)".
    fn flush_unhandled_rejections(&mut self) {
        for p in std::mem::take(&mut self.pending_rejections) {
            if let ObjectKind::Promise(pd) = &self.heap.get(p).kind
                && !pd.handled
                && self.unhandled_rejections.len() < 64
            {
                let v = pd.value.clone();
                self.unhandled_rejections.push(v.into_value());
            }
        }
    }

    /// [`Vm::run_jobs_v`] from a top level with no unrooted values: promise-driven code
    /// (callbacks with no loops) can then reclaim memory between jobs, as a browser's
    /// event loop does.
    fn run_jobs_gc_safe(&mut self) -> Result<(), Val> {
        let saved = std::mem::replace(&mut self.jobs_gc_safe, self.native_depth == 0);
        let r = self.run_jobs_v();
        self.jobs_gc_safe = saved;
        r
    }

    pub(crate) fn run_jobs_v(&mut self) -> Result<(), Val> {
        let r = self.drain_jobs_v();
        if self.jobs.is_empty() {
            // ClearKeptObjects (§9.11): the synchronous run and its jobs are over.
            self.kept_objects.clear();
        }
        r
    }

    fn drain_jobs_v(&mut self) -> Result<(), Val> {
        loop {
            // Between jobs every live value is in the queue or another root.
            if self.jobs_gc_safe && self.native_depth == 0 && self.heap.should_gc() {
                self.collect_garbage();
            }
            if self.jobs.is_empty() {
                break;
            }
            // Check before taking the job, so a stop leaves it queued.
            self.ticks += 1;
            if self.ticks & 255 == 0 {
                self.check_budget_v()?;
            }
            if self.jobs_slice_end.is_some_and(|end| Instant::now() >= end) {
                break;
            }
            let Some(job) = self.jobs.pop_front() else { break };
            match job {
                Job::Callback { func, this, args } => {
                    let _ = self.call_v(&func, this, &args);
                }
                Job::DynamicImport {
                    realm,
                    referrer,
                    specifier,
                    promise,
                    defer,
                    ty,
                } => {
                    let prev = self.heap.cur_realm;
                    self.enter_realm(realm);
                    let r = self.dynamic_import(referrer.as_deref(), &specifier, promise, defer, ty);
                    self.restore_realm(prev);
                    r?;
                }
                Job::ResolveThenable { promise, thenable, then } => {
                    let (res, rej) = self.make_promise_resolvers(promise);
                    if let Err(e) = self.call_v(&then, thenable, &[res, rej.clone()]) {
                        if self.terminating {
                            return Err(e);
                        }
                        let _ = self.call_v(&rej, Val::Undefined, &[e]);
                    }
                }
                Job::PromiseReaction { reaction, fulfilled, value } => {
                    if let Some(gen_obj) = reaction.async_resume {
                        let resume_kind = if fulfilled { GenResume::Next } else { GenResume::Throw };
                        let _ = self.resume_generator_v(gen_obj, resume_kind, value);
                        continue;
                    }
                    let handler = if fulfilled { reaction.on_fulfilled } else { reaction.on_rejected };
                    let outcome = match handler {
                        Some(h) if self.is_callable_v(&h) => self.call_v(&h, Val::Undefined, &[value]),
                        _ if fulfilled => Ok(value),
                        _ => Err(value),
                    };
                    if let Err(e) = &outcome
                        && self.terminating
                    {
                        return Err(e.clone());
                    }
                    let Some(cap) = reaction.next else { continue };
                    let r = match outcome {
                        Ok(v) => self.cap_resolve(&cap, v),
                        Err(e) => self.cap_reject(&cap, e),
                    };
                    if let Err(e) = r
                        && self.terminating
                    {
                        return Err(e);
                    }
                }
            }
        }
        Ok(())
    }

    fn run_promise_helper(&mut self, kind: PromiseHelperKind, args: &[Val]) -> Result<Val, Val> {
        let v = args.first().cloned().unwrap_or(Val::Undefined);
        match kind {
            PromiseHelperKind::Finally { on_finally, ctor, is_reject } => {
                let res = self.call_v(&on_finally, Val::Undefined, &[])?;
                let p = self.promise_resolve_with(&ctor, res)?;
                let cont_kind = if is_reject { PromiseHelperKind::ThrowValue(v) } else { PromiseHelperKind::ReturnValue(v) };
                let cont = self.alloc_builtin_fn(ObjectKind::PromiseHelper(cont_kind), 0);
                let then = self.get_v(&p, "then")?;
                self.call_v(&then, p, &[Val::Object(cont)])
            }
            PromiseHelperKind::ReturnValue(val) => Ok(val),
            PromiseHelperKind::ModuleAsync { module, rejected } => {
                if rejected {
                    self.async_module_rejected(module, v);
                } else {
                    self.async_module_fulfilled(module);
                }
                Ok(Val::Undefined)
            }
            PromiseHelperKind::ThrowValue(err) => Err(err),
            PromiseHelperKind::CapabilityExecutor(slot) => {
                let resolve = v;
                let reject = args.get(1).cloned().unwrap_or(Val::Undefined);
                {
                    let cur = slot.borrow();
                    if !cur.0.is_undefined() || !cur.1.is_undefined() {
                        drop(cur);
                        return Err(self.type_error_v("Promise executor has already been invoked with non-undefined arguments"));
                    }
                }
                *slot.borrow_mut() = (resolve, reject);
                Ok(Val::Undefined)
            }
            PromiseHelperKind::AllElement { index, values, remaining, cap, called, keys } => {
                if called.get() {
                    return Ok(Val::Undefined);
                }
                called.set(true);
                self.promise_list_set(values, index, v);
                self.combinator_element_done(&remaining, values, keys, &cap)?;
                Ok(Val::Undefined)
            }
            PromiseHelperKind::AllSettledElement { index, values, remaining, cap, called, is_reject, keys } => {
                if called.get() {
                    return Ok(Val::Undefined);
                }
                called.set(true);
                let entry = self.heap.alloc(Object::new(Some(self.realm.object_proto), ObjectKind::Ordinary));
                if is_reject {
                    self.define_v(entry, Rc::from("status"), Val::str("rejected"));
                    self.define_v(entry, Rc::from("reason"), v);
                } else {
                    self.define_v(entry, Rc::from("status"), Val::str("fulfilled"));
                    self.define_v(entry, Rc::from("value"), v);
                }
                self.promise_list_set(values, index, Val::Object(entry));
                self.combinator_element_done(&remaining, values, keys, &cap)?;
                Ok(Val::Undefined)
            }
            PromiseHelperKind::AnyReject { index, errors, remaining, cap, called } => {
                if called.get() {
                    return Ok(Val::Undefined);
                }
                called.set(true);
                self.promise_list_set(errors, index, v);
                let rem = remaining.get().saturating_sub(1);
                remaining.set(rem);
                if rem == 0 {
                    let err = self.make_aggregate_error_v(errors)?;
                    self.cap_reject(&cap, err)?;
                }
                Ok(Val::Undefined)
            }
            PromiseHelperKind::WrapIterResult(done) => Ok(self.make_iter_result_v(v, done)),
            PromiseHelperKind::AsyncDisposeStep { cap, rejected } => {
                crate::disposal::async_step_settled(self, cap, rejected, v);
                Ok(Val::Undefined)
            }
            PromiseHelperKind::CloseSyncIterator(iter) => {
                self.iter_close_on_throw_v(&iter);
                Err(v)
            }
            PromiseHelperKind::AsyncGenReturn { generator, rejected } => {
                self.async_gen_resume_settled(generator, rejected, v);
                Ok(Val::Undefined)
            }
            PromiseHelperKind::FromAsync { st, step, rejected } => {
                crate::builtins::from_async_resume(self, st, step, rejected, v);
                Ok(Val::Undefined)
            }
        }
    }

    /// Stores `v` at `index` of an internal promise-combinator list.
    pub(crate) fn promise_list_set(&mut self, list: ObjRef, index: usize, v: Val) {
        if let ObjectKind::Array(el) = &mut self.heap.get_mut(list).kind {
            if index >= el.len() {
                el.resize(index + 1, Val::Undefined);
            }
            el[index] = v;
        }
    }

    /// Appends `v` to an internal promise-combinator list.
    pub(crate) fn promise_list_push(&mut self, list: ObjRef, v: Val) {
        if let ObjectKind::Array(el) = &mut self.heap.get_mut(list).kind {
            el.push(v);
        }
    }

    /// Decrements a combinator's remaining-elements count and resolves its capability
    /// with the results once it reaches zero.
    pub(crate) fn combinator_element_done(&mut self, remaining: &Rc<Cell<usize>>, values: ObjRef, keys: Option<ObjRef>, cap: &Capability) -> Result<(), Val> {
        let rem = remaining.get().saturating_sub(1);
        remaining.set(rem);
        if rem == 0 {
            let result = self.combinator_result_v(values, keys)?;
            self.cap_resolve(cap, result)?;
        }
        Ok(())
    }

    /// CreateArrayFromList(values), or CreateKeyedPromiseCombinatorResultObject(keys, values).
    pub(crate) fn combinator_result_v(&mut self, values: ObjRef, keys: Option<ObjRef>) -> Result<Val, Val> {
        let vals = match &self.heap.get(values).kind {
            ObjectKind::Array(el) => el.clone(),
            _ => Vec::new(),
        };
        let Some(keys) = keys else { return Ok(self.new_array_v(vals)) };
        let ks = match &self.heap.get(keys).kind {
            ObjectKind::Array(el) => el.clone(),
            _ => Vec::new(),
        };
        let obj = self.heap.alloc(Object::new(None, ObjectKind::Ordinary));
        for (k, v) in ks.into_iter().zip(vals) {
            let desc = self.heap.alloc(Object::new(Some(self.realm.object_proto), ObjectKind::Ordinary));
            self.define_v(desc, Rc::from("value"), v);
            self.define_v(desc, Rc::from("writable"), Val::Bool(true));
            self.define_v(desc, Rc::from("enumerable"), Val::Bool(true));
            self.define_v(desc, Rc::from("configurable"), Val::Bool(true));
            if !self.define_own_property_v(obj, &k, &Val::Object(desc))? {
                return Err(self.type_error_v("Cannot define property on the keyed result"));
            }
        }
        Ok(Val::Object(obj))
    }

    /// A new AggregateError whose `errors` is a copy of the internal list `errors`.
    pub(crate) fn make_aggregate_error_v(&mut self, errors: ObjRef) -> Result<Val, Val> {
        let list = match &self.heap.get(errors).kind {
            ObjectKind::Array(el) => el.clone(),
            _ => Vec::new(),
        };
        let arr = self.new_array_v(list);
        let err = self.heap.alloc(Object::new(Some(self.realm.aggregate_error_proto), ObjectKind::Error));
        self.define_hidden_v(err, "message", Val::str("All promises were rejected"));
        self.define_hidden_v(err, "errors", arr);
        self.attach_stack(err);
        Ok(Val::Object(err))
    }

    /// Hot interpreter loop for a single activation frame.
    ///
    /// Keeps `code` as a borrowed `&FunctionCode` (no per-op `Rc` traffic) and routes all
    /// rare / cold / error-formatting instructions to `#[inline(never)]` helpers so LLVM
    /// keeps `ip`, `base`, `ops` and `stack` in registers with a tiny stack frame.
    #[inline(never)]
    #[allow(clippy::cognitive_complexity)]
    fn exec_frame(&mut self, fi: usize, code: &FunctionCode) -> Result<StepOutcome, Val> {
        let ops: &[Op] = &code.code;
        let consts: &[Val] = &code.consts;
        let base = self.frames[fi].base;
        let mut ip = self.frames[fi].ip;

        macro_rules! tri {
            ($e:expr) => {
                match $e {
                    Ok(v) => v,
                    Err(e) => {
                        // A tail call (`drop_frame_for_tail_call`) may have dropped frame `fi`.
                        if let Some(f) = self.frames.get_mut(fi) {
                            f.ip = ip;
                        }
                        return Err(e);
                    }
                }
            };
        }
        macro_rules! pop {
            () => {
                self.stack.pop().unwrap_or(Val::Undefined)
            };
        }
        macro_rules! backedge {
            ($t:expr) => {
                if ($t as usize) < ip {
                    self.ticks += 1;
                    if self.ticks & 255 == 0 {
                        self.frames[fi].ip = ip;
                        tri!(self.check_budget_at(true));
                        if self.native_depth == 0 && self.heap.should_gc() {
                            self.collect_garbage();
                        }
                        if crate::jit::enabled() {
                            if let Some(next_ip) = tri!(self.try_run_osr(code, base, $t)) {
                                ip = next_ip;
                                continue;
                            }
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
                    Some(Val::Number(y)) => {
                        if let Some(Val::Number(x)) = self.stack.last_mut() {
                            *x = $f(*x, y);
                        } else {
                            tri!(self.op_num_binop_rhs_num(y, $kind));
                        }
                    }
                    Some(b) => tri!(self.op_num_binop_slow(b, $kind)),
                    None => tri!(self.op_num_binop_slow(Val::Undefined, $kind)),
                }
            }};
        }
        macro_rules! const_num_op {
            ($k:expr, $f:expr, $kind:expr) => {{
                if let (Some(Val::Number(x)), Val::Number(y)) = (self.stack.last_mut(), &consts[$k as usize]) {
                    *x = $f(*x, *y);
                } else {
                    let b = consts[$k as usize].clone();
                    tri!(self.op_binop_slow(b, $kind));
                }
            }};
        }
        macro_rules! local_num_op {
            ($slot:expr, $f:expr, $kind:expr) => {{
                let rhs_i = base + $slot as usize;
                let y_opt = match self.stack[rhs_i] {
                    Val::Number(y) => Some(y),
                    _ => None,
                };
                if let Some(y) = y_opt
                    && let Some(Val::Number(x)) = self.stack.last_mut()
                {
                    *x = $f(*x, y);
                } else {
                    let b = self.stack[rhs_i].clone();
                    tri!(self.op_binop_slow(b, $kind));
                }
            }};
        }

        loop {
            let op = ops[ip];
            ip += 1;
            #[cfg(feature = "op-stats")]
            crate::op_stats::count(&op);
            match op {
                Op::Const(i) => self.stack.push(consts[i as usize].clone()),
                Op::Undefined => self.stack.push(Val::Undefined),
                Op::Null => self.stack.push(Val::Null),
                Op::True => self.stack.push(Val::Bool(true)),
                Op::False => self.stack.push(Val::Bool(false)),
                Op::Empty => self.stack.push(Val::Empty),
                Op::Pop => {
                    self.stack.pop();
                }
                Op::Dup => {
                    let v = self.stack.last().cloned().unwrap_or(Val::Undefined);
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
                    if let Some(Val::Number(n)) = self.stack.last() {
                        let n = *n;
                        if let Val::Number(dst) = &mut self.stack[at] {
                            *dst = n;
                        } else {
                            self.stack[at] = Val::Number(n);
                        }
                    } else {
                        let v = self.stack.last().cloned().unwrap_or(Val::Undefined);
                        self.stack[at] = v;
                    }
                }
                Op::StorePopLocal(i) => {
                    let at = base + i as usize;
                    let v = pop!();
                    self.stack[at] = v;
                }
                Op::IncLocal(slot) => {
                    let at = base + slot as usize;
                    if let Val::Number(n) = &mut self.stack[at] {
                        *n += 1.0;
                    } else {
                        tri!(self.op_inc_local_slow(at, 1.0));
                    }
                }
                Op::DecLocal(slot) => {
                    let at = base + slot as usize;
                    if let Val::Number(n) = &mut self.stack[at] {
                        *n -= 1.0;
                    } else {
                        tri!(self.op_inc_local_slow(at, -1.0));
                    }
                }
                Op::UpdateLocal { slot, inc, prefix } => {
                    let at = base + slot as usize;
                    if let Val::Number(n) = &mut self.stack[at] {
                        let old = *n;
                        let new = if inc { old + 1.0 } else { old - 1.0 };
                        *n = new;
                        self.stack.push(Val::Number(if prefix { new } else { old }));
                    } else {
                        tri!(self.op_update_local_slow(at, inc, prefix));
                    }
                }
                Op::AddLocalConst { slot, k } => {
                    let at = base + slot as usize;
                    if let (Val::Number(dst), Val::Number(rhs)) = (&mut self.stack[at], &consts[k as usize]) {
                        *dst += *rhs;
                    } else {
                        tri!(self.op_add_local_val_slow(at, &consts[k as usize]));
                    }
                }
                Op::AddLocalLocal { dst, src } => {
                    let d = base + dst as usize;
                    let s = base + src as usize;
                    if let Val::Number(rhs) = self.stack[s] {
                        if let Val::Number(lhs) = &mut self.stack[d] {
                            *lhs += rhs;
                        } else {
                            tri!(self.op_add_local_val_slow(d, &Val::Number(rhs)));
                        }
                    } else {
                        let rhs = self.stack[s].clone();
                        tri!(self.op_add_local_val_slow(d, &rhs));
                    }
                }
                Op::AddToLocalPop(slot) => {
                    let rhs = pop!();
                    let at = base + slot as usize;
                    if let (Val::Number(dst), Val::Number(r)) = (&mut self.stack[at], &rhs) {
                        *dst += *r;
                    } else {
                        tri!(self.op_add_local_val_slow(at, &rhs));
                    }
                }
                Op::LoadLocalGetProp { slot, name } => {
                    let o = self.stack[base + slot as usize].clone();
                    let ic_idx = code.prop_ic_map[ip - 1] as usize;
                    if let Val::Object(r) = o
                        && let Some(v) = self.prop_ic_get(r, code, ic_idx)
                    {
                        self.stack.push(v);
                        continue;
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
                    let v = self.stack.last().cloned().unwrap_or(Val::Undefined);
                    self.heap.ctx_mut(c).slots[i as usize] = v;
                }
                Op::InitCtxUndefined(i) => {
                    let c = self.ctx_at(self.frames[fi].ctx, 0);
                    self.heap.ctx_mut(c).slots[i as usize] = Val::Undefined;
                }
                Op::ArgToCtx { arg, slot } => {
                    let v = self.frame_args(fi).get(arg as usize).cloned().unwrap_or(Val::Undefined);
                    let c = self.ctx_at(self.frames[fi].ctx, 0);
                    self.heap.ctx_mut(c).slots[slot as usize] = v;
                }
                Op::LoadCtxGetProp { depth, slot, name } => {
                    let c = self.ctx_at(self.frames[fi].ctx, depth);
                    let o = self.heap.ctx(c).slots[slot as usize].clone();
                    let ic_idx = code.prop_ic_map[ip - 1] as usize;
                    if let Val::Object(r) = o
                        && let Some(v) = self.prop_ic_get(r, code, ic_idx)
                    {
                        self.stack.push(v);
                        continue;
                    }
                    let v = tri!(self.get_const_prop_ic(&o, code, ic_idx, name));
                    self.stack.push(v);
                }
                Op::StorePopCtx(d, i) => {
                    let c = self.ctx_at(self.frames[fi].ctx, d);
                    let v = pop!();
                    self.heap.ctx_mut(c).slots[i as usize] = v;
                }
                Op::StrictEqNull | Op::StrictNotEqNull => {
                    let is_null = matches!(self.stack.last(), Some(Val::Null));
                    let r = Val::Bool(is_null == matches!(op, Op::StrictEqNull));
                    match self.stack.last_mut() {
                        Some(top) => *top = r,
                        None => self.stack.push(r),
                    }
                }
                Op::LoadGlobal(n) => {
                    if let Some(v) = self.global_ic_load(code, n) {
                        self.stack.push(v);
                    } else {
                        tri!(self.op_load_global_slow(code, n));
                    }
                }
                Op::StoreGlobal(n) => {
                    let v = self.stack.last().cloned().unwrap_or(Val::Undefined);
                    if !self.global_ic_store(code, n, &v) {
                        tri!(self.op_store_global_slow(code, n));
                    }
                }
                Op::LoadArg(i) => {
                    let v = self.frame_args(fi).get(i as usize).cloned().unwrap_or(Val::Undefined);
                    self.stack.push(v);
                }
                Op::Callee => {
                    let c = self.frames[fi].callee.map(Val::Object).unwrap_or(Val::Undefined);
                    self.stack.push(c);
                }
                Op::This => {
                    let mut t = self.frames[fi].this.clone();
                    if matches!(t, Val::Empty) {
                        t = tri!(self.resolve_uninit_this(fi));
                    }
                    self.stack.push(t);
                }
                Op::GetProp(n) => {
                    let o = pop!();
                    let ic_idx = code.prop_ic_map[ip - 1] as usize;
                    if let Val::Object(r) = o
                        && let Some(v) = self.prop_ic_get(r, code, ic_idx)
                    {
                        self.stack.push(v);
                        continue;
                    }
                    let v = tri!(self.get_const_prop_ic(&o, code, ic_idx, n));
                    self.stack.push(v);
                }
                Op::ThisGetProp(n) => {
                    let ic_idx = code.prop_ic_map[ip - 1] as usize;
                    if let Val::Object(r) = self.frames[fi].this
                        && let Some(v) = self.prop_ic_get(r, code, ic_idx)
                    {
                        self.stack.push(v);
                        continue;
                    }
                    let mut t = self.frames[fi].this.clone();
                    if matches!(t, Val::Empty) {
                        t = tri!(self.resolve_uninit_this(fi));
                    }
                    let v = tri!(self.get_const_prop_ic(&t, code, ic_idx, n));
                    self.stack.push(v);
                }
                Op::GetMethod(n) => {
                    let ic_idx = code.prop_ic_map[ip - 1] as usize;
                    let o = match self.stack.last() {
                        Some(v) => v.clone(),
                        None => Val::Undefined,
                    };
                    let f = match o {
                        Val::Object(r) => match self.prop_ic_get(r, code, ic_idx) {
                            Some(v) => v,
                            None => tri!(self.get_const_prop_ic(&o, code, ic_idx, n)),
                        },
                        _ => tri!(self.get_const_prop_ic(&o, code, ic_idx, n)),
                    };
                    // `obj -> f obj`: the receiver stays where it was, under the callee.
                    match self.stack.last_mut() {
                        Some(top) => {
                            let recv = std::mem::replace(top, f);
                            self.stack.push(recv);
                        }
                        None => {
                            self.stack.push(f);
                            self.stack.push(o);
                        }
                    }
                }
                Op::ThisGetMethod(n) => {
                    let ic_idx = code.prop_ic_map[ip - 1] as usize;
                    let mut t = self.frames[fi].this.clone();
                    if matches!(t, Val::Empty) {
                        t = tri!(self.resolve_uninit_this(fi));
                    }
                    let f = match t {
                        Val::Object(r) => match self.prop_ic_get(r, code, ic_idx) {
                            Some(v) => v,
                            None => tri!(self.get_const_prop_ic(&t, code, ic_idx, n)),
                        },
                        Val::Empty => {
                            tri!(self.op_uninit_this_error());
                            Val::Undefined
                        }
                        _ => tri!(self.get_const_prop_ic(&t, code, ic_idx, n)),
                    };
                    self.stack.push(f);
                    self.stack.push(t);
                }
                Op::ArgToLocal { arg, slot } => {
                    let v = self.frame_args(fi).get(arg as usize).cloned().unwrap_or(Val::Undefined);
                    self.stack[base + slot as usize] = v;
                }
                Op::EqNull | Op::NotEqNull => {
                    let top = self.stack.last_mut();
                    let eq = match top {
                        Some(Val::Undefined | Val::Null) | None => Some(true),
                        Some(Val::Number(_) | Val::Bool(_) | Val::String(_) | Val::Symbol(_)) => Some(false),
                        _ => None,
                    };
                    let eq = match eq {
                        Some(e) => e,
                        None => {
                            let a = self.stack.last().cloned().unwrap_or(Val::Undefined);
                            tri!(self.loose_equals_v(&a, &Val::Null))
                        }
                    };
                    let r = Val::Bool(if matches!(op, Op::EqNull) { eq } else { !eq });
                    match self.stack.last_mut() {
                        Some(top) => *top = r,
                        None => self.stack.push(r),
                    }
                }
                Op::SetProp(n) => {
                    let v = pop!();
                    let o = pop!();
                    let ic_idx = code.prop_ic_map[ip - 1] as usize;
                    if let Val::Object(r) = o
                        && let Some(ic) = code.prop_ic.get(ic_idx)
                    {
                        let epoch = self.heap.proto_epoch;
                        let obj = self.heap.get_mut(r);
                        let shape = obj.shape.0;
                        if shape != 0 {
                            let mut handled = false;
                            for k in 0..PROP_IC_CAP {
                                if ic.shapes[k].get() == shape {
                                    let e = ic.entries[k].get();
                                    if e.kind == PROP_IC_OWN_WRITABLE {
                                        obj.slots[e.slot as usize] = Slot::Data(v.clone());
                                        handled = true;
                                        break;
                                    } else if e.kind == PROP_IC_TRANSITION
                                        && e.epoch == epoch
                                        && obj.proto.map_or(u32::MAX, |p| p.0) == e.proto
                                        && obj.extensible
                                        && !obj.is_proto
                                    {
                                        obj.shape = ShapeId(e.aux);
                                        obj.slots.push(Slot::Data(v.clone()));
                                        handled = true;
                                        break;
                                    }
                                }
                            }
                            if handled {
                                self.stack.push(v);
                                continue;
                            }
                        }
                    }
                    tri!(self.set_const_prop_ic(&o, code, ic_idx, n, v.clone(), code.strict));
                    self.stack.push(v);
                }
                Op::SetPropPop(n) => {
                    let mut v = Some(pop!());
                    let o = pop!();
                    let ic_idx = code.prop_ic_map[ip - 1] as usize;
                    if let Val::Object(r) = o
                        && self.prop_ic_set(r, code, ic_idx, &mut v)
                    {
                        continue;
                    }
                    tri!(self.set_const_prop_ic(&o, code, ic_idx, n, v.take().unwrap(), code.strict));
                }
                Op::ThisSetPropLocal { slot, name } => {
                    let mut v = Some(self.stack[base + slot as usize].clone());
                    let ic_idx = code.prop_ic_map[ip - 1] as usize;
                    if let Val::Object(r) = self.frames[fi].this
                        && self.prop_ic_set(r, code, ic_idx, &mut v)
                    {
                        continue;
                    }
                    let mut t = self.frames[fi].this.clone();
                    if matches!(t, Val::Empty) {
                        t = tri!(self.resolve_uninit_this(fi));
                    }
                    tri!(self.set_const_prop_ic(&t, code, ic_idx, name, v.take().unwrap(), code.strict));
                }
                Op::DefineField(n) => {
                    let v = pop!();
                    let ic_idx = code.prop_ic_map[ip - 1] as usize;
                    if let Some(Val::Object(r)) = self.stack.last() {
                        let r = *r;
                        if let Some(ic) = code.prop_ic.get(ic_idx) {
                            let obj = self.heap.get_mut(r);
                            let shape = obj.shape.0;
                            if shape != 0 && !obj.is_proto {
                                let mut handled = false;
                                for k in 0..PROP_IC_CAP {
                                    if ic.shapes[k].get() == shape {
                                        let e = ic.entries[k].get();
                                        if e.kind == PROP_IC_TRANSITION {
                                            obj.shape = ShapeId(e.aux);
                                            obj.slots.push(Slot::Data(v.clone()));
                                            handled = true;
                                            break;
                                        }
                                    }
                                }
                                if handled {
                                    continue;
                                }
                            }
                        }
                        tri!(self.op_define_field_ic(r, code, ic_idx, n, v));
                    }
                }
                Op::DefineClassField(n) => {
                    let v = pop!();
                    let ic_idx = code.prop_ic_map[ip - 1] as usize;
                    if let Some(Val::Object(r)) = self.stack.last() {
                        let r = *r;
                        if let Some(ic) = code.prop_ic.get(ic_idx) {
                            let obj = self.heap.get_mut(r);
                            let shape = obj.shape.0;
                            // A transition recorded from this shape proves the name is not yet
                            // an own property; the object must still accept new properties.
                            if shape != 0 && !obj.is_proto && obj.extensible {
                                let mut handled = false;
                                for k in 0..PROP_IC_CAP {
                                    if ic.shapes[k].get() == shape {
                                        let e = ic.entries[k].get();
                                        if e.kind == PROP_IC_TRANSITION {
                                            obj.shape = ShapeId(e.aux);
                                            obj.slots.push(Slot::Data(v.clone()));
                                            handled = true;
                                            break;
                                        }
                                    }
                                }
                                if handled {
                                    continue;
                                }
                            }
                        }
                        tri!(self.op_define_class_field(r, code, ic_idx, n, v));
                    }
                }
                Op::GetElem | Op::GetElemLocal { .. } => {
                    let mut fast_done = false;
                    let (mut o, mut k) = (Val::Undefined, Val::Undefined);
                    let (o_ref, k_ref): (&Val, &Val) = if let Op::GetElemLocal { arr, idx } = op {
                        (&self.stack[base + arr as usize], &self.stack[base + idx as usize])
                    } else {
                        k = pop!();
                        o = pop!();
                        (&o, &k)
                    };
                    if let (Val::Object(obj), Val::Number(n)) = (o_ref, k_ref)
                        && *n >= 0.0
                        && n.fract() == 0.0
                    {
                        let idx = *n as usize;
                        match &self.heap.get(*obj).kind {
                            ObjectKind::Array(el) => {
                                if let Some(v) = el.get(idx)
                                    && !matches!(v, Val::Empty)
                                {
                                    let val = v.clone();
                                    self.stack.push(val);
                                    fast_done = true;
                                }
                            }
                            ObjectKind::TypedArray {
                                kind: kind @ (TypedArrayKind::Uint8 | TypedArrayKind::Int32 | TypedArrayKind::Float64),
                                buffer,
                                byte_offset,
                                length: Some(len),
                            } if idx < *len => {
                                if let ObjectKind::ArrayBuffer { data, detached: false, .. } =
                                    &self.heap.get(*buffer).kind
                                {
                                    let bpe = kind.bytes_per_element();
                                    let start = byte_offset + idx * bpe;
                                    if let Some(bytes) = data.bytes().get(start..start + bpe) {
                                        let num = match kind {
                                            TypedArrayKind::Uint8 => bytes[0] as f64,
                                            TypedArrayKind::Int32 => {
                                                i32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f64
                                            }
                                            TypedArrayKind::Float64 => {
                                                let arr: [u8; 8] = bytes.try_into().expect("8 bytes");
                                                f64::from_ne_bytes(arr)
                                            }
                                            _ => unreachable!(),
                                        };
                                        self.stack.push(Val::Number(num));
                                        fast_done = true;
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    if fast_done {
                        continue;
                    }
                    if let Op::GetElemLocal { arr, idx } = op {
                        o = self.stack[base + arr as usize].clone();
                        k = self.stack[base + idx as usize].clone();
                    }
                    let v = tri!(self.get_elem_v(&o, &k));
                    self.stack.push(v);
                }
                Op::SetElemLocalConst { arr, idx, k } => {
                    if let (Val::Object(obj), Val::Number(n)) =
                        (&self.stack[base + arr as usize], &self.stack[base + idx as usize])
                        && *n >= 0.0
                        && n.fract() == 0.0
                    {
                        let i = *n as usize;
                        let obj = *obj;
                        let v_ref = &consts[k as usize];
                        match self.heap.get(obj).kind {
                            ObjectKind::TypedArray {
                                kind: kind @ (TypedArrayKind::Uint8 | TypedArrayKind::Int32 | TypedArrayKind::Float64 | TypedArrayKind::Float32 | TypedArrayKind::Uint32),
                                buffer,
                                byte_offset,
                                length: Some(len),
                            } if i < len => {
                                if let Val::Number(num) = *v_ref
                                    && let ObjectKind::ArrayBuffer { data, detached: false, immutable: false, .. } =
                                        &mut self.heap.get_mut(buffer).kind
                                {
                                    let bpe = kind.bytes_per_element();
                                    let start = byte_offset + i * bpe;
                                    let mut data = data.bytes_mut();
                                    if start + bpe <= data.len() {
                                        match kind {
                                            TypedArrayKind::Uint8 => data[start] = to_uint32(num) as u8,
                                            TypedArrayKind::Int32 => data[start..start + 4]
                                                .copy_from_slice(&to_int32(num).to_ne_bytes()),
                                            TypedArrayKind::Uint32 => data[start..start + 4]
                                                .copy_from_slice(&to_uint32(num).to_ne_bytes()),
                                            TypedArrayKind::Float32 => data[start..start + 4]
                                                .copy_from_slice(&(num as f32).to_ne_bytes()),
                                            TypedArrayKind::Float64 => data[start..start + 8]
                                                .copy_from_slice(&num.to_ne_bytes()),
                                            _ => unreachable!(),
                                        }
                                        continue;
                                    }
                                }
                            }
                            ObjectKind::Array(_) => {
                                if let ObjectKind::Array(el) = &mut self.heap.get_mut(obj).kind
                                    && i < el.len()
                                    && !matches!(el[i], Val::Empty)
                                {
                                    el[i] = v_ref.clone();
                                    continue;
                                }
                            }
                            _ => {}
                        }
                    }
                    let o = self.stack[base + arr as usize].clone();
                    let kv = self.stack[base + idx as usize].clone();
                    let vv = consts[k as usize].clone();
                    tri!(self.set_elem_v(&o, &kv, vv, code.strict));
                }
                Op::SetElemLocalLocal { arr, idx, val } => {
                    if let (Val::Object(obj), Val::Number(n)) =
                        (&self.stack[base + arr as usize], &self.stack[base + idx as usize])
                        && *n >= 0.0
                        && n.fract() == 0.0
                    {
                        let i = *n as usize;
                        let obj = *obj;
                        let val_slot = base + val as usize;
                        match self.heap.get(obj).kind {
                            ObjectKind::TypedArray {
                                kind: kind @ (TypedArrayKind::Uint8 | TypedArrayKind::Int32 | TypedArrayKind::Float64 | TypedArrayKind::Float32 | TypedArrayKind::Uint32),
                                buffer,
                                byte_offset,
                                length: Some(len),
                            } if i < len => {
                                if let Val::Number(num) = self.stack[val_slot]
                                    && let ObjectKind::ArrayBuffer { data, detached: false, immutable: false, .. } =
                                        &mut self.heap.get_mut(buffer).kind
                                {
                                    let bpe = kind.bytes_per_element();
                                    let start = byte_offset + i * bpe;
                                    let mut data = data.bytes_mut();
                                    if start + bpe <= data.len() {
                                        match kind {
                                            TypedArrayKind::Uint8 => data[start] = to_uint32(num) as u8,
                                            TypedArrayKind::Int32 => data[start..start + 4]
                                                .copy_from_slice(&to_int32(num).to_ne_bytes()),
                                            TypedArrayKind::Uint32 => data[start..start + 4]
                                                .copy_from_slice(&to_uint32(num).to_ne_bytes()),
                                            TypedArrayKind::Float32 => data[start..start + 4]
                                                .copy_from_slice(&(num as f32).to_ne_bytes()),
                                            TypedArrayKind::Float64 => data[start..start + 8]
                                                .copy_from_slice(&num.to_ne_bytes()),
                                            _ => unreachable!(),
                                        }
                                        continue;
                                    }
                                }
                            }
                            ObjectKind::Array(_) => {
                                let vv = self.stack[val_slot].clone();
                                if let ObjectKind::Array(el) = &mut self.heap.get_mut(obj).kind
                                    && i < el.len()
                                    && !matches!(el[i], Val::Empty)
                                {
                                    el[i] = vv;
                                    continue;
                                }
                            }
                            _ => {}
                        }
                    }
                    let o = self.stack[base + arr as usize].clone();
                    let kv = self.stack[base + idx as usize].clone();
                    let vv = self.stack[base + val as usize].clone();
                    tri!(self.set_elem_v(&o, &kv, vv, code.strict));
                }
                Op::SetElem | Op::SetElemPop => {
                    let keep = matches!(op, Op::SetElem);
                    let v = pop!();
                    let k = pop!();
                    let o = pop!();
                    if let (Val::Object(obj), Val::Number(n)) = (&o, &k)
                        && *n >= 0.0
                        && n.fract() == 0.0
                    {
                        let idx = *n as usize;
                        match self.heap.get(*obj).kind {
                            ObjectKind::TypedArray {
                                kind: kind @ (TypedArrayKind::Uint8 | TypedArrayKind::Int32 | TypedArrayKind::Float64),
                                buffer,
                                byte_offset,
                                length: Some(len),
                            } if idx < len => {
                                if let Val::Number(num) = v
                                    && let ObjectKind::ArrayBuffer { data, detached: false, immutable: false, .. } =
                                        &mut self.heap.get_mut(buffer).kind
                                {
                                    let bpe = kind.bytes_per_element();
                                    let start = byte_offset + idx * bpe;
                                    let mut data = data.bytes_mut();
                                    if start + bpe <= data.len() {
                                        match kind {
                                            TypedArrayKind::Uint8 => data[start] = to_uint32(num) as u8,
                                            TypedArrayKind::Int32 => data[start..start + 4]
                                                .copy_from_slice(&to_int32(num).to_ne_bytes()),
                                            TypedArrayKind::Float64 => data[start..start + 8]
                                                .copy_from_slice(&num.to_ne_bytes()),
                                            _ => unreachable!(),
                                        }
                                        if keep {
                                            self.stack.push(Val::Number(num));
                                        }
                                        continue;
                                    }
                                }
                            }
                            ObjectKind::Array(_) => {
                                if let ObjectKind::Array(el) = &mut self.heap.get_mut(*obj).kind
                                    && idx < el.len()
                                    && !matches!(el[idx], Val::Empty)
                                {
                                    if keep {
                                        el[idx] = v.clone();
                                        self.stack.push(v);
                                    } else {
                                        el[idx] = v;
                                    }
                                    continue;
                                }
                            }
                            _ => {}
                        }
                    }
                    if keep {
                        tri!(self.set_elem_v(&o, &k, v.clone(), code.strict));
                        self.stack.push(v);
                    } else {
                        tri!(self.set_elem_v(&o, &k, v, code.strict));
                    }
                }
                Op::NewObject => {
                    let o = self.new_object_v();
                    self.stack.push(o);
                }
                Op::NewObjectShape(tpl_idx) => {
                    let tpl = &code.obj_templates[tpl_idx as usize];
                    let shape_id = if tpl.cached_heap_id.get() == self.heap.id && tpl.cached_shape.get() != 0 {
                        ShapeId(tpl.cached_shape.get())
                    } else {
                        let mut s = ROOT_SHAPE;
                        for k in &tpl.keys {
                            s = self.heap.transition_shape(s, Rc::clone(k), PropAttrs::data());
                        }
                        tpl.cached_heap_id.set(self.heap.id);
                        tpl.cached_shape.set(s.0);
                        s
                    };
                    let n = tpl.keys.len();
                    let r = self.heap.alloc_template_object(
                        Some(self.realm.object_proto),
                        shape_id,
                        &mut self.stack,
                        n,
                    );
                    self.stack.push(Val::Object(r));
                }
                Op::NewArray => {
                    let a = self.new_array_v(Vec::new());
                    self.stack.push(a);
                }
                Op::ArrayPush => {
                    let v = pop!();
                    if let Some(Val::Object(a)) = self.stack.last()
                        && let ObjectKind::Array(el) = &mut self.heap.get_mut(*a).kind
                    {
                        el.push(v);
                    }
                }
                Op::Call(argc) => {
                    // An element-reader callee (`get(r, c) { return this[r][c] }`) runs
                    // straight off the operand stack, without moving its arguments.
                    let at = self.stack.len() - argc as usize;
                    if let Val::Object(f) = &self.stack[at - 2]
                        && let ObjectKind::Closure { code: fc, this: None, .. } = &self.heap.get(*f).kind
                        && fc.elem_leaf
                        && (fc.strict || matches!(self.stack[at - 1], Val::Object(_)))
                        && !fc.is_class_constructor
                        && (self.ticks + 1) & 255 != 0
                        && let Some(v) = Self::eval_elem_leaf(&self.heap, fc, &self.stack[at - 1], &self.stack[at..])
                    {
                        self.ticks += 1;
                        self.stack.truncate(at - 2);
                        self.stack.push(v);
                        continue;
                    }
                    // A plain script function: the JIT, or a frame for the interpreter, reads
                    // its arguments where the caller pushed them, above the callee and `this`.
                    if let Val::Object(f) = &self.stack[at - 2]
                        && let ObjectKind::Closure { code: fc, this: lexical_this, .. } = &self.heap.get(*f).kind
                        && !fc.is_class_constructor
                        && !fc.is_async
                        && !fc.is_generator
                    {
                        let f = *f;
                        let lazy = fc.lazy.is_some();
                        if !lazy && lexical_this.is_none() && !fc.jit.rejected() && crate::jit::enabled() {
                            let code = Rc::clone(fc);
                            self.frames[fi].ip = ip;
                            if let Some(v) = tri!(self.try_jit_stack(&code, f, at, argc as usize)) {
                                self.stack.truncate(at - 2);
                                self.stack.push(v);
                                continue;
                            }
                        }
                        if lazy {
                            self.frames[fi].ip = ip;
                            tri!(self.ensure_compiled(f));
                        }
                        if let ObjectKind::Closure { code: fc, ctx, this: lexical_this, home, arrow_env, .. } =
                            &self.heap.get(f).kind
                            && !fc.elem_leaf
                            && (lexical_this.is_some()
                                || fc.strict
                                || matches!(self.stack[at - 1], Val::Object(_))
                                || !fc.reads_this())
                        {
                            let code = Rc::clone(fc);
                            let ctx = *ctx;
                            let home = *home;
                            let arrow_env = *arrow_env;
                            let this = match lexical_this {
                                Some(t) => t.clone(),
                                None => self.stack[at - 1].clone(),
                            };
                            self.frames[fi].ip = ip;
                            let (arrow_nt, arrow_cell) = self.split_arrow_env(arrow_env);
                            // A call whose result this strict function returns as it is
                            // (ES 15.10 PrepareForTailCall) replaces this frame instead of
                            // stacking a new one, so tail recursion runs in constant space.
                            // Frame `fi` is gone after this, so errors skip `tri!` (which
                            // records the ip in it) and unwind from the caller.
                            let tail = code.strict && Self::returns_next(ops, ip) && self.tail_call_ok(fi);
                            if tail {
                                self.drop_frame_for_tail_call(fi, at - 2);
                                self.push_frame_stack_args(code, ctx, this, argc, f, home, arrow_nt)?;
                            } else {
                                tri!(self.push_frame_stack_args(code, ctx, this, argc, f, home, arrow_nt));
                            }
                            if arrow_cell.is_some()
                                && let Some(fr) = self.frames.last_mut()
                            {
                                fr.this_cell = arrow_cell;
                            }
                            return Ok(StepOutcome::SwitchFrame);
                        }
                    }
                    let args = self.take_call_args(argc as usize);
                    let this = pop!();
                    let callee = pop!();
                    self.frames[fi].ip = ip;
                    if !self.is_callable_v(&callee) {
                        let e = self.not_callable_error(fi, ip, &callee);
                        tri!(Err(e));
                    }
                    match tri!(self.prepare_call(callee, this, args, false)) {
                        Some(v) => self.stack.push(v),
                        None => return Ok(StepOutcome::SwitchFrame),
                    }
                }
                Op::Return | Op::ReturnUndefined => {
                    let result = if let Op::Return = op { pop!() } else { Val::Undefined };
                    debug_assert_eq!(fi + 1, self.frames.len());
                    // Read what the caller needs, then drop the frame in place (no move).
                    let frame = &mut self.frames[fi];
                    let saved_realm = frame.saved_realm;
                    let frame_base = Self::frame_pop_to(frame);
                    let stop = frame.stop;
                    let construct = frame.construct;
                    let generator = frame.generator;
                    let is_derived = frame.code.is_derived_constructor;
                    let this_cell = frame.this_cell;
                    let mut this_val = if is_derived { std::mem::replace(&mut frame.this, Val::Undefined) } else { Val::Undefined };
                    let args = std::mem::take(&mut frame.args);
                    if is_derived
                        && matches!(this_val, Val::Empty)
                        && let Some(c) = this_cell
                    {
                        this_val = self.this_cell_get(c, 0);
                    }
                    self.frames.truncate(fi);
                    self.restore_realm(saved_realm);
                    self.stack.truncate(frame_base);
                    if args.capacity() > 0 {
                        self.recycle_args(args);
                    }
                    let result = if let Some(gen_obj) = generator {
                        self.op_generator_return(gen_obj, result)?
                    } else if is_derived {
                        self.op_derived_return(result, this_val)?
                    } else {
                        match construct {
                            Some(t) if !matches!(result, Val::Object(_)) => Val::Object(t),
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
                    Some(Val::Number(y)) => {
                        if let Some(Val::Number(x)) = self.stack.last_mut() {
                            *x += y;
                        } else {
                            tri!(self.op_add_slow(Val::Number(y)));
                        }
                    }
                    Some(b) => tri!(self.op_add_slow(b)),
                    None => tri!(self.op_add_slow(Val::Undefined)),
                },
                Op::Sub => num_binop!(|x: f64, y: f64| x - y, NumBinOp::Sub),
                Op::Mul => num_binop!(|x: f64, y: f64| x * y, NumBinOp::Mul),
                Op::Div => num_binop!(|x: f64, y: f64| x / y, NumBinOp::Div),
                Op::Mod => num_binop!(js_rem, NumBinOp::Mod),
                Op::AddConst(k) => {
                    if let (Some(Val::Number(x)), Val::Number(y)) = (self.stack.last_mut(), &consts[k as usize]) {
                        *x += *y;
                    } else {
                        let b = consts[k as usize].clone();
                        tri!(self.op_add_slow(b));
                    }
                }
                Op::SubConst(k) => const_num_op!(k, |x: f64, y: f64| x - y, NumBinOp::Sub),
                Op::MulConst(k) => const_num_op!(k, |x: f64, y: f64| x * y, NumBinOp::Mul),
                Op::ModConst(k) => const_num_op!(k, js_rem, NumBinOp::Mod),
                Op::BitAndConst(k) => const_num_op!(k, |x: f64, y: f64| (to_int32(x) & to_int32(y)) as f64, NumBinOp::BitAnd),
                Op::AddLocal(slot) => {
                    let rhs_i = base + slot as usize;
                    let y_opt = match self.stack[rhs_i] {
                        Val::Number(y) => Some(y),
                        _ => None,
                    };
                    if let Some(y) = y_opt
                        && let Some(Val::Number(x)) = self.stack.last_mut()
                    {
                        *x += y;
                    } else {
                        let b = self.stack[rhs_i].clone();
                        tri!(self.op_add_slow(b));
                    }
                }
                Op::SubLocal(slot) => local_num_op!(slot, |x: f64, y: f64| x - y, NumBinOp::Sub),
                Op::MulLocal(slot) => local_num_op!(slot, |x: f64, y: f64| x * y, NumBinOp::Mul),
                Op::Exp => num_binop!(js_pow, NumBinOp::Exp),
                Op::Shl => num_binop!(|x: f64, y: f64| to_int32(x).wrapping_shl(to_uint32(y) & 31) as f64, NumBinOp::Shl),
                Op::Shr => num_binop!(|x: f64, y: f64| (to_int32(x) >> (to_uint32(y) & 31)) as f64, NumBinOp::Shr),
                Op::UShr => num_binop!(|x: f64, y: f64| (to_uint32(x) >> (to_uint32(y) & 31)) as f64, NumBinOp::UShr),
                Op::BitAnd => num_binop!(|x: f64, y: f64| (to_int32(x) & to_int32(y)) as f64, NumBinOp::BitAnd),
                Op::BitOr => num_binop!(|x: f64, y: f64| (to_int32(x) | to_int32(y)) as f64, NumBinOp::BitOr),
                Op::BitXor => num_binop!(|x: f64, y: f64| (to_int32(x) ^ to_int32(y)) as f64, NumBinOp::BitXor),
                Op::Neg => {
                    if let Some(Val::Number(n)) = self.stack.last_mut() {
                        *n = -*n;
                    } else {
                        tri!(self.op_unary_num_slow(UnaryNumOp::Neg));
                    }
                }
                Op::Plus => {
                    if !matches!(self.stack.last(), Some(Val::Number(_))) {
                        tri!(self.op_unary_num_slow(UnaryNumOp::Plus));
                    }
                }
                Op::ToNumeric => {
                    if !matches!(self.stack.last(), Some(Val::Number(_))) {
                        tri!(self.op_unary_num_slow(UnaryNumOp::ToNumeric));
                    }
                }
                Op::Not => {
                    if let Some(top) = self.stack.last_mut() {
                        *top = Val::Bool(!top.truthy());
                    }
                }
                Op::BitNot => {
                    if let Some(Val::Number(n)) = self.stack.last_mut() {
                        *n = !to_int32(*n) as f64;
                    } else {
                        tri!(self.op_unary_num_slow(UnaryNumOp::BitNot));
                    }
                }
                Op::Inc => {
                    if let Some(Val::Number(n)) = self.stack.last_mut() {
                        *n += 1.0;
                    } else {
                        tri!(self.op_unary_num_slow(UnaryNumOp::Inc));
                    }
                }
                Op::Dec => {
                    if let Some(Val::Number(n)) = self.stack.last_mut() {
                        *n -= 1.0;
                    } else {
                        tri!(self.op_unary_num_slow(UnaryNumOp::Dec));
                    }
                }
                Op::StrictEq => {
                    let b = pop!();
                    if let Some(a) = self.stack.last_mut() {
                        *a = Val::Bool(val_strict_equals(a, &b));
                    }
                }
                Op::StrictNotEq => {
                    let b = pop!();
                    if let Some(a) = self.stack.last_mut() {
                        *a = Val::Bool(!val_strict_equals(a, &b));
                    }
                }
                Op::Eq | Op::NotEq => {
                    let n = self.stack.len();
                    match (n >= 2).then(|| loose_eq_fast(&self.stack[n - 2], &self.stack[n - 1])).flatten() {
                        Some(eq) => {
                            self.stack.pop();
                            self.stack[n - 2] = Val::Bool(eq == matches!(op, Op::Eq));
                        }
                        None => tri!(self.op_eq_stack(matches!(op, Op::NotEq))),
                    }
                }
                Op::Lt => match self.stack.pop() {
                    Some(Val::Number(y)) => {
                        if let Some(top) = self.stack.last_mut() {
                            if let Val::Number(x) = *top {
                                *top = Val::Bool(x < y);
                            } else {
                                tri!(self.op_cmp_slow(Val::Number(y), CmpOp::Lt));
                            }
                        }
                    }
                    Some(b) => tri!(self.op_cmp_slow(b, CmpOp::Lt)),
                    None => tri!(self.op_cmp_slow(Val::Undefined, CmpOp::Lt)),
                },
                Op::Gt => match self.stack.pop() {
                    Some(Val::Number(y)) => {
                        if let Some(top) = self.stack.last_mut() {
                            if let Val::Number(x) = *top {
                                *top = Val::Bool(x > y);
                            } else {
                                tri!(self.op_cmp_slow(Val::Number(y), CmpOp::Gt));
                            }
                        }
                    }
                    Some(b) => tri!(self.op_cmp_slow(b, CmpOp::Gt)),
                    None => tri!(self.op_cmp_slow(Val::Undefined, CmpOp::Gt)),
                },
                Op::LtEq => match self.stack.pop() {
                    Some(Val::Number(y)) => {
                        if let Some(top) = self.stack.last_mut() {
                            if let Val::Number(x) = *top {
                                *top = Val::Bool(x <= y);
                            } else {
                                tri!(self.op_cmp_slow(Val::Number(y), CmpOp::LtEq));
                            }
                        }
                    }
                    Some(b) => tri!(self.op_cmp_slow(b, CmpOp::LtEq)),
                    None => tri!(self.op_cmp_slow(Val::Undefined, CmpOp::LtEq)),
                },
                Op::GtEq => match self.stack.pop() {
                    Some(Val::Number(y)) => {
                        if let Some(top) = self.stack.last_mut() {
                            if let Val::Number(x) = *top {
                                *top = Val::Bool(x >= y);
                            } else {
                                tri!(self.op_cmp_slow(Val::Number(y), CmpOp::GtEq));
                            }
                        }
                    }
                    Some(b) => tri!(self.op_cmp_slow(b, CmpOp::GtEq)),
                    None => tri!(self.op_cmp_slow(Val::Undefined, CmpOp::GtEq)),
                },
                Op::Jump(t) => {
                    backedge!(t);
                    ip = t as usize;
                }
                Op::JumpIfFalse(t) => {
                    let falsy = match self.stack.pop() {
                        Some(Val::Bool(b)) => !b,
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
                        Some(Val::Bool(b)) => b,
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
                    if let (Val::Number(x), Val::Number(y)) = (&self.stack[at], &consts[k as usize]) {
                        if *x >= *y || x.is_nan() || y.is_nan() {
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
                    if let (Val::Number(x), Val::Number(y)) = (&self.stack[ai], &self.stack[bi]) {
                        if *x >= *y || x.is_nan() || y.is_nan() {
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
                    if let (Val::Number(x), Val::Number(y)) = (&self.stack[at], &consts[k as usize]) {
                        if *x > *y || x.is_nan() || y.is_nan() {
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
                    if let (Val::Number(x), Val::Number(y)) = (&self.stack[ai], &self.stack[bi]) {
                        if *x > *y || x.is_nan() || y.is_nan() {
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
                Op::JumpIfLocalLtConst { slot, k, target } => {
                    let at = base + slot as usize;
                    if let (Val::Number(x), Val::Number(y)) = (&self.stack[at], &consts[k as usize]) {
                        if *x < *y {
                            backedge!(target);
                            ip = target as usize;
                        }
                    } else if !tri!(self.op_not_lt_slow(at, &consts[k as usize], false)) {
                        backedge!(target);
                        ip = target as usize;
                    }
                }
                Op::JumpIfLocalLtLocal { a, b, target } => {
                    let ai = base + a as usize;
                    let bi = base + b as usize;
                    if let (Val::Number(x), Val::Number(y)) = (&self.stack[ai], &self.stack[bi]) {
                        if *x < *y {
                            backedge!(target);
                            ip = target as usize;
                        }
                    } else {
                        let rhs = self.stack[bi].clone();
                        if !tri!(self.op_not_lt_slow(ai, &rhs, false)) {
                            backedge!(target);
                            ip = target as usize;
                        }
                    }
                }
                Op::JumpIfLocalLtEqConst { slot, k, target } => {
                    let at = base + slot as usize;
                    if let (Val::Number(x), Val::Number(y)) = (&self.stack[at], &consts[k as usize]) {
                        if *x <= *y {
                            backedge!(target);
                            ip = target as usize;
                        }
                    } else if !tri!(self.op_not_lt_slow(at, &consts[k as usize], true)) {
                        backedge!(target);
                        ip = target as usize;
                    }
                }
                Op::JumpIfLocalLtEqLocal { a, b, target } => {
                    let ai = base + a as usize;
                    let bi = base + b as usize;
                    if let (Val::Number(x), Val::Number(y)) = (&self.stack[ai], &self.stack[bi]) {
                        if *x <= *y {
                            backedge!(target);
                            ip = target as usize;
                        }
                    } else {
                        let rhs = self.stack[bi].clone();
                        if !tri!(self.op_not_lt_slow(ai, &rhs, true)) {
                            backedge!(target);
                            ip = target as usize;
                        }
                    }
                }
                Op::JumpIfFalseKeep(t) => {
                    if !self.stack.last().is_some_and(Val::truthy) {
                        ip = t as usize;
                    } else {
                        self.stack.pop();
                    }
                }
                Op::JumpIfTrueKeep(t) => {
                    if self.stack.last().is_some_and(Val::truthy) {
                        ip = t as usize;
                    } else {
                        self.stack.pop();
                    }
                }
                Op::JumpIfNotNullishKeep(t) => {
                    if !self.stack.last().is_none_or(Val::is_nullish) {
                        ip = t as usize;
                    } else {
                        self.stack.pop();
                    }
                }
                Op::JumpIfNotNullish(t) => {
                    if !self.stack.last().is_none_or(Val::is_nullish) {
                        ip = t as usize;
                    }
                }
                Op::JumpIfNotNullishPop(t) => {
                    if !pop!().is_nullish() {
                        ip = t as usize;
                    }
                }
                Op::JumpIfNullishPop(t) => {
                    if pop!().is_nullish() {
                        ip = t as usize;
                    }
                }
                Op::JumpIfNotUndefinedKeep(t) => {
                    if !self.stack.last().is_none_or(Val::is_undefined) {
                        ip = t as usize;
                    } else {
                        self.stack.pop();
                    }
                }
                Op::JumpIfEmpty(t) => {
                    if matches!(self.stack.last(), Some(Val::Empty)) {
                        ip = t as usize;
                    }
                }
                Op::GetPrivate(n) => {
                    // `obj brand -> value`: a private data field read without leaving the loop.
                    let len = self.stack.len();
                    if len >= 2
                        && let (Val::Object(o), Val::Number(b)) = (&self.stack[len - 2], &self.stack[len - 1])
                        && let Val::String(key) = &code.consts[n as usize]
                        && let Some(Slot::Data(v)) = self.heap.get(*o).private.as_ref().and_then(|m| m.get(*b as u64, key))
                    {
                        let v = v.clone();
                        self.stack.truncate(len - 2);
                        self.stack.push(v);
                        continue;
                    }
                    match tri!(self.exec_cold_op(fi, base, &mut ip, code, Op::GetPrivate(n))) {
                        ColdAction::Continue => {}
                        ColdAction::SwitchFrame => return Ok(StepOutcome::SwitchFrame),
                        ColdAction::Return(v) => return Ok(StepOutcome::Return(v)),
                        ColdAction::Yield(v) => return Ok(StepOutcome::Yield(v)),
                        ColdAction::Await(v) => return Ok(StepOutcome::Await(v)),
                    }
                }
                Op::SetPrivate(n) => {
                    // `obj brand value -> value`: a write to an existing private data field.
                    let len = self.stack.len();
                    if len >= 3
                        && let (Val::Object(o), Val::Number(b)) = (&self.stack[len - 3], &self.stack[len - 2])
                        && let Val::String(key) = &code.consts[n as usize]
                    {
                        let (o, b) = (*o, *b as u64);
                        if let Some(Slot::Data(d)) = self.heap.get_mut(o).private.as_mut().and_then(|m| m.get_mut(b, key)) {
                            let v = self.stack[len - 1].clone();
                            *d = v.clone();
                            self.stack.truncate(len - 3);
                            self.stack.push(v);
                            continue;
                        }
                    }
                    match tri!(self.exec_cold_op(fi, base, &mut ip, code, Op::SetPrivate(n))) {
                        ColdAction::Continue => {}
                        ColdAction::SwitchFrame => return Ok(StepOutcome::SwitchFrame),
                        ColdAction::Return(v) => return Ok(StepOutcome::Return(v)),
                        ColdAction::Yield(v) => return Ok(StepOutcome::Yield(v)),
                        ColdAction::Await(v) => return Ok(StepOutcome::Await(v)),
                    }
                }
                cold => match tri!(self.exec_cold_op(fi, base, &mut ip, code, cold)) {
                    ColdAction::Continue => {}
                    ColdAction::SwitchFrame => return Ok(StepOutcome::SwitchFrame),
                    ColdAction::Return(v) => return Ok(StepOutcome::Return(v)),
                    ColdAction::Yield(v) => return Ok(StepOutcome::Yield(v)),
                    ColdAction::Await(v) => return Ok(StepOutcome::Await(v)),
                },
            }
        }
    }

    /// Builds the `arguments` object for frame `fi` (§10.4.4): indices, `length`, then
    /// `callee` (strict frames get the throwing accessor). Objects of one kind and length
    /// share a cached shape, so later ones are built without per-property transitions.
    #[inline(never)]
    /// The arguments object in `ctx` for a mapped parameter, with the index that still
    /// aliases the parameter's slot.
    fn mapped_param_link(&self, ctx: CtxRef, packed: u32) -> Option<(ObjRef, usize)> {
        let (slot, args_slot) = (packed & 0xFFFF, packed >> 16);
        let Val::Object(o) = self.heap.ctx(ctx).slots.get(args_slot as usize)? else {
            return None;
        };
        let m = self.heap.get(*o).arg_map.as_ref()?;
        if m.ctx != ctx {
            return None;
        }
        Some((*o, m.index_of(slot)?))
    }

    fn mapped_param_get(&self, ctx: CtxRef, packed: u32) -> Val {
        if let Some((o, i)) = self.mapped_param_link(ctx, packed) {
            let obj = self.heap.get(o);
            if obj.arg_map.as_ref().is_some_and(|m| m.shape == obj.shape.0)
                && let Some(Slot::Data(v)) = obj.slots.get(i)
            {
                return v.clone();
            }
            if let Some(Property { slot: Slot::Data(v), .. }) = self.heap.get_prop(o, &i.to_string()) {
                return v;
            }
        }
        self.heap.ctx(ctx).slots[(packed & 0xFFFF) as usize].clone()
    }

    fn mapped_param_set(&mut self, ctx: CtxRef, packed: u32, v: Val) {
        self.heap.ctx_mut(ctx).slots[(packed & 0xFFFF) as usize] = v.clone();
        if let Some((o, i)) = self.mapped_param_link(ctx, packed) {
            let obj = self.heap.get_mut(o);
            if obj.arg_map.as_ref().is_some_and(|m| m.shape == obj.shape.0)
                && let Some(slot @ Slot::Data(_)) = obj.slots.get_mut(i)
            {
                *slot = Slot::Data(v);
                return;
            }
            let key: Rc<str> = Rc::from(i.to_string());
            if let Some(p) = self.heap.get_prop(o, &key)
                && matches!(p.slot, Slot::Data(_))
            {
                self.heap.insert_prop(o, key, Property { slot: Slot::Data(v), ..p });
            }
        }
    }

    /// Before a define, delete or freeze on a mapped arguments object: each mapped
    /// parameter takes the current value of its index.
    pub(crate) fn args_map_pull(&mut self, o: ObjRef) {
        let Some(m) = self.heap.get(o).arg_map.as_deref().cloned() else { return };
        for (i, &s) in m.slots.iter().enumerate() {
            if s != u32::MAX
                && let Some(Property { slot: Slot::Data(v), .. }) = self.heap.get_prop(o, &i.to_string())
            {
                self.heap.ctx_mut(m.ctx).slots[s as usize] = v;
            }
        }
    }

    /// After such a change (§10.4.4.2, §10.4.4.5): an index whose property is gone, an
    /// accessor or read-only stops aliasing; a data value is copied to the parameter.
    pub(crate) fn args_map_push(&mut self, o: ObjRef) {
        let Some(m) = self.heap.get(o).arg_map.as_deref().cloned() else { return };
        let mut slots = m.slots.clone();
        for (i, s) in slots.iter_mut().enumerate() {
            if *s == u32::MAX {
                continue;
            }
            match self.heap.get_prop(o, &i.to_string()) {
                Some(Property { slot: Slot::Data(v), writable, .. }) => {
                    self.heap.ctx_mut(m.ctx).slots[*s as usize] = v;
                    if !writable {
                        *s = u32::MAX;
                    }
                }
                _ => *s = u32::MAX,
            }
        }
        if let Some(am) = self.heap.get_mut(o).arg_map.as_mut() {
            am.slots = slots;
        }
    }

    pub(crate) fn make_arguments_object(&mut self, fi: usize) -> ObjRef {
        let strict = self.frames[fi].code.strict || self.frames[fi].code.unmapped_args;
        let callee = self.frames[fi].callee;
        let kind = if strict { 0 } else if callee.is_some() { 1 } else { 2 };
        let len = self.frame_args(fi).len();
        let cached = if len < ARGS_SHAPE_MAX { self.args_shapes[kind][len] } else { 0 };
        if cached != 0 {
            let mut slots = Vec::with_capacity(len + 2);
            let a: Vec<Val> = self.frame_args(fi).to_vec();
            slots.extend(a.into_iter().map(Slot::Data));
            slots.push(Slot::Data(Val::Number(len as f64)));
            if strict {
                let t = self.realm.throw_type_error;
                slots.push(Slot::Accessor { get: Some(t), set: Some(t) });
            } else if let Some(c) = callee {
                slots.push(Slot::Data(Val::Object(c)));
            }
            let mut obj = Object::new(Some(self.realm.object_proto), ObjectKind::Ordinary);
            obj.is_arguments = true;
            obj.shape = crate::heap::ShapeId(cached);
            obj.slots = slots;
            obj.insert_sym(self.realm.sym_iterator, Property::hidden(Val::Object(self.realm.array_values)));
            return self.heap.alloc(obj);
        }
        let args = self.frame_args(fi).to_vec();
        let mut obj = Object::new(Some(self.realm.object_proto), ObjectKind::Ordinary);
        obj.is_arguments = true;
        let o = self.heap.alloc(obj);
        for (i, a) in args.into_iter().enumerate() {
            self.heap.insert_prop(o, Rc::from(i.to_string()), Property::data(a));
        }
        self.heap.insert_prop(o, Rc::from("length"), Property::hidden(Val::Number(len as f64)));
        let values = self.realm.array_values;
        let sym_it = self.realm.sym_iterator;
        self.define_sym_hidden_v(o, sym_it, Val::Object(values));
        if strict {
            let t = self.realm.throw_type_error;
            let slot = Slot::Accessor { get: Some(t), set: Some(t) };
            self.heap.insert_prop(o, Rc::from("callee"), Property { slot, enumerable: false, writable: false, configurable: false });
        } else if let Some(callee) = callee {
            self.define_hidden_v(o, "callee", Val::Object(callee));
        }
        let shape = self.heap.get(o).shape;
        if len < ARGS_SHAPE_MAX && shape != crate::heap::DICT_SHAPE {
            self.args_shapes[kind][len] = shape.0;
        }
        o
    }

    /// The elements of `o` when it is an arguments object nobody has reshaped (no property
    /// added, deleted or redefined) and its `length` still covers exactly its own indices:
    /// `CreateListFromArrayLike` then reads the same values as the generic path.
    pub(crate) fn arguments_fast_list(&self, o: ObjRef) -> Option<Vec<Val>> {
        let obj = self.heap.get(o);
        if !obj.is_arguments || obj.shape == crate::heap::DICT_SHAPE {
            return None;
        }
        let shape = obj.shape.0;
        let n = self.args_shapes.iter().find_map(|row| row.iter().position(|&s| s == shape))?;
        match obj.slots.get(n) {
            Some(Slot::Data(Val::Number(l))) if *l == n as f64 => {}
            _ => return None,
        }
        obj.slots[..n]
            .iter()
            .map(|s| match s {
                Slot::Data(v) => Some(v.clone()),
                _ => None,
            })
            .collect()
    }

    /// Inline-cache hit for a named property write on `r`: an own writable data slot, or an
    /// add-property transition whose prototype chain is unchanged. Takes the value out of `v`
    /// and returns `true` on a hit; on a miss `v` is left for the generic path.
    #[inline(always)]
    fn prop_ic_set(&mut self, r: ObjRef, code: &FunctionCode, ic_idx: usize, v: &mut Option<Val>) -> bool {
        let Some(ic) = code.prop_ic.get(ic_idx) else { return false };
        let epoch = self.heap.proto_epoch;
        let obj = self.heap.get_mut(r);
        let shape = obj.shape.0;
        if shape == 0 {
            return false;
        }
        for k in 0..PROP_IC_CAP {
            if ic.shapes[k].get() == shape {
                let e = ic.entries[k].get();
                if e.kind == PROP_IC_OWN_WRITABLE {
                    obj.slots[e.slot as usize] = Slot::Data(v.take().unwrap());
                    return true;
                } else if e.kind == PROP_IC_TRANSITION
                    && e.epoch == epoch
                    && obj.proto.map_or(u32::MAX, |p| p.0) == e.proto
                    && obj.extensible
                    && !obj.is_proto
                {
                    obj.shape = ShapeId(e.aux);
                    obj.slots.push(Slot::Data(v.take().unwrap()));
                    return true;
                }
            }
        }
        false
    }

    /// Inline-cache hit for a named property read on `r`: own or prototype data slot whose
    /// shape (and, for prototype hits, prototype epoch) still matches. `None` means the caller
    /// takes the generic path, which also refills the cache.
    #[inline(always)]
    fn prop_ic_get(&self, r: ObjRef, code: &FunctionCode, ic_idx: usize) -> Option<Val> {
        let ic = code.prop_ic.get(ic_idx)?;
        let obj = self.heap.get(r);
        let shape = obj.shape.0;
        if shape == 0 {
            return None;
        }
        for k in 0..PROP_IC_CAP {
            if ic.shapes[k].get() == shape {
                let e = ic.entries[k].get();
                if e.kind == PROP_IC_OWN_WRITABLE || e.kind == PROP_IC_OWN_READONLY {
                    if let Slot::Data(ref v) = obj.slots[e.slot as usize] {
                        return Some(v.clone());
                    }
                } else if e.kind == PROP_IC_PROTO
                    && e.epoch == self.heap.proto_epoch
                    && obj.proto.map_or(u32::MAX, |p| p.0) == e.proto
                    && let Slot::Data(ref v) = self.heap.get(ObjRef(e.aux)).slots[e.slot as usize]
                {
                    return Some(v.clone());
                } else if e.kind == PROP_IC_PROTO_DICT
                    && e.epoch == self.heap.proto_epoch
                    && obj.proto.map_or(u32::MAX, |p| p.0) == e.proto
                    && let Some(d) = &self.heap.get(ObjRef(e.aux)).dict
                    && let Some((_, Property { slot: Slot::Data(v), .. })) = d.entry_at(e.slot as usize)
                {
                    return Some(v.clone());
                } else if e.kind == PROP_IC_ABSENT
                    && e.epoch == self.heap.proto_epoch
                    && obj.proto.map_or(u32::MAX, |p| p.0) == e.proto
                    // Shapes alone do not tell a proxy or other exotic object from a plain one.
                    && matches!(obj.kind, ObjectKind::Ordinary | ObjectKind::Array(_) | ObjectKind::Closure { .. })
                {
                    return Some(Val::Undefined);
                }
            }
        }
        None
    }

    #[inline(never)]
    fn get_const_prop_ic(&mut self, obj: &Val, code: &FunctionCode, ic_idx: usize, idx: u32) -> Result<Val, Val> {
        let key: &str = match &code.consts[idx as usize] {
            Val::String(s) => s,
            _ => "",
        };
        if let Val::Number(_) = obj {
            let np = self.realm.number_proto;
            if let Some(v) = self.prim_prop_ic_get(code, ic_idx, NUM_PSEUDO_SHAPE, np) {
                return Ok(v);
            }
            let val = self.get_v(obj, key)?;
            if key != "length" && array_index(key).is_none() {
                self.cache_prim_prop(code, ic_idx, key, &val, NUM_PSEUDO_SHAPE, np);
            }
            return Ok(val);
        }
        // A string's own properties are its length and indices; anything else comes from
        // `String.prototype`, cached like a number's properties.
        if obj.is_str() && key != "length" && array_index(key).is_none() {
            let sp = self.realm.string_proto;
            if let Some(v) = self.prim_prop_ic_get(code, ic_idx, STR_PSEUDO_SHAPE, sp) {
                return Ok(v);
            }
            let val = self.get_v(obj, key)?;
            self.cache_prim_prop(code, ic_idx, key, &val, STR_PSEUDO_SHAPE, sp);
            return Ok(val);
        }
        let val = self.get_v(obj, key)?;
        // Populate monomorphic IC for non-special keys on shape-backed objects.
        if let Val::Object(r) = *obj
            && key != "prototype"
            && key != "length"
            && array_index(key).is_none()
        {
            let recv_shape = self.heap.get(r).shape;
            let recv_proto = self.heap.get(r).proto.map_or(u32::MAX, |p| p.0);
            if recv_shape != DICT_SHAPE {
                if let Some((slot_idx, attrs, Slot::Data(_))) = self.heap.get_prop_slot(r, key)
                    && slot_idx <= u16::MAX as u32
                    && let Some(ic) = code.prop_ic.get(ic_idx)
                {
                    ic.insert(
                        recv_shape.0,
                        PropIcEntry {
                            proto: recv_proto,
                            aux: 0,
                            epoch: 0,
                            slot: slot_idx as u16,
                            kind: if attrs.writable { PROP_IC_OWN_WRITABLE } else { PROP_IC_OWN_READONLY },
                        },
                    );
                } else {
                    // Check prototype chain for a shape-backed data property (e.g. `p.add`, `a.push`).
                    let mut cur = self.heap.get(r).proto;
                    while let Some(h) = cur {
                        let h_shape = self.heap.get(h).shape;
                        // A big prototype in dictionary mode: cache the entry's index.
                        if h_shape == DICT_SHAPE
                            && let Some(d) = &self.heap.get(h).dict
                            && let Some(i) = d.position(key)
                            && i <= u16::MAX as usize
                            && matches!(d.entry_at(i), Some((_, Property { slot: Slot::Data(_), .. })))
                            && matches!(self.heap.get(h).kind, ObjectKind::Ordinary | ObjectKind::Closure { .. })
                            && let Some(ic) = code.prop_ic.get(ic_idx)
                        {
                            ic.insert(
                                recv_shape.0,
                                PropIcEntry {
                                    proto: recv_proto,
                                    aux: h.0,
                                    epoch: self.heap.proto_epoch,
                                    slot: i as u16,
                                    kind: PROP_IC_PROTO_DICT,
                                },
                            );
                            break;
                        }
                        if h_shape != DICT_SHAPE
                            && let Some((slot_idx, _, Slot::Data(_))) = self.heap.get_prop_slot(h, key)
                            && slot_idx <= u16::MAX as u32
                            && let Some(ic) = code.prop_ic.get(ic_idx)
                        {
                            ic.insert(
                                recv_shape.0,
                                PropIcEntry {
                                    proto: recv_proto,
                                    aux: h.0,
                                    epoch: self.heap.proto_epoch,
                                    slot: slot_idx as u16,
                                    kind: PROP_IC_PROTO,
                                },
                            );
                            break;
                        }
                        if self.heap.get_prop_slot(h, key).is_some() {
                            break;
                        }
                        cur = self.heap.get(h).proto;
                    }
                    if matches!(val, Val::Undefined) && self.absent_on_chain(r, key)
                        && let Some(ic) = code.prop_ic.get(ic_idx) {
                            ic.insert(
                                recv_shape.0,
                                PropIcEntry {
                                    proto: recv_proto,
                                    aux: 0,
                                    epoch: self.heap.proto_epoch,
                                    slot: 0,
                                    kind: PROP_IC_ABSENT,
                                },
                            );
                        }
                }
            }
        }
        Ok(val)
    }

    /// Cached read of a named property on a number or string primitive (`pseudo` tells
    /// which), which looks it up from the realm's prototype `proto`: a data property found
    /// on that chain, or a known absence.
    fn prim_prop_ic_get(&self, code: &FunctionCode, ic_idx: usize, pseudo: u32, proto: ObjRef) -> Option<Val> {
        let ic = code.prop_ic.get(ic_idx)?;
        let np = proto.0;
        for k in 0..PROP_IC_CAP {
            if ic.shapes[k].get() == pseudo {
                let e = ic.entries[k].get();
                if e.epoch != self.heap.proto_epoch || e.proto != np {
                    continue;
                }
                if e.kind == PROP_IC_ABSENT {
                    return Some(Val::Undefined);
                }
                if e.kind == PROP_IC_PROTO
                    && let Slot::Data(ref v) = self.heap.get(ObjRef(e.aux)).slots[e.slot as usize]
                {
                    return Some(v.clone());
                }
            }
        }
        None
    }

    /// Records in the IC where a number's property `key` (not `length` or an index) was found,
    /// valid while `Number.prototype` stays the realm's and `heap.proto_epoch` holds.
    fn cache_prim_prop(&mut self, code: &FunctionCode, ic_idx: usize, key: &str, val: &Val, pseudo: u32, np: ObjRef) {
        // Changes to `Number.prototype` / `String.prototype` must move the epoch like any
        // other prototype's.
        self.heap.get_mut(np).is_proto = true;
        let epoch = self.heap.proto_epoch;
        let mut cur = Some(np);
        let mut depth = 0;
        while let Some(h) = cur {
            depth += 1;
            if depth > 32 || (h != np && !self.heap.get(h).is_proto) {
                return;
            }
            if self.heap.get(h).shape != DICT_SHAPE
                && let Some((slot_idx, _, Slot::Data(_))) = self.heap.get_prop_slot(h, key)
                && slot_idx <= u16::MAX as u32
            {
                if let Some(ic) = code.prop_ic.get(ic_idx) {
                    ic.insert(
                        pseudo,
                        PropIcEntry { proto: np.0, aux: h.0, epoch, slot: slot_idx as u16, kind: PROP_IC_PROTO },
                    );
                }
                return;
            }
            if self.own_slot(h, key).is_some() {
                return;
            }
            cur = self.heap.get(h).proto;
        }
        if matches!(val, Val::Undefined)
            && self.absent_on_chain(np, key)
            && let Some(ic) = code.prop_ic.get(ic_idx)
        {
            ic.insert(pseudo, PropIcEntry { proto: np.0, aux: 0, epoch, slot: 0, kind: PROP_IC_ABSENT });
        }
    }

    /// Whether `key` (not `length`, `prototype` or an index) is missing from `r` and its whole
    /// prototype chain, with every object on it a plain object, array or function, so that
    /// the answer stays true while `r`'s shape and prototype and `heap.proto_epoch` hold.
    fn absent_on_chain(&mut self, r: ObjRef, key: &str) -> bool {
        let mut cur = Some(r);
        let mut depth = 0;
        while let Some(o) = cur {
            depth += 1;
            if depth > 32 {
                return false;
            }
            let obj = self.heap.get(o);
            if !matches!(
                obj.kind,
                ObjectKind::Ordinary | ObjectKind::Array(_) | ObjectKind::Closure { .. } | ObjectKind::NumberBox(_)
            ) {
                return false;
            }
            // Every object after the receiver must be a prototype, so changes to it move the epoch.
            if o != r && !obj.is_proto {
                return false;
            }
            if self.own_slot(o, key).is_some() {
                return false;
            }
            cur = self.heap.get(o).proto;
        }
        true
    }

    #[inline(never)]
    fn set_const_prop_ic(
        &mut self,
        obj: &Val,
        code: &FunctionCode,
        ic_idx: usize,
        idx: u32,
        val: Val,
        strict: bool,
    ) -> Result<(), Val> {
        let key = match &code.consts[idx as usize] {
            Val::String(s) => Rc::clone(s),
            _ => Rc::from(""),
        };
        let pre = if let Val::Object(r) = *obj {
            let o = self.heap.get(r);
            Some((r, o.shape, o.proto.map_or(u32::MAX, |p| p.0), o.slots.len(), o.is_proto, matches!(o.kind, ObjectKind::Array(_))))
        } else {
            None
        };
        self.set_v(obj, Rc::clone(&key), val, strict)?;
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
                    && let Some(ic) = code.prop_ic.get(ic_idx)
                {
                    ic.insert(
                        old_shape.0,
                        PropIcEntry {
                            proto: old_proto,
                            aux: 0,
                            epoch: 0,
                            slot: slot_idx as u16,
                            kind: PROP_IC_OWN_WRITABLE,
                        },
                    );
                }
            } else if new_shape != DICT_SHAPE
                && new_len == old_len + 1
                // The added slot must be `key` itself. A setter up the prototype chain
                // (Lit's reactive properties) can add a different property instead; caching
                // that as a transition would later skip the setter and write this value
                // into the other property's slot.
                && matches!(self.heap.get_prop_slot(r, &key), Some((i, a, Slot::Data(_))) if i as usize == old_len && a.writable)
                && let Some(ic) = code.prop_ic.get(ic_idx)
            {
                ic.insert(
                    old_shape.0,
                    PropIcEntry {
                        proto: old_proto,
                        aux: new_shape.0,
                        epoch: self.heap.proto_epoch,
                        slot: old_len as u16,
                        kind: PROP_IC_TRANSITION,
                    },
                );
            }
        }
        Ok(())
    }

    #[inline(never)]
    fn op_define_field_ic(&mut self, o: ObjRef, code: &FunctionCode, ic_idx: usize, idx: u32, v: Val) -> Result<(), Val> {
        let key = match &code.consts[idx as usize] {
            Val::String(s) => Rc::clone(s),
            _ => Rc::from(""),
        };
        if &*key == "__proto__" {
            match v {
                Val::Object(p) => self.heap.set_proto(o, Some(p)),
                Val::Null => self.heap.set_proto(o, None),
                _ => {}
            }
            return Ok(());
        }
        let old_shape = self.heap.get(o).shape;
        let old_len = self.heap.get(o).slots.len();
        let is_arr = matches!(self.heap.get(o).kind, ObjectKind::Array(_));
        self.define_v(o, key, v);
        if old_shape != DICT_SHAPE && !is_arr && !self.heap.get(o).is_proto {
            let new_shape = self.heap.get(o).shape;
            if new_shape != DICT_SHAPE
                && new_shape != old_shape
                && self.heap.get(o).slots.len() == old_len + 1
                && let Some(ic) = code.prop_ic.get(ic_idx)
            {
                ic.insert(
                    old_shape.0,
                    PropIcEntry {
                        proto: 0,
                        aux: new_shape.0,
                        epoch: 0,
                        slot: old_len as u16,
                        kind: PROP_IC_TRANSITION,
                    },
                );
            }
        }
        Ok(())
    }

    /// A class field definition (ES2022 DefineField): CreateDataPropertyOrThrow on the
    /// receiver. Unlike an object literal, `__proto__` is an ordinary property name, and a
    /// receiver that is non-extensible or has a non-configurable property of that name throws.
    #[inline(never)]
    fn op_define_class_field(&mut self, o: ObjRef, code: &FunctionCode, ic_idx: usize, idx: u32, v: Val) -> Result<(), Val> {
        let key = match &code.consts[idx as usize] {
            Val::String(s) => Rc::clone(s),
            _ => Rc::from(""),
        };
        let fast = {
            let obj = self.heap.get(o);
            matches!(obj.kind, ObjectKind::Ordinary) && obj.extensible && obj.arg_map.is_none()
        };
        if fast && self.heap.get_prop(o, &key).is_none() {
            let old_shape = self.heap.get(o).shape;
            let old_len = self.heap.get(o).slots.len();
            self.define_v(o, Rc::clone(&key), v);
            if old_shape != DICT_SHAPE && !self.heap.get(o).is_proto {
                let new_shape = self.heap.get(o).shape;
                if new_shape != DICT_SHAPE
                    && new_shape != old_shape
                    && self.heap.get(o).slots.len() == old_len + 1
                    && let Some(ic) = code.prop_ic.get(ic_idx)
                {
                    ic.insert(
                        old_shape.0,
                        PropIcEntry {
                            proto: 0,
                            aux: new_shape.0,
                            epoch: 0,
                            slot: old_len as u16,
                            kind: PROP_IC_TRANSITION,
                        },
                    );
                }
            }
            return Ok(());
        }
        self.create_data_property_or_throw(o, &Val::String(key), v)
    }

    /// DefinePropertyOrThrow for a method or accessor with a computed name: a class
    /// constructor's own `prototype` (or any other non-configurable property) cannot be
    /// replaced, so `static ['prototype']() {}` throws a TypeError.
    fn check_redefinable(&mut self, o: ObjRef, key: &str) -> Result<(), Val> {
        if let Some(p) = self.get_own_property(o, key)
            && !p.configurable
        {
            return Err(self.type_error_v(&format!("Cannot redefine property: {key}")));
        }
        Ok(())
    }

    /// CreateDataPropertyOrThrow(o, key, v): defines {value, writable, enumerable,
    /// configurable: true}, throwing a TypeError when the object refuses it.
    pub(crate) fn create_data_property_or_throw(&mut self, o: ObjRef, key: &Val, v: Val) -> Result<(), Val> {
        let desc = self.heap.alloc(Object::new(Some(self.realm.object_proto), ObjectKind::Ordinary));
        self.define_v(desc, Rc::from("value"), v);
        self.define_v(desc, Rc::from("writable"), Val::Bool(true));
        self.define_v(desc, Rc::from("enumerable"), Val::Bool(true));
        self.define_v(desc, Rc::from("configurable"), Val::Bool(true));
        if !self.define_own_property_v(o, key, &Val::Object(desc))? {
            let name = match key {
                Val::String(s) => s.to_string(),
                _ => String::from("symbol"),
            };
            return Err(self.type_error_v(&format!("Cannot define property {name}, object is not extensible or the property is not configurable")));
        }
        Ok(())
    }

    /// The shared `[this, constructor, new.target]` cell of frame `fi`, made on first use.
    /// An arrow function or eval made in a derived constructor before `super()` runs gets
    /// this cell, so `this`, `super()` and `new.target` inside it see the constructor's
    /// own bindings, and a `super()` inside it binds the constructor's `this` (§9.1.1.3).
    fn this_cell(&mut self, fi: usize) -> ObjRef {
        if let Some(c) = self.frames[fi].this_cell {
            return c;
        }
        let f = &self.frames[fi];
        let cell = vec![f.this.clone(), f.callee.map_or(Val::Undefined, Val::Object), f.new_target.map_or(Val::Undefined, Val::Object)];
        let c = self.heap.alloc(Object::new(None, ObjectKind::Array(cell)));
        self.frames[fi].this_cell = Some(c);
        c
    }

    /// Gives arrow `f`, just made in frame `fi`, what it needs of the enclosing function:
    /// its `new.target` and, in a derived constructor, the shared `this` cell.
    #[cold]
    #[inline(never)]
    fn attach_arrow_env(&mut self, fi: usize, f: ObjRef, fcode_uses_env: bool) {
        // Arrows see the enclosing function's `new.target`, and, before `super()`
        // has bound `this`, share the constructor's `this` cell.
        let nt = if fcode_uses_env { self.frames[fi].new_target } else { None };
        let mut cell = None;
        // Only a derived constructor (and the arrows and evals inside it) can
        // run `super()` or start with an unbound `this`.
        let in_derived = self.frames[fi].this_cell.is_some() || self.frames[fi].code.is_derived_constructor;
        if in_derived && (fcode_uses_env || matches!(self.frames[fi].this, Val::Empty)) {
            let c = self.this_cell(fi);
            cell = Some(c);
            if matches!(self.frames[fi].this, Val::Empty) {
                let t = self.this_cell_get(c, 0);
                if !matches!(t, Val::Empty) {
                    self.frames[fi].this = t.clone();
                    if let ObjectKind::Closure { this, .. } = &mut self.heap.get_mut(f).kind {
                        *this = Some(t);
                    }
                }
            }
        }
        if let Some(env) = cell.or(nt)
            && let ObjectKind::Closure { arrow_env, .. } = &mut self.heap.get_mut(f).kind
        {
            *arrow_env = Some(env);
        }
    }

    /// An arrow's `(new.target, this cell)` from its `arrow_env`.
    #[inline]
    fn split_arrow_env(&self, env: Option<ObjRef>) -> (Option<ObjRef>, Option<ObjRef>) {
        match env {
            None => (None, None),
            Some(c) => self.split_arrow_env_slow(c),
        }
    }

    #[cold]
    #[inline(never)]
    fn split_arrow_env_slow(&self, c: ObjRef) -> (Option<ObjRef>, Option<ObjRef>) {
        if matches!(self.heap.get(c).kind, ObjectKind::Array(_)) { (self.this_cell_get(c, 2).as_object(), Some(c)) } else { (Some(c), None) }
    }

    fn this_cell_get(&self, c: ObjRef, i: usize) -> Val {
        match &self.heap.get(c).kind {
            ObjectKind::Array(el) => el.get(i).cloned().unwrap_or(Val::Undefined),
            _ => Val::Undefined,
        }
    }

    /// `this` of frame `fi` when the frame itself still holds none: the value a `super()`
    /// stored in its shared cell, or a ReferenceError while `this` is uninitialised.
    #[cold]
    #[inline(never)]
    fn resolve_uninit_this(&mut self, fi: usize) -> Result<Val, Val> {
        if let Some(c) = self.frames[fi].this_cell {
            let t = self.this_cell_get(c, 0);
            if !matches!(t, Val::Empty) {
                self.frames[fi].this = t.clone();
                return Ok(t);
            }
        }
        self.op_uninit_this_error()?;
        Ok(Val::Undefined)
    }

    #[cold]
    #[inline(never)]
    fn op_uninit_this_error(&mut self) -> Result<(), Val> {
        Err(self.reference_error_v("Must call super constructor in derived class before accessing 'this' or returning from derived constructor"))
    }

    #[cold]
    #[inline(never)]
    fn op_derived_return(&mut self, result: Val, this_val: Val) -> Result<Val, Val> {
        if matches!(result, Val::Object(_)) {
            return Ok(result);
        }
        if matches!(result, Val::Undefined) {
            if matches!(this_val, Val::Empty) {
                return Err(self.reference_error_v("Must call super constructor in derived class before accessing 'this' or returning from derived constructor"));
            }
            return Ok(this_val);
        }
        Err(self.type_error_v("Derived constructors may only return object or undefined"))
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

    fn super_base(&mut self, fi: usize) -> Result<ObjRef, Val> {
        let home = self.frames[fi].home.ok_or_else(|| self.type_error_v("Invalid 'super' reference"))?;
        self.heap.get(home).proto.ok_or_else(|| self.type_error_v("Cannot read properties of null (super)"))
    }

    fn set_super(&mut self, fi: usize, key: Rc<str>, v: Val, strict: bool) -> Result<(), Val> {
        let mut receiver = self.frames[fi].this.clone();
        if matches!(receiver, Val::Empty) {
            receiver = self.resolve_uninit_this(fi)?;
        }
        let base = self.super_base(fi)?;
        self.set_super_with(base, receiver, key, v, strict)
    }

    /// PutValue of a super reference whose base was already read (`super[expr] = v`).
    fn set_super_on(
        &mut self,
        fi: usize,
        base: ObjRef,
        key: Rc<str>,
        v: Val,
        strict: bool,
    ) -> Result<(), Val> {
        let mut receiver = self.frames[fi].this.clone();
        if matches!(receiver, Val::Empty) {
            receiver = self.resolve_uninit_this(fi)?;
        }
        self.set_super_with(base, receiver, key, v, strict)
    }

    fn set_super_with(
        &mut self,
        base: ObjRef,
        receiver: Val,
        key: Rc<str>,
        v: Val,
        strict: bool,
    ) -> Result<(), Val> {
        // Check prototype chain starting at `base` for an accessor setter.
        let mut cur = Some(base);
        while let Some(o) = cur {
            if let Some(Slot::Accessor { set, .. }) = self.own_slot(o, &key) {
                return match set {
                    Some(s) => {
                        self.call_v(&Val::Object(s), receiver, &[v])?;
                        Ok(())
                    }
                    None if strict => Err(self.type_error_v(&format!("Cannot set property {key} which has only a getter"))),
                    None => Ok(()),
                };
            }
            cur = self.heap.get(o).proto;
        }
        // Otherwise define/set on `receiver`. A module namespace receiver first reads its
        // own export (OrdinarySetWithOwnDescriptor step 2.c: a TDZ ReferenceError), then
        // refuses the redefinition.
        if let Val::Object(r) = receiver
            && self.heap.get(r).is_module_ns
        {
            if self.heap.get(r).deferred_ns && &*key != "then" {
                self.ensure_deferred_ns(r)?;
            }
            if let Some(p) = self.get_own_property(r, &key) {
                self.module_ns_own_property(p)?;
            }
            if strict {
                return Err(self.type_error_v(&format!("Cannot assign to property '{key}' of a module namespace")));
            }
            return Ok(());
        }
        self.set_v(&receiver, key, v, strict)
    }

    /// PrivateFieldAdd / PrivateMethodOrAccessorAdd step 1 (nonextensible-applies-to-
    /// private): a non-extensible object cannot gain private elements.
    fn check_private_add(&mut self, o: ObjRef, key: &str) -> Result<(), Val> {
        let obj = self.heap.get(o);
        if !obj.extensible && !matches!(obj.kind, ObjectKind::Proxy(_)) {
            return Err(self.type_error_v(&format!(
                "Cannot define private element #{key} on a non-extensible object"
            )));
        }
        Ok(())
    }

    fn brand_id(v: &Val) -> u64 {
        match v {
            Val::Number(n) => *n as u64,
            _ => 0,
        }
    }

    fn val_as_bigint(v: &Val) -> BigInt {
        match v {
            Val::SmallBigInt(n) => BigInt::from_i64(*n),
            Val::BigInt(b) => (**b).clone(),
            _ => unreachable!("non-BigInt value"),
        }
    }

    fn bigint_binop(&mut self, na: &Val, nb: &Val, kind: NumBinOp) -> Result<Val, Val> {
        if let (Val::SmallBigInt(x), Val::SmallBigInt(y)) = (na, nb) {
            let fast = match kind {
                NumBinOp::Sub => x.checked_sub(*y).map(Val::SmallBigInt),
                NumBinOp::Mul => x.checked_mul(*y).map(Val::SmallBigInt),
                NumBinOp::Div => {
                    if *y == 0 {
                        return Err(self.range_error_v("Division by zero"));
                    }
                    x.checked_div(*y).map(Val::SmallBigInt)
                }
                NumBinOp::Mod => {
                    if *y == 0 {
                        return Err(self.range_error_v("Division by zero"));
                    }
                    Some(Val::SmallBigInt(x.checked_rem(*y).unwrap_or(0)))
                }
                NumBinOp::BitAnd => Some(Val::SmallBigInt(*x & *y)),
                NumBinOp::BitOr => Some(Val::SmallBigInt(*x | *y)),
                NumBinOp::BitXor => Some(Val::SmallBigInt(*x ^ *y)),
                NumBinOp::Shl => {
                    if *y >= 0 && *y < 64 {
                        let s = *y as u32;
                        let r = x.wrapping_shl(s);
                        ((r >> s) == *x).then_some(Val::SmallBigInt(r))
                    } else {
                        None
                    }
                }
                NumBinOp::Shr => {
                    if *y >= 0 && *y < 64 {
                        Some(Val::SmallBigInt(*x >> (*y as u32)))
                    } else if *y >= 64 {
                        Some(Val::SmallBigInt(if *x < 0 { -1 } else { 0 }))
                    } else {
                        None
                    }
                }
                NumBinOp::UShr => {
                    return Err(self.type_error_v("BigInts have no unsigned right shift, use >> instead"));
                }
                NumBinOp::Exp => None,
            };
            if let Some(v) = fast {
                return Ok(v);
            }
        }
        let x = Self::val_as_bigint(na);
        let y = Self::val_as_bigint(nb);
        let res = match kind {
            NumBinOp::Sub => x.sub(&y),
            NumBinOp::Mul => x.mul(&y).map_err(|m| self.range_error_v(m))?,
            NumBinOp::Div => x.div_rem(&y).map_err(|m| self.range_error_v(m))?.0,
            NumBinOp::Mod => x.div_rem(&y).map_err(|m| self.range_error_v(m))?.1,
            NumBinOp::Exp => x.pow(&y).map_err(|m| self.range_error_v(m))?,
            NumBinOp::Shl => x.shl(&y).map_err(|m| self.range_error_v(m))?,
            NumBinOp::Shr => x.shr(&y).map_err(|m| self.range_error_v(m))?,
            NumBinOp::UShr => return Err(self.type_error_v("BigInts have no unsigned right shift, use >> instead")),
            NumBinOp::BitAnd => x.bit_and(&y),
            NumBinOp::BitOr => x.bit_or(&y),
            NumBinOp::BitXor => x.bit_xor(&y),
        };
        Ok(Val::from_bigint(res))
    }

    #[cold]
    #[inline(never)]
    fn op_inc_local_slow(&mut self, at: usize, delta: f64) -> Result<(), Val> {
        let cur = self.stack[at].clone();
        match self.to_numeric_v(&cur)? {
            Val::SmallBigInt(n) => {
                let d = if delta >= 0.0 { 1i64 } else { -1i64 };
                self.stack[at] = n
                    .checked_add(d)
                    .map(Val::SmallBigInt)
                    .unwrap_or_else(|| {
                        let step = BigInt::one();
                        let b = BigInt::from_i64(n);
                        Val::from_bigint(if delta >= 0.0 { b.add(&step) } else { b.sub(&step) })
                    });
            }
            Val::BigInt(b) => {
                let step = BigInt::one();
                let next = if delta >= 0.0 { b.add(&step) } else { b.sub(&step) };
                self.stack[at] = Val::from_bigint(next);
            }
            Val::Number(n) => self.stack[at] = Val::Number(n + delta),
            _ => unreachable!(),
        }
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn op_update_local_slow(&mut self, at: usize, inc: bool, prefix: bool) -> Result<(), Val> {
        let cur = self.stack[at].clone();
        match self.to_numeric_v(&cur)? {
            Val::SmallBigInt(n) => {
                let old = Val::SmallBigInt(n);
                let d = if inc { 1i64 } else { -1i64 };
                let next = n
                    .checked_add(d)
                    .map(Val::SmallBigInt)
                    .unwrap_or_else(|| {
                        let step = BigInt::one();
                        let b = BigInt::from_i64(n);
                        Val::from_bigint(if inc { b.add(&step) } else { b.sub(&step) })
                    });
                self.stack[at] = next.clone();
                self.stack.push(if prefix { next } else { old });
            }
            Val::BigInt(b) => {
                let step = BigInt::one();
                let next = Val::from_bigint(if inc { b.add(&step) } else { b.sub(&step) });
                self.stack[at] = next.clone();
                self.stack.push(if prefix { next } else { Val::BigInt(b) });
            }
            Val::Number(old) => {
                let new = if inc { old + 1.0 } else { old - 1.0 };
                self.stack[at] = Val::Number(new);
                self.stack.push(Val::Number(if prefix { new } else { old }));
            }
            _ => unreachable!(),
        }
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn op_add_local_val_slow(&mut self, at: usize, rhs: &Val) -> Result<(), Val> {
        let lhs = std::mem::replace(&mut self.stack[at], Val::Undefined);
        if lhs.is_str() && rhs.is_str() {
            let total = lhs.str_byte_len().unwrap_or(0).saturating_add(rhs.str_byte_len().unwrap_or(0));
            if total > crate::value::MAX_ROPE_BYTES {
                self.stack[at] = lhs;
                return Err(self.range_error_v("Invalid string length"));
            }
            let res = concat_str_vals(lhs, rhs.clone())
                .ok_or_else(|| self.range_error_v("Invalid string length"))?;
            self.stack[at] = res;
            return Ok(());
        }
        // A throwing `+` (a Symbol, a throwing `valueOf`) leaves the variable as it was.
        match self.add(&lhs, rhs) {
            Ok(res) => {
                self.stack[at] = res;
                Ok(())
            }
            Err(e) => {
                self.stack[at] = lhs;
                Err(e)
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn op_add_slow(&mut self, b: Val) -> Result<(), Val> {
        let a = self.stack.pop().unwrap_or(Val::Undefined);
        let r = match (&a, &b) {
            (Val::Number(x), Val::Number(y)) => Val::Number(x + y),
            (Val::String(s), Val::Number(n)) => {
                let mut buf = String::with_capacity(s.len() + 24);
                buf.push_str(s);
                write_number_to_string(*n, &mut buf);
                Val::String(Rc::from(buf))
            }
            (Val::Number(n), Val::String(s)) => {
                let mut buf = String::with_capacity(s.len() + 24);
                write_number_to_string(*n, &mut buf);
                buf.push_str(s);
                Val::String(Rc::from(buf))
            }
            _ if a.is_str() && b.is_str() => concat_str_vals(a, b)
                .ok_or_else(|| self.range_error_v("Invalid string length"))?,
            _ => self.add(&a, &b)?,
        };
        self.stack.push(r);
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn op_binop_slow(&mut self, b: Val, kind: NumBinOp) -> Result<(), Val> {
        self.op_num_binop_slow(b, kind)
    }

    #[cold]
    #[inline(never)]
    fn op_num_binop_rhs_num(&mut self, y: f64, kind: NumBinOp) -> Result<(), Val> {
        let a = self.stack.pop().unwrap_or(Val::Undefined);
        let x = self.to_number_v(&a)?;
        self.stack.push(Val::Number(kind.apply(x, y)));
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn op_num_binop_slow(&mut self, b: Val, kind: NumBinOp) -> Result<(), Val> {
        let a = self.stack.pop().unwrap_or(Val::Undefined);
        let na = self.to_numeric_v(&a)?;
        let nb = self.to_numeric_v(&b)?;
        match (&na, &nb) {
            (Val::Number(x), Val::Number(y)) => {
                self.stack.push(Val::Number(kind.apply(*x, *y)));
            }
            (Val::SmallBigInt(_) | Val::BigInt(_), Val::SmallBigInt(_) | Val::BigInt(_)) => {
                let res = self.bigint_binop(&na, &nb, kind)?;
                self.stack.push(res);
            }
            _ => return Err(self.type_error_v("Cannot mix BigInt and other types, use explicit conversions")),
        }
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn op_unary_num_slow(&mut self, kind: UnaryNumOp) -> Result<(), Val> {
        let v = self.stack.pop().unwrap_or(Val::Undefined);
        if matches!(kind, UnaryNumOp::Plus) {
            let n = self.to_number_v(&v)?;
            self.stack.push(Val::Number(n));
            return Ok(());
        }
        match self.to_numeric_v(&v)? {
            Val::Number(n) => {
                let r = match kind {
                    UnaryNumOp::Neg => -n,
                    UnaryNumOp::Plus | UnaryNumOp::ToNumeric => n,
                    UnaryNumOp::BitNot => !to_int32(n) as f64,
                    UnaryNumOp::Inc => n + 1.0,
                    UnaryNumOp::Dec => n - 1.0,
                };
                self.stack.push(Val::Number(r));
            }
            Val::SmallBigInt(n) => {
                let res = match kind {
                    UnaryNumOp::Neg => n
                        .checked_neg()
                        .map(Val::SmallBigInt)
                        .unwrap_or_else(|| Val::from_bigint(BigInt::from_i64(n).neg())),
                    UnaryNumOp::ToNumeric => Val::SmallBigInt(n),
                    UnaryNumOp::BitNot => Val::SmallBigInt(!n),
                    UnaryNumOp::Inc => n
                        .checked_add(1)
                        .map(Val::SmallBigInt)
                        .unwrap_or_else(|| Val::from_bigint(BigInt::from_i64(n).add(&BigInt::one()))),
                    UnaryNumOp::Dec => n
                        .checked_sub(1)
                        .map(Val::SmallBigInt)
                        .unwrap_or_else(|| Val::from_bigint(BigInt::from_i64(n).sub(&BigInt::one()))),
                    UnaryNumOp::Plus => unreachable!(),
                };
                self.stack.push(res);
            }
            Val::BigInt(b) => {
                let res = match kind {
                    UnaryNumOp::Neg => Val::from_bigint(b.neg()),
                    UnaryNumOp::ToNumeric => Val::BigInt(b),
                    UnaryNumOp::BitNot => Val::from_bigint(b.bit_not()),
                    UnaryNumOp::Inc => Val::from_bigint(b.add(&BigInt::one())),
                    UnaryNumOp::Dec => Val::from_bigint(b.sub(&BigInt::one())),
                    UnaryNumOp::Plus => unreachable!(),
                };
                self.stack.push(res);
            }
            _ => unreachable!(),
        }
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn op_eq_stack(&mut self, invert: bool) -> Result<(), Val> {
        let b = self.stack.pop().unwrap_or(Val::Undefined);
        let a = self.stack.pop().unwrap_or(Val::Undefined);
        let r = if invert { self.op_loose_neq(&a, &b)? } else { self.op_loose_eq(&a, &b)? };
        self.stack.push(r);
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn op_cmp_slow(&mut self, b: Val, kind: CmpOp) -> Result<(), Val> {
        let a = self.stack.pop().unwrap_or(Val::Undefined);
        let r = match kind {
            CmpOp::Lt => self.compare(&a, &b, true)? == Some(true),
            CmpOp::Gt => self.compare(&b, &a, false)? == Some(true),
            CmpOp::LtEq => self.compare(&b, &a, false)? == Some(false),
            CmpOp::GtEq => self.compare(&a, &b, true)? == Some(false),
        };
        self.stack.push(Val::Bool(r));
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn op_not_lt_slow(&mut self, at: usize, rhs: &Val, is_lte: bool) -> Result<bool, Val> {
        let lhs = self.stack[at].clone();
        if is_lte {
            Ok(self.compare(rhs, &lhs, false)? != Some(false))
        } else {
            Ok(self.compare(&lhs, rhs, true)? != Some(true))
        }
    }

    #[cold]
    #[inline(never)]
    fn op_load_global_slow(&mut self, code: &FunctionCode, n: u32) -> Result<(), Val> {
        let key = match &code.consts[n as usize] {
            Val::String(s) => Rc::clone(s),
            _ => Rc::from(""),
        };
        let v = self.load_global(&key)?;
        self.global_ic_fill(code, n, &key);
        self.stack.push(v);
        Ok(())
    }

    #[cold]
    #[inline(never)]
    /// Executes a direct `eval(...)` call against the active frame's live scope chain.
    fn exec_direct_eval(
        &mut self,
        fi: usize,
        callee: Val,
        this: Val,
        args: Vec<Val>,
        code: &FunctionCode,
        in_class_field: bool,
    ) -> Result<ColdAction, Val> {
        if matches!(callee, Val::Object(o) if o == self.realm.eval_fn) {
            let arg0 = args.first().cloned().unwrap_or(Val::Undefined);
            self.recycle_args(args);
            let Some(src) = arg0.flatten_str() else {
                self.stack.push(arg0);
                return Ok(ColdAction::Continue);
            };
            let mut outer = Vec::new();
            let mut cur = self.frames[fi].ctx;
            while let Some(c) = cur {
                let (meta, parent) = {
                    let ctx = self.heap.ctx(c);
                    (ctx.meta.clone(), ctx.parent)
                };
                outer.push(crate::compiler::EvalScopeDesc { meta });
                cur = parent;
            }
            outer.reverse();
            let allow_new_target = self.frames[fi].callee.is_some();
            let allow_super_prop = self.frames[fi].home.is_some();
            let allow_super_call = self.frames[fi].this_cell.is_some() || self.frames[fi].code.is_derived_constructor;
            let prog = match crate::parser::parse_eval_in(&src, code.strict, allow_new_target, allow_super_prop, allow_super_call, in_class_field) {
                Ok(p) => p,
                Err(e) => return Err(self.syntax_error_v(&e.to_string())),
            };
            let eval_code = match crate::compiler::compile_eval_with_source(&prog, &outer, code.strict, Rc::from(&*src)) {
                Ok(c) => c,
                Err(e) => return Err(self.syntax_error_v(&e.to_string())),
            };
            // An eval in a derived constructor (or in an arrow that shares one's cell) can
            // run `super()` and must see a `this` that `super()` binds later.
            let f_cell = if self.frames[fi].this_cell.is_some() || self.frames[fi].code.is_derived_constructor { Some(self.this_cell(fi)) } else { None };
            let f_ctx = self.frames[fi].ctx;
            let f_this = self.frames[fi].this.clone();
            let f_home = self.frames[fi].home;
            let f_nt = self.frames[fi].new_target;
            self.push_frame(eval_code, f_ctx, f_this, Vec::new(), None, f_home, f_nt, None, None, false)?;
            if let Some(f) = self.frames.last_mut() {
                f.this_cell = f_cell;
            }
            return Ok(ColdAction::SwitchFrame);
        }
        // `return eval(x)` in strict code where `eval` is some other function: a tail call
        // like any other (the frame goes first; a native result goes to the caller).
        let tail = code.strict && Self::returns_next(&code.code, self.frames[fi].ip) && self.tail_call_ok(fi);
        if tail {
            let top = self.stack.len();
            self.drop_frame_for_tail_call(fi, top);
            if let Some(v) = self.prepare_call(callee, this, args, false)? {
                self.stack.push(v);
            }
            return Ok(ColdAction::SwitchFrame);
        }
        match self.prepare_call(callee, this, args, false)? {
            Some(v) => {
                self.stack.push(v);
                Ok(ColdAction::Continue)
            }
            None => Ok(ColdAction::SwitchFrame),
        }
    }

    fn find_eval_dyn(&mut self, mut cur: Option<CtxRef>, key: &str) -> Result<Option<(ObjRef, bool)>, Val> {
        let sym_unscop = self.realm.sym_unscopables;
        while let Some(c) = cur {
            let (with_obj, dyn_obj, next) = {
                let ctx = self.heap.ctx(c);
                (ctx.with_obj, ctx.dyn_obj, ctx.parent)
            };
            if let Some(w) = with_obj
                && self.has_property_v(w, key)?
            {
                let mut blocked = false;
                if let Val::Object(u) = self.get_sym_v(&Val::Object(w), sym_unscop)? {
                    let b = self.get_v(&Val::Object(u), key)?;
                    blocked = b.truthy();
                }
                if !blocked {
                    return Ok(Some((w, true)));
                }
            }
            if let Some(d) = dyn_obj
                && self.heap.get_prop_slot(d, key).is_some()
            {
                return Ok(Some((d, false)));
            }
            cur = next;
        }
        Ok(None)
    }

    #[inline(never)]
    fn op_store_global_slow(&mut self, code: &FunctionCode, n: u32) -> Result<(), Val> {
        let v = self.stack.last().cloned().unwrap_or(Val::Undefined);
        let key = match &code.consts[n as usize] {
            Val::String(s) => Rc::clone(s),
            _ => Rc::from(""),
        };
        self.store_global(Rc::clone(&key), v, code.strict)?;
        self.global_ic_fill(code, n, &key);
        Ok(())
    }

    /// Out-of-line handler for all rare, complex, or allocation-heavy instructions.
    #[inline(never)]
    fn exec_cold_op(&mut self, fi: usize, base: usize, ip: &mut usize, code: &FunctionCode, op: Op) -> Result<ColdAction, Val> {
        let const_name = |i: u32| -> Rc<str> {
            match &code.consts[i as usize] {
                Val::String(s) => Rc::clone(s),
                _ => Rc::from(""),
            }
        };
        let pop = |s: &mut Vec<Val>| s.pop().unwrap_or(Val::Undefined);
        let peek = |s: &Vec<Val>| s.last().cloned().unwrap_or(Val::Undefined);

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
                if matches!(v, Val::Empty) {
                    let msg = format!("Cannot access '{}' before initialization", const_name(n));
                    return Err(self.reference_error_v(&msg));
                }
                self.stack.push(v);
            }
            Op::StoreLocalChecked(i, n) => {
                if matches!(self.stack[base + i as usize], Val::Empty) {
                    let msg = format!("Cannot access '{}' before initialization", const_name(n));
                    return Err(self.reference_error_v(&msg));
                }
                self.stack[base + i as usize] = peek(&self.stack);
            }
            Op::LoadCtxChecked(d, i, n) => {
                let c = self.ctx_at(self.frames[fi].ctx, d);
                let v = self.heap.ctx(c).slots[i as usize].clone();
                if matches!(v, Val::Empty) {
                    let msg = format!("Cannot access '{}' before initialization", const_name(n));
                    return Err(self.reference_error_v(&msg));
                }
                self.stack.push(v);
            }
            Op::StoreCtxChecked(d, i, n) => {
                let c = self.ctx_at(self.frames[fi].ctx, d);
                if matches!(self.heap.ctx(c).slots[i as usize], Val::Empty) {
                    let msg = format!("Cannot access '{}' before initialization", const_name(n));
                    return Err(self.reference_error_v(&msg));
                }
                let v = peek(&self.stack);
                self.heap.ctx_mut(c).slots[i as usize] = v;
            }
            Op::PushContext(n) => {
                let parent = self.frames[fi].ctx;
                let c = self.heap.alloc_context(n as usize, parent);
                self.frames[fi].ctx = Some(c);
            }
            Op::PushWith => {
                let v = pop(&mut self.stack);
                let obj = self.to_object_v(&v)?;
                let parent = self.frames[fi].ctx;
                let c = self.heap.alloc_with_context(obj, parent);
                self.frames[fi].ctx = Some(c);
            }
            Op::FindWith { name, limit } => {
                let key = const_name(name);
                let sym_unscop = self.realm.sym_unscopables;
                let mut cur = self.frames[fi].ctx;
                let mut found = Val::Empty;
                for _ in 0..limit {
                    let Some(c) = cur else { break };
                    let (with_obj, dyn_obj, next) = {
                        let ctx = self.heap.ctx(c);
                        (ctx.with_obj, ctx.dyn_obj, ctx.parent)
                    };
                    // Variables a sloppy direct eval declared in this scope.
                    if let Some(d) = dyn_obj
                        && self.heap.get_prop_slot(d, &key).is_some()
                    {
                        found = Val::Object(d);
                        break;
                    }
                    if let Some(obj) = with_obj
                        && self.has_property_v(obj, &key)?
                    {
                        let blocked = if let Val::Object(unscop) = self.get_sym_v(&Val::Object(obj), sym_unscop)? {
                            self.get_v(&Val::Object(unscop), &key)?.truthy()
                        } else {
                            false
                        };
                        if !blocked {
                            found = Val::Object(obj);
                            break;
                        }
                    }
                    cur = next;
                }
                self.stack.push(found);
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
                    Some(Val::Empty) => {
                        return Err(self.reference_error_v(&format!("Cannot access '{key}' before initialization")));
                    }
                    Some(v) => v,
                    None if self.has_property_v(self.global, &key)? => self.get_v(&Val::Object(self.global), &key)?,
                    None => Val::Undefined,
                };
                let t = self.type_of_v(&v);
                self.stack.push(type_string(t));
            }
            Op::DeleteGlobal(n) => {
                let key = const_name(n);
                let g = self.global;
                let ok = self.delete_property(g, &key);

                self.stack.push(Val::Bool(ok));
            }
            Op::SetCtxMeta(idx) => {
                if let Some(c) = self.frames[fi].ctx
                    && let Some(meta) = code.ctx_metas.get(idx as usize)
                {
                    self.heap.ctx_mut(c).meta = Some(Rc::clone(meta));
                }
            }
            Op::DeclareEvalVar(n, depth) => {
                let key = const_name(n);
                if depth == u16::MAX {
                    if self.global_lex_index.contains_key(&key) {
                        return Err(self.syntax_error_v(&format!("Identifier '{key}' has already been declared")));
                    }
                    // CreateGlobalVarBinding(N, true).
                    let g = self.global;
                    if self.heap.get_prop_slot(g, &key).is_none() && self.heap.get(g).extensible {
                        self.heap.insert_prop(
                            g,
                            key,
                            Property { slot: Slot::Data(Val::Undefined), enumerable: true, writable: true, configurable: true },
                        );
                    }
                } else {
                    let target = self.ctx_at(self.frames[fi].ctx, depth);
                    let dyn_obj = match self.heap.ctx(target).dyn_obj {
                        Some(d) => d,
                        None => {
                            let d = self.heap.alloc(Object::new(None, ObjectKind::Ordinary));
                            self.heap.ctx_mut(target).dyn_obj = Some(d);
                            d
                        }
                    };
                    if self.heap.get_prop_slot(dyn_obj, &key).is_none() {
                        self.heap.insert_prop(
                            dyn_obj,
                            key,
                            Property { slot: Slot::Data(Val::Undefined), enumerable: true, writable: true, configurable: true },
                        );
                    }
                }
            }
            Op::LoadEvalDyn(n) => {
                let key = const_name(n);
                let ctx = self.frames[fi].ctx;
                let v = if let Some((obj, _)) = self.find_eval_dyn(ctx, &key)? {
                    self.get_v(&Val::Object(obj), &key)?
                } else {
                    self.load_global(&key)?
                };
                self.stack.push(v);
            }
            Op::StoreEvalDyn(n) => {
                let key = const_name(n);
                let v = peek(&self.stack);
                let ctx = self.frames[fi].ctx;
                if let Some((obj, _)) = self.find_eval_dyn(ctx, &key)? {
                    self.set_v(&Val::Object(obj), key, v, code.strict)?;
                } else {
                    self.store_global(key, v, code.strict)?;
                }
            }
            Op::TypeofEvalDyn(n) => {
                let key = const_name(n);
                let ctx = self.frames[fi].ctx;
                let v = if let Some((obj, _)) = self.find_eval_dyn(ctx, &key)? {
                    self.get_v(&Val::Object(obj), &key)?
                } else if let Some(&i) = self.global_lex_index.get(&key) {
                    let gv = self.global_lex[i as usize].value.clone();
                    if matches!(gv, Val::Empty) {
                        return Err(self.reference_error_v(&format!("Cannot access '{key}' before initialization")));
                    }
                    gv
                } else if self.has_property_v(self.global, &key)? {
                    self.get_v(&Val::Object(self.global), &key)?
                } else {
                    Val::Undefined
                };
                let t = self.type_of_v(&v);
                self.stack.push(type_string(t));
            }
            Op::DeleteEvalDyn(n) => {
                let key = const_name(n);
                let ctx = self.frames[fi].ctx;
                let ok = if let Some((obj, _)) = self.find_eval_dyn(ctx, &key)? {
                    self.delete_property(obj, &key)
                } else {
                    let g = self.global;
                    self.delete_property(g, &key)
                };
                self.stack.push(Val::Bool(ok));
            }
            Op::CalleeEvalDyn(n) => {
                let key = const_name(n);
                let ctx = self.frames[fi].ctx;
                if let Some((obj, is_with)) = self.find_eval_dyn(ctx, &key)? {
                    let f = self.get_v(&Val::Object(obj), &key)?;
                    self.stack.push(f);
                    self.stack.push(if is_with { Val::Object(obj) } else { Val::Undefined });
                } else {
                    let f = self.load_global(&key)?;
                    self.stack.push(f);
                    self.stack.push(Val::Undefined);
                }
            }
            Op::DeclareVar(n) => {
                let key = const_name(n);
                let g = self.global;
                if self.heap.get_prop_slot(g, &key).is_none() && self.heap.get(g).extensible {
                    // CreateGlobalVarBinding(N, false): not deletable.
                    self.heap.insert_prop(
                        g,
                        key,
                        Property {
                            slot: Slot::Data(Val::Undefined),
                            enumerable: true,
                            writable: true,
                            configurable: false,
                        },
                    );
                }
            }
            Op::DeclareGlobalFunc(n, deletable) => {
                // CreateGlobalFunctionBinding: a configurable (or missing) property is
                // redefined as a plain data property; any other keeps its attributes.
                let key = const_name(n);
                let g = self.global;
                let replace = self.heap.get_prop(g, &key).is_none_or(|p| p.configurable);
                if replace {
                    self.heap.insert_prop(
                        g,
                        key,
                        Property {
                            slot: Slot::Data(Val::Undefined),
                            enumerable: true,
                            writable: true,
                            configurable: deletable,
                        },
                    );
                }
            }
            Op::CheckGlobalLex(n) => {
                let key = const_name(n);
                let g = self.global;
                let restricted = self.heap.get_prop(g, &key).is_some_and(|p| !p.configurable);
                // Global vars and functions of scripts are non-configurable, so they count
                // as restricted; vars made by sloppy direct eval may be shadowed.
                if self.global_lex_index.contains_key(&key) || restricted {
                    return Err(self
                        .syntax_error_v(&format!("Identifier '{key}' has already been declared")));
                }
            }
            Op::CheckGlobalVar(n, kind) => {
                let key = const_name(n);
                let g = self.global;
                let ok = match kind {
                    0 => {
                        if self.global_lex_index.contains_key(&key) {
                            return Err(self.syntax_error_v(&format!(
                                "Identifier '{key}' has already been declared"
                            )));
                        }
                        true
                    }
                    1 => match self.heap.get_prop(g, &key) {
                        None => self.heap.get(g).extensible,
                        Some(p) => {
                            p.configurable
                                || (matches!(p.slot, Slot::Data(_)) && p.writable && p.enumerable)
                        }
                    },
                    _ => self.heap.get_prop_slot(g, &key).is_some() || self.heap.get(g).extensible,
                };
                if !ok {
                    return Err(self.type_error_v(&format!("Cannot declare global '{key}'")));
                }
            }
            Op::DeclareLex(n, is_const) => {
                let key = const_name(n);
                if self.global_lex_index.contains_key(&key) {
                    return Err(self.syntax_error_v(&format!("Identifier '{key}' has already been declared")));
                }
                self.global_lex_index.insert(key, self.global_lex.len() as u32);
                self.global_lex.push(GlobalLex { value: Val::Empty, is_const });
                self.lex_epoch += 1;
            }
            Op::InitGlobalLex(n) => {
                let v = peek(&self.stack);
                if let Some(&i) = self.global_lex_index.get(&const_name(n)) {
                    self.global_lex[i as usize].value = v;
                }
            }
            Op::ThrowInvalidAssignTarget => {
                return Err(self.reference_error_v("Invalid left-hand side in assignment"));
            }
            Op::ThrowConstAssign(n) => {
                return Err(self.type_error_v(&format!("Assignment to constant variable '{}'.", const_name(n))));
            }
            Op::CheckWithBinding(n, strict) => {
                if let Some(Val::Object(o)) = self.stack.last().cloned() {
                    let key = const_name(n);
                    if !self.has_property_v(o, &key)? && strict {
                        return Err(self.reference_error_v(&format!("{key} is not defined")));
                    }
                }
            }
            Op::GetWithBinding(n, strict) => {
                let o = self.stack.pop().unwrap_or(Val::Undefined);
                let v = match o {
                    Val::Object(r) => {
                        let key = const_name(n);
                        if self.has_property_v(r, &key)? {
                            self.get_v(&Val::Object(r), &key)?
                        } else if strict {
                            return Err(self.reference_error_v(&format!("{key} is not defined")));
                        } else {
                            Val::Undefined
                        }
                    }
                    _ => Val::Undefined,
                };
                self.stack.push(v);
            }
            Op::RestArgs(i) => {
                let rest: Vec<Val> = self.frame_args(fi).iter().skip(i as usize).cloned().collect();
                let a = self.new_array_v(rest);
                self.stack.push(a);
            }
            Op::CreateArguments => {
                let o = self.make_arguments_object(fi);
                self.stack.push(Val::Object(o));
            }
            Op::LoadMappedParam(d, packed) => {
                let c = self.ctx_at(self.frames[fi].ctx, d);
                let v = self.mapped_param_get(c, packed);
                self.stack.push(v);
            }
            Op::StoreMappedParam(d, packed) => {
                let c = self.ctx_at(self.frames[fi].ctx, d);
                let v = self.stack.last().cloned().unwrap_or(Val::Undefined);
                self.mapped_param_set(c, packed, v);
            }
            Op::ToElemKey => {
                if matches!(self.stack.last(), Some(Val::Object(_))) {
                    let len = self.stack.len();
                    if len >= 2 && self.stack[len - 2].is_nullish() {
                        let s = self.display_v(&self.stack[len - 2].clone());
                        return Err(self.type_error_v(&format!("Cannot read properties of {s}")));
                    }
                    let v = pop(&mut self.stack);
                    let k = crate::builtins::to_property_key_val(self, &v)?;
                    self.stack.push(k);
                }
            }
            Op::MapArgParam(index, slot) => {
                if (index as usize) < self.frame_args(fi).len()
                    && let Some(Val::Object(o)) = self.stack.last()
                {
                    let o = *o;
                    let ctx = self.ctx_at(self.frames[fi].ctx, 0);
                    let sh = self.heap.get(o).shape;
                    let shape = if sh == crate::heap::DICT_SHAPE { u32::MAX } else { sh.0 };
                    let m = self.heap.get_mut(o).arg_map.get_or_insert_with(|| Box::new(crate::heap::ArgMap { ctx, slots: Vec::new(), shape }));
                    if m.slots.len() <= index as usize {
                        m.slots.resize(index as usize + 1, u32::MAX);
                    }
                    m.slots[index as usize] = slot;
                }
            }

            Op::DeleteProp(n) => {
                let o = pop(&mut self.stack);
                let key = Val::String(const_name(n));
                let r = self.delete_op(o, &key, code.strict)?;
                self.stack.push(Val::Bool(r));
            }
            Op::DeleteElem => {
                let k = pop(&mut self.stack);
                let o = pop(&mut self.stack);
                let r = self.delete_op(o, &k, code.strict)?;
                self.stack.push(Val::Bool(r));
            }
            Op::RequireObjectCoercible => {
                if self.stack.last().is_some_and(Val::is_nullish) {
                    let v = peek(&self.stack);
                    let s = self.display_v(&v);
                    return Err(self.type_error_v(&format!("Cannot destructure '{s}' as it is {s}.")));
                }
            }
            Op::TemplateObject(site) => {
                let raw = pop(&mut self.stack);
                let cooked = pop(&mut self.stack);
                if let Some(&cached) = self.template_cache.get(&site) {
                    self.stack.push(Val::Object(cached));
                } else {
                    if let (Val::Object(o), Val::Object(r)) = (&cooked, &raw) {
                        self.freeze_array_elements(*r);
                        self.heap.freeze_props(*r);
                        // `raw` is non-enumerable, non-writable, non-configurable.
                        self.define_hidden_v(*o, "raw", raw.clone());
                        self.freeze_array_elements(*o);
                        self.heap.freeze_props(*o);
                        if self.template_cache.len() < 1 << 16 {
                            self.template_cache.insert(site, *o);
                        }
                    }
                    self.stack.push(cooked);
                }
            }
            Op::ArrayPushHole => {
                if let Some(Val::Object(a)) = self.stack.last()
                    && let ObjectKind::Array(el) = &mut self.heap.get_mut(*a).kind
                {
                    el.push(Val::Empty);
                }
            }
            Op::ArrayPushSpread => {
                let src = pop(&mut self.stack);
                if let (Some(&Val::Object(dst)), Val::Object(so)) = (self.stack.last(), &src)
                    && dst != *so
                    && self.array_iteration_intact(*so)
                {
                    let len = match &self.heap.get(*so).kind {
                        ObjectKind::Array(el) => el.len(),
                        _ => unreachable!(),
                    };
                    if len <= 16 {
                        let mut buf: [Option<Val>; 16] = [const { None }; 16];
                        if let ObjectKind::Array(el) = &self.heap.get(*so).kind {
                            for (slot, x) in buf[..len].iter_mut().zip(el.iter()) {
                                *slot = Some(if matches!(x, Val::Empty) { Val::Undefined } else { x.clone() });
                            }
                        }
                        if let ObjectKind::Array(dst_el) = &mut self.heap.get_mut(dst).kind {
                            for item in &mut buf[..len] {
                                dst_el.push(item.take().unwrap());
                            }
                        }
                    } else {
                        let cloned = match &self.heap.get(*so).kind {
                            ObjectKind::Array(el) => el
                                .iter()
                                .map(|x| if matches!(x, Val::Empty) { Val::Undefined } else { x.clone() })
                                .collect::<Vec<_>>(),
                            _ => unreachable!(),
                        };
                        if let ObjectKind::Array(dst_el) = &mut self.heap.get_mut(dst).kind {
                            dst_el.extend(cloned);
                        }
                    }
                } else {
                    let items = self.iterate_to_vec_v(&src)?;
                    if let Some(Val::Object(a)) = self.stack.last()
                        && let ObjectKind::Array(el) = &mut self.heap.get_mut(*a).kind
                    {
                        el.extend(items);
                    }
                }
            }
            Op::DefineComputed => {
                let v = pop(&mut self.stack);
                let k = pop(&mut self.stack);
                if let Some(Val::Object(o)) = self.stack.last().cloned() {
                    if let Val::Symbol(sym) = k {
                        self.define_sym_v(o, sym, v);
                    } else {
                        let key = self.to_property_key_v(&k)?;
                        self.define_v(o, key, v);
                    }
                }
            }
            Op::DefineClassFieldComputed => {
                let v = pop(&mut self.stack);
                let k = pop(&mut self.stack);
                if let Some(Val::Object(o)) = self.stack.last().cloned() {
                    let key = match k {
                        Val::Symbol(_) | Val::String(_) => k,
                        other => Val::String(self.to_property_key_v(&other)?),
                    };
                    self.create_data_property_or_throw(o, &key, v)?;
                }
            }
            Op::DefineGetter(_) | Op::DefineSetter(_) | Op::DefineGetterComputed | Op::DefineSetterComputed => {
                let f = pop(&mut self.stack).as_object();
                let is_get = matches!(op, Op::DefineGetter(_) | Op::DefineGetterComputed);
                match op {
                    Op::DefineGetter(n) | Op::DefineSetter(n) => {
                        let key = const_name(n);
                        if let Some(Val::Object(o)) = self.stack.last().cloned() {
                            self.define_accessor(o, key, if is_get { f } else { None }, if is_get { None } else { f });
                        }
                    }
                    _ => {
                        let k = pop(&mut self.stack);
                        if let Some(Val::Object(o)) = self.stack.last().cloned() {
                            if let Val::Symbol(sym) = k {
                                self.define_sym_accessor(o, sym, if is_get { f } else { None }, if is_get { None } else { f }, true);
                            } else {
                                let key = self.to_property_key_v(&k)?;
                                self.define_accessor(o, key, if is_get { f } else { None }, if is_get { None } else { f });
                            }
                        }
                    }
                }
            }
            Op::CopyDataProps => {
                let src = pop(&mut self.stack);
                if let Some(Val::Object(o)) = self.stack.last().cloned() {
                    self.copy_data_props(o, &src, &[])?;
                }
            }
            Op::ObjectRest(n) => {
                let mut keys = Vec::with_capacity(n as usize);
                for _ in 0..n {
                    let k = pop(&mut self.stack);
                    keys.push(self.to_property_key_val_v(&k)?);
                }
                let src = pop(&mut self.stack);
                let o = self.new_object_v();
                if let Val::Object(r) = o {
                    self.copy_data_props(r, &src, &keys)?;
                }
                self.stack.push(o);
            }
            Op::Closure(i) => {
                let fcode = Rc::clone(&code.functions[i as usize]);
                let ctx = self.frames[fi].ctx;
                let is_arrow = fcode.is_arrow;
                let fcode_uses_env = fcode.uses_fn_env;
                let (this, home) = if is_arrow {
                    (Some(self.frames[fi].this.clone()), self.frames[fi].home)
                } else {
                    (None, None)
                };
                let f = self.make_closure(fcode, ctx, this, home);
                if is_arrow {
                    let fr = &self.frames[fi];
                    if fcode_uses_env || fr.this_cell.is_some() || matches!(fr.this, Val::Empty) {
                        self.attach_arrow_env(fi, f, fcode_uses_env);
                    }
                }
                self.stack.push(Val::Object(f));
            }
            Op::NewRegExp(p, f) => {
                let pat = const_name(p);
                let fl = const_name(f);
                let re = self.new_regexp_v(&pat, &fl, None)?;
                self.stack.push(Val::Object(re));
            }
            Op::NewTarget => {
                let nt = self.frames[fi].new_target.map(Val::Object).unwrap_or(Val::Undefined);
                self.stack.push(nt);
            }
            Op::DefineClass { has_super, ctor } => {
                let (ctor_proto, proto_proto) = if has_super {
                    let sup = pop(&mut self.stack);
                    match sup {
                        Val::Null => (self.realm.function_proto, None),
                        Val::Object(s) => {
                            // IsConstructor looks through bound functions and proxies.
                            if !self.is_constructor_v(&sup) {
                                let name = self.display_v(&sup);
                                return Err(self.type_error_v(&format!("Class extends value {name} is not a constructor or null")));
                            }
                            let sp = match self.get_v(&Val::Object(s), "prototype")? {
                                Val::Object(p) => Some(p),
                                Val::Null => None,
                                _ => {
                                    return Err(self.type_error_v("Class extends value does not have valid prototype property"));
                                }
                            };
                            (s, sp)
                        }
                        _ => {
                            let name = self.display_v(&sup);
                            return Err(self.type_error_v(&format!("Class extends value {name} is not a constructor or null")));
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
                self.heap.insert_prop(proto, Rc::from("constructor"), Property::hidden(Val::Object(cls)));
                self.heap.insert_prop(
                    cls,
                    Rc::from("prototype"),
                    Property { slot: Slot::Data(Val::Object(proto)), enumerable: false, writable: false, configurable: false },
                );
                self.stack.push(Val::Object(cls));
                self.stack.push(Val::Object(proto));
            }
            Op::SetClassFieldInit => {
                let init_fn = pop(&mut self.stack).as_object();
                let n = self.stack.len();
                if n >= 2
                    && let Val::Object(cls) = self.stack[n - 2]
                    && let ObjectKind::Closure { field_init, .. } = &mut self.heap.get_mut(cls).kind
                {
                    *field_init = init_fn;
                }
            }
            Op::DefineMethod(n) => {
                let f = pop(&mut self.stack);
                let key = const_name(n);
                if let Some(Val::Object(o)) = self.stack.last().cloned() {
                    if let Val::Object(fo) = f {
                        self.set_closure_home(fo, o);
                    }
                    self.heap.insert_prop(o, key, Property::hidden(f));
                }
            }
            Op::DefineMethodComputed => {
                let f = pop(&mut self.stack);
                let k = pop(&mut self.stack);
                if let Some(Val::Object(o)) = self.stack.last().cloned() {
                    if let Val::Object(fo) = f {
                        self.set_closure_home(fo, o);
                    }
                    if let Val::Symbol(sym) = k {
                        self.define_sym_hidden_v(o, sym, f);
                    } else {
                        let key = self.to_property_key_v(&k)?;
                        self.check_redefinable(o, &key)?;
                        self.heap.insert_prop(o, key, Property::hidden(f));
                    }
                }
            }
            Op::DefineClassAccessor { name, is_get } => {
                let f = pop(&mut self.stack).as_object();
                let key = const_name(name);
                if let Some(Val::Object(o)) = self.stack.last().cloned() {
                    if let Some(fo) = f {
                        self.set_closure_home(fo, o);
                    }
                    self.define_class_accessor(o, key, if is_get { f } else { None }, if is_get { None } else { f });
                }
            }
            Op::DefineClassAccessorComputed(is_get) => {
                let f = pop(&mut self.stack).as_object();
                let k = pop(&mut self.stack);
                if let Some(Val::Object(o)) = self.stack.last().cloned() {
                    if let Some(fo) = f {
                        self.set_closure_home(fo, o);
                    }
                    if let Val::Symbol(sym) = k {
                        self.define_sym_accessor(o, sym, if is_get { f } else { None }, if is_get { None } else { f }, false);
                    } else {
                        let key = self.to_property_key_v(&k)?;
                        self.check_redefinable(o, &key)?;
                        self.define_class_accessor(o, key, if is_get { f } else { None }, if is_get { None } else { f });
                    }
                }
            }
            Op::SetHomeObject => {
                let n = self.stack.len();
                if n >= 2
                    && let (Val::Object(home), Val::Object(fo)) = (&self.stack[n - 2], &self.stack[n - 1])
                {
                    let (home, fo) = (*home, *fo);
                    self.set_closure_home(fo, home);
                }
            }
            Op::SetFnName(prefix) => {
                let n = self.stack.len();
                if n >= 2
                    && let Val::Object(fo) = self.stack[n - 1].clone()
                {
                    let key = self.stack[n - 2].clone();
                    self.set_function_name_v(fo, &key, prefix);
                }
            }
            Op::SetHomeObjectUnder => {
                let n = self.stack.len();
                if n >= 3
                    && let (Val::Object(home), Val::Object(fo)) = (&self.stack[n - 3], &self.stack[n - 1])
                {
                    let (home, fo) = (*home, *fo);
                    self.set_closure_home(fo, home);
                }
            }
            Op::CallApplyArgs => {
                let this_arg = pop(&mut self.stack);
                let func = pop(&mut self.stack);
                let apply_fn = pop(&mut self.stack);
                self.frames[fi].ip = *ip;
                let intrinsic_apply = match &apply_fn {
                    Val::Object(a) => matches!(
                        self.heap.get(*a).kind,
                        ObjectKind::Native { f, .. } if f as usize == crate::builtins::function_apply as NativeFn as usize
                    ),
                    _ => false,
                };
                let (callee, this, args) = if intrinsic_apply && self.is_callable_v(&func) {
                    let n = self.frame_args(fi).len();
                    let mut args = self.args_pool.pop().unwrap_or_else(|| Vec::with_capacity(n));
                    let lo = match self.frames[fi].stack_argc {
                        Some(c) => self.frames[fi].base - c as usize,
                        None => usize::MAX,
                    };
                    if lo == usize::MAX {
                        args.extend(self.frames[fi].args.iter().cloned());
                    } else {
                        args.extend(self.stack[lo..lo + n].iter().cloned());
                    }
                    (func, this_arg, args)
                } else {
                    // Not the intrinsic `apply` (or a non-callable receiver, whose TypeError
                    // `apply` itself reports): run the call exactly as written.
                    if !self.is_callable_v(&apply_fn) {
                        return Err(self.not_callable_error(fi, *ip, &apply_fn));
                    }
                    let o = self.make_arguments_object(fi);
                    let mut args = self.args_pool.pop().unwrap_or_default();
                    args.push(this_arg);
                    args.push(Val::Object(o));
                    (apply_fn, func, args)
                };
                match self.prepare_call(callee, this, args, false)? {
                    Some(v) => self.stack.push(v),
                    None => return Ok(ColdAction::SwitchFrame),
                }
            }
            Op::SuperCall(_) | Op::SuperCallSpread => {
                let args = match op {
                    Op::SuperCall(argc) => self.take_call_args(argc as usize),
                    _ => {
                        let a = pop(&mut self.stack);
                        self.array_values_v(&a)
                    }
                };
                // In an arrow or eval inside a derived constructor, `super()` calls that
                // constructor's parent with its new.target (both kept in the shared cell).
                let (ctor, nt) = match self.frames[fi].this_cell {
                    Some(c) => (self.this_cell_get(c, 1).as_object(), self.this_cell_get(c, 2).as_object()),
                    None => (self.frames[fi].callee, self.frames[fi].new_target),
                };
                let callee = ctor.ok_or_else(|| self.type_error_v("Invalid super() call"))?;
                let super_ctor = self.heap.get(callee).proto.ok_or_else(|| self.type_error_v("Super constructor is not a constructor"))?;
                let nt = nt.unwrap_or(callee);
                self.frames[fi].ip = *ip;
                match self.prepare_construct(Val::Object(super_ctor), args, nt, false)? {
                    Some(v) => self.stack.push(v),
                    None => return Ok(ColdAction::SwitchFrame),
                }
            }
            Op::BindThis => {
                let val = pop(&mut self.stack);
                let cell = self.frames[fi].this_cell;
                let already = !matches!(self.frames[fi].this, Val::Empty) || cell.is_some_and(|c| !matches!(self.this_cell_get(c, 0), Val::Empty));
                if already {
                    return Err(self.reference_error_v("Super constructor may only be called once"));
                }
                self.frames[fi].this = val.clone();
                if self.frames[fi].code.is_derived_constructor {
                    self.frames[fi].construct = val.as_object();
                }
                let ctor = match cell {
                    Some(c) => {
                        if let ObjectKind::Array(el) = &mut self.heap.get_mut(c).kind
                            && let Some(slot) = el.first_mut()
                        {
                            *slot = val.clone();
                        }
                        self.this_cell_get(c, 1).as_object()
                    }
                    None => self.frames[fi].callee,
                };
                if let Some(callee) = ctor
                    && let ObjectKind::Closure { field_init: Some(init_fn), .. } = self.heap.get(callee).kind
                {
                    self.call_v(&Val::Object(init_fn), val.clone(), &[])?;
                }
                self.stack.push(val);
            }
            Op::GetSuperProp(n) => {
                let mut receiver = self.frames[fi].this.clone();
                if matches!(receiver, Val::Empty) {
                    receiver = self.resolve_uninit_this(fi)?;
                }
                let base = self.super_base(fi)?;
                let key = const_name(n);
                let v = self.get_from(base, &key, &receiver)?;
                self.stack.push(v);
            }
            Op::SetSuperProp(n) => {
                let v = pop(&mut self.stack);
                let key = const_name(n);
                self.set_super(fi, key, v.clone(), code.strict)?;
                self.stack.push(v);
            }
            Op::SuperElemRef(convert) => {
                let k = pop(&mut self.stack);
                let home = self.frames[fi]
                    .home
                    .ok_or_else(|| self.type_error_v("Invalid 'super' reference"))?;
                match self.heap.get(home).proto {
                    Some(base) => {
                        let key = if convert {
                            self.to_property_key_val_v(&k)?
                        } else {
                            k
                        };
                        self.stack.push(Val::Object(base));
                        self.stack.push(key);
                    }
                    None => {
                        self.stack.push(Val::Null);
                        self.stack.push(k);
                    }
                }
            }
            Op::GetSuperRef => {
                let k = pop(&mut self.stack);
                let Val::Object(base) = pop(&mut self.stack) else {
                    return Err(self.type_error_v("Cannot read properties of null (super)"));
                };
                let mut receiver = self.frames[fi].this.clone();
                if matches!(receiver, Val::Empty) {
                    receiver = self.resolve_uninit_this(fi)?;
                }
                let v = match &k {
                    Val::String(key) => self.get_from(base, key, &receiver)?,
                    _ => self.get_key_with_receiver_v(base, &k, &receiver)?,
                };
                self.stack.push(v);
            }
            Op::SetSuperRef => {
                let v = pop(&mut self.stack);
                let k = pop(&mut self.stack);
                let Val::Object(base) = pop(&mut self.stack) else {
                    return Err(self.type_error_v("Cannot set properties of null (super)"));
                };
                let k = self.to_property_key_val_v(&k)?;
                match k {
                    Val::String(key) => self.set_super_on(fi, base, key, v.clone(), code.strict)?,
                    _ => {
                        let mut receiver = self.frames[fi].this.clone();
                        if matches!(receiver, Val::Empty) {
                            receiver = self.resolve_uninit_this(fi)?;
                        }
                        if !self.set_key_with_receiver_v(base, &k, v.clone(), &receiver)?
                            && code.strict
                        {
                            let ks = self.display_v(&k);
                            return Err(self.type_error_v(&format!(
                                "Cannot assign to read only property '{ks}' of object"
                            )));
                        }
                    }
                }
                self.stack.push(v);
            }
            Op::ThrowSuperDelete => {
                return Err(self.reference_error_v("Unsupported reference to 'super'"));
            }
            Op::NewPrivateBrand => {
                let id = self.next_brand;
                self.next_brand += 1;
                self.stack.push(Val::Number(id as f64));
            }
            Op::DefinePrivateField(n) => {
                let val = pop(&mut self.stack);
                let brand = Self::brand_id(&pop(&mut self.stack));
                let key = const_name(n);
                let Some(Val::Object(o)) = self.stack.last().cloned() else {
                    return Err(self.type_error_v("Cannot define private field on non-object"));
                };
                self.check_private_add(o, &key)?;
                let map = self
                    .heap
                    .get_mut(o)
                    .private
                    .get_or_insert_with(Box::default);
                if map.contains(brand, &key) {
                    return Err(self.type_error_v(&format!("Cannot initialize private field #{key} twice on the same object")));
                }
                map.insert(brand, key, Slot::Data(val));
            }
            Op::DefinePrivateMethod(n) => {
                let f = pop(&mut self.stack);
                let brand = Self::brand_id(&pop(&mut self.stack));
                let key = const_name(n);
                let Some(Val::Object(o)) = self.stack.last().cloned() else {
                    return Err(self.type_error_v("Cannot define private method on non-object"));
                };
                self.check_private_add(o, &key)?;
                let map = self
                    .heap
                    .get_mut(o)
                    .private
                    .get_or_insert_with(Box::default);
                if map.contains(brand, &key) {
                    return Err(self.type_error_v(&format!("Cannot initialize #{key} twice on the same object")));
                }
                map.insert_method(brand, key, Slot::Data(f));
            }
            Op::DefinePrivateAccessor { name, is_get } => {
                let f = pop(&mut self.stack).as_object();
                let brand = Self::brand_id(&pop(&mut self.stack));
                let key = const_name(name);
                let Some(Val::Object(o)) = self.stack.last().cloned() else {
                    return Err(self.type_error_v("Cannot define private accessor on non-object"));
                };
                self.check_private_add(o, &key)?;
                let map = self
                    .heap
                    .get_mut(o)
                    .private
                    .get_or_insert_with(Box::default);
                let (mut g, mut s) = (None, None);
                match map.get(brand, &key) {
                    // A getter and setter of one name arrive as two halves; finding the
                    // half being added already present means the class ran its
                    // initializers on this object twice (PrivateMethodOrAccessorAdd).
                    Some(Slot::Accessor { get, set }) if (is_get && get.is_none()) || (!is_get && set.is_none()) => {
                        g = *get;
                        s = *set;
                    }
                    Some(_) => return Err(self.type_error_v(&format!("Cannot initialize #{key} twice on the same object"))),
                    None => {}
                }
                map.insert(
                    brand,
                    key,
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
                let Val::Object(o) = obj else {
                    return Err(self.type_error_v(&format!("Cannot read private member #{key} from an object whose class did not declare it")));
                };
                let slot = self.heap.get(o).private.as_ref().and_then(|m| m.get(brand, &key)).cloned();
                match slot {
                    Some(Slot::Data(v)) => self.stack.push(v),
                    Some(Slot::Accessor { get: Some(g), .. }) => {
                        let v = self.call_v(&Val::Object(g), Val::Object(o), &[])?;
                        self.stack.push(v);
                    }
                    Some(Slot::Accessor { get: None, .. }) => {
                        return Err(self.type_error_v(&format!("Private accessor #{key} was defined without a getter")));
                    }
                    None => {
                        return Err(self.type_error_v(&format!("Cannot read private member #{key} from an object whose class did not declare it")));
                    }
                }
            }
            Op::SetPrivate(n) => {
                let val = pop(&mut self.stack);
                let brand = Self::brand_id(&pop(&mut self.stack));
                let obj = pop(&mut self.stack);
                let key = const_name(n);
                let Val::Object(o) = obj else {
                    return Err(self.type_error_v(&format!("Cannot write private member #{key} to an object whose class did not declare it")));
                };
                let slot = self.heap.get(o).private.as_ref().and_then(|m| m.get(brand, &key)).cloned();
                match slot {
                    Some(Slot::Data(_)) if self.heap.get(o).private.as_ref().is_some_and(|m| m.is_method(brand, &key)) => {
                        return Err(self.type_error_v(&format!("Private method #{key} is not writable")));
                    }
                    Some(Slot::Data(_)) => {
                        if let Some(Slot::Data(d)) = self.heap.get_mut(o).private.as_mut().and_then(|m| m.get_mut(brand, &key)) {
                            *d = val.clone();
                        }
                        self.stack.push(val);
                    }
                    Some(Slot::Accessor { set: Some(s), .. }) => {
                        self.call_v(&Val::Object(s), Val::Object(o), std::slice::from_ref(&val))?;
                        self.stack.push(val);
                    }
                    Some(Slot::Accessor { set: None, .. }) => {
                        return Err(self.type_error_v(&format!("Private accessor #{key} was defined without a setter")));
                    }
                    None => {
                        return Err(self.type_error_v(&format!("Cannot write private member #{key} to an object whose class did not declare it")));
                    }
                }
            }
            Op::HasPrivate(n) => {
                let brand = Self::brand_id(&pop(&mut self.stack));
                let obj = pop(&mut self.stack);
                let key = const_name(n);
                let Val::Object(o) = obj else {
                    return Err(self.type_error_v("Cannot use 'in' operator to search for private field in non-object"));
                };
                let has = self.heap.get(o).private.as_ref().is_some_and(|m| m.contains(brand, &key));
                self.stack.push(Val::Bool(has));
            }
            Op::DirectEval { argc, field } => {
                let args = self.take_call_args(argc as usize);
                let this = pop(&mut self.stack);
                let callee = pop(&mut self.stack);
                self.frames[fi].ip = *ip;
                return self.exec_direct_eval(fi, callee, this, args, code, field);
            }
            Op::DirectEvalSpread { field } => {
                let a = pop(&mut self.stack);
                let args = self.array_values_v(&a);
                let this = pop(&mut self.stack);
                let callee = pop(&mut self.stack);
                self.frames[fi].ip = *ip;
                return self.exec_direct_eval(fi, callee, this, args, code, field);
            }
            Op::CallSpread => {
                let a = pop(&mut self.stack);
                let args = self.array_values_v(&a);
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
                        self.array_values_v(&a)
                    }
                };
                let callee = pop(&mut self.stack);
                self.frames[fi].ip = *ip;
                let Some(nt) = callee.as_object() else {
                    let s = self.display_v(&callee);
                    return Err(self.type_error_v(&format!("{s} is not a constructor")));
                };
                match self.prepare_construct(callee, args, nt, false)? {
                    Some(v) => self.stack.push(v),
                    None => return Ok(ColdAction::SwitchFrame),
                }
            }
            Op::TypeOf => {
                let v = pop(&mut self.stack);
                let t = self.type_of_v(&v);
                self.stack.push(type_string(t));
            }
            Op::ConcatN(n) => {
                let at = self.stack.len() - n as usize;
                let parts = self.stack.split_off(at);
                let mut acc = Val::str("");
                for p in &parts {
                    let t = self.to_str_val(p)?;
                    acc = concat_str_vals(acc, t).ok_or_else(|| self.range_error_v("Invalid string length"))?;
                }
                self.stack.push(acc);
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
                let it = self.get_iterator_v(&v)?;
                self.stack.push(it);
            }
            Op::ForInPrepare => {
                let v = pop(&mut self.stack);
                let it = self.for_in_iterator(&v)?;
                self.stack.push(it);
            }
            Op::IterNext(t) => {
                let it = peek(&self.stack);
                match self.iter_next_v(&it)? {
                    Some(v) => self.stack.push(v),
                    None => *ip = t as usize,
                }
            }
            Op::IterNextGuarded(t) => {
                let it = peek(&self.stack);
                match self.iter_next_v(&it) {
                    Ok(Some(v)) => self.stack.push(v),
                    Ok(None) => *ip = t as usize,
                    Err(e) => {
                        self.frames[fi].handlers.pop();
                        return Err(e);
                    }
                }
            }
            Op::IterClose => {
                let it = pop(&mut self.stack);
                self.iter_close_normal_v(&it)?;
            }
            Op::IterCloseThrow => {
                let e = pop(&mut self.stack);
                let it = pop(&mut self.stack);
                self.iter_close_on_throw_v(&it);
                return Err(e);
            }
            Op::IterCloseThrowIfNotDone(slot) => {
                let e = pop(&mut self.stack);
                let it = pop(&mut self.stack);
                if !self.stack[base + slot as usize].truthy() {
                    self.iter_close_on_throw_v(&it);
                }
                return Err(e);
            }
            Op::AsyncIterReturnCall(t) => {
                let it = pop(&mut self.stack);
                match self.async_iter_return_call_v(&it)? {
                    Some(r) => self.stack.push(r),
                    None => *ip = t as usize,
                }
            }
            Op::IterCloseLocalIfNotDone { iter, done } => {
                if !self.stack[base + done as usize].truthy() {
                    // Mark it done first so a close that runs again (a `finally` around
                    // it) does not call `return` twice.
                    self.stack[base + done as usize] = Val::Bool(true);
                    let it = self.stack[base + iter as usize].clone();
                    self.iter_close_normal_v(&it)?;
                }
            }
            Op::ToPropertyKey => {
                if matches!(self.stack.last(), Some(Val::Object(_))) {
                    let v = pop(&mut self.stack);
                    let k = crate::builtins::to_property_key_val(self, &v)?;
                    self.stack.push(k);
                }
            }
            Op::CheckIterResultObject => {
                let r = pop(&mut self.stack);
                if !matches!(r, Val::Object(_)) {
                    return Err(self.type_error_v("Iterator result is not an object"));
                }
            }
            Op::IterStep => {
                let it = peek(&self.stack);
                let v = self.iter_next_v(&it)?.unwrap_or(Val::Undefined);
                self.stack.push(v);
            }
            Op::IterStepTracked(slot) => {
                let v = if self.stack[base + slot as usize].truthy() {
                    Val::Undefined
                } else {
                    let it = peek(&self.stack);
                    match self.iter_next_v(&it) {
                        Ok(Some(v)) => v,
                        Ok(None) => {
                            self.stack[base + slot as usize] = Val::Bool(true);
                            Val::Undefined
                        }
                        Err(e) => {
                            // An abrupt IteratorStepValue also sets [[Done]].
                            self.stack[base + slot as usize] = Val::Bool(true);
                            return Err(e);
                        }
                    }
                };
                self.stack.push(v);
            }
            Op::IterRest => {
                let it = peek(&self.stack);
                let mut rest = Vec::new();
                while let Some(v) = self.iter_next_v(&it)? {
                    rest.push(v);
                }
                let a = self.new_array_v(rest);
                self.stack.push(a);
            }
            Op::IterCloseIfNotDone(slot) => {
                if !self.stack[base + slot as usize].truthy() {
                    let it = peek(&self.stack);
                    self.iter_close_normal_v(&it)?;
                }
            }
            Op::GenInit => {
                let callee = self.frames[fi].callee;
                let is_async = self.frames[fi].code.is_async;
                let default_proto = if is_async {
                    self.realm.async_generator_proto
                } else {
                    self.realm.generator_proto
                };
                let gen_proto = match callee {
                    Some(c) => match self.get_v(&Val::Object(c), "prototype")? {
                        Val::Object(p) => p,
                        _ => default_proto,
                    },
                    None => default_proto,
                };
                let frame = self.frames.pop().expect("frame");
                debug_assert!(frame.stack_argc.is_none());
                self.restore_realm(frame.saved_realm);
                let stop = frame.stop;
                let saved_stack: Vec<Val> = self.stack.drain(frame.base..).collect();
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
                    ip: *ip,
                    this: frame.this,
                    ctx: frame.ctx,
                    args: frame.args,
                    callee: frame.callee,
                    home: frame.home,
                    new_target: frame.new_target,
                    this_cell: frame.this_cell,
                    handlers,
                    saved_stack,
                };
                let g = self.heap.alloc(Object::new(
                    Some(gen_proto),
                    ObjectKind::Generator(Box::new(GeneratorData {
                        state: GenState::SuspendedStart,
                        frame: Some(saved),
                        stack_buf: Vec::new(),
                        async_promise: None,
                        is_async_gen: is_async,
                        active_promise: None,
                        async_queue: VecDeque::new(),
                    })),
                ));
                if stop {
                    return Ok(ColdAction::Return(Val::Object(g)));
                }
                self.stack.push(Val::Object(g));
                return Ok(ColdAction::SwitchFrame);
            }
            Op::Yield => {
                let v = pop(&mut self.stack);
                self.frames[fi].ip = *ip;
                return Ok(ColdAction::Yield(v));
            }
            Op::YieldRaw => {
                let v = pop(&mut self.stack);
                self.frames[fi].ip = *ip;
                self.yield_raw = true;
                return Ok(ColdAction::Yield(v));
            }
            Op::YieldStarInit => {
                let v = pop(&mut self.stack);
                let is_async = self.frames[fi].code.is_async;
                let (it, next) = self.yield_star_init(&v, is_async)?;
                self.stack.push(it);
                self.stack.push(next);
            }
            Op::YieldStarCall { ret, close } => {
                let kind = pop(&mut self.stack);
                let val = pop(&mut self.stack);
                let next = pop(&mut self.stack);
                let it = pop(&mut self.stack);
                let is_async = self.frames[fi].code.is_async;
                let k = if let Val::Number(n) = kind { n as u8 } else { 0 };
                match self.yield_star_call(&it, &next, val, k, is_async)? {
                    crate::yield_star::Step::Result(r) => self.stack.push(r),
                    crate::yield_star::Step::Return(v) => {
                        self.stack.push(v);
                        *ip = ret as usize;
                    }
                    crate::yield_star::Step::Close(r) => {
                        self.stack.push(r);
                        *ip = close as usize;
                    }
                }
            }
            Op::YieldStarCheck { done, ret } => {
                let kind = pop(&mut self.stack);
                let res = pop(&mut self.stack);
                let is_async = self.frames[fi].code.is_async;
                let k = if let Val::Number(n) = kind { n as u8 } else { 0 };
                match self.yield_star_check(&res, k, is_async)? {
                    crate::yield_star::Check::Continue(v) => self.stack.push(v),
                    crate::yield_star::Check::Done(v) => {
                        self.stack.push(v);
                        *ip = done as usize;
                    }
                    crate::yield_star::Check::Return(v) => {
                        self.stack.push(v);
                        *ip = ret as usize;
                    }
                }
            }
            Op::YieldStarResume { val, kind } => {
                let v = pop(&mut self.stack);
                let k = std::mem::take(&mut self.yield_star_kind);
                self.stack[base + val as usize] = v;
                self.stack[base + kind as usize] = Val::Number(k as f64);
            }
            Op::YieldStarNoThrow => {
                let r = pop(&mut self.stack);
                if !matches!(r, Val::Object(_)) {
                    return Err(self.type_error_v("Iterator result is not an object"));
                }
                return Err(self.type_error_v("The iterator does not provide a 'throw' method"));
            }
            Op::Await => {
                let v = pop(&mut self.stack);
                self.frames[fi].ip = *ip;
                return Ok(ColdAction::Await(v));
            }
            Op::GetAsyncIterator => {
                let v = pop(&mut self.stack);
                let it = self.get_async_iterator_v(&v)?;
                self.stack.push(it);
            }
            Op::AsyncIterNext => {
                let it = pop(&mut self.stack);
                let p = self.async_iter_next_v(&it)?;
                self.stack.push(p);
            }
            Op::DynamicImport | Op::DynamicImportDefer => {
                let defer = matches!(op, Op::DynamicImportDefer);
                let options = pop(&mut self.stack);
                let spec_val = pop(&mut self.stack);
                let referrer = self.frames[fi].code.module_url.clone();
                let p = self.new_promise(None);
                let spec = self.to_string_v(&spec_val).and_then(|spec| Ok((spec, self.check_import_options(&options)?)));
                match spec {
                    Ok((spec, ty)) => {
                        // The module is loaded, linked and evaluated in a later job, never
                        // in the middle of the importing code (or of its module's
                        // evaluation, which would run the imported module out of order).
                        let realm = self.heap.cur_realm;
                        if let Some(host) = self.module_host.clone() {
                            let url = self.resolve_module_url(referrer.as_deref(), &spec);
                            if !self.modules.by_url.contains_key(&(realm, Rc::clone(&url), ty)) {
                                host.prefetch(&url);
                            }
                        }
                        self.jobs.push_back(Job::DynamicImport {
                            realm,
                            referrer,
                            specifier: spec,
                            promise: p,
                            defer,
                            ty,
                        });
                    }
                    Err(e) => self.reject_promise_v(p, e),
                }
                self.stack.push(Val::Object(p));
            }
            Op::DynamicImportSource => {
                let options = pop(&mut self.stack);
                let spec_val = pop(&mut self.stack);
                let p = self.new_promise(None);
                let checked = self.to_string_v(&spec_val).and_then(|_| self.check_import_options(&options).map(|_| ()));
                // Only WebAssembly modules have a source phase, and this host loads none
                // through `import.source`, so a valid call rejects with a SyntaxError.
                let error = match checked {
                    Ok(()) => self.syntax_error_v("Source phase imports are not available for this module"),
                    Err(e) => e,
                };
                self.reject_promise_v(p, error);
                self.stack.push(Val::Object(p));
            }
            Op::ImportMeta => {
                let url = self.frames[fi].code.module_url.clone().unwrap_or_else(|| Rc::from(""));
                let meta = self.module_meta_object(&url);
                self.stack.push(Val::Object(meta));
            }
            Op::Debugger => {}
            Op::GenReturnCheck(target) => {
                if !std::mem::take(&mut self.gen_return_pending) {
                    *ip = target as usize;
                }
            }
            Op::Intrinsic(id, argc) => {
                let at = self.stack.len() - argc as usize;
                let args: Vec<Val> = self.stack.drain(at..).collect();
                let r = crate::disposal::call_intrinsic(self, id, &args)?;
                self.stack.push(r);
            }
            _ => unreachable!("hot op dispatched to exec_cold_op"),
        }
        Ok(ColdAction::Continue)
    }

    // -----------------------------------------------------------------------
    // Object creation

    pub(crate) fn new_object_v(&mut self) -> Val {
        Val::Object(self.heap.alloc(Object::new(Some(self.realm.object_proto), ObjectKind::Ordinary)))
    }

    pub(crate) fn new_array_v(&mut self, items: Vec<Val>) -> Val {
        Val::Object(self.heap.alloc(Object::new(Some(self.realm.array_proto), ObjectKind::Array(items))))
    }

    /// Compiles `pattern`/`flags`, reusing an earlier compilation of the same pair.
    pub(crate) fn compile_regexp_cached(&mut self, pattern: &str, flags: &str) -> Result<Rc<crate::regexp::CompiledRegExp>, Val> {
        const MAX_CACHED: usize = 512;
        let key: (Rc<str>, Rc<str>) = (Rc::from(pattern), Rc::from(flags));
        if let Some(c) = self.regexp_cache.get(&key) {
            return Ok(c.clone());
        }
        let compiled = match crate::regexp::CompiledRegExp::compile(pattern, flags) {
            Ok(c) => Rc::new(c),
            Err(msg) => return Err(self.syntax_error_v(&msg)),
        };
        if self.regexp_cache.len() >= MAX_CACHED {
            self.regexp_cache.clear();
        }
        self.regexp_cache.insert(key, compiled.clone());
        Ok(compiled)
    }

    pub(crate) fn new_regexp_v(&mut self, pattern: &str, flags: &str, proto: Option<ObjRef>) -> Result<ObjRef, Val> {
        let compiled = self.compile_regexp_cached(pattern, flags)?;
        let p = proto.unwrap_or(self.realm.regexp_proto);
        let mut obj = Object::new(Some(p), ObjectKind::RegExp(compiled));
        obj.shape = self.realm.regexp_shape;
        obj.slots = vec![Slot::Data(Val::Number(0.0))];
        Ok(self.heap.alloc(obj))
    }

    fn make_closure(&mut self, code: Rc<FunctionCode>, ctx: Option<CtxRef>, this: Option<Val>, home: Option<ObjRef>) -> ObjRef {
        let len = code.length as f64;
        let name = code.name.clone();
        let fn_proto = match (code.is_generator, code.is_async) {
            (true, true) => self.realm.async_generator_function_proto,
            (true, false) => self.realm.generator_function_proto,
            (false, true) => self.realm.async_function_proto,
            (false, false) => self.realm.function_proto,
        };
        let mut obj = Object::new(
            Some(fn_proto),
            ObjectKind::Closure { code, ctx, this, home, field_init: None, arrow_env: None },
        );
        obj.shape = self.realm.closure_shape;
        obj.slots = vec![Slot::Data(Val::Number(len)), Slot::Data(Val::String(name))];
        self.heap.alloc(obj)
    }

    /// Creates a constructor's `prototype` object the first time it is needed.
    fn ensure_prototype(&mut self, f: ObjRef) {
        let info = match &self.heap.get(f).kind {
            ObjectKind::Closure { code, .. }
                if (code.is_constructor || code.is_generator) && self.heap.get_prop_slot(f, "prototype").is_none() =>
            {
                Some((code.is_generator, code.is_async))
            }
            _ => None,
        };
        if let Some((is_gen, is_async)) = info {
            // The prototype object belongs to the function's realm, whichever realm
            // happens to touch it first.
            let fr = self.heap.get(f).realm;
            let realm = self.realm_record(fr).copied().unwrap_or(self.realm);
            let proto = if is_gen {
                if is_async { realm.async_generator_proto } else { realm.generator_proto }
            } else {
                realm.object_proto
            };
            let p = self.heap.alloc(Object::new(Some(proto), ObjectKind::Ordinary));
            if !is_gen {
                self.heap.insert_prop(p, Rc::from("constructor"), Property::hidden(Val::Object(f)));
            }
            self.heap.insert_prop(
                f,
                Rc::from("prototype"),
                Property { slot: Slot::Data(Val::Object(p)), enumerable: false, writable: true, configurable: false },
            );
        }
    }

    /// Fails with a RangeError when an array would need more than [`MAX_DENSE_ELEMENTS`]
    /// dense slots. Arrays are stored densely, so without this `a[4e9] = 1` or
    /// `a.length = 4e9` would try to allocate tens of gigabytes and abort the process.
    pub(crate) fn check_dense_len(&mut self, n: usize) -> Result<(), Val> {
        if n > MAX_DENSE_ELEMENTS {
            return Err(self.range_error_v("Invalid array length: too large for this engine"));
        }
        Ok(())
    }

    /// The `length` of an Array exotic object, dense or sparse; `None` for anything else.
    pub(crate) fn array_length(&self, o: ObjRef) -> Option<usize> {
        match &self.heap.get(o).kind {
            ObjectKind::Array(el) => Some(el.len()),
            ObjectKind::SparseArray(n) => Some(*n as usize),
            _ => None,
        }
    }

    /// Whether `o` is an Array exotic object (dense or sparse), not looking through proxies.
    pub(crate) fn is_array_obj(&self, o: ObjRef) -> bool {
        matches!(self.heap.get(o).kind, ObjectKind::Array(_) | ObjectKind::SparseArray(_))
    }

    /// Whether writing index `i` into a dense array of length `len` should switch it to
    /// sparse storage: past [`MAX_DENSE_ELEMENTS`], or a gap of a million holes that is
    /// also most of the array (like `ids[123456789] = x`).
    fn should_go_sparse(len: usize, i: usize) -> bool {
        i >= MAX_DENSE_ELEMENTS || (i >= len + (1 << 20) && i / 4 >= len)
    }

    /// Moves a dense array's elements into ordinary own properties (in dictionary mode),
    /// so it can hold indices and a length up to 2^32 - 1 without a slot for every index.
    pub(crate) fn make_sparse(&mut self, o: ObjRef) {
        let ObjectKind::Array(el) = &mut self.heap.get_mut(o).kind else { return };
        let el = std::mem::take(el);
        self.heap.get_mut(o).kind = ObjectKind::SparseArray(el.len() as u32);
        self.heap.convert_to_dict(o);
        for (i, v) in el.into_iter().enumerate() {
            if !matches!(v, Val::Empty) {
                self.heap.insert_prop(o, Rc::from(i.to_string()), Property::data(v));
            }
        }
    }

    /// Sets a sparse array's `length` field (the caller has checked writability).
    fn set_sparse_len(&mut self, o: ObjRef, n: usize) {
        if let ObjectKind::SparseArray(len) = &mut self.heap.get_mut(o).kind {
            *len = n as u32;
        }
    }

    /// ArraySetLength's deletion loop for a sparse array: removes the index properties
    /// at `new_len` and above, highest first, stopping at a non-configurable one. Returns
    /// the length the array ends up with (above `new_len` when a deletion failed).
    fn sparse_truncate(&mut self, o: ObjRef, new_len: usize) -> usize {
        let Some(cur) = self.array_length(o) else { return new_len };
        let mut idx: Vec<(usize, Rc<str>)> = self
            .heap
            .own_prop_keys(o, false)
            .into_iter()
            .filter_map(|k| array_index(&k).filter(|&i| i >= new_len && i < cur).map(|i| (i, k)))
            .collect();
        idx.sort_by_key(|e| std::cmp::Reverse(e.0));
        for (i, k) in idx {
            if self.heap.get_prop(o, &k).is_some_and(|p| !p.configurable) {
                self.set_sparse_len(o, i + 1);
                return i + 1;
            }
            self.heap.remove_prop(o, &k);
        }
        self.set_sparse_len(o, new_len);
        new_len
    }

    /// A new, empty sparse array of length `len` (`new Array(4294967295)`).
    pub(crate) fn new_sparse_array_v(&mut self, len: usize) -> Val {
        let a = self.new_array_v(Vec::new());
        if let Val::Object(o) = a {
            self.make_sparse(o);
            self.set_sparse_len(o, len);
        }
        a
    }

    /// Defines an own enumerable data property (CreateDataProperty).
    pub(crate) fn define_v(&mut self, o: ObjRef, key: Rc<str>, v: Val) {
        if let ObjectKind::Array(el) = &self.heap.get(o).kind
            && let Some(i) = array_index(&key)
            && Self::should_go_sparse(el.len(), i)
        {
            self.make_sparse(o);
        }
        if let ObjectKind::Array(el) = &mut self.heap.get_mut(o).kind
            && let Some(i) = array_index(&key)
        {
            if i >= el.len() {
                el.resize(i + 1, Val::Empty);
            }
            el[i] = v;
            return;
        }
        let grow = match (&self.heap.get(o).kind, array_index(&key)) {
            (ObjectKind::SparseArray(n), Some(i)) if i >= *n as usize => Some(i + 1),
            _ => None,
        };
        self.heap.insert_prop(o, key, Property::data(v));
        if let Some(n) = grow {
            self.set_sparse_len(o, n);
        }
    }

    pub(crate) fn define_hidden_v(&mut self, o: ObjRef, key: &str, v: Val) {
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
        self.heap.insert_prop(o, Rc::from("length"), ro(Val::Number(len as f64)));
        self.heap.insert_prop(o, Rc::from("name"), ro(Val::str(name)));
        o
    }

    pub fn define_host_fn<F>(&mut self, target: ObjRef, name: &str, len: u32, f: F)
    where
        F: Fn(&mut Vm, Value, &[Value], Option<ObjRef>) -> Result<Value, Value> + 'static,
    {
        let m = self.new_host_fn(name, len, f);
        self.define_hidden_v(target, name, Val::Object(m));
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

    /// ToPropertyKey (§7.1.19) keeping symbols: a Symbol, or a String key.
    #[allow(clippy::wrong_self_convention)]
    pub(crate) fn to_property_key_val_v(&mut self, v: &Val) -> Result<Val, Val> {
        match v {
            Val::Symbol(_) => Ok(v.clone()),
            Val::Object(_) => {
                let p = self.to_primitive_v(v, Hint::String)?;
                if matches!(p, Val::Symbol(_)) { Ok(p) } else { Ok(Val::String(self.to_property_key_v(&p)?)) }
            }
            _ => Ok(Val::String(self.to_property_key_v(v)?)),
        }
    }

    /// SetFunctionName (§10.2.9) for a function made from an anonymous definition whose
    /// name is only known at run time. A class that defined its own `name` keeps it.
    pub(crate) fn set_function_name_v(&mut self, f: ObjRef, key: &Val, prefix: u8) {
        let base: Rc<str> = match key {
            Val::Symbol(sym) => match self.symbol_description(*sym) {
                Some(d) => Rc::from(format!("[{d}]")),
                None => Rc::from(""),
            },
            Val::String(s) => Rc::clone(s),
            other => match self.to_string_v(other) {
                Ok(s) => s,
                Err(_) => return,
            },
        };
        let name: Rc<str> = match prefix {
            1 => Rc::from(format!("get {base}")),
            2 => Rc::from(format!("set {base}")),
            _ => base,
        };
        match self.get_own_property(f, "name") {
            Some(p) if !matches!(&p.slot, Slot::Data(Val::String(s)) if s.is_empty()) => {}
            Some(p) => {
                self.heap.insert_prop(f, Rc::from("name"), Property { slot: Slot::Data(Val::String(name)), ..p });
            }
            None => {
                self.heap.insert_prop(
                    f,
                    Rc::from("name"),
                    Property { slot: Slot::Data(Val::String(name)), enumerable: false, writable: false, configurable: true },
                );
            }
        }
    }

    /// CopyDataProperties (§7.3.25): own enumerable string and symbol keyed properties of
    /// `src`, except `exclude`, become data properties of `target`.
    fn copy_data_props(&mut self, target: ObjRef, src: &Val, exclude: &[Val]) -> Result<(), Val> {
        let excluded = |k: &Val| exclude.iter().any(|e| match (e, k) {
            (Val::String(a), Val::String(b)) => a == b,
            (Val::Symbol(a), Val::Symbol(b)) => a == b,
            _ => false,
        });
        let Val::Object(s) = src else {
            if let Some(st) = src.flatten_str() {
                for (i, c) in st.chars().enumerate() {
                    let k: Rc<str> = Rc::from(i.to_string());
                    if excluded(&Val::String(Rc::clone(&k))) {
                        continue;
                    }
                    self.define_v(target, k, Val::String(Rc::from(c.to_string())));
                }
            }
            return Ok(());
        };
        if matches!(self.heap.get(*s).kind, ObjectKind::Proxy(_)) {
            // Through the traps: ownKeys, then getOwnPropertyDescriptor and get per key.
            for k in self.own_all_keys_v(*s)? {
                if excluded(&k) {
                    continue;
                }
                let d = self.get_own_property_descriptor_v(*s, &k)?;
                if d.is_undefined() || !self.get_v(&d, "enumerable")?.truthy() {
                    continue;
                }
                let v = self.get_elem_v(src, &k)?;
                self.define_key_data_v(target, &k, v);
            }
            return Ok(());
        }
        let shape_id = {
            let obj = self.heap.get(*s);
            if matches!(obj.kind, ObjectKind::Ordinary) && obj.shape != DICT_SHAPE {
                let sh = self.heap.shape(obj.shape);
                let fast = !sh.entries.iter().any(|(k, a)| {
                    a.is_accessor || k.bytes().next().is_some_and(|b| b.is_ascii_digit())
                });
                if fast { Some((obj.shape, sh.entries.len())) } else { None }
            } else {
                None
            }
        };
        if let Some((saved_shape, len)) = shape_id {
            for idx in 0..len {
                let k = {
                    let e = &self.heap.shape(saved_shape).entries[idx];
                    if !e.1.enumerable {
                        continue;
                    }
                    Rc::clone(&e.0)
                };
                if !exclude.is_empty() && excluded(&Val::String(Rc::clone(&k))) {
                    continue;
                }
                if self.heap.get(*s).shape != saved_shape {
                    let v = self.get_v(src, &k)?;
                    self.heap.insert_prop(target, k, Property::data(v));
                    continue;
                }
                if let Slot::Data(val) = &self.heap.get(*s).slots[idx] {
                    self.heap.insert_prop(target, k, Property::data(val.clone()));
                }
            }
        } else {
            for key in self.own_keys(*s, true) {
                if !exclude.is_empty() && excluded(&Val::String(Rc::clone(&key))) {
                    continue;
                }
                let v = self.get_v(src, &key)?;
                self.define_v(target, key, v);
            }
        }
        // Symbol keys follow the string keys; each one's enumerability is read when it
        // is reached, since a getter may have changed it.
        for sym in self.heap.get(*s).sym_keys() {
            let k = Val::Symbol(sym);
            if excluded(&k) || !self.heap.get(*s).get_sym(sym).is_some_and(|p| p.enumerable) {
                continue;
            }
            let v = self.get_elem_v(src, &k)?;
            self.define_key_data_v(target, &k, v);
        }
        Ok(())
    }

    /// CreateDataProperty(o, key, v) on an ordinary object, for a String or Symbol key.
    fn define_key_data_v(&mut self, o: ObjRef, key: &Val, v: Val) {
        match key {
            Val::Symbol(sym) => self.heap.get_mut(o).insert_sym(*sym, Property::data(v)),
            Val::String(k) => self.define_v(o, Rc::clone(k), v),
            _ => {}
        }
    }

    // -----------------------------------------------------------------------
    // Property access

    fn own_slot(&self, o: ObjRef, key: &str) -> Option<Slot> {
        if let Some((_, _, s)) = self.heap.get_prop_slot(o, key) {
            return Some(s.clone());
        }
        let obj = self.heap.get(o);
        match &obj.kind {
            ObjectKind::Array(el) => {
                if key == "length" {
                    return Some(Slot::Data(Val::Number(el.len() as f64)));
                }
                if let Some(i) = array_index(key) {
                    return el.get(i).filter(|v| !matches!(v, Val::Empty)).cloned().map(Slot::Data);
                }
            }
            ObjectKind::SparseArray(n) if key == "length" => return Some(Slot::Data(Val::Number(*n as f64))),
            ObjectKind::StringBox(s) => {
                if key == "length" {
                    return Some(Slot::Data(Val::Number(utf16_len(s) as f64)));
                }
                if let Some(i) = array_index(key) {
                    return utf16_at(s, i).map(|u| Slot::Data(Val::String(Rc::from(String::from_utf16_lossy(&[u])))));
                }
            }
            ObjectKind::TypedArray { kind, buffer, byte_offset, length } => {
                if let Some(n) = canonical_numeric_index(key) {
                    let i = self.ta_valid_index(*kind, *buffer, *byte_offset, *length, n)?;
                    return Some(Slot::Data(crate::typed_array::read_typed_element(self, *kind, *buffer, *byte_offset, i)));
                }
            }
            _ => {}
        }
        None
    }

    pub(crate) fn get_own_property(&mut self, o: ObjRef, key: &str) -> Option<Property> {
        if key == "prototype" {
            self.ensure_prototype(o);
        }
        if let Some(p) = self.heap.get_prop(o, key) {
            if key == "length" && let Some(len) = self.array_length(o) {
                let len = len as f64;
                return Some(Property { slot: Slot::Data(Val::Number(len)), enumerable: false, writable: p.writable, configurable: false });
            }
            return Some(p);
        }
        let slot = self.own_slot(o, key)?;
        if matches!(self.heap.get(o).kind, ObjectKind::StringBox(_)) {
            let is_len = key == "length";
            return Some(Property { slot, enumerable: !is_len, writable: false, configurable: false });
        }
        if matches!(self.heap.get(o).kind, ObjectKind::TypedArray { .. }) && canonical_numeric_index(key).is_some() {
            let mutable = !self.ta_is_immutable(o);
            return Some(Property { slot, enumerable: true, writable: mutable, configurable: mutable });
        }
        let length_like = key == "length";
        Some(Property { slot, enumerable: !length_like, writable: true, configurable: !length_like })
    }

    pub(crate) fn has_property_v(&mut self, mut o: ObjRef, key: &str) -> Result<bool, Val> {
        loop {
            if matches!(self.heap.get(o).kind, ObjectKind::Proxy(_)) {
                let (target, handler, trap) = self.proxy_trap_v(o, "has")?;
                if let Some(trap_fn) = trap {
                    let res = self.call_v(&trap_fn, Val::Object(handler), &[Val::Object(target), Val::str(key)])?.truthy();
                    if !res {
                        let td = crate::proxy_invariants::target_own_str(self, target, key)?;
                        crate::proxy_invariants::check_has_false(self, target, td)?;
                    }
                    return Ok(res);
                }
                return self.has_property_v(target, key);
            }
            if key == "prototype" {
                self.ensure_prototype(o);
            }
            if let Some(valid) = self.ta_numeric_key(o, key) {
                return Ok(valid.is_some());
            }
            if self.own_slot(o, key).is_some() {
                return Ok(true);
            }
            match self.heap.get(o).proto {
                Some(p) => o = p,
                None if self.heap.get(o).deferred_ns && key != "then" => {
                    self.ensure_deferred_ns(o)?
                }
                None => return Ok(false),
            }
        }
    }

    pub(crate) fn has_sym_trapped_v(&mut self, mut o: ObjRef, sym: SymId) -> Result<bool, Val> {
        loop {
            if matches!(self.heap.get(o).kind, ObjectKind::Proxy(_)) {
                let (target, handler, trap) = self.proxy_trap_v(o, "has")?;
                if let Some(trap_fn) = trap {
                    let res = self.call_v(&trap_fn, Val::Object(handler), &[Val::Object(target), Val::Symbol(sym)])?.truthy();
                    if !res {
                        let td = crate::proxy_invariants::target_own(self, target, &Val::Symbol(sym))?;
                        crate::proxy_invariants::check_has_false(self, target, td)?;
                    }
                    return Ok(res);
                }
                return self.has_sym_trapped_v(target, sym);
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

    fn proto_for_primitive(&mut self, v: &Val, key: &str) -> Result<ObjRef, Val> {
        Ok(match v {
            Val::Object(o) => *o,
            Val::String(_) | Val::Rope(_) => self.realm.string_proto,
            Val::Number(_) => self.realm.number_proto,
            Val::SmallBigInt(_) | Val::BigInt(_) => self.realm.bigint_proto,
            Val::Bool(_) => self.realm.boolean_proto,
            Val::Symbol(_) => self.realm.symbol_proto,
            _ => {
                let s = self.display_v(v);
                return Err(self.type_error_v(&format!("Cannot read properties of {s} (reading '{key}')")));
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

    pub(crate) fn define_sym_v(&mut self, o: ObjRef, sym: SymId, v: Val) {
        self.heap.get_mut(o).insert_sym(sym, Property::data(v));
    }

    pub(crate) fn define_sym_hidden_v(&mut self, o: ObjRef, sym: SymId, v: Val) {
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

    pub(crate) fn get_sym_v(&mut self, base: &Val, sym: SymId) -> Result<Val, Val> {
        let mut o = self.proto_for_primitive(base, "Symbol")?;
        let mut hops = 0u32;
        loop {
            if matches!(self.heap.get(o).kind, ObjectKind::Proxy(_)) {
                let (target, handler, trap) = self.proxy_trap_v(o, "get")?;
                if let Some(trap_fn) = trap {
                    let r = self.call_v(
                        &trap_fn,
                        Val::Object(handler),
                        &[Val::Object(target), Val::Symbol(sym), base.clone()],
                    )?;
                    let td = crate::proxy_invariants::target_own(self, target, &Val::Symbol(sym))?;
                    crate::proxy_invariants::check_get(self, td, &r)?;
                    return Ok(r);
                }
                // A proxy whose target's prototype chain leads back to it loops forever.
                hops += 1;
                if hops > MAX_PROXY_HOPS {
                    return Err(self.range_error_v("Maximum call stack size exceeded"));
                }
                o = target;
                continue;
            }
            if let Some(p) = self.heap.get(o).get_sym(sym) {
                return match &p.slot {
                    Slot::Data(v) => Ok(v.clone()),
                    Slot::Accessor { get: Some(g), .. } => {
                        let g = *g;
                        self.call_v(&Val::Object(g), base.clone(), &[])
                    }
                    Slot::Accessor { get: None, .. } => Ok(Val::Undefined),
                };
            }
            match self.heap.get(o).proto {
                Some(p) => o = p,
                None => return Ok(Val::Undefined),
            }
        }
    }

    pub(crate) fn set_sym_v(&mut self, base: &Val, sym: SymId, v: Val, strict: bool) -> Result<(), Val> {
        let o = match base {
            Val::Object(o) => *o,
            Val::Undefined | Val::Null => {
                let s = self.display_v(base);
                return Err(self.type_error_v(&format!("Cannot set symbol property of {s}")));
            }
            _ => return Ok(()),
        };
        if matches!(self.heap.get(o).kind, ObjectKind::Proxy(_)) {
            let (target, handler, trap) = self.proxy_trap_v(o, "set")?;
            if let Some(trap_fn) = trap {
                let ok = self
                    .call_v(
                        &trap_fn,
                        Val::Object(handler),
                        &[Val::Object(target), Val::Symbol(sym), v.clone(), base.clone()],
                    )?
                    .truthy();
                if ok {
                    let td = crate::proxy_invariants::target_own(self, target, &Val::Symbol(sym))?;
                    crate::proxy_invariants::check_set(self, td, &v)?;
                }
                if !ok && strict {
                    return Err(self.type_error_v("'set' on proxy: trap returned falsish"));
                }
                return Ok(());
            }
            return self.set_sym_v(&Val::Object(target), sym, v, strict);
        }
        let mut cur = Some(o);
        while let Some(c) = cur {
            if let Some(p) = self.heap.get(c).get_sym(sym).cloned() {
                match p.slot {
                    Slot::Accessor { set: Some(s), .. } => {
                        self.call_v(&Val::Object(s), base.clone(), &[v])?;
                        return Ok(());
                    }
                    Slot::Accessor { set: None, .. } => {
                        return if strict {
                            Err(self.type_error_v("Cannot set property which has only a getter"))
                        } else {
                            Ok(())
                        };
                    }
                    Slot::Data(_) => {
                        if !p.writable {
                            return if strict {
                                Err(self.type_error_v("Cannot assign to read only property"))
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
            return if strict { Err(self.type_error_v("Cannot add property, object is not extensible")) } else { Ok(()) };
        }
        self.define_sym_v(o, sym, v);
        Ok(())
    }

    /// UTF-16 length of `s`, cached for long strings.
    pub(crate) fn str_len16(&mut self, s: &Rc<str>) -> usize {
        if s.len() < STR_INFO_MIN_LEN {
            return utf16_len(s);
        }
        self.str_info_of(s).len16
    }

    /// Whether `s` is all ASCII, using the per-string cache for long strings.
    pub(crate) fn str_is_ascii(&mut self, s: &Rc<str>) -> bool {
        if s.len() < STR_INFO_MIN_LEN {
            return s.is_ascii();
        }
        self.str_info_of(s).units.is_none()
    }

    /// The UTF-16 code unit of `s` at `i`, with cached indexing for long strings.
    pub(crate) fn str_unit_at(&mut self, s: &Rc<str>, i: usize) -> Option<u16> {
        if s.len() < STR_INFO_MIN_LEN {
            return utf16_at(s, i);
        }
        let info = self.str_info_of(s);
        match &info.units {
            None => s.as_bytes().get(i).map(|b| *b as u16),
            Some(u) => u.get(i).copied(),
        }
    }

    /// `s` restricted to UTF-16 offsets `start..end` (clamped), using the cached index.
    pub(crate) fn str_slice16(&mut self, s: &Rc<str>, start: usize, end: usize) -> Rc<str> {
        if s.len() < STR_INFO_MIN_LEN {
            return Rc::from(crate::value::utf16_slice(s, start, end));
        }
        let info = self.str_info_of(s);
        let end = end.min(info.len16);
        let start = start.min(end);
        if start == 0 && end == info.len16 {
            return s.clone();
        }
        let (out, units, known) = match &info.units {
            None => (Rc::<str>::from(&s[start..end]), None, true),
            Some(u) => {
                let part = &u[start..end];
                let out = Rc::<str>::from(String::from_utf16_lossy(part));
                if part.iter().all(|&c| c < 0x80) {
                    (out, None, true)
                } else if part.iter().any(|c| (0xD800..0xE000).contains(c)) {
                    // Surrogates may have turned into U+FFFD, so the units would not match.
                    (out, None, false)
                } else {
                    let units = (out.len() >= STR_INFO_MIN_LEN).then(|| Rc::<[u16]>::from(part));
                    (out, units, true)
                }
            }
        };
        // A lexer that keeps cutting the front off a long string (`str = str.slice(n)`) would
        // otherwise rescan every new piece; the slice already knows its length and units.
        if known && out.len() >= STR_INFO_MIN_LEN {
            let addr = Rc::as_ptr(&out) as *const u8 as usize;
            let slot = (addr >> 4) % STR_INFO_SLOTS;
            self.str_info[slot] = Some((out.clone(), StrInfo { len16: end - start, units }));
        }
        out
    }

    /// The UTF-16 code units of a long non-ASCII string (cached); `None` for ASCII text,
    /// whose bytes are its code units.
    pub(crate) fn str_units(&mut self, s: &Rc<str>) -> Option<Rc<[u16]>> {
        if s.len() < STR_INFO_MIN_LEN {
            return if s.is_ascii() { None } else { Some(s.encode_utf16().collect()) };
        }
        self.str_info_of(s).units.clone()
    }

    /// A one-code-unit string, shared for ASCII.
    pub(crate) fn unit_string(&self, u: u16) -> Val {
        if u < 128 {
            Val::String(Rc::clone(&self.ascii_chars[u as usize]))
        } else {
            Val::String(Rc::from(String::from_utf16_lossy(&[u])))
        }
    }

    fn str_info_of(&mut self, s: &Rc<str>) -> &StrInfo {
        let addr = Rc::as_ptr(s) as *const u8 as usize;
        let slot = (addr >> 4) % STR_INFO_SLOTS;
        let hit = matches!(&self.str_info[slot], Some((k, _)) if Rc::ptr_eq(k, s));
        if !hit {
            let info = if s.is_ascii() {
                StrInfo { len16: s.len(), units: None }
            } else {
                let u: Rc<[u16]> = s.encode_utf16().collect();
                StrInfo { len16: u.len(), units: Some(u) }
            };
            self.str_info[slot] = Some((s.clone(), info));
        }
        &self.str_info[slot].as_ref().expect("just filled").1
    }

    /// EvaluateImportCall steps for the second argument of `import()`: it must be an
    /// object (or undefined), its `with` must be an object (or undefined), and every
    /// attribute value must be a string. `type` is the only attribute this host supports.
    /// The `with` attributes of `import(specifier, options)` (§13.3.10.1 steps 11-12),
    /// read as EnumerableOwnProperties (proxy traps included); returns the module type they
    /// ask for.
    fn check_import_options(&mut self, options: &Val) -> Result<crate::module_graph::ModuleType, Val> {
        use crate::module_graph::ModuleType;
        if options.is_undefined() {
            return Ok(ModuleType::JavaScript);
        }
        if !matches!(options, Val::Object(_)) {
            return Err(self.type_error_v("The second argument to import() must be an object"));
        }
        let with = self.get_v(options, "with")?;
        if with.is_undefined() {
            return Ok(ModuleType::JavaScript);
        }
        let Val::Object(with_obj) = with else {
            return Err(self.type_error_v("The 'with' option of import() must be an object"));
        };
        let mut attributes = Vec::new();
        for key in self.own_string_keys_trapped_v(with_obj, true)? {
            let value = self.get_v(&with, &key)?;
            let Some(text) = value.flatten_str() else {
                return Err(self.type_error_v("Import attribute values must be strings"));
            };
            attributes.push((key.to_string(), text.to_string()));
        }
        if attributes.iter().any(|(k, _)| k != "type") {
            return Err(self.type_error_v("Unsupported import attribute"));
        }
        Ok(ModuleType::from_attributes(&attributes))
    }

    pub(crate) fn get_v(&mut self, base: &Val, key: &str) -> Result<Val, Val> {
        match base {
            Val::String(s) => {
                if key == "length" {
                    return Ok(Val::Number(self.str_len16(s) as f64));
                }
                // An index past the end is not an own property: it is looked up on the
                // prototype chain like any other key (`String.prototype[5]`).
                if let Some(i) = array_index(key)
                    && let Some(u) = self.str_unit_at(s, i)
                {
                    return Ok(self.unit_string(u));
                }
            }
            Val::Rope(r) => {
                if key == "length" {
                    return Ok(Val::Number(r.utf16_len as f64));
                }
                if let Some(i) = array_index(key)
                    && let Some(u) = self.str_unit_at(&r.flatten(), i)
                {
                    return Ok(self.unit_string(u));
                }
            }
            _ => {}
        }
        let o = self.proto_for_primitive(base, key)?;
        self.get_from(o, key, base)
    }

    fn get_from(&mut self, mut o: ObjRef, key: &str, receiver: &Val) -> Result<Val, Val> {
        let mut hops = 0u32;
        loop {
            if matches!(self.heap.get(o).kind, ObjectKind::Proxy(_)) {
                let (target, handler, trap) = self.proxy_trap_v(o, "get")?;
                if let Some(trap_fn) = trap {
                    let r = self.call_v(
                        &trap_fn,
                        Val::Object(handler),
                        &[Val::Object(target), Val::str(key), receiver.clone()],
                    )?;
                    let td = crate::proxy_invariants::target_own_str(self, target, key)?;
                    crate::proxy_invariants::check_get(self, td, &r)?;
                    return Ok(r);
                }
                // A proxy whose target's prototype chain leads back to it loops forever.
                hops += 1;
                if hops > MAX_PROXY_HOPS {
                    return Err(self.range_error_v("Maximum call stack size exceeded"));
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
                        Some(g) => self.call_v(&Val::Object(g), receiver.clone(), &[]),
                        None => Ok(Val::Undefined),
                    };
                }
                // A typed array answers every numeric key itself: no prototype lookup.
                None if self.ta_numeric_key(o, key).is_some() => return Ok(Val::Undefined),
                None => {}
            }
            match self.heap.get(o).proto {
                Some(p) => o = p,
                // A deferred namespace (always the end of a chain) evaluates its module
                // and fills in its exports on the first such read.
                None if self.heap.get(o).deferred_ns && key != "then" => {
                    self.ensure_deferred_ns(o)?
                }
                None => return Ok(Val::Undefined),
            }
        }
    }

    #[inline(never)]
    pub(crate) fn get_elem_v(&mut self, base: &Val, key: &Val) -> Result<Val, Val> {
        if let (Val::Object(o), Val::Number(n)) = (base, key) {
            if *n >= 0.0 && n.fract() == 0.0 {
                let idx = *n as usize;
                match &self.heap.get(*o).kind {
                    ObjectKind::Array(el) => {
                        if let Some(v) = el.get(idx)
                            && !matches!(v, Val::Empty)
                        {
                            return Ok(v.clone());
                        }
                    }
                    ObjectKind::TypedArray { kind, buffer, byte_offset, length } => {
                        return Ok(if let Some(len) = self.typed_array_len(*kind, *buffer, *byte_offset, *length)
                            && idx < len
                        {
                            crate::typed_array::read_typed_element(self, *kind, *buffer, *byte_offset, idx)
                        } else {
                            Val::Undefined
                        });
                    }
                    _ => {}
                }
            } else if matches!(self.heap.get(*o).kind, ObjectKind::TypedArray { .. }) {
                return Ok(Val::Undefined);
            }
        }
        // `str[i]` inside the string: the same answer `get_v` gives for the index key,
        // without making the key. Past the end, the key is looked up on the prototype chain.
        if let (Val::String(s), Val::Number(n)) = (base, key)
            && *n >= 0.0
            && n.fract() == 0.0
            && *n < u32::MAX as f64
            && let Some(u) = self.str_unit_at(s, *n as usize)
        {
            return Ok(self.unit_string(u));
        }
        if let Val::Symbol(sym) = key {
            return self.get_sym_v(base, *sym);
        }
        if base.is_nullish() {
            let k = self.display_v(key);
            let s = self.display_v(base);
            return Err(self.type_error_v(&format!("Cannot read properties of {s} (reading '{k}')")));
        }
        let k = self.to_property_key_v(key)?;
        self.get_v(base, &k)
    }

    #[inline(never)]
    pub(crate) fn set_elem_v(&mut self, base: &Val, key: &Val, v: Val, strict: bool) -> Result<(), Val> {
        if let Val::Symbol(sym) = key {
            return self.set_sym_v(base, *sym, v, strict);
        }
        if let (Val::Object(o), Val::Number(n)) = (base, key) {
            if let ObjectKind::TypedArray { kind, buffer, byte_offset, length } = self.heap.get(*o).kind {
                if self.buffer_is_immutable(buffer) {
                    // Every number is a canonical numeric key; an immutable buffer refuses
                    // the write before the value is converted.
                    let k = crate::numconv::number_to_string(*n);
                    return self.readonly(strict, &k);
                }
                if let Some(len) = self.typed_array_len(kind, buffer, byte_offset, length)
                    && *n >= 0.0
                    && n.fract() == 0.0
                    && (*n as usize) < len
                {
                    crate::typed_array::write_typed_element(self, kind, buffer, byte_offset, *n as usize, &v)?;
                    return Ok(());
                }
                // Every number is a canonical numeric key ("-0" becomes "0"): convert the
                // value, store it only if the index is valid.
                let idx = if *n == 0.0 { 0.0 } else { *n };
                return crate::typed_array_proto::ta_set(self, *o, idx, &v);
            }
            if *n >= 0.0
                && n.fract() == 0.0
                && let ObjectKind::Array(el) = &mut self.heap.get_mut(*o).kind
            {
                let i = *n as usize;
                if i < el.len() && !matches!(el[i], Val::Empty) {
                    el[i] = v;
                    return Ok(());
                }
                let o = *o;
                let v = match self.store_new_dense_element(o, i, v) {
                    Ok(()) => return Ok(()),
                    Err(v) => v,
                };
                let k = self.to_property_key_v(key)?;
                return self.set_v(base, k, v, strict);
            }
        }
        if base.is_nullish() {
            let s = self.display_v(base);
            let k = self.display_v(key);
            return Err(self.type_error_v(&format!("Cannot set properties of {s} (setting '{k}')")));
        }
        let k = self.to_property_key_v(key)?;
        self.set_v(base, k, v, strict)
    }

    /// Stores `v` into a hole of an array or appends it at `length`, when nothing can
    /// observe the difference from a full [[Set]]: the array is extensible, has no index
    /// properties of its own (and, to append, no own named properties, so `length` is
    /// writable), and no object on its prototype chain has index properties or exotic
    /// behaviour. Hands `v` back when any of that does not hold.
    #[inline(never)]
    fn store_new_dense_element(&mut self, o: ObjRef, i: usize, v: Val) -> Result<(), Val> {
        let obj = self.heap.get(o);
        let len = match &obj.kind {
            ObjectKind::Array(el) => el.len(),
            _ => return Err(v),
        };
        let fits = if i < len { !self.heap.has_index_props(o) } else { i == len && obj.shape == ROOT_SHAPE };
        if !fits || !obj.extensible || i >= MAX_DENSE_ELEMENTS || !self.protos_index_free(o) {
            return Err(v);
        }
        if let ObjectKind::Array(el) = &mut self.heap.get_mut(o).kind {
            if i == el.len() {
                el.push(v);
            } else {
                el[i] = v;
            }
        }
        Ok(())
    }

    /// True when every object on `o`'s prototype chain is an ordinary object (or an
    /// empty array) without index-like keys, so an index lookup or store can skip it.
    pub(crate) fn protos_index_free(&self, o: ObjRef) -> bool {
        let mut p = self.heap.get(o).proto;
        let mut depth = 0;
        while let Some(q) = p {
            let obj = self.heap.get(q);
            match &obj.kind {
                ObjectKind::Array(el) if el.is_empty() => {}
                ObjectKind::Ordinary => {}
                _ => return false,
            }
            if self.heap.has_index_props(q) {
                return false;
            }
            depth += 1;
            if depth > 8 {
                return false;
            }
            p = obj.proto;
        }
        true
    }

    pub(crate) fn set_v(&mut self, base: &Val, key: Rc<str>, v: Val, strict: bool) -> Result<(), Val> {
        let o = match base {
            Val::Object(o) => *o,
            Val::Undefined | Val::Null => {
                let s = self.display_v(base);
                return Err(self.type_error_v(&format!("Cannot set properties of {s} (setting '{key}')")));
            }
            _ => return self.set_on_primitive(base, key, v, strict),
        };
        if matches!(self.heap.get(o).kind, ObjectKind::Proxy(_)) {
            let (target, handler, trap) = self.proxy_trap_v(o, "set")?;
            if let Some(trap_fn) = trap {
                let ok = self
                    .call_v(
                        &trap_fn,
                        Val::Object(handler),
                        &[Val::Object(target), Val::String(key.clone()), v.clone(), base.clone()],
                    )?
                    .truthy();
                if ok {
                    let td = crate::proxy_invariants::target_own_str(self, target, &key)?;
                    crate::proxy_invariants::check_set(self, td, &v)?;
                }
                if !ok && strict {
                    return Err(self.type_error_v(&format!("'set' on proxy: trap returned falsish for property '{key}'")));
                }
                return Ok(());
            }
            // No trap: target.[[Set]](key, v, receiver = the proxy), so defining the
            // property on the receiver goes through the proxy's own traps.
            let ok = self.set_key_with_receiver_v(target, &Val::String(Rc::clone(&key)), v, base)?;
            if !ok && strict {
                return Err(self.type_error_v(&format!("Cannot assign to property '{key}' of object")));
            }
            return Ok(());
        }
        // TypedArrays: canonical numeric indices write into backing ArrayBuffer.
        if matches!(self.heap.get(o).kind, ObjectKind::TypedArray { .. })
            && let Some(n) = canonical_numeric_index(&key)
        {
            if self.ta_is_immutable(o) {
                return self.readonly(strict, &key);
            }
            return crate::typed_array_proto::ta_set(self, o, n, &v);
        }
        // String exotic objects: `length` and the in-range indices are read-only.
        if let ObjectKind::StringBox(s) = &self.heap.get(o).kind
            && (&*key == "length" || array_index(&key).is_some_and(|i| i < utf16_len(s)))
        {
            return self.readonly(strict, &key);
        }
        // Arrays: indices and length (respecting custom overrides, writability, extensibility, and proto setters).
        if self.is_array_obj(o) {
            if let Some(i) = array_index(&key)
                && self.heap.get_prop_slot(o, &key).is_none()
            {
                let cur_len = self.array_length(o).unwrap_or(0);
                let len_writable = self.heap.get_prop(o, "length").is_none_or(|p| p.writable);
                let extensible = self.heap.get(o).extensible;
                if i < cur_len {
                    let present = matches!(&self.heap.get(o).kind, ObjectKind::Array(el) if !matches!(el[i], Val::Empty));
                    if present {
                        if let ObjectKind::Array(el) = &mut self.heap.get_mut(o).kind {
                            el[i] = v;
                        }
                        return Ok(());
                    }
                }
                // Hole or append: check inherited setters / read-only properties before storing dense element.
                let mut p = self.heap.get(o).proto;
                while let Some(pr) = p {
                    if matches!(self.heap.get(pr).kind, ObjectKind::Proxy(_)) {
                        return self.set_via_proxy_parent(pr, key, v, base, strict);
                    }
                    // A typed array on the chain owns every numeric key (§10.4.5.5).
                    if let Some(valid) = self.ta_numeric_key(pr, &key) {
                        if self.ta_is_immutable(pr) {
                            return self.readonly(strict, &key);
                        }
                        if valid.is_none() {
                            return Ok(());
                        }
                        break;
                    }
                    if let Some((_, attrs, slot)) = self.heap.get_prop_slot(pr, &key).map(|(si, a, s)| (si, a, s.clone())) {
                        match slot {
                            Slot::Accessor { set, .. } => return self.call_setter(set, base, v, strict, &key),
                            Slot::Data(_) if !attrs.writable => return self.readonly(strict, &key),
                            Slot::Data(_) => break,
                        }
                    }
                    p = self.heap.get(pr).proto;
                }
                // OrdinarySet consults the prototype chain first; only then does defining the
                // new element fail on a non-extensible array or a read-only `length`.
                if !extensible || (i >= cur_len && !len_writable) {
                    if strict {
                        return Err(self.type_error_v(&format!("Cannot assign to read only or non-extensible index '{key}'")));
                    }
                    return Ok(());
                }
                if matches!(self.heap.get(o).kind, ObjectKind::Array(_)) && Self::should_go_sparse(cur_len, i) {
                    self.make_sparse(o);
                }
                if matches!(self.heap.get(o).kind, ObjectKind::SparseArray(_)) {
                    self.heap.insert_prop(o, key, Property::data(v));
                    if i >= cur_len {
                        self.set_sparse_len(o, i + 1);
                    }
                    return Ok(());
                }
                if let ObjectKind::Array(el) = &mut self.heap.get_mut(o).kind {
                    if i >= el.len() {
                        el.resize(i + 1, Val::Empty);
                    }
                    el[i] = v;
                }
                return Ok(());
            }
            if &*key == "length" {
                // ToUint32(v) then ToNumber(v): two observable coercions (§10.4.2.4).
                let n = match &v {
                    Val::Number(n) => *n,
                    _ => {
                        let first = self.to_number_v(&v)?;
                        let second = self.to_number_v(&v)?;
                        if crate::numconv::to_uint32(first) as f64 != second {
                            return Err(self.range_error_v("Invalid array length"));
                        }
                        second
                    }
                };
                if n.is_nan() || n.is_infinite() || n < 0.0 || n.fract() != 0.0 || n > 4_294_967_295.0 {
                    return Err(self.range_error_v("Invalid array length"));
                }
                // Read only now: the coercions above may have changed `length`.
                let Some(cur_len) = self.array_length(o) else {
                    return self.set_v(&Val::Object(o), key, v, strict);
                };
                if self.heap.get_prop(o, "length").is_some_and(|p| !p.writable) {
                    return self.readonly(strict, "length");
                }
                let target = n as usize;
                if target > MAX_DENSE_ELEMENTS {
                    self.make_sparse(o);
                }
                if matches!(self.heap.get(o).kind, ObjectKind::SparseArray(_)) {
                    if target >= cur_len {
                        self.set_sparse_len(o, target);
                    } else if self.sparse_truncate(o, target) > target {
                        return self.readonly(strict, "length");
                    }
                    return Ok(());
                }
                if target < cur_len {
                    let mut actual_len = target;
                    let mut remove_keys = Vec::new();
                    for idx in target..cur_len {
                        let key_s = idx.to_string();
                        if let Some(hp) = self.heap.get_prop(o, &key_s) {
                            if !hp.configurable {
                                actual_len = idx + 1;
                                break;
                            }
                            remove_keys.push(key_s);
                        }
                    }
                    for rk in remove_keys {
                        if rk.parse::<usize>().is_ok_and(|x| x >= actual_len) {
                            self.heap.remove_prop(o, &rk);
                        }
                    }
                    if let ObjectKind::Array(el) = &mut self.heap.get_mut(o).kind {
                        el.resize(actual_len, Val::Empty);
                    }
                    if actual_len > target {
                        return self.readonly(strict, "length");
                    }
                } else if target > cur_len
                    && let ObjectKind::Array(el) = &mut self.heap.get_mut(o).kind
                {
                    el.resize(target, Val::Empty);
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
            // OrdinarySetWithOwnDescriptor step 2.b: a proxy on the chain gets the rest of
            // the assignment through its [[Set]], with the original receiver.
            if matches!(self.heap.get(pr).kind, ObjectKind::Proxy(_)) {
                return self.set_via_proxy_parent(pr, key, v, base, strict);
            }
            // A typed array on the chain owns every numeric key: an invalid index ignores
            // the write, a valid one is a writable data property (so the receiver gets it).
            if let Some(valid) = self.ta_numeric_key(pr, &key) {
                if self.ta_is_immutable(pr) {
                    return self.readonly(strict, &key);
                }
                if valid.is_none() {
                    return Ok(());
                }
                break;
            }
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
            return if strict { Err(self.type_error_v(&format!("Cannot add property {key}, object is not extensible"))) } else { Ok(()) };
        }
        self.heap.insert_prop(o, key, Property::data(v));
        Ok(())
    }

    fn set_via_proxy_parent(&mut self, proxy: ObjRef, key: Rc<str>, v: Val, receiver: &Val, strict: bool) -> Result<(), Val> {
        let ok = self.set_key_with_receiver_v(proxy, &Val::String(Rc::clone(&key)), v, receiver)?;
        if !ok && strict {
            return Err(self.type_error_v(&format!("Cannot assign to property '{key}' of object")));
        }
        Ok(())
    }

    /// PutValue with a primitive base (§6.2.5.6 step 3.e): OrdinarySet on the wrapper's
    /// prototype chain with the primitive itself as the receiver. A setter or a proxy
    /// `set` trap runs; anything that would create or change a data property fails,
    /// which throws in strict code.
    fn set_on_primitive(&mut self, base: &Val, key: Rc<str>, v: Val, strict: bool) -> Result<(), Val> {
        let s = match base {
            Val::String(s) => Some(Rc::clone(s)),
            Val::Rope(r) => Some(r.flatten()),
            _ => None,
        };
        if let Some(s) = s
            && (&*key == "length" || array_index(&key).is_some_and(|i| i < utf16_len(&s)))
        {
            return self.readonly(strict, &key);
        }
        let mut p = Some(self.proto_for_primitive(base, &key)?);
        while let Some(pr) = p {
            if matches!(self.heap.get(pr).kind, ObjectKind::Proxy(_)) {
                return self.set_via_proxy_parent(pr, key, v, base, strict);
            }
            if let Some((_, attrs, slot)) = self.heap.get_prop_slot(pr, &key).map(|(si, a, s)| (si, a, s.clone())) {
                return match slot {
                    Slot::Accessor { set, .. } => self.call_setter(set, base, v, strict, &key),
                    Slot::Data(_) if !attrs.writable => self.readonly(strict, &key),
                    Slot::Data(_) => self.primitive_receiver(strict, &key),
                };
            }
            p = self.heap.get(pr).proto;
        }
        self.primitive_receiver(strict, &key)
    }

    fn primitive_receiver(&mut self, strict: bool, key: &str) -> Result<(), Val> {
        if strict {
            return Err(self.type_error_v(&format!("Cannot create property '{key}' on a primitive value")));
        }
        Ok(())
    }

    fn readonly(&mut self, strict: bool, key: &str) -> Result<(), Val> {
        if strict {
            return Err(self.type_error_v(&format!("Cannot assign to read only property '{key}' of object")));
        }
        Ok(())
    }

    fn call_setter(&mut self, set: Option<ObjRef>, receiver: &Val, v: Val, strict: bool, key: &str) -> Result<(), Val> {
        match set {
            Some(s) => self.call_v(&Val::Object(s), receiver.clone(), &[v]).map(|_| ()),
            None if strict => Err(self.type_error_v(&format!("Cannot set property {key} which has only a getter"))),
            None => Ok(()),
        }
    }

    /// Object.freeze on an Array: present elements live in `el` as plain writable data, so
    /// move each one into the property map as a frozen data property (leaving a hole), and
    /// make `length` non-writable. Reads of a hole already fall back to the property map.
    pub(crate) fn freeze_array_elements(&mut self, o: ObjRef) {
        if let ObjectKind::SparseArray(len) = self.heap.get(o).kind {
            // The elements are already properties; only `length` needs a frozen descriptor.
            self.heap.insert_prop(
                o,
                Rc::from("length"),
                Property { slot: Slot::Data(Val::Number(len as f64)), enumerable: false, writable: false, configurable: false },
            );
            return;
        }
        let ObjectKind::Array(el) = &mut self.heap.get_mut(o).kind else { return };
        let len = el.len();
        let moved: Vec<(usize, Val)> =
            el.iter_mut().enumerate().filter(|(_, v)| !matches!(v, Val::Empty)).map(|(i, v)| (i, std::mem::replace(v, Val::Empty))).collect();
        for (i, v) in moved {
            self.heap.insert_prop(o, Rc::from(i.to_string()), Property { slot: Slot::Data(v), enumerable: true, writable: false, configurable: false });
        }
        self.heap.insert_prop(
            o,
            Rc::from("length"),
            Property { slot: Slot::Data(Val::Number(len as f64)), enumerable: false, writable: false, configurable: false },
        );
    }

    pub fn delete_property(&mut self, o: ObjRef, key: &str) -> bool {
        if key == "prototype" {
            // A function's `prototype` is created lazily; it must exist to be seen as
            // non-configurable.
            self.ensure_prototype(o);
        }
        match &self.heap.get(o).kind {
            // String exotic objects: `length` and the index properties are non-configurable.
            ObjectKind::StringBox(s) if key == "length" || array_index(key).is_some_and(|i| i < utf16_len(s)) => return false,
            ObjectKind::Array(_) | ObjectKind::SparseArray(_) if key == "length" => return false,
            _ => {}
        }
        if let Some(valid) = self.ta_numeric_key(o, key) {
            return valid.is_none();
        }
        if let ObjectKind::Array(el) = &mut self.heap.get_mut(o).kind
            && let Some(i) = array_index(key)
        {
            // A present element is always a plain writable/enumerable/configurable data
            // property. Accessor or non-default elements live in the property map with a
            // hole in `el`, so those go through the ordinary path below.
            if i < el.len() && !matches!(el[i], Val::Empty) {
                el[i] = Val::Empty;
                return true;
            }
        }
        match self.heap.get_prop_slot(o, key) {
            Some((_, attrs, _)) if !attrs.configurable => false,
            Some(_) => self.heap.remove_prop(o, key),
            None => true,
        }
    }

    // -----------------------------------------------------------------------
    // Proxy / Reflect Meta-Object Protocol helpers

    pub(crate) fn proxy_trap_v(&mut self, proxy: ObjRef, trap: &str) -> Result<(ObjRef, ObjRef, Option<Val>), Val> {
        let (target, handler, revoked) = match &self.heap.get(proxy).kind {
            ObjectKind::Proxy(pd) => (pd.target, pd.handler, pd.revoked.get()),
            _ => return Err(self.type_error_v("Expected a Proxy object")),
        };
        if revoked {
            return Err(self.type_error_v(&format!("Cannot perform '{trap}' on a proxy that has been revoked")));
        }
        // A proxy without a trap forwards to its target, and the target's prototype chain
        // may lead back to the proxy (`Object.setPrototypeOf(globalThis, new
        // Proxy(globalThis, {}))`): that loop runs entirely in Rust, so bound it by stack.
        if self.outer_stack_base != 0 && self.outer_stack_base.saturating_sub(stack_marker()) > self.native_stack_limit {
            return Err(self.range_error_v("Maximum call stack size exceeded"));
        }
        let f = self.get_v(&Val::Object(handler), trap)?;
        if f.is_nullish() {
            Ok((target, handler, None))
        } else if self.is_callable_v(&f) {
            Ok((target, handler, Some(f)))
        } else {
            Err(self.type_error_v(&format!("Proxy handler trap '{trap}' is not a function")))
        }
    }

    pub(crate) fn get_key_with_receiver_v(&mut self, target: ObjRef, key: &Val, receiver: &Val) -> Result<Val, Val> {
        if let Val::Symbol(sym) = key {
            if matches!(self.heap.get(target).kind, ObjectKind::Proxy(_)) {
                let (t, handler, trap) = self.proxy_trap_v(target, "get")?;
                if let Some(trap_fn) = trap {
                    let r = self.call_v(&trap_fn, Val::Object(handler), &[Val::Object(t), Val::Symbol(*sym), receiver.clone()])?;
                    let td = crate::proxy_invariants::target_own(self, t, key)?;
                    crate::proxy_invariants::check_get(self, td, &r)?;
                    return Ok(r);
                }
                return self.get_key_with_receiver_v(t, key, receiver);
            }
            let mut o = target;
            loop {
                if let Some(p) = self.heap.get(o).get_sym(*sym) {
                    return match &p.slot {
                        Slot::Data(v) => Ok(v.clone()),
                        Slot::Accessor { get: Some(g), .. } => {
                            let g = *g;
                            self.call_v(&Val::Object(g), receiver.clone(), &[])
                        }
                        Slot::Accessor { get: None, .. } => Ok(Val::Undefined),
                    };
                }
                match self.heap.get(o).proto {
                    Some(p) => o = p,
                    None => return Ok(Val::Undefined),
                }
            }
        }
        let k = self.to_property_key_v(key)?;
        self.get_from(target, &k, receiver)
    }

    pub(crate) fn set_key_with_receiver_v(&mut self, target: ObjRef, key: &Val, val: Val, receiver: &Val) -> Result<bool, Val> {
        if matches!(self.heap.get(target).kind, ObjectKind::Proxy(_)) {
            let (t, handler, trap) = self.proxy_trap_v(target, "set")?;
            if let Some(trap_fn) = trap {
                let key_v = if matches!(key, Val::Symbol(_)) {
                    key.clone()
                } else {
                    Val::String(self.to_property_key_v(key)?)
                };
                let ok = self
                    .call_v(&trap_fn, Val::Object(handler), &[Val::Object(t), key_v.clone(), val.clone(), receiver.clone()])?
                    .truthy();
                if ok {
                    let td = crate::proxy_invariants::target_own(self, t, &key_v)?;
                    crate::proxy_invariants::check_set(self, td, &val)?;
                }
                return Ok(ok);
            }
            return self.set_key_with_receiver_v(t, key, val, receiver);
        }
        if let Val::Symbol(sym) = key {
            let mut cur = Some(target);
            while let Some(c) = cur {
                if let Some(p) = self.heap.get(c).get_sym(*sym).cloned() {
                    return match p.slot {
                        Slot::Accessor { set: Some(s), .. } => {
                            self.call_v(&Val::Object(s), receiver.clone(), &[val])?;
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
                                self.define_sym_v(recv, *sym, val);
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
            self.define_sym_v(recv, *sym, val);
            return Ok(true);
        }
        let k = self.to_property_key_v(key)?;
        // Check setter / writable along target prototype chain, then write to receiver.
        let mut cur = Some(target);
        while let Some(c) = cur {
            if let Some(n) = canonical_numeric_index(&k)
                && matches!(self.heap.get(c).kind, ObjectKind::TypedArray { .. })
            {
                // TypedArray [[Set]] (§10.4.5.5).
                if self.ta_is_immutable(c) {
                    return Ok(false);
                }
                if receiver.as_object() == Some(c) {
                    crate::typed_array_proto::ta_set(self, c, n, &val)?;
                    return Ok(true);
                }
                if self.ta_numeric_key(c, &k).flatten().is_none() {
                    return Ok(true);
                }
                break;
            }
            if let Some((_, attrs, slot)) = self.heap.get_prop_slot(c, &k).map(|(i, a, s)| (i, a, s.clone())) {
                match slot {
                    Slot::Accessor { set: Some(s), .. } => {
                        self.call_v(&Val::Object(s), receiver.clone(), &[val])?;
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
        // OrdinarySetWithOwnDescriptor step 2.c-e: a receiver other than the target gets
        // the value through its own [[GetOwnProperty]] and [[DefineOwnProperty]], so an
        // accessor or read-only property there refuses the write and no setter runs.
        if matches!(self.heap.get(recv).kind, ObjectKind::Proxy(_))
            || (recv != target && self.ta_numeric_key(recv, &k).is_none())
        {
            let key_v = Val::String(k);
            let existing = self.get_own_property_descriptor_v(recv, &key_v)?;
            let desc = self.heap.alloc(Object::new(Some(self.realm.object_proto), ObjectKind::Ordinary));
            if matches!(existing, Val::Object(_)) {
                if !self.get_v(&existing, "get")?.is_undefined() || !self.get_v(&existing, "set")?.is_undefined() {
                    return Ok(false);
                }
                if !self.get_v(&existing, "writable")?.truthy() {
                    return Ok(false);
                }
                self.define_v(desc, Rc::from("value"), val);
            } else {
                self.define_v(desc, Rc::from("value"), val);
                self.define_v(desc, Rc::from("writable"), Val::Bool(true));
                self.define_v(desc, Rc::from("enumerable"), Val::Bool(true));
                self.define_v(desc, Rc::from("configurable"), Val::Bool(true));
            }
            return self.define_own_property_v(recv, &key_v, &Val::Object(desc));
        }
        // A typed-array receiver: OrdinarySet ends in its [[DefineOwnProperty]], which
        // refuses a numeric key that names no element or an element of an immutable buffer.
        if let Some(valid) = self.ta_numeric_key(recv, &k) {
            let Some(i) = valid else { return Ok(false) };
            if self.ta_is_immutable(recv) {
                return Ok(false);
            }
            crate::typed_array_proto::ta_set(self, recv, i as f64, &val)?;
            return Ok(true);
        }
        if !self.heap.get(recv).extensible && self.heap.get_prop_slot(recv, &k).is_none() {
            return Ok(false);
        }
        self.set_v(&Val::Object(recv), k, val, true).map(|_| true).or(Ok(false))
    }

    /// The `delete` operator on a property reference (§13.5.1.2): ToObject on the base,
    /// ToPropertyKey on the key, [[Delete]], and a TypeError in strict code when the
    /// property could not be deleted.
    fn delete_op(&mut self, base: Val, key: &Val, strict: bool) -> Result<bool, Val> {
        let o = match base {
            Val::Object(o) => o,
            Val::Undefined | Val::Null => {
                let s = self.display_v(&base);
                return Err(self.type_error_v(&format!("Cannot convert {s} to object")));
            }
            _ => self.to_object_v(&base)?,
        };
        let ok = self.delete_key_v(o, key)?;
        if !ok && strict {
            let k = if let Val::Symbol(_) = key { self.display_v(key) } else { self.to_property_key_v(key)?.to_string() };
            return Err(self.type_error_v(&format!("Cannot delete property '{k}' of object")));
        }
        Ok(ok)
    }

    pub(crate) fn delete_key_v(&mut self, o: ObjRef, key: &Val) -> Result<bool, Val> {
        if self.heap.get(o).deferred_ns && !matches!(key, Val::Symbol(_)) {
            let k = self.to_property_key_v(key)?;
            if &*k != "then" {
                self.ensure_deferred_ns(o)?;
            }
            return self.delete_key_plain_v(o, &Val::String(k));
        }
        if self.heap.get(o).arg_map.is_some() {
            self.args_map_pull(o);
            let r = self.delete_key_plain_v(o, key);
            self.args_map_push(o);
            return r;
        }
        self.delete_key_plain_v(o, key)
    }

    fn delete_key_plain_v(&mut self, o: ObjRef, key: &Val) -> Result<bool, Val> {
        if matches!(self.heap.get(o).kind, ObjectKind::Proxy(_)) {
            let (target, handler, trap) = self.proxy_trap_v(o, "deleteProperty")?;
            if let Some(trap_fn) = trap {
                let key_v = if matches!(key, Val::Symbol(_)) {
                    key.clone()
                } else {
                    Val::String(self.to_property_key_v(key)?)
                };
                let ok = self.call_v(&trap_fn, Val::Object(handler), &[Val::Object(target), key_v.clone()])?.truthy();
                if ok {
                    let td = crate::proxy_invariants::target_own(self, target, &key_v)?;
                    crate::proxy_invariants::check_delete_true(self, target, td)?;
                }
                return Ok(ok);
            }
            return self.delete_key_v(target, key);
        }
        if let Val::Symbol(sym) = key {
            if let Some(p) = self.heap.get(o).get_sym(*sym)
                && !p.configurable
            {
                return Ok(false);
            }
            self.heap.get_mut(o).remove_sym(*sym);
            return Ok(true);
        }
        let k = self.to_property_key_v(key)?;
        Ok(self.delete_property(o, &k))
    }

    pub(crate) fn get_proto_of_v(&mut self, o: ObjRef) -> Result<Option<ObjRef>, Val> {
        if matches!(self.heap.get(o).kind, ObjectKind::Proxy(_)) {
            let (target, handler, trap) = self.proxy_trap_v(o, "getPrototypeOf")?;
            if let Some(trap_fn) = trap {
                let res = self.call_v(&trap_fn, Val::Object(handler), &[Val::Object(target)])?;
                let trap_proto = match res {
                    Val::Object(p) => Some(p),
                    Val::Null => None,
                    _ => return Err(self.type_error_v("'getPrototypeOf' on proxy: trap returned neither object nor null")),
                };
                if !self.is_extensible_obj_v(target)? && trap_proto != self.get_proto_of_v(target)? {
                    return Err(self.type_error_v("'getPrototypeOf' on proxy: trap returned inconsistent prototype for non-extensible target"));
                }
                return Ok(trap_proto);
            }
            return self.get_proto_of_v(target);
        }
        Ok(self.heap.get(o).proto)
    }

    /// Whether `o` is %Object.prototype% of this or another realm.
    fn is_object_prototype(&self, o: ObjRef) -> bool {
        o == self.realm.object_proto || self.realms.iter().flatten().any(|r| r.realm.object_proto == o)
    }

    pub(crate) fn set_proto_of_v(&mut self, o: ObjRef, proto: Option<ObjRef>) -> Result<bool, Val> {
        if matches!(self.heap.get(o).kind, ObjectKind::Proxy(_)) {
            let (target, handler, trap) = self.proxy_trap_v(o, "setPrototypeOf")?;
            if let Some(trap_fn) = trap {
                let pv = proto.map(Val::Object).unwrap_or(Val::Null);
                let ok = self.call_v(&trap_fn, Val::Object(handler), &[Val::Object(target), pv])?.truthy();
                if ok && !self.is_extensible_obj_v(target)? && proto != self.get_proto_of_v(target)? {
                    return Err(self.type_error_v("'setPrototypeOf' on proxy: trap returned truish for non-extensible target with different prototype"));
                }
                return Ok(ok);
            }
            return self.set_proto_of_v(target, proto);
        }
        if self.heap.get(o).proto == proto {
            return Ok(true);
        }
        if !self.heap.get(o).extensible || self.is_object_prototype(o) {
            // %Object.prototype% is an immutable prototype exotic object (§10.4.7).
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

    pub(crate) fn is_extensible_obj_v(&mut self, o: ObjRef) -> Result<bool, Val> {
        if matches!(self.heap.get(o).kind, ObjectKind::Proxy(_)) {
            let (target, handler, trap) = self.proxy_trap_v(o, "isExtensible")?;
            if let Some(trap_fn) = trap {
                let res = self.call_v(&trap_fn, Val::Object(handler), &[Val::Object(target)])?.truthy();
                if res != self.is_extensible_obj_v(target)? {
                    return Err(self.type_error_v("'isExtensible' on proxy: trap result does not reflect extensibility of target"));
                }
                return Ok(res);
            }
            return self.is_extensible_obj_v(target);
        }
        Ok(self.heap.get(o).extensible)
    }

    pub(crate) fn prevent_extensions_obj_v(&mut self, o: ObjRef) -> Result<bool, Val> {
        if matches!(self.heap.get(o).kind, ObjectKind::Proxy(_)) {
            let (target, handler, trap) = self.proxy_trap_v(o, "preventExtensions")?;
            if let Some(trap_fn) = trap {
                let res = self.call_v(&trap_fn, Val::Object(handler), &[Val::Object(target)])?.truthy();
                if res && self.is_extensible_obj_v(target)? {
                    return Err(self.type_error_v("'preventExtensions' on proxy: trap returned truish but target is extensible"));
                }
                return Ok(res);
            }
            return self.prevent_extensions_obj_v(target);
        }
        self.heap.get_mut(o).extensible = false;
        Ok(true)
    }

    pub(crate) fn get_own_property_descriptor_v(&mut self, o: ObjRef, key: &Val) -> Result<Val, Val> {
        if matches!(self.heap.get(o).kind, ObjectKind::Proxy(_)) {
            let (target, handler, trap) = self.proxy_trap_v(o, "getOwnPropertyDescriptor")?;
            if let Some(trap_fn) = trap {
                let key_v = if matches!(key, Val::Symbol(_)) {
                    key.clone()
                } else {
                    Val::String(self.to_property_key_v(key)?)
                };
                let res = self.call_v(&trap_fn, Val::Object(handler), &[Val::Object(target), key_v.clone()])?;
                return crate::proxy_invariants::get_own_property_result(self, target, &key_v, res);
            }
            return self.get_own_property_descriptor_v(target, key);
        }
        let prop = if let Val::Symbol(sym) = key {
            self.heap.get(o).get_sym(*sym).cloned()
        } else {
            let k = self.to_property_key_v(key)?;
            if self.heap.get(o).deferred_ns && &*k != "then" {
                self.ensure_deferred_ns(o)?;
            }
            self.get_own_property(o, &k)
        };
        let Some(mut p) = prop else { return Ok(Val::Undefined) };
        if self.heap.get(o).is_module_ns && !matches!(key, Val::Symbol(_)) {
            p = self.module_ns_own_property(p)?;
        }
        let d = self.heap.alloc(Object::new(Some(self.realm.object_proto), ObjectKind::Ordinary));
        match p.slot {
            Slot::Data(v) => {
                self.define_v(d, Rc::from("value"), v);
                self.define_v(d, Rc::from("writable"), Val::Bool(p.writable));
            }
            Slot::Accessor { get, set } => {
                self.define_v(d, Rc::from("get"), get.map(Val::Object).unwrap_or(Val::Undefined));
                self.define_v(d, Rc::from("set"), set.map(Val::Object).unwrap_or(Val::Undefined));
            }
        }
        self.define_v(d, Rc::from("enumerable"), Val::Bool(p.enumerable));
        self.define_v(d, Rc::from("configurable"), Val::Bool(p.configurable));
        Ok(Val::Object(d))
    }

    /// [[GetOwnProperty]] of a module namespace export: the binding's current value as a
    /// writable, enumerable, non-configurable data property (a ReferenceError before the
    /// binding is initialized).
    fn module_ns_own_property(&mut self, p: Property) -> Result<Property, Val> {
        match p.slot {
            Slot::Accessor { get: Some(g), .. } => {
                let v = self.call_v(&Val::Object(g), Val::Undefined, &[])?;
                Ok(Property { slot: Slot::Data(v), enumerable: true, writable: true, configurable: false })
            }
            _ => Ok(p),
        }
    }

    /// [[DefineOwnProperty]] of a module namespace object (§10.4.6.6) for a string key:
    /// succeeds only when the descriptor already describes the export as it is.
    fn module_ns_define_own_property(&mut self, o: ObjRef, key: &str, desc: &Val) -> Result<bool, Val> {
        let Val::Object(d) = desc else {
            return Err(self.type_error_v("Property description must be an object"));
        };
        let d = *d;
        let mut fields: [Option<Val>; 6] = Default::default();
        for (i, name) in ["enumerable", "configurable", "value", "writable", "get", "set"].iter().enumerate() {
            if self.has_property_v(d, name)? {
                fields[i] = Some(self.get_v(desc, name)?);
            }
        }
        let [enumerable, configurable, value, writable, get, set] = fields;
        if (value.is_some() || writable.is_some()) && (get.is_some() || set.is_some()) {
            return Err(self.type_error_v("Invalid property descriptor. Cannot both specify accessors and a value or writable attribute"));
        }
        let Some(current) = self.get_own_property(o, key) else { return Ok(false) };
        let current = self.module_ns_own_property(current)?;
        if configurable.is_some_and(|c| c.truthy()) || enumerable.is_some_and(|e| !e.truthy()) || get.is_some() || set.is_some() || writable.is_some_and(|w| !w.truthy()) {
            return Ok(false);
        }
        if let (Some(v), Slot::Data(cur)) = (value, &current.slot) {
            return Ok(crate::value::val_same_value(&v, cur));
        }
        Ok(true)
    }

    pub(crate) fn define_own_property_v(&mut self, o: ObjRef, key: &Val, desc: &Val) -> Result<bool, Val> {
        if self.heap.get(o).is_module_ns && !matches!(key, Val::Symbol(_)) {
            let k = self.to_property_key_v(key)?;
            if self.heap.get(o).deferred_ns && &*k != "then" {
                self.ensure_deferred_ns(o)?;
            }
            return self.module_ns_define_own_property(o, &k, desc);
        }
        if self.heap.get(o).arg_map.is_some() {
            self.args_map_pull(o);
            let r = self.define_own_property_plain_v(o, key, desc);
            self.args_map_push(o);
            return r;
        }
        self.define_own_property_plain_v(o, key, desc)
    }

    fn define_own_property_plain_v(&mut self, o: ObjRef, key: &Val, desc: &Val) -> Result<bool, Val> {
        if matches!(self.heap.get(o).kind, ObjectKind::Proxy(_)) {
            let pd = crate::proxy_invariants::to_prop_desc(self, desc)?;
            let (target, handler, trap) = self.proxy_trap_v(o, "defineProperty")?;
            if let Some(trap_fn) = trap {
                let key_v = if matches!(key, Val::Symbol(_)) {
                    key.clone()
                } else {
                    Val::String(self.to_property_key_v(key)?)
                };
                let desc_obj = crate::proxy_invariants::from_prop_desc(self, &pd);
                let ok = self
                    .call_v(&trap_fn, Val::Object(handler), &[Val::Object(target), key_v.clone(), desc_obj])?
                    .truthy();
                if ok {
                    crate::proxy_invariants::check_define_true(self, target, &key_v, &pd)?;
                }
                return Ok(ok);
            }
            return self.define_own_property_v(target, key, desc);
        }
        if !matches!(desc, Val::Object(_)) {
            return Err(self.type_error_v("Property description must be an object"));
        }
        let d_obj = desc.as_object().expect("object");
        let get_val = if self.has_property_v(d_obj, "get")? { Some(self.get_v(desc, "get")?) } else { None };
        let set_val = if self.has_property_v(d_obj, "set")? { Some(self.get_v(desc, "set")?) } else { None };
        let value = if self.has_property_v(d_obj, "value")? { Some(self.get_v(desc, "value")?) } else { None };
        let has_value = value.is_some();
        let writable = if self.has_property_v(d_obj, "writable")? { Some(self.get_v(desc, "writable")?.truthy()) } else { None };
        let enumerable = if self.has_property_v(d_obj, "enumerable")? { Some(self.get_v(desc, "enumerable")?.truthy()) } else { None };
        let configurable = if self.has_property_v(d_obj, "configurable")? { Some(self.get_v(desc, "configurable")?.truthy()) } else { None };

        let is_acc_desc = get_val.is_some() || set_val.is_some();
        let is_data_desc = value.is_some() || writable.is_some();
        if is_acc_desc && is_data_desc {
            return Err(self.type_error_v("Invalid property descriptor. Cannot both specify accessors and a value or writable attribute"));
        }
        let parsed_get = match get_val {
            None => None,
            Some(Val::Undefined) => Some(None),
            Some(f) if self.is_callable_v(&f) => Some(f.as_object()),
            Some(_) => return Err(self.type_error_v("Getter must be a function")),
        };
        let parsed_set = match set_val {
            None => None,
            Some(Val::Undefined) => Some(None),
            Some(f) if self.is_callable_v(&f) => Some(f.as_object()),
            Some(_) => return Err(self.type_error_v("Setter must be a function")),
        };

        let sym_key = match key {
            Val::Symbol(sym) => Some(*sym),
            _ => None,
        };
        let str_key = if sym_key.is_none() { Some(self.to_property_key_v(key)?) } else { None };
        // ArraySetLength (§10.4.2.4) steps 3-5: the new length is coerced (ToUint32, then
        // ToNumber) and range-checked before the current `length` descriptor is read, so
        // user code in valueOf may still change it, and a bad value is a RangeError even
        // when the descriptor would be rejected anyway.
        let mut value = value;
        if let (Some(v), Some(k)) = (&value, &str_key)
            && &**k == "length"
            && self.is_array_obj(o)
            && !matches!(v, Val::Number(_))
        {
            let v = v.clone();
            let n1 = self.to_number_v(&v)?;
            let new_len = crate::numconv::to_uint32(n1);
            let n2 = self.to_number_v(&v)?;
            if new_len as f64 != n2 {
                return Err(self.range_error_v("Invalid array length"));
            }
            value = Some(Val::Number(new_len as f64));
        }
        if let (Some(Val::Number(n)), Some(k)) = (&value, &str_key)
            && &**k == "length"
            && self.is_array_obj(o)
            && crate::numconv::to_uint32(*n) as f64 != *n
        {
            return Err(self.range_error_v("Invalid array length"));
        }
        let existing = match (sym_key, &str_key) {
            (Some(sym), _) => self.heap.get(o).get_sym(sym).cloned(),
            (None, Some(k)) => self.get_own_property(o, k),
            _ => None,
        };

        let prop = match existing {
            None => {
                if !self.heap.get(o).extensible {
                    return Ok(false);
                }
                let slot = if is_acc_desc {
                    Slot::Accessor { get: parsed_get.unwrap_or(None), set: parsed_set.unwrap_or(None) }
                } else {
                    Slot::Data(value.unwrap_or(Val::Undefined))
                };
                Property {
                    slot,
                    enumerable: enumerable.unwrap_or(false),
                    writable: if is_acc_desc { false } else { writable.unwrap_or(false) },
                    configurable: configurable.unwrap_or(false),
                }
            }
            Some(cur) => {
                if !is_acc_desc
                    && !is_data_desc
                    && enumerable.is_none()
                    && writable.is_none()
                    && configurable.is_none()
                {
                    return Ok(true);
                }
                if !cur.configurable {
                    if configurable == Some(true) {
                        return Ok(false);
                    }
                    if let Some(en) = enumerable
                        && en != cur.enumerable
                    {
                        return Ok(false);
                    }
                    match &cur.slot {
                        Slot::Data(cur_val) => {
                            if is_acc_desc {
                                return Ok(false);
                            }
                            if !cur.writable {
                                if writable == Some(true) {
                                    return Ok(false);
                                }
                                if let Some(new_val) = &value
                                    && !val_same_value(new_val, cur_val)
                                {
                                    return Ok(false);
                                }
                            }
                        }
                        Slot::Accessor { get: old_g, set: old_s } => {
                            if is_data_desc {
                                return Ok(false);
                            }
                            if let Some(new_g) = parsed_get
                                && new_g != *old_g
                            {
                                return Ok(false);
                            }
                            if let Some(new_s) = parsed_set
                                && new_s != *old_s
                            {
                                return Ok(false);
                            }
                        }
                    }
                }
                let (slot, next_writable) = match (&cur.slot, is_acc_desc, is_data_desc) {
                    (Slot::Accessor { get: old_g, set: old_s }, true, _) => (
                        Slot::Accessor { get: parsed_get.unwrap_or(*old_g), set: parsed_set.unwrap_or(*old_s) },
                        false,
                    ),
                    (_, true, _) => (
                        Slot::Accessor { get: parsed_get.unwrap_or(None), set: parsed_set.unwrap_or(None) },
                        false,
                    ),
                    (Slot::Data(cur_val), false, _) => (
                        Slot::Data(value.unwrap_or_else(|| cur_val.clone())),
                        writable.unwrap_or(cur.writable),
                    ),
                    (Slot::Accessor { .. }, false, true) => {
                        (Slot::Data(value.unwrap_or(Val::Undefined)), writable.unwrap_or(false))
                    }
                    (Slot::Accessor { get, set }, false, false) => {
                        (Slot::Accessor { get: *get, set: *set }, false)
                    }
                };
                Property {
                    slot,
                    enumerable: enumerable.unwrap_or(cur.enumerable),
                    writable: next_writable,
                    configurable: configurable.unwrap_or(cur.configurable),
                }
            }
        };

        if let Some(sym) = sym_key {
            self.heap.get_mut(o).insert_sym(sym, prop);
            return Ok(true);
        }
        let k = str_key.expect("string key");
        if matches!(self.heap.get(o).kind, ObjectKind::TypedArray { .. })
            && let Some(valid) = self.ta_numeric_key(o, &k)
        {
            let (kind, buffer, byte_offset) = match self.heap.get(o).kind {
                ObjectKind::TypedArray { kind, buffer, byte_offset, .. } => (kind, buffer, byte_offset),
                _ => unreachable!(),
            };
            let Some(i) = valid else { return Ok(false) };
            if self.buffer_is_immutable(buffer) {
                // Elements of an immutable buffer are frozen data properties: a define
                // succeeds only when it changes nothing.
                if is_acc_desc || configurable == Some(true) || enumerable == Some(false) || writable == Some(true) {
                    return Ok(false);
                }
                if let Slot::Data(v) = &prop.slot
                    && has_value
                {
                    let cur = crate::typed_array::read_typed_element(self, kind, buffer, byte_offset, i);
                    return Ok(crate::value::val_same_value(&cur, v));
                }
                return Ok(true);
            }
            if is_acc_desc || configurable == Some(false) || enumerable == Some(false) || writable == Some(false) {
                return Ok(false);
            }
            if let Slot::Data(v) = &prop.slot
                && has_value
            {
                crate::typed_array::write_typed_element(self, kind, buffer, byte_offset, i, v)?;
            }
            return Ok(true);
        }
        if self.is_array_obj(o) {
            if &*k == "length" {
                let cur_len = self.array_length(o).unwrap_or(0);
                let cur_writable = self.heap.get_prop(o, "length").is_none_or(|p| p.writable);
                let new_writable = writable.unwrap_or(cur_writable);
                let new_len = if has_value && let Slot::Data(v) = &prop.slot {
                    let n = match v {
                        Val::Number(n) => *n,
                        _ => self.to_number_v(v)?,
                    };
                    let u = self.to_number_v(v)?;
                    let _ = u;
                    if n.is_nan() || n.is_infinite() || n < 0.0 || n.fract() != 0.0 || n > 4_294_967_295.0 {
                        return Err(self.range_error_v("Invalid array length"));
                    }
                    let target = n as usize;
                    if !cur_writable && target != cur_len {
                        return Ok(false);
                    }
                    if target > MAX_DENSE_ELEMENTS {
                        self.make_sparse(o);
                    }
                    target
                } else {
                    cur_len
                };
                if matches!(self.heap.get(o).kind, ObjectKind::SparseArray(_)) {
                    let actual_len = if new_len < cur_len { self.sparse_truncate(o, new_len) } else { new_len };
                    self.set_sparse_len(o, actual_len);
                    if !new_writable {
                        self.heap.insert_prop(
                            o,
                            Rc::from("length"),
                            Property { slot: Slot::Data(Val::Number(actual_len as f64)), enumerable: false, writable: false, configurable: false },
                        );
                    }
                    return Ok(actual_len == new_len);
                }
                if new_len < cur_len {
                    // Do not delete non-configurable indexed overrides in `heap`.
                    let mut actual_len = new_len;
                    let mut remove_keys = Vec::new();
                    for idx in new_len..cur_len {
                        let key_s = idx.to_string();
                        if let Some(hp) = self.heap.get_prop(o, &key_s) {
                            if !hp.configurable {
                                actual_len = idx + 1;
                                break;
                            }
                            remove_keys.push(key_s);
                        }
                    }
                    for rk in remove_keys {
                        if rk.parse::<usize>().is_ok_and(|x| x >= actual_len) {
                            self.heap.remove_prop(o, &rk);
                        }
                    }
                    if let ObjectKind::Array(el) = &mut self.heap.get_mut(o).kind {
                        el.resize(actual_len, Val::Empty);
                    }
                    if actual_len > new_len {
                        if !new_writable {
                            self.heap.insert_prop(
                                o,
                                Rc::from("length"),
                                Property { slot: Slot::Data(Val::Number(actual_len as f64)), enumerable: false, writable: false, configurable: false },
                            );
                        }
                        return Ok(false);
                    }
                } else if new_len > cur_len
                    && let ObjectKind::Array(el) = &mut self.heap.get_mut(o).kind
                {
                    el.resize(new_len, Val::Empty);
                }
                if !new_writable {
                    self.heap.insert_prop(
                        o,
                        Rc::from("length"),
                        Property { slot: Slot::Data(Val::Number(new_len as f64)), enumerable: false, writable: false, configurable: false },
                    );
                } else {
                    self.heap.remove_prop(o, "length");
                }
                return Ok(true);
            }
            if let Some(i) = array_index(&k) {
                let cur_len = self.array_length(o).unwrap_or(0);
                let len_writable = self.heap.get_prop(o, "length").is_none_or(|p| p.writable);
                if i >= cur_len && !len_writable {
                    return Ok(false);
                }
                if matches!(self.heap.get(o).kind, ObjectKind::Array(_)) && i >= cur_len && Self::should_go_sparse(cur_len, i) {
                    self.make_sparse(o);
                }
                if matches!(self.heap.get(o).kind, ObjectKind::SparseArray(_)) {
                    self.heap.insert_prop(o, k, prop);
                    if i >= cur_len {
                        self.set_sparse_len(o, i + 1);
                    }
                    return Ok(true);
                }
                if i >= cur_len
                    && let ObjectKind::Array(el) = &mut self.heap.get_mut(o).kind
                {
                    el.resize(i + 1, Val::Empty);
                }
                if let Slot::Data(v) = &prop.slot
                    && prop.enumerable
                    && prop.writable
                    && prop.configurable
                {
                    let val = v.clone();
                    self.heap.remove_prop(o, &k);
                    if let ObjectKind::Array(el) = &mut self.heap.get_mut(o).kind {
                        el[i] = val;
                    }
                } else {
                    if let ObjectKind::Array(el) = &mut self.heap.get_mut(o).kind {
                        el[i] = Val::Empty;
                    }
                    self.heap.insert_prop(o, k, prop);
                }
                return Ok(true);
            }
        }
        self.heap.insert_prop(o, k, prop);
        Ok(true)
    }

    pub(crate) fn own_all_keys_v(&mut self, o: ObjRef) -> Result<Vec<Val>, Val> {
        if self.heap.get(o).deferred_ns {
            self.ensure_deferred_ns(o)?;
        }
        if matches!(self.heap.get(o).kind, ObjectKind::Proxy(_)) {
            let (target, handler, trap) = self.proxy_trap_v(o, "ownKeys")?;
            if let Some(trap_fn) = trap {
                let list = self.call_v(&trap_fn, Val::Object(handler), &[Val::Object(target)])?;
                let Val::Object(lo) = list else {
                    return Err(self.type_error_v("'ownKeys' on proxy: trap returned non-object"));
                };
                let len_v = self.get_v(&Val::Object(lo), "length")?;
                let n = self.to_number_v(&len_v)?.max(0.0).trunc() as usize;
                let mut out = Vec::with_capacity(n.min(CAPACITY_HINT_MAX));
                for i in 0..n {
                    self.native_tick()?;
                    let elem = match self.get_v(&Val::Object(lo), &i.to_string())? {
                        e @ (Val::String(_) | Val::Symbol(_)) => e,
                        e @ Val::Rope(_) => Val::String(self.to_property_key_v(&e)?),
                        _ => return Err(self.type_error_v("'ownKeys' on proxy: trap result element is neither string nor symbol")),
                    };
                    out.push(elem);
                }
                crate::proxy_invariants::check_own_keys(self, target, &out)?;
                return Ok(out);
            }
            return self.own_all_keys_v(target);
        }
        let mut out: Vec<Val> = self.own_keys(o, false).into_iter().map(Val::String).collect();
        for sym in self.heap.get(o).sym_keys() {
            out.push(Val::Symbol(sym));
        }
        Ok(out)
    }

    pub(crate) fn own_string_keys_trapped_v(
        &mut self,
        o: ObjRef,
        only_enumerable: bool,
    ) -> Result<Vec<Rc<str>>, Val> {
        if self.heap.get(o).deferred_ns {
            self.ensure_deferred_ns(o)?;
        }
        if self.heap.get(o).is_module_ns && only_enumerable {
            // [[GetOwnProperty]] of each export reads its binding (§10.4.6.5), so an
            // uninitialized one throws a ReferenceError.
            let keys = self.own_keys(o, true);
            for k in &keys {
                if let Some(p) = self.get_own_property(o, k) {
                    self.module_ns_own_property(p)?;
                }
            }
            return Ok(keys);
        }
        if !matches!(self.heap.get(o).kind, ObjectKind::Proxy(_)) {
            return Ok(self.own_keys(o, only_enumerable));
        }
        let all = self.own_all_keys_v(o)?;
        let mut out = Vec::new();
        for k in all {
            let Val::String(s) = k else { continue };
            if only_enumerable {
                let d = self.get_own_property_descriptor_v(o, &Val::String(s.clone()))?;
                if d.is_undefined() || !self.get_v(&d, "enumerable")?.truthy() {
                    continue;
                }
            }
            out.push(s);
        }
        Ok(out)
    }

    /// Own string keys in spec order: integer indices ascending, then insertion order.
    pub fn own_keys(&mut self, o: ObjRef, only_enumerable: bool) -> Vec<Rc<str>> {
        if self.heap.get(o).is_module_ns {
            // A namespace lists its exports in code unit order (§10.4.6.11).
            let mut keys = self.own_keys_in_order(o, only_enumerable);
            keys.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
            return keys;
        }
        self.own_keys_in_order(o, only_enumerable)
    }

    fn own_keys_in_order(&mut self, o: ObjRef, only_enumerable: bool) -> Vec<Rc<str>> {
        let obj = self.heap.get(o);
        if matches!(obj.kind, ObjectKind::Ordinary) && obj.shape != DICT_SHAPE {
            let sh = self.heap.shape(obj.shape);
            if !sh.entries.iter().any(|(k, _)| k.bytes().next().is_some_and(|b| b.is_ascii_digit())) {
                return sh
                    .entries
                    .iter()
                    .filter(|(_, a)| !only_enumerable || a.enumerable)
                    .map(|(k, _)| Rc::clone(k))
                    .collect();
            }
        }
        let mut out: Vec<Rc<str>> = Vec::new();
        match &obj.kind {
            ObjectKind::Array(el) => {
                // Dense elements and index properties (frozen or accessor elements) in one
                // ascending run, then `length`, then the other string keys.
                let mut indexed: Vec<(usize, Rc<str>)> = Vec::new();
                let mut named = Vec::new();
                for k in self.heap.own_prop_keys(o, only_enumerable) {
                    match array_index(&k) {
                        Some(i) => indexed.push((i, k)),
                        None if &*k == "length" => {}
                        None => named.push(k),
                    }
                }
                if indexed.is_empty() {
                    out.extend(el.iter().enumerate().filter(|(_, v)| !matches!(v, Val::Empty)).map(|(i, _)| index_key(i as u64)));
                } else {
                    indexed.extend(el.iter().enumerate().filter(|(_, v)| !matches!(v, Val::Empty)).map(|(i, _)| (i, index_key(i as u64))));
                    indexed.sort_by_key(|(i, _)| *i);
                    out.extend(indexed.into_iter().map(|(_, k)| k));
                }
                if !only_enumerable {
                    out.push(Rc::from("length"));
                }
                out.extend(named);
                return out;
            }
            ObjectKind::StringBox(s) => {
                // The string's indices, then index properties above them, ascending, then
                // `length` and the other string keys (§10.4.3.3).
                let n = utf16_len(s);
                out.extend((0..n).map(|i| index_key(i as u64)));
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
                if !only_enumerable {
                    out.push(Rc::from("length"));
                }
                out.extend(named);
                return out;
            }
            ObjectKind::SparseArray(_) => {
                // Index properties ascending, then `length`, then the other string keys.
                let mut indexed: Vec<(usize, Rc<str>)> = Vec::new();
                let mut named = Vec::new();
                for k in self.heap.own_prop_keys(o, only_enumerable) {
                    match array_index(&k) {
                        Some(i) => indexed.push((i, k)),
                        None if &*k == "length" => {}
                        None => named.push(k),
                    }
                }
                indexed.sort_by_key(|(i, _)| *i);
                out.extend(indexed.into_iter().map(|(_, k)| k));
                if !only_enumerable {
                    out.push(Rc::from("length"));
                }
                out.extend(named);
                return out;
            }
            ObjectKind::TypedArray { kind, buffer, byte_offset, length } => {
                if let Some(len) = self.typed_array_len(*kind, *buffer, *byte_offset, *length) {
                    for i in 0..len {
                        out.push(Rc::from(i.to_string()));
                    }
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
    fn global_ic_load(&self, code: &FunctionCode, n: u32) -> Option<Val> {
        let c = code.global_ic[n as usize].get();
        match c & IC_TAG {
            IC_LEX => {
                let v = &self.global_lex[(c & 0xFFFF_FFFF) as usize].value;
                (!matches!(v, Val::Empty)).then(|| v.clone())
            }
            IC_PROP if (c >> 32) & 0x3FFF_FFFF == self.lex_epoch & 0x3FFF_FFFF => {
                let Val::String(key) = &code.consts[n as usize] else { return None };
                self.heap.get_data_at_checked(self.global, (c & 0xFFFF_FFFF) as usize, key)
            }
            _ => None,
        }
    }

    /// Fast path for `StoreGlobal`; false means take the slow path.
    #[inline]
    fn global_ic_store(&mut self, code: &FunctionCode, n: u32, v: &Val) -> bool {
        let c = code.global_ic[n as usize].get();
        match c & IC_TAG {
            IC_LEX => {
                let slot = &mut self.global_lex[(c & 0xFFFF_FFFF) as usize];
                if slot.is_const || matches!(slot.value, Val::Empty) {
                    return false;
                }
                slot.value = v.clone();
                true
            }
            IC_PROP if (c >> 32) & 0x3FFF_FFFF == self.lex_epoch & 0x3FFF_FFFF => {
                let Val::String(key) = &code.consts[n as usize] else { return false };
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

    fn load_global(&mut self, key: &Rc<str>) -> Result<Val, Val> {
        if let Some(&i) = self.global_lex_index.get(key) {
            let v = &self.global_lex[i as usize].value;
            if matches!(v, Val::Empty) {
                return Err(self.reference_error_v(&format!("Cannot access '{key}' before initialization")));
            }
            return Ok(v.clone());
        }
        let g = self.global;
        if let Some((_, _, Slot::Data(v))) = self.heap.get_prop_slot(g, key) {
            return Ok(v.clone());
        }
        if self.has_property_v(g, key)? {
            return self.get_v(&Val::Object(g), key);
        }
        Err(self.reference_error_v(&format!("{key} is not defined")))
    }

    fn store_global(&mut self, key: Rc<str>, v: Val, strict: bool) -> Result<(), Val> {
        if let Some(&i) = self.global_lex_index.get(&key) {
            let slot = &self.global_lex[i as usize];
            if matches!(slot.value, Val::Empty) {
                return Err(self.reference_error_v(&format!("Cannot access '{key}' before initialization")));
            }
            if slot.is_const {
                return Err(self.type_error_v(&format!("Assignment to constant variable '{key}'.")));
            }
            self.global_lex[i as usize].value = v;
            return Ok(());
        }
        let g = self.global;
        if strict && !self.has_property_v(g, &key)? {
            return Err(self.reference_error_v(&format!("{key} is not defined")));
        }
        self.set_v(&Val::Object(g), key, v, strict)
    }

    // -----------------------------------------------------------------------
    // Conversions

    pub(crate) fn type_of_v(&self, v: &Val) -> &'static str {
        match v {
            Val::Undefined | Val::Empty => "undefined",
            Val::Null => "object",
            Val::Bool(_) => "boolean",
            Val::Number(_) => "number",
            Val::SmallBigInt(_) | Val::BigInt(_) => "bigint",
            Val::String(_) | Val::Rope(_) => "string",
            Val::Symbol(_) => "symbol",
            Val::Object(o) if self.heap.get(*o).is_callable() => "function",
            Val::Object(_) => "object",
        }
    }

    pub(crate) fn is_callable_v(&self, v: &Val) -> bool {
        matches!(v, Val::Object(o) if self.heap.get(*o).is_callable())
    }

    #[allow(clippy::wrong_self_convention)]
    pub(crate) fn to_primitive_v(&mut self, v: &Val, hint: Hint) -> Result<Val, Val> {
        let Val::Object(o) = v else { return Ok(v.clone()) };
        let sym = self.realm.sym_to_primitive;
        let exotic = self.get_sym_v(v, sym)?;
        if !exotic.is_nullish() {
            if !self.is_callable_v(&exotic) {
                return Err(self.type_error_v("@@toPrimitive is not a function"));
            }
            let h = match hint {
                Hint::Default => "default",
                Hint::Number => "number",
                Hint::String => "string",
            };
            let res = self.call_v(&exotic, v.clone(), &[Val::str(h)])?;
            if matches!(res, Val::Object(_)) {
                return Err(self.type_error_v("Cannot convert object to primitive value"));
            }
            return Ok(res);
        }
        let _ = o;
        let order = if hint == Hint::String { ["toString", "valueOf"] } else { ["valueOf", "toString"] };
        for m in order {
            let f = self.get_v(v, m)?;
            if self.is_callable_v(&f) {
                let r = self.call_v(&f, v.clone(), &[])?;
                if !matches!(r, Val::Object(_)) {
                    return Ok(r);
                }
            }
        }
        Err(self.type_error_v("Cannot convert object to primitive value"))
    }

    #[allow(clippy::wrong_self_convention)]
    pub(crate) fn to_number_v(&mut self, v: &Val) -> Result<f64, Val> {
        Ok(match v {
            Val::Undefined | Val::Empty => f64::NAN,
            Val::Null => 0.0,
            Val::Bool(b) => *b as u8 as f64,
            Val::Number(n) => *n,
            Val::String(s) => string_to_number(s),
            Val::Rope(r) => string_to_number(&r.flatten()),
            Val::SmallBigInt(_) | Val::BigInt(_) => {
                return Err(self.type_error_v("Cannot convert a BigInt value to a number"));
            }
            Val::Symbol(_) => return Err(self.type_error_v("Cannot convert a Symbol value to a number")),
            Val::Object(_) => {
                let p = self.to_primitive_v(v, Hint::Number)?;
                self.to_number_v(&p)?
            }
        })
    }

    #[allow(clippy::wrong_self_convention)]
    pub(crate) fn to_numeric_v(&mut self, v: &Val) -> Result<Val, Val> {
        let prim = self.to_primitive_v(v, Hint::Number)?;
        if matches!(prim, Val::SmallBigInt(_) | Val::BigInt(_)) {
            return Ok(prim);
        }
        Ok(Val::Number(self.to_number_v(&prim)?))
    }

    #[allow(clippy::wrong_self_convention)]
    pub(crate) fn to_bigint_v(&mut self, v: &Val) -> Result<Rc<crate::bigint::BigInt>, Val> {
        let prim = self.to_primitive_v(v, Hint::Number)?;
        match prim {
            Val::SmallBigInt(n) => Ok(Rc::new(BigInt::from_i64(n))),
            Val::BigInt(b) => Ok(b),
            Val::Bool(true) => Ok(Rc::new(BigInt::one())),
            Val::Bool(false) => Ok(Rc::new(BigInt::zero())),
            Val::String(s) => BigInt::parse_js_string(&s)
                .map(Rc::new)
                .map_err(|m| self.syntax_error_v(m)),
            Val::Rope(r) => BigInt::parse_js_string(&r.flatten())
                .map(Rc::new)
                .map_err(|m| self.syntax_error_v(m)),
            Val::Number(_) => Err(self.type_error_v("Cannot convert a Number to a BigInt")),
            Val::Undefined | Val::Null | Val::Empty => {
                Err(self.type_error_v("Cannot convert undefined or null to a BigInt"))
            }
            Val::Symbol(_) => Err(self.type_error_v("Cannot convert a Symbol value to a BigInt")),
            Val::Object(_) => unreachable!(),
        }
    }

    /// Converts `v` to a string value, preserving lazy [`Val::Rope`] without flattening.
    #[allow(clippy::wrong_self_convention)]
    pub(crate) fn to_str_val(&mut self, v: &Val) -> Result<Val, Val> {
        match v {
            Val::String(_) | Val::Rope(_) => Ok(v.clone()),
            Val::Symbol(_) => Err(self.type_error_v("Cannot convert a Symbol value to a string")),
            Val::Object(_) => {
                let p = self.to_primitive_v(v, Hint::String)?;
                self.to_str_val(&p)
            }
            other => Ok(Val::String(Rc::from(primitive_to_string_v(other)))),
        }
    }

    #[allow(clippy::wrong_self_convention)]
    pub(crate) fn to_string_v(&mut self, v: &Val) -> Result<Rc<str>, Val> {
        Ok(match v {
            Val::String(s) => s.clone(),
            Val::Rope(r) => r.flatten(),
            Val::Symbol(_) => return Err(self.type_error_v("Cannot convert a Symbol value to a string")),
            Val::Object(_) => {
                let p = self.to_primitive_v(v, Hint::String)?;
                self.to_string_v(&p)?
            }
            other => Rc::from(primitive_to_string_v(other)),
        })
    }

    #[allow(clippy::wrong_self_convention)]
    pub(crate) fn to_property_key_v(&mut self, v: &Val) -> Result<Rc<str>, Val> {
        match v {
            Val::String(s) => Ok(s.clone()),
            Val::Rope(r) => Ok(r.flatten()),
            Val::Number(n) if *n >= 0.0 && n.fract() == 0.0 && *n < 1e15 => Ok(index_key(*n as u64)),
            _ => self.to_string_v(v),
        }
    }

    #[allow(clippy::wrong_self_convention)]
    pub(crate) fn to_object_v(&mut self, v: &Val) -> Result<ObjRef, Val> {
        let (proto, kind) = match v {
            Val::Object(o) => return Ok(*o),
            Val::String(s) => (self.realm.string_proto, ObjectKind::StringBox(s.clone())),
            Val::Rope(r) => (self.realm.string_proto, ObjectKind::StringBox(r.flatten())),
            Val::Number(n) => (self.realm.number_proto, ObjectKind::NumberBox(*n)),
            Val::SmallBigInt(n) => (self.realm.bigint_proto, ObjectKind::BigIntBox(Rc::new(BigInt::from_i64(*n)))),
            Val::BigInt(b) => (self.realm.bigint_proto, ObjectKind::BigIntBox(Rc::clone(b))),
            Val::Bool(b) => (self.realm.boolean_proto, ObjectKind::BooleanBox(*b)),
            Val::Symbol(s) => (self.realm.symbol_proto, ObjectKind::SymbolBox(*s)),
            _ => return Err(self.type_error_v("Cannot convert undefined or null to object")),
        };
        Ok(self.heap.alloc(Object::new(Some(proto), kind)))
    }

    /// A short human-readable rendering (error messages, console).
    #[inline(never)]
    pub(crate) fn display_v(&mut self, v: &Val) -> String {
        match v {
            Val::String(s) => s.to_string(),
            Val::Rope(r) => r.flatten().to_string(),
            Val::SmallBigInt(n) => format!("{n}n"),
            Val::BigInt(b) => format!("{b}n"),
            Val::Symbol(id) => self.symbol_to_string(*id),
            Val::Object(o) => {
                let o = *o;
                match &self.heap.get(o).kind {
                    ObjectKind::Closure { code, .. } => format!("function {}", code.name),
                    ObjectKind::Native { .. } | ObjectKind::HostFn { .. } | ObjectKind::Bound { .. } => "function".into(),
                    ObjectKind::Array(_) => {
                        let items = self.array_values_v(v);
                        let parts: Vec<String> = items.iter().map(|x| match x {
                            Val::String(s) => format!("'{s}'"),
                            Val::Rope(r) => format!("'{}'", r.flatten()),
                            Val::Object(_) => "…".into(),
                            other => primitive_to_string_v(other),
                        }).collect();
                        format!("[{}]", parts.join(", "))
                    }
                    ObjectKind::Error => {
                        let e = v.clone();
                        self.describe_error_v(&e)
                    }
                    _ => {
                        // Like Node: `Foo { ... }` for instances of a named class (data
                        // properties only, so no user code runs).
                        let class_prefix = self.heap.get(o).proto.and_then(|p| match self.heap.get_prop_slot(p, "constructor") {
                            Some((_, _, Slot::Data(Val::Object(c)))) => match &self.heap.get(*c).kind {
                                ObjectKind::Closure { code, .. } if !code.name.is_empty() && &*code.name != "Object" => Some(format!("{} ", code.name)),
                                _ => None,
                            },
                            _ => None,
                        }).unwrap_or_default();
                        let keys = self.own_keys(o, true);
                        if keys.is_empty() {
                            return format!("{class_prefix}{{}}");
                        }
                        let mut parts = Vec::new();
                        for k in keys.iter().take(8) {
                            let val = match self.heap.get_prop_slot(o, k) {
                                Some((_, _, Slot::Data(x))) => x.clone(),
                                _ => Val::Undefined,
                            };
                            let s = match &val {
                                Val::String(s) => format!("'{s}'"),
                                Val::Rope(r) => format!("'{}'", r.flatten()),
                                Val::Object(_) => "…".into(),
                                other => primitive_to_string_v(other),
                            };
                            parts.push(format!("{k}: {s}"));
                        }
                        format!("{class_prefix}{{ {} }}", parts.join(", "))
                    }
                }
            }
            other => primitive_to_string_v(other),
        }
    }

    /// The elements of an array object (holes as undefined).
    pub(crate) fn array_values_v(&self, v: &Val) -> Vec<Val> {
        match v {
            Val::Object(o) => match &self.heap.get(*o).kind {
                ObjectKind::Array(el) => el.iter().map(|x| if matches!(x, Val::Empty) { Val::Undefined } else { x.clone() }).collect(),
                _ => Vec::new(),
            },
            _ => Vec::new(),
        }
    }

    // -----------------------------------------------------------------------
    // Operators

    fn add(&mut self, a: &Val, b: &Val) -> Result<Val, Val> {
        let pa = self.to_primitive_v(a, Hint::Default)?;
        let pb = self.to_primitive_v(b, Hint::Default)?;
        if pa.is_str() || pb.is_str() {
            let x = self.to_str_val(&pa)?;
            let y = self.to_str_val(&pb)?;
            return concat_str_vals(x, y).ok_or_else(|| self.range_error_v("Invalid string length"));
        }
        let na = self.to_numeric_v(&pa)?;
        let nb = self.to_numeric_v(&pb)?;
        match (&na, &nb) {
            (Val::Number(x), Val::Number(y)) => Ok(Val::Number(x + y)),
            (Val::SmallBigInt(x), Val::SmallBigInt(y)) => Ok(x
                .checked_add(*y)
                .map(Val::SmallBigInt)
                .unwrap_or_else(|| Val::from_bigint(BigInt::from_i64(*x).add(&BigInt::from_i64(*y))))),
            (Val::SmallBigInt(_) | Val::BigInt(_), Val::SmallBigInt(_) | Val::BigInt(_)) => {
                let x = Self::val_as_bigint(&na);
                let y = Self::val_as_bigint(&nb);
                Ok(Val::from_bigint(x.add(&y)))
            }
            _ => Err(self.type_error_v("Cannot mix BigInt and other types, use explicit conversions")),
        }
    }

    pub(crate) fn loose_equals_v(&mut self, a: &Val, b: &Val) -> Result<bool, Val> {
        Ok(match (a, b) {
            (Val::Undefined | Val::Null, Val::Undefined | Val::Null) => true,
            (Val::Undefined | Val::Null, _) | (_, Val::Undefined | Val::Null) => false,
            (Val::Number(_), Val::String(_) | Val::Rope(_)) => {
                let s = b.flatten_str().expect("str");
                val_strict_equals(a, &Val::Number(string_to_number(&s)))
            }
            (Val::String(_) | Val::Rope(_), Val::Number(_)) => {
                let s = a.flatten_str().expect("str");
                val_strict_equals(&Val::Number(string_to_number(&s)), b)
            }
            (Val::SmallBigInt(_) | Val::BigInt(_), Val::String(_) | Val::Rope(_)) => {
                let s = b.flatten_str().expect("str");
                let x = Self::val_as_bigint(a);
                BigInt::parse_js_string(&s).is_ok_and(|y| x == y)
            }
            (Val::String(_) | Val::Rope(_), Val::SmallBigInt(_) | Val::BigInt(_)) => {
                let s = a.flatten_str().expect("str");
                let y = Self::val_as_bigint(b);
                BigInt::parse_js_string(&s).is_ok_and(|x| x == y)
            }
            (Val::SmallBigInt(x), Val::Number(n)) => BigInt::from_i64(*x).cmp_f64(*n) == Some(std::cmp::Ordering::Equal),
            (Val::Number(n), Val::SmallBigInt(y)) => BigInt::from_i64(*y).cmp_f64(*n) == Some(std::cmp::Ordering::Equal),
            (Val::BigInt(x), Val::Number(n)) => x.cmp_f64(*n) == Some(std::cmp::Ordering::Equal),
            (Val::Number(n), Val::BigInt(y)) => y.cmp_f64(*n) == Some(std::cmp::Ordering::Equal),
            (Val::Bool(x), _) => {
                let n = Val::Number(*x as u8 as f64);
                return self.loose_equals_v(&n, b);
            }
            (_, Val::Bool(y)) => {
                let n = Val::Number(*y as u8 as f64);
                return self.loose_equals_v(a, &n);
            }
            (
                Val::Object(_),
                Val::Number(_) | Val::String(_) | Val::Rope(_) | Val::SmallBigInt(_) | Val::BigInt(_) | Val::Symbol(_),
            ) => {
                let p = self.to_primitive_v(a, Hint::Default)?;
                return self.loose_equals_v(&p, b);
            }
            (
                Val::Number(_) | Val::String(_) | Val::Rope(_) | Val::SmallBigInt(_) | Val::BigInt(_) | Val::Symbol(_),
                Val::Object(_),
            ) => {
                let p = self.to_primitive_v(b, Hint::Default)?;
                return self.loose_equals_v(a, &p);
            }
            _ => val_strict_equals(a, b),
        })
    }

    fn op_loose_eq(&mut self, a: &Val, b: &Val) -> Result<Val, Val> {
        Ok(Val::Bool(self.loose_equals_v(a, b)?))
    }

    fn op_loose_neq(&mut self, a: &Val, b: &Val) -> Result<Val, Val> {
        Ok(Val::Bool(!self.loose_equals_v(a, b)?))
    }

    /// `IsLessThan(a, b)`: Some(true/false), or None when a NaN is involved.
    fn compare(&mut self, a: &Val, b: &Val, left_first: bool) -> Result<Option<bool>, Val> {
        let (pa, pb) = if left_first {
            let pa = self.to_primitive_v(a, Hint::Number)?;
            (pa, self.to_primitive_v(b, Hint::Number)?)
        } else {
            let pb = self.to_primitive_v(b, Hint::Number)?;
            (self.to_primitive_v(a, Hint::Number)?, pb)
        };
        if pa.is_str() && pb.is_str() {
            let x = pa.flatten_str().expect("str");
            let y = pb.flatten_str().expect("str");
            return Ok(Some(x.encode_utf16().lt(y.encode_utf16())));
        }
        if matches!(pa, Val::SmallBigInt(_) | Val::BigInt(_)) && pb.is_str() {
            let s = pb.flatten_str().expect("str");
            let Ok(y) = BigInt::parse_js_string(&s) else {
                return Ok(None);
            };
            return Ok(Some(Self::val_as_bigint(&pa) < y));
        }
        if pa.is_str() && matches!(pb, Val::SmallBigInt(_) | Val::BigInt(_)) {
            let s = pa.flatten_str().expect("str");
            let Ok(x) = BigInt::parse_js_string(&s) else {
                return Ok(None);
            };
            return Ok(Some(x < Self::val_as_bigint(&pb)));
        }
        let nx = self.to_numeric_v(&pa)?;
        let ny = self.to_numeric_v(&pb)?;
        match (&nx, &ny) {
            (Val::Number(x), Val::Number(y)) => {
                if x.is_nan() || y.is_nan() {
                    Ok(None)
                } else {
                    Ok(Some(x < y))
                }
            }
            (Val::SmallBigInt(x), Val::SmallBigInt(y)) => Ok(Some(x < y)),
            (Val::SmallBigInt(_) | Val::BigInt(_), Val::SmallBigInt(_) | Val::BigInt(_)) => {
                Ok(Some(Self::val_as_bigint(&nx) < Self::val_as_bigint(&ny)))
            }
            (Val::SmallBigInt(x), Val::Number(y)) => Ok(BigInt::from_i64(*x).cmp_f64(*y).map(|o| o == std::cmp::Ordering::Less)),
            (Val::Number(x), Val::SmallBigInt(y)) => Ok(BigInt::from_i64(*y).cmp_f64(*x).map(|o| o == std::cmp::Ordering::Greater)),
            (Val::BigInt(x), Val::Number(y)) => Ok(x.cmp_f64(*y).map(|o| o == std::cmp::Ordering::Less)),
            (Val::Number(x), Val::BigInt(y)) => Ok(y.cmp_f64(*x).map(|o| o == std::cmp::Ordering::Greater)),
            _ => unreachable!(),
        }
    }

    fn op_in(&mut self, a: &Val, b: &Val) -> Result<Val, Val> {
        let Val::Object(o) = b else {
            let s = self.display_v(b);
            return Err(self.type_error_v(&format!("Cannot use 'in' operator to search for a key in {s}")));
        };
        if let Val::Symbol(sym) = a {
            return Ok(Val::Bool(self.has_sym_trapped_v(*o, *sym)?));
        }
        let key = self.to_property_key_v(a)?;
        Ok(Val::Bool(self.has_property_v(*o, &key)?))
    }

    /// InstanceofOperator (§13.10.2).
    fn op_instance_of(&mut self, a: &Val, b: &Val) -> Result<Val, Val> {
        let Val::Object(bo) = b else {
            return Err(self.type_error_v("Right-hand side of 'instanceof' is not an object"));
        };
        let sym = self.realm.sym_has_instance;
        let checker = self.get_sym_v(b, sym)?;
        if !checker.is_nullish() {
            // The built-in Function.prototype[@@hasInstance] is OrdinaryHasInstance:
            // skip the call.
            let builtin = matches!(&checker, Val::Object(c)
                if matches!(self.heap.get(*c).kind, ObjectKind::Native { f, .. } if crate::builtins::is_has_instance_native(f)));
            if builtin {
                return Ok(Val::Bool(self.ordinary_has_instance_v(b, a)?));
            }
            let res = self.call_v(&checker, b.clone(), std::slice::from_ref(a))?;
            return Ok(Val::Bool(res.truthy()));
        }
        let _ = bo;
        if !self.is_callable_v(b) {
            return Err(self.type_error_v("Right-hand side of 'instanceof' is not callable"));
        }
        Ok(Val::Bool(self.ordinary_has_instance_v(b, a)?))
    }

    /// OrdinaryHasInstance (§7.3.21).
    pub(crate) fn ordinary_has_instance_v(&mut self, c: &Val, o: &Val) -> Result<bool, Val> {
        if !self.is_callable_v(c) {
            return Ok(false);
        }
        let co = c.as_object().expect("callable");
        if let ObjectKind::Bound { target, .. } = &self.heap.get(co).kind {
            let t = Val::Object(*target);
            return Ok(self.op_instance_of(o, &t)?.truthy());
        }
        let Val::Object(mut o) = o.clone() else { return Ok(false) };
        let Val::Object(proto) = self.get_v(c, "prototype")? else {
            return Err(self.type_error_v("Function has non-object prototype in instanceof check"));
        };
        loop {
            self.native_tick()?;
            match self.get_proto_of_v(o)? {
                Some(p) if p == proto => return Ok(true),
                Some(p) => o = p,
                None => return Ok(false),
            }
        }
    }

    // -----------------------------------------------------------------------
    // Iteration

    pub(crate) fn new_iterator_v(&mut self, state: IterState) -> Val {
        let proto = match state {
            IterState::Array { .. } | IterState::Indexed { .. } => self.realm.array_iterator_proto,
            IterState::Collection { target, .. } => {
                if matches!(self.heap.get(target).kind, ObjectKind::Map(_)) {
                    self.realm.map_iterator_proto
                } else {
                    self.realm.set_iterator_proto
                }
            }
            IterState::String { .. } => self.realm.string_iterator_proto,
            _ => self.realm.builtin_iterator_proto,
        };
        Val::Object(self.heap.alloc(Object::new(Some(proto), ObjectKind::Iterator(state))))
    }

    pub(crate) fn get_iterator_v(&mut self, v: &Val) -> Result<Val, Val> {
        match v {
            Val::String(s) => Ok(self.new_iterator_v(IterState::String { s: s.clone(), pos: 0 })),
            Val::Rope(r) => Ok(self.new_iterator_v(IterState::String { s: r.flatten(), pos: 0 })),
            Val::Object(o) => {
                let o = *o;
                // Fast path for built-in unmodified Arrays (unless own `[Symbol.iterator]` overrides it).
                let sym_it = self.realm.sym_iterator;
                if self.array_iteration_intact(o) {
                    return Ok(self.new_iterator_v(IterState::Array { target: o, index: 0 }));
                }
                if self.typed_array_iteration_intact(o) {
                    return Ok(self.new_iterator_v(IterState::Indexed { target: o, index: 0, mode: IndexedMode::Values }));
                }
                // ECMAScript standard iterator protocol: check `v[Symbol.iterator]()`.
                let iter_fn = self.get_sym_v(v, sym_it)?;
                if !iter_fn.is_nullish() {
                    return self.iterator_from_method_v(v, &iter_fn);
                }
                // Web compatibility for host collections that predate `@@iterator`: a plain
                // object with a `length` iterates as an array-like. Objects whose kind the
                // spec defines (arrays, iterators, typed arrays, functions...) never do.
                if matches!(self.heap.get(o).kind, ObjectKind::Ordinary)
                    && !self.is_callable_v(v)
                    && self.has_property_v(o, "length")?
                {
                    let len = self.get_v(v, "length")?;
                    let n = self.to_number_v(&len)? as usize;
                    let mut items = Vec::with_capacity(n.min(CAPACITY_HINT_MAX));
                    for i in 0..n {
                        self.native_tick()?;
                        items.push(self.get_v(v, &i.to_string())?);
                    }
                    let arr = self.heap.alloc(Object::new(Some(self.realm.array_proto), ObjectKind::Array(items)));
                    return Ok(self.new_iterator_v(IterState::Array { target: arr, index: 0 }));
                }
                let s = self.display_v(v);
                Err(self.type_error_v(&format!("{s} is not iterable")))
            }
            // A number, boolean, BigInt or symbol iterates when its prototype has an
            // @@iterator (GetIterator reads it through ToObject).
            Val::Number(_) | Val::Bool(_) | Val::BigInt(_) | Val::Symbol(_) => {
                let sym_it = self.realm.sym_iterator;
                let iter_fn = self.get_sym_v(v, sym_it)?;
                if !iter_fn.is_nullish() {
                    return self.iterator_from_method_v(v, &iter_fn);
                }
                let s = self.display_v(v);
                Err(self.type_error_v(&format!("{s} is not iterable")))
            }
            _ => {
                let s = self.display_v(v);
                Err(self.type_error_v(&format!("{s} is not iterable")))
            }
        }
    }

    /// GetIteratorFromMethod: calls `@@iterator` on `v` and wraps a script iterator.
    fn iterator_from_method_v(&mut self, v: &Val, iter_fn: &Val) -> Result<Val, Val> {
        if !self.is_callable_v(iter_fn) {
            return Err(self.type_error_v("@@iterator is not a function"));
        }
        let iter = self.call_v(iter_fn, v.clone(), &[])?;
        if let Val::Object(io) = iter {
            // GetIteratorFromMethod reads `next` once and does not check it;
            // calling a non-callable one fails at the first step.
            let next = self.get_v(&iter, "next")?;
            // A built-in iterator is stepped internally only while its `next`
            // is still the engine's own (a script may have replaced it).
            let internal = match self.heap.get(io).kind {
                ObjectKind::Iterator(_) => crate::builtins::is_builtin_next(self, &next, false),
                ObjectKind::Generator(_) => crate::builtins::is_builtin_next(self, &next, true),
                _ => false,
            };
            if internal {
                return Ok(iter);
            }
            return Ok(self.new_iterator_v(IterState::Script {
                iterator: iter,
                next,
            }));
        }
        Err(self.type_error_v("Result of the Symbol.iterator method is not an object"))
    }

    /// Obtains an async iterator via `[Symbol.asyncIterator]`, falling back to `[Symbol.iterator]`
    /// wrapped in `IterState::AsyncFromSync`.
    pub(crate) fn get_async_iterator_v(&mut self, v: &Val) -> Result<Val, Val> {
        let sym_async = self.realm.sym_async_iterator;
        if let Val::Object(o) = v {
            let o = *o;
            if let ObjectKind::Generator(gd) = &self.heap.get(o).kind
                && gd.is_async_gen
                && self.heap.get(o).get_sym(sym_async).is_none()
            {
                return Ok(v.clone());
            }
            let async_fn = self.get_sym_v(v, sym_async)?;
            if !async_fn.is_nullish() {
                if !self.is_callable_v(&async_fn) {
                    return Err(self.type_error_v("@@asyncIterator is not a function"));
                }
                let iter = self.call_v(&async_fn, v.clone(), &[])?;
                if matches!(iter, Val::Object(_)) {
                    return Ok(iter);
                }
                return Err(self.type_error_v("Result of Symbol.asyncIterator is not an object"));
            }
        }
        let sync_it = self.get_iterator_v(v)?;
        let Val::Object(sync_o) = sync_it else {
            return Err(self.type_error_v("Value is not async iterable"));
        };
        Ok(self.new_iterator_v(IterState::AsyncFromSync(sync_o)))
    }

    /// IteratorClose(iteratorRecord, throwCompletion) (§7.4.11): calls the iterator's
    /// `return` and ignores what it does, so the original error stands. Looks through the
    /// engine's wrapper around script iterators.
    /// IteratorClose(iteratorRecord, normalCompletion) (§7.4.11): GetMethod(return), call
    /// it and require an object result; every error propagates. Looks through the
    /// engine's wrapper around script iterators, and skips the lookup for built-in
    /// iterators whose prototype chain has no `return`.
    pub(crate) fn iter_close_normal_v(&mut self, iter: &Val) -> Result<(), Val> {
        let Val::Object(io) = iter else { return Ok(()) };
        let target = match &self.heap.get(*io).kind {
            ObjectKind::Iterator(IterState::Script { iterator, .. }) => iterator.clone(),
            ObjectKind::Iterator(_) => {
                if !self.chain_may_have_return(*io) {
                    return Ok(());
                }
                iter.clone()
            }
            _ => iter.clone(),
        };
        let ret_fn = self.get_v(&target, "return")?;
        if ret_fn.is_nullish() {
            return Ok(());
        }
        if !self.is_callable_v(&ret_fn) {
            return Err(self.type_error_v("Iterator return method is not callable"));
        }
        let res = self.call_v(&ret_fn, target, &[])?;
        if !matches!(res, Val::Object(_)) {
            return Err(self.type_error_v("Iterator result is not an object"));
        }
        Ok(())
    }

    /// Whether a `return` property may be found on `o` or its prototypes (any proxy on
    /// the way, or a chain deeper than a few links, counts as maybe).
    fn chain_may_have_return(&self, o: ObjRef) -> bool {
        let mut cur = Some(o);
        let mut depth = 0usize;
        while let Some(id) = cur {
            if depth > 8 {
                return true;
            }
            let ob = self.heap.get(id);
            if ob.shape == DICT_SHAPE {
                if ob.dict.as_ref().is_some_and(|d| d.get("return").is_some()) {
                    return true;
                }
            } else if self.heap.shape(ob.shape).lookup("return").is_some() {
                return true;
            }
            if matches!(ob.kind, ObjectKind::Proxy(_)) {
                return true;
            }
            cur = ob.proto;
            depth += 1;
        }
        false
    }

    /// The call half of AsyncIteratorClose: GetMethod(iterator, "return") and its result,
    /// or None when there is no such method. A sync iterator adapted for for-await is
    /// closed through its own `return`.
    pub(crate) fn async_iter_return_call_v(&mut self, iter: &Val) -> Result<Option<Val>, Val> {
        let target = match iter {
            Val::Object(io) => match &self.heap.get(*io).kind {
                ObjectKind::Iterator(IterState::AsyncFromSync(sync_o)) => {
                    // %AsyncFromSyncIteratorPrototype%.return (§27.1.6.2.2).
                    let sync_o = *sync_o;
                    return Ok(Some(self.async_from_sync_step(sync_o, 2, None)));
                }
                ObjectKind::Iterator(IterState::Script { iterator, .. }) => iterator.clone(),
                _ => iter.clone(),
            },
            _ => return Ok(None),
        };
        let ret = self.get_v(&target, "return")?;
        if ret.is_nullish() {
            return Ok(None);
        }
        if !self.is_callable_v(&ret) {
            return Err(self.type_error_v("Iterator return method is not callable"));
        }
        Ok(Some(self.call_v(&ret, target, &[])?))
    }

    pub(crate) fn iter_close_on_throw_v(&mut self, iter: &Val) {
        let target = match iter {
            Val::Object(o) => match &self.heap.get(*o).kind {
                ObjectKind::Iterator(IterState::Script { iterator, .. }) => iterator.clone(),
                ObjectKind::Iterator(_) => return,
                _ => iter.clone(),
            },
            _ => return,
        };
        if let Ok(ret) = self.get_v(&target, "return")
            && self.is_callable_v(&ret)
        {
            let _ = self.call_v(&ret, target, &[]);
        }
    }

    pub(crate) fn async_iter_next_v(&mut self, it: &Val) -> Result<Val, Val> {
        if let Val::Object(io) = it {
            let io = *io;
            if let ObjectKind::Generator(gd) = &self.heap.get(io).kind
                && gd.is_async_gen
            {
                let p = self.async_gen_enqueue_v(io, GenResume::Next, Val::Undefined);
                return Ok(Val::Object(p));
            }
            if let ObjectKind::Iterator(IterState::AsyncFromSync(sync_o)) = self.heap.get(io).kind {
                // %AsyncFromSyncIteratorPrototype%.next (§27.1.6.2.1).
                return Ok(self.async_from_sync_step(sync_o, 0, None));
            }
        }
        // The caller Awaits the raw result (§14.7.5.7 step 6.b), which performs the one
        // PromiseResolve the spec asks for.
        let next_fn = self.get_v(it, "next")?;
        self.call_v(&next_fn, it.clone(), &[])
    }

    /// The `for-in` keys of `o` when nothing on its prototype chain can add one: no proxy
    /// anywhere and no enumerable string key on any prototype. Then the keys are just the
    /// enumerable own keys of `o`, which are already unique, so no set of seen keys is built.
    /// `None` sends the caller to the general walk.
    fn for_in_own_only_keys(&mut self, o: ObjRef) -> Option<Vec<Rc<str>>> {
        if matches!(self.heap.get(o).kind, ObjectKind::Proxy(_)) {
            return None;
        }
        let mut cur = self.heap.get(o).proto;
        let mut depth = 0;
        while let Some(p) = cur {
            depth += 1;
            if depth > 64 || matches!(self.heap.get(p).kind, ObjectKind::Proxy(_)) || !self.own_keys(p, true).is_empty() {
                return None;
            }
            cur = self.heap.get(p).proto;
        }
        if matches!(self.heap.get(o).kind, ObjectKind::Ordinary) {
            // The shape (or dictionary) already knows which own keys are enumerable.
            return Some(self.own_keys(o, true));
        }
        let mut keys = Vec::new();
        for k in self.own_keys(o, false) {
            // An element stored as a property (defined with attributes) has its own
            // `enumerable`; dense elements, string indices and typed array elements are enumerable.
            let enumerable = match self.heap.get_prop_slot(o, &k) {
                Some((_, a, _)) => a.enumerable,
                None => matches!(
                    self.heap.get(o).kind,
                    ObjectKind::Array(_) | ObjectKind::StringBox(_) | ObjectKind::TypedArray { .. }
                ) && array_index(&k).is_some(),
            };
            if enumerable {
                keys.push(k);
            }
        }
        Some(keys)
    }

    fn for_in_iterator(&mut self, v: &Val) -> Result<Val, Val> {
        if v.is_nullish() {
            return Ok(self.new_iterator_v(IterState::Keys { obj: None, keys: Vec::new(), index: 0 }));
        }
        let o = self.to_object_v(v)?;
        if self.heap.get(o).is_module_ns {
            // Every export is enumerable, and its [[GetOwnProperty]] reads the binding, so
            // an uninitialized one throws its ReferenceError here (EnumerateObjectProperties).
            let keys = self.own_string_keys_trapped_v(o, true)?;
            return Ok(self.new_iterator_v(IterState::Keys { obj: Some(o), keys, index: 0 }));
        }
        if let Some(keys) = self.for_in_own_only_keys(o) {
            return Ok(self.new_iterator_v(IterState::Keys { obj: Some(o), keys, index: 0 }));
        }
        let mut keys: Vec<Rc<str>> = Vec::new();
        let mut seen: std::collections::HashSet<Rc<str>, FxBuildHasher> = std::collections::HashSet::default();
        let mut seen_protos: std::collections::HashSet<ObjRef, FxBuildHasher> = std::collections::HashSet::default();
        let mut saw_proxy = false;
        let mut cur = Some(o);
        while let Some(c) = cur {
            if !seen_protos.insert(c) {
                break;
            }
            if matches!(self.heap.get(c).kind, ObjectKind::Proxy(_)) {
                saw_proxy = true;
                let all = self.own_all_keys_v(c)?;
                for kv in all {
                    let Val::String(k) = kv else { continue };
                    let desc = self.get_own_property_descriptor_v(c, &Val::String(k.clone()))?;
                    if !desc.is_undefined()
                        && seen.insert(k.clone())
                        && self.get_v(&desc, "enumerable")?.truthy()
                    {
                        keys.push(k);
                    }
                }
                cur = self.get_proto_of_v(c)?;
                continue;
            }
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
            cur = self.get_proto_of_v(c)?;
        }
        Ok(self.new_iterator_v(IterState::Keys {
            obj: if saw_proxy { None } else { Some(o) },
            keys,
            index: 0,
        }))
    }

    /// Advances an engine iterator: Some(value), or None when done.
    pub(crate) fn iter_next_v(&mut self, it: &Val) -> Result<Option<Val>, Val> {
        let Val::Object(io) = it else { return Ok(None) };
        let io = *io;
        if matches!(self.heap.get(io).kind, ObjectKind::Generator(_)) {
            let res = self.resume_generator_v(io, GenResume::Next, Val::Undefined)?;
            if let Val::Object(ro) = res {
                let obj = self.heap.get(ro);
                if obj.shape == self.realm.iter_result_shape {
                    let done = matches!(obj.slots.get(1), Some(Slot::Data(Val::Bool(true))))
                        || (!matches!(obj.slots.get(1), Some(Slot::Data(Val::Bool(false))))
                            && matches!(obj.slots.get(1), Some(Slot::Data(v)) if v.truthy()));
                    if done {
                        return Ok(None);
                    }
                    if let Some(Slot::Data(val)) = obj.slots.first() {
                        return Ok(Some(val.clone()));
                    }
                }
            }
            let done = self.get_v(&res, "done")?.truthy();
            return (!done).then(|| self.get_v(&res, "value")).transpose();
        }
        if let ObjectKind::Iterator(IterState::Array { target, index }) = &self.heap.get(io).kind {
            let target = *target;
            let idx = *index;
            let item = match &self.heap.get(target).kind {
                ObjectKind::Array(el) => el.get(idx).cloned(),
                _ => None,
            };
            // A hole reads through [[Get]]: an accessor defined on the index or an
            // element inherited from the prototype chain.
            let item = match item {
                Some(Val::Empty) => Some(self.get_v(&Val::Object(target), &idx.to_string())?),
                other => other,
            };
            if let ObjectKind::Iterator(IterState::Array { index, .. }) =
                &mut self.heap.get_mut(io).kind
            {
                // An exhausted array iterator stays exhausted even if the array grows.
                *index = if item.is_some() { *index + 1 } else { usize::MAX };
            }
            return Ok(item);
        }
        // `for (k in o)` steps read their key list in place: cloning the state would copy the
        // whole list on every step.
        if let ObjectKind::Iterator(IterState::Keys { obj, index, .. }) = &self.heap.get(io).kind {
            let obj = *obj;
            let mut i = *index;
            loop {
                let k = match &self.heap.get(io).kind {
                    ObjectKind::Iterator(IterState::Keys { keys, .. }) => keys.get(i).cloned(),
                    _ => None,
                };
                let Some(k) = k else { break };
                i += 1;
                // Skip keys deleted during the loop (proxies already snapshot validated descriptors).
                let still = match obj {
                    Some(o) => self.has_property_v(o, &k)?,
                    None => true,
                };
                if still {
                    if let ObjectKind::Iterator(IterState::Keys { index, .. }) = &mut self.heap.get_mut(io).kind {
                        *index = i;
                    }
                    return Ok(Some(Val::String(k)));
                }
            }
            if let ObjectKind::Iterator(IterState::Keys { index, .. }) = &mut self.heap.get_mut(io).kind {
                *index = i;
            }
            return Ok(None);
        }
        let ObjectKind::Iterator(state) = &self.heap.get(io).kind else { return Ok(None) };
        match state.clone() {
            IterState::Array { .. } | IterState::Keys { .. } => unreachable!(),
            IterState::Indexed { target, index, mode } => self.indexed_iter_next(io, target, index, mode),
            IterState::String { s, pos } => {
                let Some(c) = s[pos..].chars().next() else { return Ok(None) };
                if let ObjectKind::Iterator(IterState::String { pos, .. }) = &mut self.heap.get_mut(io).kind {
                    *pos += c.len_utf8();
                }
                Ok(Some(if c.is_ascii() { self.unit_string(c as u16) } else { Val::String(Rc::from(c.to_string())) }))
            }
            IterState::Script { iterator, next } => {
                let r = self.call_v(&next, iterator, &[])?;
                let Val::Object(ro) = r else {
                    let s = self.display_v(&r);
                    return Err(self.type_error_v(&format!("Iterator result {s} is not an object")));
                };
                // `{ value, done }` written as a literal in that order has the shared result
                // shape: both are plain data properties, so reading the slots is the same
                // as the two [[Get]]s.
                let obj = self.heap.get(ro);
                if obj.shape == self.realm.iter_result_shape
                    && let (Some(Slot::Data(value)), Some(Slot::Data(done))) = (obj.slots.first(), obj.slots.get(1))
                {
                    return Ok((!done.truthy()).then(|| value.clone()));
                }
                if self.get_v(&r, "done")?.truthy() {
                    return Ok(None);
                }
                Ok(Some(self.get_v(&r, "value")?))
            }
            IterState::AsyncFromSync(sync_o) => self.iter_next_v(&Val::Object(sync_o)),
            IterState::RegExpString { .. } => crate::builtins::regexp_string_iter_step(self, &Val::Object(io)),
            IterState::Collection { target, seq, hint, mode } => {
                Ok(crate::collections::collection_iter_step(self, io, target, seq, hint, mode))
            }
        }
    }

    /// Whether iterating the array `o` is unobservable, so its elements can be read
    /// directly: it is an Array whose `[Symbol.iterator]` is still the original
    /// `Array.prototype.values`, found on `Array.prototype` itself.
    /// %ArrayIteratorPrototype%.next for an [`IterState::Indexed`] iterator (§23.1.5.1).
    fn indexed_iter_next(&mut self, io: ObjRef, target: ObjRef, index: usize, mode: IndexedMode) -> Result<Option<Val>, Val> {
        if mode == IndexedMode::Done {
            return Ok(None);
        }
        let len = if let ObjectKind::TypedArray { kind, buffer, byte_offset, length } = self.heap.get(target).kind {
            match self.typed_array_len(kind, buffer, byte_offset, length) {
                Some(l) => l,
                None => return Err(self.type_error_v("Cannot iterate a detached or out-of-bounds TypedArray")),
            }
        } else {
            let l = self.get_v(&Val::Object(target), "length")?;
            let n = crate::numconv::to_integer_or_infinity(self.to_number_v(&l)?);
            n.clamp(0.0, 9_007_199_254_740_991.0) as usize
        };
        if index >= len {
            if let ObjectKind::Iterator(IterState::Indexed { mode, .. }) = &mut self.heap.get_mut(io).kind {
                *mode = IndexedMode::Done;
            }
            return Ok(None);
        }
        if let ObjectKind::Iterator(IterState::Indexed { index: i, .. }) = &mut self.heap.get_mut(io).kind {
            *i = index + 1;
        }
        let value = |vm: &mut Vm| -> Result<Val, Val> {
            if let ObjectKind::TypedArray { kind, buffer, byte_offset, .. } = vm.heap.get(target).kind {
                Ok(crate::typed_array::read_typed_element(vm, kind, buffer, byte_offset, index))
            } else {
                vm.get_v(&Val::Object(target), &index.to_string())
            }
        };
        Ok(Some(match mode {
            IndexedMode::Keys => Val::Number(index as f64),
            IndexedMode::Values => value(self)?,
            IndexedMode::Entries => {
                let v = value(self)?;
                self.new_array_v(vec![Val::Number(index as f64), v])
            }
            IndexedMode::Done => unreachable!(),
        }))
    }

    pub(crate) fn array_iteration_intact(&self, o: ObjRef) -> bool {
        let ob = self.heap.get(o);
        if !matches!(ob.kind, ObjectKind::Array(_)) {
            return false;
        }
        let sym_it = self.realm.sym_iterator;
        if ob.get_sym(sym_it).is_some() || ob.proto != Some(self.realm.array_proto) {
            return false;
        }
        matches!(
            self.heap.get(self.realm.array_proto).get_sym(sym_it),
            Some(Property { slot: Slot::Data(Val::Object(f)), .. }) if *f == self.realm.array_values
        ) && self.array_iterator_next_intact()
    }

    /// `%ArrayIteratorPrototype%.next` is still the built-in one.
    fn array_iterator_next_intact(&self) -> bool {
        matches!(
            self.heap.get_prop(self.realm.array_iterator_proto, "next"),
            Some(Property { slot: Slot::Data(Val::Object(f)), .. }) if f == self.realm.array_iterator_next
        )
    }

    /// A typed array whose iteration script has not changed: its prototype is the
    /// intrinsic one, neither defines its own `@@iterator`, `%TypedArray%.prototype`'s is
    /// the built-in `values`, and `%ArrayIteratorPrototype%.next` is the built-in one.
    pub(crate) fn typed_array_iteration_intact(&self, o: ObjRef) -> bool {
        let ob = self.heap.get(o);
        let ObjectKind::TypedArray { kind, .. } = ob.kind else { return false };
        let sym_it = self.realm.sym_iterator;
        let proto = self.realm.typed_array_protos[kind as usize];
        if ob.get_sym(sym_it).is_some() || ob.proto != Some(proto) || self.heap.get(proto).get_sym(sym_it).is_some() {
            return false;
        }
        matches!(
            self.heap.get(self.realm.typed_array_proto).get_sym(sym_it),
            Some(Property { slot: Slot::Data(Val::Object(f)), .. }) if *f == self.realm.typed_array_values
        ) && self.array_iterator_next_intact()
    }

    pub(crate) fn iterate_to_vec_v(&mut self, v: &Val) -> Result<Vec<Val>, Val> {
        if let Val::Object(o) = v
            && self.array_iteration_intact(*o)
        {
            return Ok(self.array_values_v(v));
        }
        let it = self.get_iterator_v(v)?;
        let mut out = Vec::new();
        while let Some(x) = self.iter_next_v(&it)? {
            out.push(x);
        }
        Ok(out)
    }

    // -----------------------------------------------------------------------
    // Host handles & Precise Mark-Sweep Garbage Collector

    /// A host object with the own properties `props`, in that order, made in one step: every
    /// object built from the same `template` (and the same names and kinds of property)
    /// shares one shape, found once, instead of adding the properties one by one (which
    /// was most of the cost of wrapping a DOM node). `Hidden` is a non-enumerable,
    /// writable, configurable data property (`define_hidden`); `Accessor` is an
    /// enumerable, configurable accessor (`define_host_accessor`).
    pub fn new_host_object_with(
        &mut self,
        host_id: u32,
        proto: Option<ObjRef>,
        template: &'static str,
        props: Vec<(&'static str, HostProp)>,
    ) -> ObjRef {
        let prop_of = |p: HostProp| match p {
            HostProp::Hidden(v) => Property::hidden(Val::from_value(v)),
            HostProp::Accessor(get, set) => {
                Property { slot: Slot::Accessor { get, set }, enumerable: true, writable: false, configurable: true }
            }
        };
        let props: Vec<(&'static str, Property)> = props.into_iter().map(|(k, p)| (k, prop_of(p))).collect();
        let same = |l: &[(&'static str, crate::heap::PropAttrs)]| {
            l.len() == props.len()
                && l.iter().zip(&props).all(|((k, a), (pk, p))| (std::ptr::eq(*k, *pk) || *k == *pk) && *a == crate::heap::PropAttrs::from_prop(p))
        };
        let cached = self.host_shapes.iter().find(|(t, l, _)| *t == template && same(l)).map(|e| e.2);
        let shape = match cached {
            Some(s) => Some(s),
            None => {
                let layout: HostLayout =
                    props.iter().map(|(k, p)| (*k, crate::heap::PropAttrs::from_prop(p))).collect();
                let mut s = crate::heap::ROOT_SHAPE;
                for (k, a) in &layout {
                    s = self.heap.transition_shape(s, Rc::from(*k), *a);
                }
                // Too many properties for a shape: build the object the slow way.
                (s != DICT_SHAPE && self.heap.shape(s).entries.len() == layout.len()).then(|| {
                    self.host_shapes.push((template, layout, s));
                    s
                })
            }
        };
        let p = proto.or(Some(self.realm.object_proto));
        let mut obj = Object::new(p, ObjectKind::Host(host_id));
        if let Some(s) = shape {
            obj.shape = s;
            obj.slots = props.into_iter().map(|(_, p)| p.slot).collect();
            return self.heap.alloc(obj);
        }
        let o = self.heap.alloc(obj);
        for (k, p) in props {
            self.heap.insert_prop(o, Rc::from(k), p);
        }
        o
    }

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
        if self.gc.is_active() {
            self.gc.abort_cycle(&mut self.heap);
        }
        let n_obj = self.heap.objects.len();
        let n_ctx = self.heap.contexts.len();
        let mut obj_marks = vec![false; n_obj];
        let mut ctx_marks = vec![false; n_ctx];
        let mut obj_work: Vec<ObjRef> = Vec::with_capacity(256);
        let mut ctx_work: Vec<CtxRef> = Vec::with_capacity(64);
        let mut weak_maps: Vec<ObjRef> = Vec::new();
        let mut weak_sets: Vec<ObjRef> = Vec::new();
        let mut weak_refs: Vec<ObjRef> = Vec::new();
        let mut fin_regs: Vec<ObjRef> = Vec::new();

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
        let mark_val = |v: &Val, marks: &mut [bool], work: &mut Vec<ObjRef>| {
            if let Val::Object(o) = v {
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
        for root in self.realm.objects() {
            mark_obj(root, &mut obj_marks, &mut obj_work);
        }
        for st in self.realms.iter().flatten() {
            mark_obj(st.global, &mut obj_marks, &mut obj_work);
            for root in st.realm.objects() {
                mark_obj(root, &mut obj_marks, &mut obj_work);
            }
            for gl in &st.global_lex {
                mark_val(&gl.value, &mut obj_marks, &mut obj_work);
            }
            for &t in st.template_cache.values().chain(st.module_meta_cache.values()) {
                mark_obj(t, &mut obj_marks, &mut obj_work);
            }
        }
        self.modules.for_each_root(|v| mark_val(v, &mut obj_marks, &mut obj_work));
        for &meta in self.module_meta_cache.values() {
            mark_obj(meta, &mut obj_marks, &mut obj_work);
        }
        for &hr in self.host_roots.iter().chain(&self.kept_objects) {
            mark_obj(hr, &mut obj_marks, &mut obj_work);
        }
        for &pr in &self.pending_rejections {
            mark_obj(pr, &mut obj_marks, &mut obj_work);
        }
        for w in &self.async_waiters {
            mark_obj(w.buffer, &mut obj_marks, &mut obj_work);
            mark_obj(w.promise, &mut obj_marks, &mut obj_work);
        }
        for &t in self.template_cache.values() {
            mark_obj(t, &mut obj_marks, &mut obj_work);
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
            if let Some(o) = f.this_cell {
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
                Job::DynamicImport { promise, .. } => mark_obj(*promise, &mut obj_marks, &mut obj_work),
                Job::Callback { func, this, args } => {
                    mark_val(func, &mut obj_marks, &mut obj_work);
                    mark_val(this, &mut obj_marks, &mut obj_work);
                    for a in args {
                        mark_val(a, &mut obj_marks, &mut obj_work);
                    }
                }
                Job::ResolveThenable { promise, thenable, then } => {
                    mark_obj(*promise, &mut obj_marks, &mut obj_work);
                    mark_val(thenable, &mut obj_marks, &mut obj_work);
                    mark_val(then, &mut obj_marks, &mut obj_work);
                }
                Job::PromiseReaction { reaction, value, .. } => {
                    mark_val(value, &mut obj_marks, &mut obj_work);
                    if let Some(v) = &reaction.on_fulfilled {
                        mark_val(v, &mut obj_marks, &mut obj_work);
                    }
                    if let Some(v) = &reaction.on_rejected {
                        mark_val(v, &mut obj_marks, &mut obj_work);
                    }
                    if let Some(n) = &reaction.next {
                        n.for_each_val(|v| mark_val(v, &mut obj_marks, &mut obj_work));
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
                    if let Some(w) = ctx.with_obj {
                        mark_obj(w, &mut obj_marks, &mut obj_work);
                    }
                    if let Some(d) = ctx.dyn_obj {
                        mark_obj(d, &mut obj_marks, &mut obj_work);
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
                        for (_, prop) in syms.iter() {
                            mark_slot(&prop.slot, &mut obj_marks, &mut obj_work);
                        }
                    }
                    if let Some(privs) = &obj.private {
                        for slot in privs.values() {
                            mark_slot(slot, &mut obj_marks, &mut obj_work);
                        }
                    }
                    if let Some(m) = &obj.arg_map {
                        mark_ctx(m.ctx, &mut ctx_marks, &mut ctx_work);
                    }
                    match &obj.kind {
                        ObjectKind::Array(el) => {
                            for v in el {
                                mark_val(v, &mut obj_marks, &mut obj_work);
                            }
                        }
                        ObjectKind::Closure { ctx, this, home, field_init, arrow_env, .. } => {
                            if let Some(c) = ctx {
                                mark_ctx(*c, &mut ctx_marks, &mut ctx_work);
                            }
                            if let Some(o) = arrow_env {
                                mark_obj(*o, &mut obj_marks, &mut obj_work);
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
                        ObjectKind::WrappedFunction(target) => mark_obj(*target, &mut obj_marks, &mut obj_work),
                        ObjectKind::ShadowRealm(_) | ObjectKind::RawJson => {}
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
                        ObjectKind::WeakRef(_) => weak_refs.push(o),
                        ObjectKind::FinalizationRegistry(reg) => {
                            mark_val(&reg.cleanup, &mut obj_marks, &mut obj_work);
                            for cell in &reg.cells {
                                mark_val(&cell.held, &mut obj_marks, &mut obj_work);
                            }
                            fin_regs.push(o);
                        }
                        ObjectKind::Iterator(st) => match st {
                            IterState::Array { target, .. }
                            | IterState::Indexed { target, .. }
                            | IterState::Collection { target, .. }
                            | IterState::AsyncFromSync(target) => {
                                mark_obj(*target, &mut obj_marks, &mut obj_work)
                            }
                            IterState::Keys { obj: Some(t), .. } => mark_obj(*t, &mut obj_marks, &mut obj_work),
                            IterState::Script { iterator, next } => {
                                mark_val(iterator, &mut obj_marks, &mut obj_work);
                                mark_val(next, &mut obj_marks, &mut obj_work);
                            }
                            IterState::RegExpString { matcher, .. } => mark_val(matcher, &mut obj_marks, &mut obj_work),
                            _ => {}
                        },
                        ObjectKind::IterHelper { data: Some(d), .. } => {
                            d.for_each_val(|v| mark_val(v, &mut obj_marks, &mut obj_work));
                        }
                        ObjectKind::IterHelper { data: None, .. } => {}
                        ObjectKind::DisposeCapability(c) => {
                            c.for_each_val(|v| mark_val(v, &mut obj_marks, &mut obj_work));
                        }
                        ObjectKind::DisposableStack { resources, .. } => {
                            for r in resources {
                                mark_val(&r.value, &mut obj_marks, &mut obj_work);
                                mark_val(&r.method, &mut obj_marks, &mut obj_work);
                            }
                        }
                        ObjectKind::WrapForValidIter(r) => {
                            mark_val(&r.iter, &mut obj_marks, &mut obj_work);
                            mark_val(&r.next, &mut obj_marks, &mut obj_work);
                        }
                        ObjectKind::Promise(pd) => {
                            mark_val(&pd.value, &mut obj_marks, &mut obj_work);
                            for rx in &pd.reactions {
                                if let Some(v) = &rx.on_fulfilled {
                                    mark_val(v, &mut obj_marks, &mut obj_work);
                                }
                                if let Some(v) = &rx.on_rejected {
                                    mark_val(v, &mut obj_marks, &mut obj_work);
                                }
                                if let Some(n) = &rx.next {
                                    n.for_each_val(|v| mark_val(v, &mut obj_marks, &mut obj_work));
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
                            PromiseHelperKind::Finally { on_finally, ctor, .. } => {
                                mark_val(on_finally, &mut obj_marks, &mut obj_work);
                                mark_val(ctor, &mut obj_marks, &mut obj_work);
                            }
                            PromiseHelperKind::ReturnValue(v) | PromiseHelperKind::ThrowValue(v) => {
                                mark_val(v, &mut obj_marks, &mut obj_work);
                            }
                            PromiseHelperKind::CapabilityExecutor(slot) => {
                                let s = slot.borrow();
                                mark_val(&s.0, &mut obj_marks, &mut obj_work);
                                mark_val(&s.1, &mut obj_marks, &mut obj_work);
                            }
                            PromiseHelperKind::AllElement { values, cap, keys, .. }
                            | PromiseHelperKind::AllSettledElement { values, cap, keys, .. } => {
                                mark_obj(*values, &mut obj_marks, &mut obj_work);
                                if let Some(k) = keys {
                                    mark_obj(*k, &mut obj_marks, &mut obj_work);
                                }
                                cap.for_each_val(|v| mark_val(v, &mut obj_marks, &mut obj_work));
                            }
                            PromiseHelperKind::AnyReject { errors, cap, .. } => {
                                mark_obj(*errors, &mut obj_marks, &mut obj_work);
                                cap.for_each_val(|v| mark_val(v, &mut obj_marks, &mut obj_work));
                            }
                            PromiseHelperKind::WrapIterResult(_) | PromiseHelperKind::ModuleAsync { .. } => {}
                            PromiseHelperKind::AsyncDisposeStep { cap, .. } => mark_obj(*cap, &mut obj_marks, &mut obj_work),
                            PromiseHelperKind::CloseSyncIterator(it) => mark_val(it, &mut obj_marks, &mut obj_work),
                            PromiseHelperKind::AsyncGenReturn { generator, .. } => mark_obj(*generator, &mut obj_marks, &mut obj_work),
                            PromiseHelperKind::FromAsync { st, .. } => st.borrow().for_each_val(|v| mark_val(v, &mut obj_marks, &mut obj_work)),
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
                                if let Some(o) = sf.this_cell {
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
                            for v in &gd.stack_buf {
                                mark_val(v, &mut obj_marks, &mut obj_work);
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
                        | ObjectKind::SparseArray(_)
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
                        | ObjectKind::Temporal(_)
                        | ObjectKind::Free => {}
                    }
                }
            }
            // Ephemeron step: for every live WeakMap, if a key is marked, mark its value.
            let mut newly_marked = false;
            for &wm in &weak_maps {
                if let ObjectKind::WeakMap(map) = &self.heap.objects[wm.0 as usize].kind {
                    for (&k, v) in map {
                        let key_live = match k {
                            WeakKey::Obj(k) => obj_marks.get(k.0 as usize).copied().unwrap_or(false),
                            WeakKey::Sym(_) => true,
                        };
                        if key_live
                            && let Val::Object(vo) = v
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
                map.retain(|k, _| match k {
                    WeakKey::Obj(k) => obj_marks.get(k.0 as usize).copied().unwrap_or(false),
                    WeakKey::Sym(_) => true,
                });
            }
        }
        let alive = |k: &WeakKey| match k {
            WeakKey::Obj(k) => obj_marks.get(k.0 as usize).copied().unwrap_or(false),
            WeakKey::Sym(_) => true,
        };
        for wr in weak_refs {
            if let ObjectKind::WeakRef(target) = &mut self.heap.objects[wr.0 as usize].kind
                && target.is_some_and(|t| !alive(&t))
            {
                *target = None;
            }
        }
        // FinalizationRegistry: cells whose target died are removed and their cleanup
        // callback is queued as a job (HostEnqueueFinalizationRegistryCleanupJob). The
        // held values and callbacks are already marked, so they survive this sweep.
        for fr in fin_regs {
            if let ObjectKind::FinalizationRegistry(reg) = &mut self.heap.objects[fr.0 as usize].kind {
                let cleanup = reg.cleanup.clone();
                let mut dead = Vec::new();
                reg.cells.retain_mut(|cell| {
                    if cell.token.is_some_and(|t| !alive(&t)) {
                        cell.token = None;
                    }
                    if alive(&cell.target) {
                        true
                    } else {
                        dead.push(std::mem::replace(&mut cell.held, Val::Undefined));
                        false
                    }
                });
                for held in dead {
                    self.jobs.push_back(Job::Callback { func: cleanup.clone(), this: Val::Undefined, args: vec![held] });
                }
            }
        }
        for ws in weak_sets {
            if let ObjectKind::WeakSet(set) = &mut self.heap.objects[ws.0 as usize].kind {
                set.retain(|k| match k {
                    WeakKey::Obj(k) => obj_marks.get(k.0 as usize).copied().unwrap_or(false),
                    WeakKey::Sym(_) => true,
                });
            }
        }

        // 4. Sweep unmarked objects and contexts back onto free lists.
        let mut freed = 0u64;
        let mut live = 0usize;
        for (i, marked) in obj_marks.into_iter().enumerate() {
            if marked {
                live += 1;
            } else if !matches!(self.heap.objects[i].kind, ObjectKind::Free) {
                let obj = &mut self.heap.objects[i];
                obj.proto = None;
                obj.shape = DICT_SHAPE;
                if obj.slots.capacity() <= 16 {
                    obj.slots.clear();
                } else {
                    obj.slots = Vec::new();
                }
                obj.dict = None;
                obj.symbols = None;
                obj.kind = ObjectKind::Free;
                obj.extensible = false;
                obj.is_proto = false;
                obj.private = None;
                obj.arg_map = None;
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
        self.heap.gc_threshold = (live * 3).max(32_768);
        self.heap.gc_collections += 1;
        self.heap.gc_freed_objects += freed;
        // Invalidate any prototype-chain ICs that might reference a swept ObjRef.
        self.heap.proto_epoch = self.heap.proto_epoch.wrapping_add(1);
    }

    // -----------------------------------------------------------------------
    // Stable external `Value` API wrappers (embedders, DOM host, integration tests)

    pub fn eval(&mut self, src: &str) -> Result<Value, String> {
        self.eval_v(src).map(Val::into_value)
    }

    pub fn eval_code(&mut self, code: Rc<FunctionCode>) -> Result<Value, String> {
        self.eval_code_v(code).map(Val::into_value)
    }

    pub fn eval_script(&mut self, src: &str) -> Result<Value, Value> {
        self.eval_script_v(src).map(Val::into_value).map_err(Val::into_value)
    }

    pub fn call(&mut self, callee: &Value, this: Value, args: &[Value]) -> Result<Value, Value> {
        let c = Val::from_value_ref(callee);
        let t = Val::from_value(this);
        let a: Vec<Val> = args.iter().map(Val::from_value_ref).collect();
        self.call_v(&c, t, &a).map(Val::into_value).map_err(Val::into_value)
    }

    pub fn call_toplevel(&mut self, callee: &Value, this: Value, args: &[Value]) -> Result<Value, Value> {
        let c = Val::from_value_ref(callee);
        let t = Val::from_value(this);
        let a: Vec<Val> = args.iter().map(Val::from_value_ref).collect();
        self.call_toplevel_v(&c, t, &a).map(Val::into_value).map_err(Val::into_value)
    }

    pub fn construct(&mut self, callee: &Value, args: &[Value]) -> Result<Value, Value> {
        let c = Val::from_value_ref(callee);
        let a: Vec<Val> = args.iter().map(Val::from_value_ref).collect();
        self.construct_v(&c, &a).map(Val::into_value).map_err(Val::into_value)
    }

    /// Runs queued jobs for about `slice`, leaving the rest queued, and says whether any
    /// remain. For agents that may run forever (a worker's `for (;;) await ...`), which
    /// the host keeps responsive by running them a slice at a time.
    pub fn run_jobs_for(&mut self, slice: std::time::Duration) -> Result<bool, Value> {
        self.jobs_slice_end = Some(Instant::now() + slice);
        let r = self.run_jobs();
        self.jobs_slice_end = None;
        r.map(|()| !self.jobs.is_empty())
    }

    /// [`Vm::run_jobs_toplevel`] that stops between jobs once `slice` has passed, leaving
    /// the rest queued, and says whether any remain. A job that has started is never cut
    /// short by the slice: only the budget or deadline armed for the run can stop it.
    pub fn run_jobs_toplevel_for(&mut self, slice: std::time::Duration) -> Result<bool, Value> {
        let saved = self.jobs_slice_end.replace(Instant::now() + slice);
        let r = self.run_jobs_toplevel();
        self.jobs_slice_end = saved;
        r.map(|()| !self.jobs.is_empty())
    }

    /// Whether Promise reactions or other jobs are waiting to run.
    pub fn has_pending_jobs(&self) -> bool {
        !self.jobs.is_empty()
    }

    pub fn run_jobs(&mut self) -> Result<(), Value> {
        let r = self.run_jobs_v().map_err(Val::into_value);
        if self.jobs.is_empty() {
            self.flush_unhandled_rejections();
        }
        r
    }

    pub fn describe_error(&mut self, e: &Value) -> String {
        let ev = Val::from_value_ref(e);
        self.describe_error_v(&ev)
    }

    pub fn display(&mut self, v: &Value) -> String {
        let vv = Val::from_value_ref(v);
        self.display_v(&vv)
    }

    pub fn type_error(&mut self, msg: &str) -> Value {
        self.type_error_v(msg).into_value()
    }

    pub fn range_error(&mut self, msg: &str) -> Value {
        self.range_error_v(msg).into_value()
    }

    pub fn reference_error(&mut self, msg: &str) -> Value {
        self.reference_error_v(msg).into_value()
    }

    pub fn syntax_error(&mut self, msg: &str) -> Value {
        self.syntax_error_v(msg).into_value()
    }

    pub fn is_callable(&self, v: &Value) -> bool {
        matches!(v, Value::Object(o) if self.heap.get(*o).is_callable())
    }

    pub fn new_object(&mut self) -> Value {
        self.new_object_v().into_value()
    }

    pub fn new_array(&mut self, items: Vec<Value>) -> Value {
        let v: Vec<Val> = items.into_iter().map(Val::from_value).collect();
        self.new_array_v(v).into_value()
    }

    pub fn define(&mut self, o: ObjRef, key: Rc<str>, v: Value) {
        self.define_v(o, key, Val::from_value(v));
    }

    pub fn define_hidden(&mut self, o: ObjRef, key: &str, v: Value) {
        self.define_hidden_v(o, key, Val::from_value(v));
    }

    pub fn has_property(&mut self, o: ObjRef, key: &str) -> Result<bool, Value> {
        self.has_property_v(o, key).map_err(Val::into_value)
    }

    pub fn get(&mut self, base: &Value, key: &str) -> Result<Value, Value> {
        let b = Val::from_value_ref(base);
        self.get_v(&b, key).map(Val::into_value).map_err(Val::into_value)
    }

    pub fn set(&mut self, base: &Value, key: Rc<str>, v: Value, strict: bool) -> Result<(), Value> {
        let b = Val::from_value_ref(base);
        self.set_v(&b, key, Val::from_value(v), strict).map_err(Val::into_value)
    }

    pub fn get_proto_of(&mut self, o: ObjRef) -> Result<Option<ObjRef>, Value> {
        self.get_proto_of_v(o).map_err(Val::into_value)
    }

    pub fn set_proto_of(&mut self, o: ObjRef, proto: Option<ObjRef>) -> Result<bool, Value> {
        self.set_proto_of_v(o, proto).map_err(Val::into_value)
    }

    pub fn define_own_property(&mut self, o: ObjRef, key: &Value, desc: &Value) -> Result<bool, Value> {
        let kv = Val::from_value_ref(key);
        let dv = Val::from_value_ref(desc);
        self.define_own_property_v(o, &kv, &dv).map_err(Val::into_value)
    }

    pub fn get_own_property_descriptor_val(&mut self, o: ObjRef, key: &Value) -> Result<Value, Value> {
        let kv = Val::from_value_ref(key);
        self.get_own_property_descriptor_v(o, &kv).map(Val::into_value).map_err(Val::into_value)
    }

    pub fn to_number(&mut self, v: &Value) -> Result<f64, Value> {
        let vv = Val::from_value_ref(v);
        self.to_number_v(&vv).map_err(Val::into_value)
    }

    pub fn to_string(&mut self, v: &Value) -> Result<Rc<str>, Value> {
        let vv = Val::from_value_ref(v);
        self.to_string_v(&vv).map_err(Val::into_value)
    }

    pub fn to_object(&mut self, v: &Value) -> Result<ObjRef, Value> {
        let vv = Val::from_value_ref(v);
        self.to_object_v(&vv).map_err(Val::into_value)
    }

    #[inline]
    pub(crate) fn typed_array_len(
        &self,
        kind: TypedArrayKind,
        buffer: ObjRef,
        byte_offset: usize,
        length: Option<usize>,
    ) -> Option<usize> {
        let ObjectKind::ArrayBuffer { data, detached, .. } = &self.heap.get(buffer).kind else {
            return None;
        };
        if *detached || byte_offset > data.len() {
            return None;
        }
        let bpe = kind.bytes_per_element();
        match length {
            Some(fixed) => {
                let byte_len = fixed.checked_mul(bpe)?;
                let end = byte_offset.checked_add(byte_len)?;
                (end <= data.len()).then_some(fixed)
            }
            None => Some((data.len() - byte_offset) / bpe),
        }
    }

    /// IsValidIntegerIndex (§10.4.5.14): `n` as an index of the typed array's elements
    /// right now, or None when it is not an integer, is -0, or is out of range (or the
    /// buffer is detached or the view out of bounds).
    #[inline]
    pub(crate) fn ta_valid_index(
        &self,
        kind: TypedArrayKind,
        buffer: ObjRef,
        byte_offset: usize,
        length: Option<usize>,
        n: f64,
    ) -> Option<usize> {
        if n.is_nan() || n < 0.0 || n.fract() != 0.0 || (n == 0.0 && n.is_sign_negative()) {
            return None;
        }
        let len = self.typed_array_len(kind, buffer, byte_offset, length)?;
        (n < len as f64).then_some(n as usize)
    }

    /// True for an ArrayBuffer made by transferToImmutable or sliceToImmutable.
    #[inline]
    pub(crate) fn buffer_is_immutable(&self, buffer: ObjRef) -> bool {
        matches!(self.heap.get(buffer).kind, ObjectKind::ArrayBuffer { immutable: true, .. })
    }

    /// True for a typed array or DataView whose buffer is immutable.
    #[inline]
    pub(crate) fn ta_is_immutable(&self, o: ObjRef) -> bool {
        match self.heap.get(o).kind {
            ObjectKind::TypedArray { buffer, .. } | ObjectKind::DataView { buffer, .. } => self.buffer_is_immutable(buffer),
            _ => false,
        }
    }

    /// For a typed array `o` and a canonical numeric key: `Some(Some(i))` for a valid
    /// index, `Some(None)` for a numeric key that names no element. None when `o` is not a
    /// typed array or `key` is not numeric (an ordinary property lookup applies).
    #[inline]
    pub(crate) fn ta_numeric_key(&self, o: ObjRef, key: &str) -> Option<Option<usize>> {
        let ObjectKind::TypedArray { kind, buffer, byte_offset, length } = self.heap.get(o).kind else { return None };
        let n = canonical_numeric_index(key)?;
        Some(self.ta_valid_index(kind, buffer, byte_offset, length, n))
    }

    pub(crate) fn data_view_len(
        &self,
        buffer: ObjRef,
        byte_offset: usize,
        byte_length: Option<usize>,
    ) -> Option<usize> {
        let ObjectKind::ArrayBuffer { data, detached, .. } = &self.heap.get(buffer).kind else {
            return None;
        };
        if *detached || byte_offset > data.len() {
            return None;
        }
        match byte_length {
            Some(fixed) => {
                let end = byte_offset.checked_add(fixed)?;
                (end <= data.len()).then_some(fixed)
            }
            None => Some(data.len() - byte_offset),
        }
    }

    /// The memory behind a `SharedArrayBuffer`, to hand to another agent.
    pub fn shared_memory(&self, value: &Value) -> Option<SharedMemory> {
        let Value::Object(o) = value else { return None };
        match &self.heap.get(*o).kind {
            ObjectKind::ArrayBuffer { data: BufData::Shared(memory), .. } => Some(memory.clone()),
            _ => None,
        }
    }

    /// A new `SharedArrayBuffer` on memory another agent created. `max_byte_length`
    /// is set for a growable one.
    pub fn new_shared_array_buffer(&mut self, memory: SharedMemory, max_byte_length: Option<usize>) -> Value {
        let proto = self.realm.shared_array_buffer_proto;
        let o = self.heap.alloc(Object::new(
            Some(proto),
            ObjectKind::ArrayBuffer { data: BufData::Shared(memory), detached: false, max_byte_length, shared: true, immutable: false },
        ));
        Value::Object(o)
    }

    /// `maxByteLength` of a growable buffer.
    pub fn buffer_max_byte_length(&self, value: &Value) -> Option<usize> {
        let Value::Object(o) = value else { return None };
        match &self.heap.get(*o).kind {
            ObjectKind::ArrayBuffer { max_byte_length, .. } => *max_byte_length,
            _ => None,
        }
    }

    pub fn detach_array_buffer(&mut self, v: &Value) -> Result<(), Value> {
        let Value::Object(o) = v else {
            return Err(self.type_error("Argument is not an ArrayBuffer"));
        };
        if matches!(self.heap.get(*o).kind, ObjectKind::ArrayBuffer { shared: true, .. }) {
            return Err(self.type_error("Cannot detach a SharedArrayBuffer"));
        }
        if matches!(self.heap.get(*o).kind, ObjectKind::ArrayBuffer { immutable: true, .. }) {
            return Err(self.type_error("Cannot detach an immutable ArrayBuffer"));
        }
        // A detached resizable buffer stays resizable: it keeps [[ArrayBufferMaxByteLength]].
        if let ObjectKind::ArrayBuffer { data, detached, .. } = &mut self.heap.get_mut(*o).kind {
            if !*detached {
                data.bytes_mut().clear();
                *detached = true;
            }
            Ok(())
        } else {
            Err(self.type_error("Argument is not an ArrayBuffer"))
        }
    }
}

/// Formats captured frames as V8 does: one `\n    at name (url:line)` per frame.
/// Largest dense element store an array may have (16M slots, roughly 400 MB).
pub(crate) const MAX_DENSE_ELEMENTS: usize = 1 << 24;

/// Upper bound for `Vec::with_capacity` hints taken from script-controlled lengths;
/// the vector still grows past it as elements actually arrive.
pub(crate) const CAPACITY_HINT_MAX: usize = 1 << 16;

const STR_INFO_SLOTS: usize = 16;
/// Strings shorter than this are cheap to scan, so they bypass the cache.
pub(crate) const STR_INFO_MIN_LEN: usize = 48;
/// IC key for property reads on number primitives (no real shape id gets this large).
const NUM_PSEUDO_SHAPE: u32 = u32::MAX - 1;
/// The inline-cache shape id that stands for any string primitive.
const STR_PSEUDO_SHAPE: u32 = u32::MAX - 2;

#[derive(Clone, Debug)]
pub(crate) struct StrInfo {
    len16: usize,
    /// UTF-16 code units for non-ASCII strings (ASCII strings index their bytes).
    units: Option<Rc<[u16]>>,
}

fn format_frames(frames: &[(Rc<FunctionCode>, u32)]) -> String {
    let mut out = String::new();
    for (code, ip) in frames {
        let at = (*ip as usize).saturating_sub(1);
        let line = code.lines.get(at).copied().unwrap_or(0);
        let col = code.cols.get(at).copied().unwrap_or(0);
        let url = code.module_url.as_deref().unwrap_or("<anonymous>");
        let pos = if col > 0 { format!("{url}:{line}:{col}") } else { format!("{url}:{line}") };
        if code.name.is_empty() {
            out.push_str(&format!("\n    at {pos}"));
        } else {
            out.push_str(&format!("\n    at {} ({pos})", code.name));
        }
    }
    out
}

pub(crate) fn primitive_to_string_v(v: &Val) -> String {
    match v {
        Val::Undefined | Val::Empty => "undefined".into(),
        Val::Null => "null".into(),
        Val::Bool(b) => b.to_string(),
        Val::Number(n) => number_to_string(*n),
        Val::SmallBigInt(n) => n.to_string(),
        Val::BigInt(b) => b.to_string(),
        Val::String(s) => s.to_string(),
        Val::Rope(r) => r.flatten().to_string(),
        Val::Symbol(_) => "Symbol()".into(),
        Val::Object(_) => "[object Object]".into(),
    }
}

/// `%` on numbers: integer fast path avoids libm `fmod` for common loop arithmetic.
#[inline]
pub(crate) fn js_rem(x: f64, y: f64) -> f64 {
    if x > 0.0
        && y > 0.0
        && x < 4_503_599_627_370_496.0
        && y < 4_503_599_627_370_496.0
        && x.fract() == 0.0
        && y.fract() == 0.0
    {
        return ((x as u64) % (y as u64)) as f64;
    }
    if x == 0.0 && y.is_finite() && y != 0.0 {
        return x;
    }
    if y != 0.0
        && x.is_finite()
        && y.is_finite()
        && x.abs() < 4_503_599_627_370_496.0
        && y.abs() < 4_503_599_627_370_496.0
        && x.fract() == 0.0
        && y.fract() == 0.0
    {
        let r = (x as i64) % (y as i64);
        return if r == 0 && x.is_sign_negative() { -0.0 } else { r as f64 };
    }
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
    // Normalise the referrer's own `.`/`..` segments too, so `./a.js` importing `./a.js`
    // resolves to `./a.js` (the cache key) and not `././a.js`.
    let mut segs: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                segs.pop();
            }
            other => segs.push(other),
        }
    }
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

/// Built-in methods are not constructors (ECMA-262 §18: "Built-in function objects that are
/// not identified as constructors do not implement [[Construct]]"). The prelude writes them
/// as plain `function` expressions, so after compiling it every function whose name does not
/// start with an upper-case letter (constructors such as `Iterator`, `AggregateError`) loses
/// [[Construct]] and therefore never gets a `prototype` property either.
fn mark_prelude_methods(code: &mut Rc<FunctionCode>) {
    let Some(c) = Rc::get_mut(code) else { return };
    for f in &mut c.functions {
        if let Some(inner) = Rc::get_mut(f)
            && !inner.is_class_constructor
            && !inner.name.starts_with(|ch: char| ch.is_ascii_uppercase())
        {
            inner.is_constructor = false;
        }
        mark_prelude_methods(f);
    }
}

/// The property key for a non-negative integer. Keys below 1024 are made once per thread
/// and shared (`obj[3]` on an object that is not an array then allocates nothing); larger
/// ones are written into a stack buffer and copied once.
fn index_key(n: u64) -> Rc<str> {
    const CACHED: usize = 1024;
    thread_local! {
        static KEYS: std::cell::RefCell<Vec<Option<Rc<str>>>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let write = |n: u64| -> Rc<str> {
        let mut buf = [0u8; 20];
        let mut at = buf.len();
        let mut v = n;
        loop {
            at -= 1;
            buf[at] = b'0' + (v % 10) as u8;
            v /= 10;
            if v == 0 {
                break;
            }
        }
        Rc::from(std::str::from_utf8(&buf[at..]).unwrap_or("0"))
    };
    if (n as usize) < CACHED {
        return KEYS.with(|k| {
            let mut k = k.borrow_mut();
            if k.is_empty() {
                k.resize(CACHED, None);
            }
            k[n as usize].get_or_insert_with(|| write(n)).clone()
        });
    }
    write(n)
}

/// A `typeof` result. The eight possible strings are made once per thread and shared, so
/// `typeof x` allocates nothing.
fn type_string(t: &'static str) -> Val {
    thread_local! {
        static NAMES: [Val; 8] =
            ["undefined", "object", "boolean", "number", "string", "function", "symbol", "bigint"].map(Val::str);
    }
    let i = match t {
        "undefined" => 0,
        "object" => 1,
        "boolean" => 2,
        "number" => 3,
        "string" => 4,
        "function" => 5,
        "symbol" => 6,
        "bigint" => 7,
        _ => return Val::str(t),
    };
    NAMES.with(|n| n[i].clone())
}

/// IsLooselyEqual without conversions, for the cases that need none: two values of the
/// same type compare as with `===`, and null or undefined equal only each other (there
/// is no [[IsHTMLDDA]] object). None means the full algorithm must run.
#[inline]
fn loose_eq_fast(a: &Val, b: &Val) -> Option<bool> {
    if std::mem::discriminant(a) == std::mem::discriminant(b) {
        return Some(val_strict_equals(a, b));
    }
    let an = matches!(a, Val::Undefined | Val::Null);
    let bn = matches!(b, Val::Undefined | Val::Null);
    (an || bn).then_some(an && bn)
}

/// A compiled classic script kept by [`compile_script_cached`].
struct CachedScript {
    hash: u64,
    name: Option<Rc<str>>,
    source: Rc<str>,
    code: Rc<FunctionCode>,
}

/// Scripts shorter than this compile in well under a millisecond; not worth keeping.
const SCRIPT_CACHE_MIN_BYTES: usize = 2048;
/// Source bytes the cache may hold (compiled code is a few times that, plus the bodies of
/// the functions that ran, which every copy shares).
const SCRIPT_CACHE_BUDGET_BYTES: usize = 6 << 20;
const SCRIPT_CACHE_MAX_ENTRIES: usize = 48;

/// Compiles a classic script, reusing an earlier compilation of the same source and name
/// on this thread (a code cache): a site's bundles are the same on every page of it and on
/// every reload, and parsing and compiling them was about half of a big page's script
/// time. Each run gets a `fresh_copy` with inline caches of its own; the lazily compiled
/// function bodies are shared. The least recently used entries go first.
/// Scripts at least this big are parsed lazily, the way browsers parse them: the bodies of
/// functions that are not called at once are read only for where they end (and the names
/// they mention), and parsed when first called. Big scripts are bundles, where most
/// functions never run during page load. Smaller scripts get the full parse, which reports
/// every syntax error up front.
pub(crate) const LAZY_PARSE_MIN_BYTES: usize = 128 * 1024;

/// Parses and compiles a page script, lazily when it is big (see [`LAZY_PARSE_MIN_BYTES`]).
/// If the lazy parse or its compile fails, the script gets the full parse, so a real
/// syntax error is reported the same way as for any script. A syntax error inside a lazily
/// parsed function body is thrown when that function is first called.
fn compile_page_script(src: &str, name: Option<&str>, source: Rc<str>) -> Result<Rc<FunctionCode>, String> {
    if src.len() >= LAZY_PARSE_MIN_BYTES
        && let Ok(program) = crate::parser::parse_script_skipping(src)
        && let Ok(code) = crate::compiler::compile_script_with_source(&program, name, Rc::clone(&source))
    {
        return Ok(code);
    }
    let program = crate::parser::parse_script(src).map_err(|e| e.to_string())?;
    crate::compiler::compile_script_with_source(&program, name, source).map_err(|e| format!("SyntaxError: {e}"))
}

fn compile_script_cached(src: &str, name: Option<&str>) -> Result<Rc<FunctionCode>, String> {
    use std::hash::{Hash, Hasher};
    thread_local! {
        static CACHE: std::cell::RefCell<Vec<CachedScript>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    if src.len() < SCRIPT_CACHE_MIN_BYTES {
        return Vm::precompile_script(src, name);
    }
    if src.len() > SCRIPT_CACHE_BUDGET_BYTES / 2 {
        return compile_page_script(src, name, Rc::from(src));
    }
    let mut h = std::collections::hash_map::DefaultHasher::new();
    src.hash(&mut h);
    name.hash(&mut h);
    let hash = h.finish();
    let hit = CACHE.with(|c| {
        let mut c = c.borrow_mut();
        let i = c.iter().position(|e| e.hash == hash && e.name.as_deref() == name && *e.source == *src)?;
        let e = c.remove(i);
        let code = e.code.fresh_copy();
        c.push(e);
        Some(code)
    });
    if let Some(code) = hit {
        return Ok(code);
    }
    let source: Rc<str> = Rc::from(src);
    let code = compile_page_script(src, name, Rc::clone(&source))?;
    let run = code.fresh_copy();
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        c.push(CachedScript { hash, name: name.map(Rc::from), source, code });
        let mut total: usize = c.iter().map(|e| e.source.len()).sum();
        while c.len() > SCRIPT_CACHE_MAX_ENTRIES || total > SCRIPT_CACHE_BUDGET_BYTES {
            total -= c[0].source.len();
            c.remove(0);
        }
    });
    Ok(run)
}

/// Property names and attributes of a [`Vm::new_host_object_with`] template.
type HostLayout = Vec<(&'static str, crate::heap::PropAttrs)>;

/// One own property of an object made by [`Vm::new_host_object_with`].
pub enum HostProp {
    /// A non-enumerable, writable, configurable data property.
    Hidden(Value),
    /// An enumerable, configurable accessor with these getter and setter.
    Accessor(Option<ObjRef>, Option<ObjRef>),
}
