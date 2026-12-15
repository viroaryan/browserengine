//! `SharedArrayBuffer` and the `Atomics` namespace (ECMA-262 §25.2, §25.4).
//!
//! priti12 runs one agent per `Vm`, so a shared buffer is never touched by another
//! thread while a script runs. The atomic operations are therefore plain reads and
//! writes on the buffer, and they keep the exact conversion, validation and ordering
//! steps the spec gives (which test262 checks closely).
//!
//! Waiting:
//! - `Atomics.wait` throws a TypeError unless the host said this agent may block
//!   ([`Vm::set_can_block`]); a browser main thread may not. A finite timeout sleeps and
//!   returns `"timed-out"`. An infinite wait returns `"timed-out"` at once, because no
//!   other agent exists that could ever notify this one, so blocking would hang forever.
//! - `Atomics.waitAsync` returns a promise that `Atomics.notify` resolves with `"ok"`,
//!   or that resolves with `"timed-out"` once its timeout passes and the host calls
//!   [`Vm::fire_expired_waiters`] (or [`Vm::run_jobs_and_waiters`]).

use std::rc::Rc;
use std::time::{Duration, Instant};

use crate::heap::*;
use crate::shared_memory::{BufData, SharedMemory, WaitToken};
use crate::numconv::{to_int32, to_integer_or_infinity};
use crate::typed_array::{arg, checked_block_len, getter, make_native, method, proto_from, read_typed_element, rel_index, to_index, to_index_full};
use crate::value::Val;
use crate::vm::Vm;

type R = Result<Val, Val>;

/// A pending `Atomics.waitAsync` waiter.
pub(crate) struct AsyncWaiter {
    pub(crate) buffer: ObjRef,
    pub(crate) memory: SharedMemory,
    pub(crate) token: WaitToken,
    pub(crate) promise: ObjRef,
    pub(crate) deadline: Option<Instant>,
}

/// Longest single sleep of a synchronous `Atomics.wait`, so a script can't freeze its
/// host for hours. Scripts that need longer waits loop.
const MAX_SYNC_WAIT: Duration = Duration::from_secs(60);

impl Vm {
    /// Whether `Atomics.wait` may block this agent. Off by default, as on a browser's
    /// main thread; a worker or a shell turns it on.
    pub fn set_can_block(&mut self, can_block: bool) {
        self.can_block = can_block;
    }

    /// Whether `Atomics.wait` may block this agent.
    pub fn can_block(&self) -> bool {
        self.can_block
    }

    /// When the earliest pending `Atomics.waitAsync` timeout ends, if any waiter has one.
    pub fn next_waiter_deadline(&self) -> Option<Instant> {
        self.async_waiters.iter().filter_map(|w| w.deadline).min()
    }

    /// Number of `Atomics.waitAsync` waiters still pending.
    pub fn pending_waiters(&self) -> usize {
        self.async_waiters.len()
    }

    /// Lets another thread end a blocked `Atomics.wait` of this agent by setting `flag`.
    pub fn set_interrupt(&mut self, flag: std::sync::Arc<std::sync::atomic::AtomicBool>) {
        self.interrupt = Some(flag);
    }

    /// Whether an agent other than this one holds `memory`, and so could notify it.
    /// `held` is how many handles this call site itself accounts for.
    fn shared_with_others(&self, memory: &SharedMemory, held: usize) -> bool {
        let own = self.async_waiters.iter().filter(|w| w.memory.same_block(memory)).count();
        memory.holders() > held + own
    }

    /// Resolves the `waitAsync` promises that some agent's `Atomics.notify` woke.
    pub(crate) fn settle_woken_waiters(&mut self) -> Result<usize, Val> {
        let mut woken = Vec::new();
        self.async_waiters.retain(|w| {
            let done = w.token.is_woken();
            if done {
                woken.push(w.promise);
            }
            !done
        });
        for p in &woken {
            self.resolve_promise_v(*p, Val::str("ok"))?;
        }
        Ok(woken.len())
    }

    /// Resolves every `Atomics.waitAsync` promise that another agent has notified, or
    /// whose timeout has passed, and returns how many. Run the job queue afterwards.
    pub fn fire_expired_waiters(&mut self) -> usize {
        let settled = self.settle_woken_waiters().unwrap_or(0);
        let now = Instant::now();
        let mut fired = Vec::new();
        self.async_waiters.retain(|w| {
            if w.deadline.is_some_and(|d| d <= now) {
                w.memory.cancel_waiter(&w.token);
                fired.push((w.promise, if w.token.is_woken() { "ok" } else { "timed-out" }));
                false
            } else {
                true
            }
        });
        for (p, outcome) in &fired {
            let _ = self.resolve_promise_v(*p, Val::str(outcome));
        }
        settled + fired.len()
    }

    /// Runs the job queue, then keeps waiting for `Atomics.waitAsync` waiters (and
    /// running the jobs they start) until none can settle or `budget` has passed.
    /// A waiter with no timeout on memory nothing else holds is left pending.
    pub fn run_jobs_and_waiters(&mut self, budget: Duration) -> Result<(), crate::Value> {
        let end = Instant::now() + budget;
        loop {
            self.run_jobs()?;
            if self.fire_expired_waiters() > 0 {
                continue;
            }
            // Each waiter counts once, so one reference here is its buffer's.
            let external = self.async_waiters.iter().any(|w| self.shared_with_others(&w.memory, 1));
            let next = self.next_waiter_deadline();
            let now = Instant::now();
            if now >= end || (!external && next.is_none_or(|n| n > end)) {
                return Ok(());
            }
            let until = next.unwrap_or(end).min(end);
            let nap = until.saturating_duration_since(now);
            std::thread::sleep(if external { nap.min(Duration::from_millis(1)) } else { nap });
        }
    }
}

// ---------------------------------------------------------------------------
// Installation

pub fn install(vm: &mut Vm) {
    install_shared_array_buffer(vm);
    install_atomics(vm);
}

fn install_shared_array_buffer(vm: &mut Vm) {
    let p = vm.realm.shared_array_buffer_proto;
    let c = make_native(vm, "SharedArrayBuffer", 1, sab_ctor, true);
    vm.realm.shared_array_buffer_ctor = c;
    vm.heap.insert_prop(c, Rc::from("prototype"), Property::frozen(Val::Object(p)));
    vm.define_hidden_v(p, "constructor", Val::Object(c));
    let g = vm.global;
    vm.define_hidden_v(g, "SharedArrayBuffer", Val::Object(c));

    let species = vm.realm.sym_species;
    let sp = make_native(vm, "get [Symbol.species]", 0, crate::builtins::species_identity, false);
    vm.define_sym_accessor(c, species, Some(sp), None, false);

    getter(vm, p, "byteLength", sab_byte_length);
    getter(vm, p, "growable", sab_growable);
    getter(vm, p, "maxByteLength", sab_max_byte_length);
    method(vm, p, "grow", 1, sab_grow);
    method(vm, p, "slice", 2, sab_slice);
    let tag = vm.realm.sym_to_string_tag;
    vm.heap.get_mut(p).insert_sym(
        tag,
        Property { slot: Slot::Data(Val::str("SharedArrayBuffer")), enumerable: false, writable: false, configurable: true },
    );
}

fn install_atomics(vm: &mut Vm) {
    let obj_proto = vm.realm.object_proto;
    let a = vm.heap.alloc(Object::new(Some(obj_proto), ObjectKind::Ordinary));
    let fns: &[(&str, u32, NativeFn)] = &[
        ("add", 3, atomics_add),
        ("and", 3, atomics_and),
        ("compareExchange", 4, atomics_compare_exchange),
        ("exchange", 3, atomics_exchange),
        ("isLockFree", 1, atomics_is_lock_free),
        ("load", 2, atomics_load),
        ("or", 3, atomics_or),
        ("store", 3, atomics_store),
        ("sub", 3, atomics_sub),
        ("wait", 4, atomics_wait),
        ("waitAsync", 4, atomics_wait_async),
        ("notify", 3, atomics_notify),
        ("xor", 3, atomics_xor),
        ("pause", 0, atomics_pause),
    ];
    for &(name, len, f) in fns {
        method(vm, a, name, len, f);
    }
    let tag = vm.realm.sym_to_string_tag;
    vm.heap.get_mut(a).insert_sym(
        tag,
        Property { slot: Slot::Data(Val::str("Atomics")), enumerable: false, writable: false, configurable: true },
    );
    let g = vm.global;
    vm.define_hidden_v(g, "Atomics", Val::Object(a));
}

// ---------------------------------------------------------------------------
// SharedArrayBuffer

fn sab_ctor(vm: &mut Vm, _this: Val, args: &[Val], nt: Option<ObjRef>) -> R {
    if nt.is_none() {
        return Err(vm.type_error_v("Constructor SharedArrayBuffer requires 'new'"));
    }
    let len = to_index_full(vm, &arg(args, 0))?;
    let opts = arg(args, 1);
    let max = if matches!(opts, Val::Object(_)) {
        let max_v = vm.get_v(&opts, "maxByteLength")?;
        if max_v.is_undefined() { None } else { Some(to_index_full(vm, &max_v)?) }
    } else {
        None
    };
    if let Some(m) = max
        && len > m
    {
        return Err(vm.range_error_v("Invalid SharedArrayBuffer maxByteLength"));
    }
    let proto = proto_from(vm, nt, vm.realm.shared_array_buffer_proto)?;
    let len = checked_block_len(vm, len)?;
    let max_byte_length = match max {
        Some(m) => Some(checked_block_len(vm, m)?),
        None => None,
    };
    let o = vm.heap.alloc(Object::new(
        Some(proto),
        ObjectKind::ArrayBuffer { data: BufData::Shared(SharedMemory::new(vec![0u8; len])), detached: false, max_byte_length, shared: true, immutable: false },
    ));
    Ok(Val::Object(o))
}

fn this_sab(vm: &mut Vm, this: &Val, what: &str) -> Result<ObjRef, Val> {
    if let Val::Object(o) = this
        && matches!(vm.heap.get(*o).kind, ObjectKind::ArrayBuffer { shared: true, .. })
    {
        return Ok(*o);
    }
    Err(vm.type_error_v(&format!("Method SharedArrayBuffer.prototype.{what} called on incompatible receiver")))
}

fn sab_parts(vm: &Vm, o: ObjRef) -> (usize, Option<usize>) {
    match &vm.heap.get(o).kind {
        ObjectKind::ArrayBuffer { data, max_byte_length, .. } => (data.len(), *max_byte_length),
        _ => (0, None),
    }
}

fn sab_byte_length(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_sab(vm, &this, "byteLength")?;
    Ok(Val::Number(sab_parts(vm, o).0 as f64))
}

fn sab_growable(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_sab(vm, &this, "growable")?;
    Ok(Val::Bool(sab_parts(vm, o).1.is_some()))
}

fn sab_max_byte_length(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_sab(vm, &this, "maxByteLength")?;
    let (len, max) = sab_parts(vm, o);
    Ok(Val::Number(max.unwrap_or(len) as f64))
}

fn sab_grow(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    // RequireInternalSlot([[ArrayBufferMaxByteLength]]) comes before the shared check.
    let o = match &this {
        Val::Object(o) if matches!(vm.heap.get(*o).kind, ObjectKind::ArrayBuffer { max_byte_length: Some(_), .. }) => *o,
        _ => return Err(vm.type_error_v("Method SharedArrayBuffer.prototype.grow called on incompatible receiver")),
    };
    let o = this_sab(vm, &Val::Object(o), "grow")?;
    let new_len = to_index(vm, &arg(args, 0))?;
    let (len, max) = sab_parts(vm, o);
    let max = max.unwrap_or(len);
    if new_len < len || new_len > max {
        return Err(vm.range_error_v("Invalid length parameter for SharedArrayBuffer.prototype.grow"));
    }
    if let ObjectKind::ArrayBuffer { data, .. } = &mut vm.heap.get_mut(o).kind {
        data.bytes_mut().resize(new_len, 0);
    }
    Ok(Val::Undefined)
}

fn sab_slice(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_sab(vm, &this, "slice")?;
    let len = sab_parts(vm, o).0;
    let start = if arg(args, 0).is_undefined() { 0 } else { rel_index(vm.to_number_v(&arg(args, 0))?, len) };
    let end = if arg(args, 1).is_undefined() { len } else { rel_index(vm.to_number_v(&arg(args, 1))?, len) };
    let new_len = end.saturating_sub(start);
    let default = Val::Object(vm.realm.shared_array_buffer_ctor);
    let ctor = vm.species_constructor_v(&this, default.clone())?;
    let out = if crate::value::val_same_value_zero(&ctor, &default) {
        let proto = vm.realm.shared_array_buffer_proto;
        vm.heap.alloc(Object::new(
            Some(proto),
            ObjectKind::ArrayBuffer { data: BufData::Shared(SharedMemory::new(vec![0u8; new_len])), detached: false, max_byte_length: None, shared: true, immutable: false },
        ))
    } else {
        let made = vm.construct_v(&ctor, &[Val::Number(new_len as f64)])?;
        let n = match made {
            Val::Object(n) if matches!(vm.heap.get(n).kind, ObjectKind::ArrayBuffer { shared: true, .. }) => n,
            _ => return Err(vm.type_error_v("SharedArrayBuffer species constructor did not return a SharedArrayBuffer")),
        };
        if n == o {
            return Err(vm.type_error_v("SharedArrayBuffer species constructor returned the same buffer"));
        }
        if sab_parts(vm, n).0 < new_len {
            return Err(vm.type_error_v("SharedArrayBuffer species constructor returned a buffer that is too small"));
        }
        n
    };
    let src: Vec<u8> = match &vm.heap.get(o).kind {
        // One guard at a time: `len` locks the same block as `bytes`.
        ObjectKind::ArrayBuffer { data, .. } => {
            let have = data.len();
            if start < have { data.bytes()[start..(start + new_len).min(have)].to_vec() } else { Vec::new() }
        }
        _ => Vec::new(),
    };
    if let ObjectKind::ArrayBuffer { data, .. } = &mut vm.heap.get_mut(out).kind {
        data.bytes_mut()[..src.len()].copy_from_slice(&src);
    }
    Ok(Val::Object(out))
}

// ---------------------------------------------------------------------------
// Validation (§25.4.3)

/// A validated integer typed array: the view, its element kind, buffer and offset.
#[derive(Clone, Copy)]
struct IntTa {
    ta: ObjRef,
    kind: TypedArrayKind,
    buffer: ObjRef,
    byte_offset: usize,
    len: usize,
}

/// ValidateIntegerTypedArray(typedArray, waitable).
fn validate_integer_ta(vm: &mut Vm, v: &Val, waitable: bool) -> Result<IntTa, Val> {
    let Val::Object(o) = v else {
        return Err(vm.type_error_v("Atomics operation requires an integer TypedArray"));
    };
    let ObjectKind::TypedArray { kind, buffer, byte_offset, length } = vm.heap.get(*o).kind else {
        return Err(vm.type_error_v("Atomics operation requires an integer TypedArray"));
    };
    let len = vm
        .typed_array_len(kind, buffer, byte_offset, length)
        .ok_or_else(|| vm.type_error_v("TypedArray buffer is detached or out of bounds"))?;
    let ok = if waitable {
        matches!(kind, TypedArrayKind::Int32 | TypedArrayKind::BigInt64)
    } else {
        !matches!(
            kind,
            TypedArrayKind::Float16 | TypedArrayKind::Float32 | TypedArrayKind::Float64 | TypedArrayKind::Uint8Clamped
        )
    };
    if !ok {
        let msg = if waitable {
            "Atomics wait/notify requires an Int32Array or BigInt64Array"
        } else {
            "Atomics operation requires an integer TypedArray"
        };
        return Err(vm.type_error_v(msg));
    }
    Ok(IntTa { ta: *o, kind, buffer, byte_offset, len })
}

/// ValidateIntegerTypedArray with write access: refuses a view of an immutable buffer
/// before the index or value is read.
fn validate_integer_ta_writable(vm: &mut Vm, v: &Val) -> Result<IntTa, Val> {
    let t = validate_integer_ta(vm, v, false)?;
    if vm.buffer_is_immutable(t.buffer) {
        return Err(vm.type_error_v("Atomics cannot modify a typed array backed by an immutable ArrayBuffer"));
    }
    Ok(t)
}

/// ValidateAtomicAccess: the byte index in the buffer of element `index`.
fn validate_atomic_access(vm: &mut Vm, t: &IntTa, index: &Val) -> Result<usize, Val> {
    let i = to_index(vm, index)?;
    if i >= t.len {
        return Err(vm.range_error_v("Atomics access index out of range"));
    }
    Ok(i * t.kind.bytes_per_element() + t.byte_offset)
}

/// RevalidateAtomicAccess: the view may have been detached or shrunk by a conversion.
fn revalidate(vm: &mut Vm, t: &IntTa, byte_index: usize) -> Result<(), Val> {
    let ObjectKind::TypedArray { kind, buffer, byte_offset, length } = vm.heap.get(t.ta).kind else {
        return Err(vm.type_error_v("Atomics operation requires an integer TypedArray"));
    };
    if vm.typed_array_len(kind, buffer, byte_offset, length).is_none() {
        return Err(vm.type_error_v("TypedArray buffer is detached or out of bounds"));
    }
    let buf_len = match &vm.heap.get(buffer).kind {
        ObjectKind::ArrayBuffer { data, .. } => data.len(),
        _ => 0,
    };
    if byte_index + kind.bytes_per_element() > buf_len {
        return Err(vm.range_error_v("Atomics access index out of range"));
    }
    Ok(())
}

fn is_bigint_kind(kind: TypedArrayKind) -> bool {
    matches!(kind, TypedArrayKind::BigInt64 | TypedArrayKind::BigUint64)
}

/// Converts `v` for a store into `kind`: the raw element bits, and the value that
/// `Atomics.store` returns (the converted number or BigInt).
fn to_raw(vm: &mut Vm, kind: TypedArrayKind, v: &Val) -> Result<(u64, Val), Val> {
    if is_bigint_kind(kind) {
        let bi = vm.to_bigint_v(v)?;
        let bits = bi.to_u64_wrapping();
        Ok((bits, Val::from_bigint_rc(bi)))
    } else {
        let n = to_integer_or_infinity(vm.to_number_v(v)?);
        let bits = u64::from(to_int32(n) as u32) & width_mask(kind);
        Ok((bits, Val::Number(n)))
    }
}

fn width_mask(kind: TypedArrayKind) -> u64 {
    match kind.bytes_per_element() {
        1 => 0xff,
        2 => 0xffff,
        4 => 0xffff_ffff,
        _ => u64::MAX,
    }
}

fn bits_at(data: &[u8], byte_index: usize, bpe: usize) -> u64 {
    let Some(bytes) = data.get(byte_index..byte_index + bpe) else { return 0 };
    let mut b = [0u8; 8];
    if cfg!(target_endian = "big") {
        b[8 - bpe..].copy_from_slice(bytes);
        u64::from_be_bytes(b)
    } else {
        b[..bpe].copy_from_slice(bytes);
        u64::from_le_bytes(b)
    }
}

fn put_bits(data: &mut [u8], byte_index: usize, bpe: usize, bits: u64) {
    let Some(dst) = data.get_mut(byte_index..byte_index + bpe) else { return };
    if cfg!(target_endian = "big") {
        dst.copy_from_slice(&bits.to_be_bytes()[8 - bpe..]);
    } else {
        dst.copy_from_slice(&bits.to_le_bytes()[..bpe]);
    }
}

fn write_bits(vm: &mut Vm, buffer: ObjRef, byte_index: usize, bpe: usize, bits: u64) {
    let ObjectKind::ArrayBuffer { data, .. } = &mut vm.heap.get_mut(buffer).kind else { return };
    put_bits(&mut data.bytes_mut(), byte_index, bpe, bits);
}

/// Reads an element and stores what `change` returns for it (nothing for `None`), as
/// one step that no other agent can interleave with. Returns the old bits.
fn update_bits(vm: &mut Vm, buffer: ObjRef, byte_index: usize, bpe: usize, change: impl FnOnce(u64) -> Option<u64>) -> u64 {
    let ObjectKind::ArrayBuffer { data, .. } = &mut vm.heap.get_mut(buffer).kind else { return 0 };
    let mut bytes = data.bytes_mut();
    let old = bits_at(&bytes, byte_index, bpe);
    if let Some(new) = change(old) {
        put_bits(&mut bytes, byte_index, bpe, new);
    }
    old
}

/// The JS value of an integer element's raw bits.
fn element_value(kind: TypedArrayKind, bits: u64) -> Val {
    match kind {
        TypedArrayKind::Int8 => Val::Number(f64::from(bits as u8 as i8)),
        TypedArrayKind::Int16 => Val::Number(f64::from(bits as u16 as i16)),
        TypedArrayKind::Int32 => Val::Number(f64::from(bits as u32 as i32)),
        TypedArrayKind::BigInt64 => Val::SmallBigInt(bits as i64),
        TypedArrayKind::BigUint64 => Val::from_bigint(crate::bigint::BigInt::from_u64(bits)),
        _ => Val::Number(bits as f64),
    }
}

fn element_at(vm: &Vm, t: &IntTa, byte_index: usize) -> Val {
    read_typed_element(vm, t.kind, t.buffer, byte_index, 0)
}

// ---------------------------------------------------------------------------
// Read-modify-write operations

#[derive(Clone, Copy)]
enum Rmw {
    Add,
    Sub,
    And,
    Or,
    Xor,
    Exchange,
}

fn atomic_rmw(vm: &mut Vm, args: &[Val], op: Rmw) -> R {
    let t = validate_integer_ta_writable(vm, &arg(args, 0))?;
    let byte_index = validate_atomic_access(vm, &t, &arg(args, 1))?;
    let (v, _) = to_raw(vm, t.kind, &arg(args, 2))?;
    revalidate(vm, &t, byte_index)?;
    let mask = width_mask(t.kind);
    let old = update_bits(vm, t.buffer, byte_index, t.kind.bytes_per_element(), |cur| {
        Some(match op {
            Rmw::Add => cur.wrapping_add(v),
            Rmw::Sub => cur.wrapping_sub(v),
            Rmw::And => cur & v,
            Rmw::Or => cur | v,
            Rmw::Xor => cur ^ v,
            Rmw::Exchange => v,
        } & mask)
    });
    Ok(element_value(t.kind, old))
}

fn atomics_add(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    atomic_rmw(vm, args, Rmw::Add)
}

fn atomics_sub(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    atomic_rmw(vm, args, Rmw::Sub)
}

fn atomics_and(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    atomic_rmw(vm, args, Rmw::And)
}

fn atomics_or(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    atomic_rmw(vm, args, Rmw::Or)
}

fn atomics_xor(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    atomic_rmw(vm, args, Rmw::Xor)
}

fn atomics_exchange(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    atomic_rmw(vm, args, Rmw::Exchange)
}

fn atomics_compare_exchange(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let t = validate_integer_ta_writable(vm, &arg(args, 0))?;
    let byte_index = validate_atomic_access(vm, &t, &arg(args, 1))?;
    let (expected, _) = to_raw(vm, t.kind, &arg(args, 2))?;
    let (replacement, _) = to_raw(vm, t.kind, &arg(args, 3))?;
    revalidate(vm, &t, byte_index)?;
    let old = update_bits(vm, t.buffer, byte_index, t.kind.bytes_per_element(), |cur| {
        (cur == expected).then_some(replacement)
    });
    Ok(element_value(t.kind, old))
}

fn atomics_load(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let t = validate_integer_ta(vm, &arg(args, 0), false)?;
    let byte_index = validate_atomic_access(vm, &t, &arg(args, 1))?;
    revalidate(vm, &t, byte_index)?;
    Ok(element_at(vm, &t, byte_index))
}

fn atomics_store(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let t = validate_integer_ta_writable(vm, &arg(args, 0))?;
    let byte_index = validate_atomic_access(vm, &t, &arg(args, 1))?;
    let (bits, ret) = to_raw(vm, t.kind, &arg(args, 2))?;
    revalidate(vm, &t, byte_index)?;
    write_bits(vm, t.buffer, byte_index, t.kind.bytes_per_element(), bits);
    Ok(ret)
}

fn atomics_is_lock_free(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let n = to_integer_or_infinity(vm.to_number_v(&arg(args, 0))?);
    Ok(Val::Bool(n == 1.0 || n == 2.0 || n == 4.0 || n == 8.0))
}

fn atomics_pause(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    match arg(args, 0) {
        Val::Undefined => {}
        Val::Number(n) if n.is_finite() && n.trunc() == n => {}
        _ => return Err(vm.type_error_v("Atomics.pause argument must be undefined or an integral Number")),
    }
    std::hint::spin_loop();
    Ok(Val::Undefined)
}

// ---------------------------------------------------------------------------
// wait / waitAsync / notify

fn is_shared(vm: &Vm, buffer: ObjRef) -> bool {
    matches!(vm.heap.get(buffer).kind, ObjectKind::ArrayBuffer { shared: true, .. })
}

/// DoWait(mode, typedArray, index, value, timeout) (§25.4.3.14).
fn do_wait(vm: &mut Vm, args: &[Val], is_async: bool) -> R {
    let t = validate_integer_ta(vm, &arg(args, 0), true)?;
    if !is_shared(vm, t.buffer) {
        return Err(vm.type_error_v("Atomics wait requires a shared typed array"));
    }
    let byte_index = validate_atomic_access(vm, &t, &arg(args, 1))?;
    let expected = if t.kind == TypedArrayKind::BigInt64 {
        vm.to_bigint_v(&arg(args, 2))?.to_u64_wrapping()
    } else {
        u64::from(to_int32(vm.to_number_v(&arg(args, 2))?) as u32)
    };
    let q = vm.to_number_v(&arg(args, 3))?;
    let timeout_ms = if q.is_nan() || q == f64::INFINITY {
        f64::INFINITY
    } else if q == f64::NEG_INFINITY {
        0.0
    } else {
        q.max(0.0)
    };
    if !is_async && !vm.can_block {
        return Err(vm.type_error_v("Atomics.wait cannot be called in this context"));
    }
    let bpe = t.kind.bytes_per_element();
    let Some(memory) = shared_memory_of(vm, t.buffer) else {
        return Err(vm.type_error_v("Atomics wait requires a shared typed array"));
    };
    // Comparing the value and joining the wait list are one step.
    let Some(token) = memory.enqueue_waiter(byte_index, |data| bits_at(data, byte_index, bpe) == expected) else {
        return Ok(wait_result(vm, is_async, Val::str("not-equal")));
    };
    let deadline = timeout_ms
        .is_finite()
        .then(|| Instant::now() + Duration::from_secs_f64((timeout_ms / 1000.0).min(1e9)));
    if !is_async {
        // An unbounded wait that nothing else could ever end is given up at once.
        // (The buffer and `memory` are this agent's own two holders.)
        let limit = Instant::now() + MAX_SYNC_WAIT;
        let deadline = match deadline {
            Some(d) => d.min(limit),
            None if vm.shared_with_others(&memory, 2) => limit,
            None => Instant::now(),
        };
        let woken = memory.block_on(&token, deadline, vm.interrupt.as_deref());
        return Ok(Val::str(if woken { "ok" } else { "timed-out" }));
    }
    if timeout_ms == 0.0 {
        memory.cancel_waiter(&token);
        return Ok(wait_result(vm, true, Val::str("timed-out")));
    }
    let promise = vm.new_promise(None);
    vm.async_waiters.push(AsyncWaiter { buffer: t.buffer, memory, token, promise, deadline });
    Ok(result_record(vm, true, Val::Object(promise)))
}

fn shared_memory_of(vm: &Vm, buffer: ObjRef) -> Option<SharedMemory> {
    match &vm.heap.get(buffer).kind {
        ObjectKind::ArrayBuffer { data: BufData::Shared(memory), .. } => Some(memory.clone()),
        _ => None,
    }
}

/// The value `Atomics.wait` returns, or the `{ async: false, value }` record of
/// `Atomics.waitAsync` when it settles at once.
fn wait_result(vm: &mut Vm, is_async: bool, value: Val) -> Val {
    if !is_async {
        return value;
    }
    result_record(vm, false, value)
}

/// `{ async, value }`, a fresh ordinary object with two plain data properties.
fn result_record(vm: &mut Vm, is_async: bool, value: Val) -> Val {
    let proto = vm.realm.object_proto;
    let o = vm.heap.alloc(Object::new(Some(proto), ObjectKind::Ordinary));
    let data = |v| Property { slot: Slot::Data(v), enumerable: true, writable: true, configurable: true };
    vm.heap.insert_prop(o, Rc::from("async"), data(Val::Bool(is_async)));
    vm.heap.insert_prop(o, Rc::from("value"), data(value));
    Val::Object(o)
}

fn atomics_wait(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    do_wait(vm, args, false)
}

fn atomics_wait_async(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    do_wait(vm, args, true)
}

fn atomics_notify(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let t = validate_integer_ta(vm, &arg(args, 0), true)?;
    let byte_index = validate_atomic_access(vm, &t, &arg(args, 1))?;
    let count = arg(args, 2);
    let c = if count.is_undefined() {
        f64::INFINITY
    } else {
        to_integer_or_infinity(vm.to_number_v(&count)?).max(0.0)
    };
    let Some(memory) = shared_memory_of(vm, t.buffer) else {
        return Ok(Val::Number(0.0));
    };
    let woken = memory.notify(byte_index, c);
    // This agent's own `waitAsync` promises resolve now; other agents see their token.
    vm.settle_woken_waiters()?;
    Ok(Val::Number(woken as f64))
}
