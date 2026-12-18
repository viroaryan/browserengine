//! `ArrayBuffer`, `DataView`, and all 11 ECMAScript `TypedArray` views.
//!
//! Pure Rust (`#![forbid(unsafe_code)]`), backed by `ObjectKind::ArrayBuffer`.

use std::rc::Rc;

use crate::bigint::BigInt;
use crate::heap::*;
use crate::shared_memory::BufData;
use crate::numconv::{to_int32, to_uint32};
use crate::value::Val;
use crate::vm::Vm;

type R = Result<Val, Val>;

/// Cap single buffer allocation at 256 MiB to guard against untrusted OOM scripts.
pub(crate) const MAX_BUFFER_BYTES: usize = 256 * 1024 * 1024;

pub(crate) fn arg(args: &[Val], i: usize) -> Val {
    args.get(i).cloned().unwrap_or(Val::Undefined)
}

pub(crate) fn make_native(vm: &mut Vm, name: &str, len: u32, f: NativeFn, ctor: bool) -> ObjRef {
    let o = vm.heap.alloc(Object::new(Some(vm.realm.function_proto), ObjectKind::Native { f, ctor }));
    let ro = |v| Property { slot: Slot::Data(v), enumerable: false, writable: false, configurable: true };
    vm.heap.insert_prop(o, Rc::from("length"), ro(Val::Number(len as f64)));
    vm.heap.insert_prop(o, Rc::from("name"), ro(Val::str(name)));
    o
}

pub(crate) fn method(vm: &mut Vm, target: ObjRef, name: &str, len: u32, f: NativeFn) {
    let m = make_native(vm, name, len, f, false);
    vm.define_hidden_v(target, name, Val::Object(m));
}

pub(crate) fn getter(vm: &mut Vm, target: ObjRef, name: &str, f: NativeFn) {
    let g = make_native(vm, &format!("get {name}"), 0, f, false);
    vm.heap.insert_prop(
        target,
        Rc::from(name),
        Property { slot: Slot::Accessor { get: Some(g), set: None }, enumerable: false, writable: false, configurable: true },
    );
}

pub(crate) fn proto_from(vm: &mut Vm, nt: Option<ObjRef>, default: ObjRef) -> Result<ObjRef, Val> {
    let Some(n) = nt else { return Ok(default) };
    match vm.get_v(&Val::Object(n), "prototype")? {
        Val::Object(p) => Ok(p),
        _ => vm.intrinsic_in_realm_of(n, default),
    }
}

pub(crate) fn to_index(vm: &mut Vm, v: &Val) -> Result<usize, Val> {
    if v.is_undefined() {
        return Ok(0);
    }
    // ToIndex: ToIntegerOrInfinity first, so -0.9 is index 0.
    let n = vm.to_number_v(v)?.trunc();
    if n.is_nan() || n == 0.0 {
        return Ok(0);
    }
    if !n.is_finite() || n < 0.0 || n > (MAX_BUFFER_BYTES as f64) {
        return Err(vm.range_error_v("Invalid typed array / ArrayBuffer length or offset"));
    }
    Ok(n.trunc() as usize)
}

/// ToIndex up to 2^53 - 1, for byte lengths that are checked against
/// [`MAX_BUFFER_BYTES`] only when the buffer's data block is created (after its
/// prototype was read, as AllocateArrayBuffer orders it).
pub(crate) fn to_index_full(vm: &mut Vm, v: &Val) -> Result<f64, Val> {
    if v.is_undefined() {
        return Ok(0.0);
    }
    let n = vm.to_number_v(v)?.trunc();
    if n.is_nan() || n == 0.0 {
        return Ok(0.0);
    }
    if !n.is_finite() || n < 0.0 || n > 9_007_199_254_740_991.0 {
        return Err(vm.range_error_v("Invalid typed array / ArrayBuffer length or offset"));
    }
    Ok(n)
}

/// CreateByteDataBlock's allocation check.
pub(crate) fn checked_block_len(vm: &mut Vm, n: f64) -> Result<usize, Val> {
    if n > MAX_BUFFER_BYTES as f64 {
        return Err(vm.range_error_v("Array buffer allocation failed"));
    }
    Ok(n as usize)
}

pub(crate) fn rel_index(idx: f64, len: usize) -> usize {
    // ToIntegerOrInfinity first: NaN and -0.6 both mean 0.
    let i = crate::numconv::to_integer_or_infinity(idx);
    let l = len as f64;
    if i < 0.0 { (l + i).max(0.0) as usize } else { i.min(l) as usize }
}

// ---------------------------------------------------------------------------
// Element read / write primitives (used by both TypedArray methods and VM indexing)

#[inline]
pub(crate) fn read_typed_element(vm: &Vm, kind: TypedArrayKind, buffer: ObjRef, byte_offset: usize, index: usize) -> Val {
    let ObjectKind::ArrayBuffer { data, detached, .. } = &vm.heap.get(buffer).kind else {
        return Val::Undefined;
    };
    if *detached {
        return Val::Undefined;
    }
    let bpe = kind.bytes_per_element();
    let start = byte_offset + index * bpe;
    let all = data.bytes(); let Some(bytes) = all.get(start..start + bpe) else {
        return Val::Undefined;
    };
    match kind {
        TypedArrayKind::Int8 => Val::Number((bytes[0] as i8) as f64),
        TypedArrayKind::Uint8 | TypedArrayKind::Uint8Clamped => Val::Number(bytes[0] as f64),
        TypedArrayKind::Int16 => Val::Number(i16::from_ne_bytes([bytes[0], bytes[1]]) as f64),
        TypedArrayKind::Uint16 => Val::Number(u16::from_ne_bytes([bytes[0], bytes[1]]) as f64),
        TypedArrayKind::Int32 => Val::Number(i32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f64),
        TypedArrayKind::Uint32 => Val::Number(u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f64),
        TypedArrayKind::Float16 => Val::Number(crate::numconv::f16_bits_to_f64(u16::from_ne_bytes([bytes[0], bytes[1]]))),
        TypedArrayKind::Float32 => Val::Number(f32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f64),
        TypedArrayKind::Float64 => {
            let arr: [u8; 8] = bytes.try_into().expect("8 bytes");
            Val::Number(f64::from_ne_bytes(arr))
        }
        TypedArrayKind::BigInt64 => {
            let arr: [u8; 8] = bytes.try_into().expect("8 bytes");
            Val::SmallBigInt(i64::from_ne_bytes(arr))
        }
        TypedArrayKind::BigUint64 => {
            let arr: [u8; 8] = bytes.try_into().expect("8 bytes");
            Val::from_bigint(BigInt::from_u64(u64::from_ne_bytes(arr)))
        }
    }
}

fn clamp_u8(n: f64) -> u8 {
    if n.is_nan() || n <= 0.0 {
        return 0;
    }
    if n >= 255.0 {
        return 255;
    }
    // Round half to even (ECMAScript ToUint8Clamp).
    let f = n.floor();
    let diff = n - f;
    if diff < 0.5 {
        f as u8
    } else if diff > 0.5 || (f as u32) & 1 == 1 {
        (f + 1.0) as u8
    } else {
        f as u8
    }
}

/// Converts `val` to the raw bytes of a `kind` element (ToNumber / ToBigInt and the
/// element type's conversion). Runs script (`valueOf`), so call it before touching the buffer.
pub(crate) fn encode_typed_value(vm: &mut Vm, kind: TypedArrayKind, val: &Val) -> Result<[u8; 8], Val> {
    let mut encoded = [0u8; 8];
    match (kind, val) {
        (TypedArrayKind::Int8, Val::Number(n)) => encoded[0] = (to_int32(*n) as i8) as u8,
        (TypedArrayKind::Uint8, Val::Number(n)) => encoded[0] = to_uint32(*n) as u8,
        (TypedArrayKind::Uint8Clamped, Val::Number(n)) => encoded[0] = clamp_u8(*n),
        (TypedArrayKind::Int16, Val::Number(n)) => encoded[..2].copy_from_slice(&(to_int32(*n) as i16).to_ne_bytes()),
        (TypedArrayKind::Uint16, Val::Number(n)) => encoded[..2].copy_from_slice(&(to_uint32(*n) as u16).to_ne_bytes()),
        (TypedArrayKind::Int32, Val::Number(n)) => encoded[..4].copy_from_slice(&to_int32(*n).to_ne_bytes()),
        (TypedArrayKind::Uint32, Val::Number(n)) => encoded[..4].copy_from_slice(&to_uint32(*n).to_ne_bytes()),
        (TypedArrayKind::Float16, Val::Number(n)) => {
            encoded[..2].copy_from_slice(&crate::numconv::f64_to_f16_bits(*n).to_ne_bytes())
        }
        (TypedArrayKind::Float32, Val::Number(n)) => encoded[..4].copy_from_slice(&(*n as f32).to_ne_bytes()),
        (TypedArrayKind::Float64, Val::Number(n)) => encoded[..8].copy_from_slice(&n.to_ne_bytes()),
        (TypedArrayKind::BigInt64, _) => {
            let bi = vm.to_bigint_v(val)?;
            encoded[..8].copy_from_slice(&bi.to_i64_wrapping().to_ne_bytes());
        }
        (TypedArrayKind::BigUint64, _) => {
            let bi = vm.to_bigint_v(val)?;
            encoded[..8].copy_from_slice(&bi.to_u64_wrapping().to_ne_bytes());
        }
        (_, _) => {
            let n = vm.to_number_v(val)?;
            return encode_typed_value(vm, kind, &Val::Number(n));
        }
    }
    Ok(encoded)
}

/// Writes already-encoded element bytes at `byte_index`, if the buffer still holds them.
#[inline]
pub(crate) fn store_typed_bytes(vm: &mut Vm, buffer: ObjRef, byte_index: usize, bytes: &[u8]) {
    if let ObjectKind::ArrayBuffer { data, detached, .. } = &mut vm.heap.get_mut(buffer).kind
        && !*detached
        && let Some(dst) = data.bytes_mut().get_mut(byte_index..byte_index + bytes.len())
    {
        dst.copy_from_slice(bytes);
    }
}

#[inline]
pub(crate) fn write_typed_element(
    vm: &mut Vm,
    kind: TypedArrayKind,
    buffer: ObjRef,
    byte_offset: usize,
    index: usize,
    val: &Val,
) -> Result<(), Val> {
    // Coerce BEFORE borrowing buffer mutably (coercion can run JS code / valueOf).
    let encoded = encode_typed_value(vm, kind, val)?;
    let bpe = kind.bytes_per_element();
    store_typed_bytes(vm, buffer, byte_offset + index * bpe, &encoded[..bpe]);
    Ok(())
}

// ---------------------------------------------------------------------------
// Installation

pub fn install(vm: &mut Vm) {
    install_array_buffer(vm);
    install_data_view(vm);
    install_typed_arrays(vm);
    crate::base64::install(vm);
}

fn install_array_buffer(vm: &mut Vm) {
    let p = vm.realm.array_buffer_proto;
    let c = make_native(vm, "ArrayBuffer", 1, ab_ctor, true);
    vm.realm.array_buffer_ctor = c;
    vm.heap.insert_prop(c, Rc::from("prototype"), Property::frozen(Val::Object(p)));
    vm.define_hidden_v(p, "constructor", Val::Object(c));
    let g = vm.global;
    vm.define_hidden_v(g, "ArrayBuffer", Val::Object(c));

    method(vm, c, "isView", 1, ab_is_view);
    let species = vm.realm.sym_species;
    if vm.heap.get(c).get_sym(species).is_none() {
        let sp = make_native(vm, "get [Symbol.species]", 0, crate::builtins::species_identity, false);
        vm.define_sym_accessor(c, species, Some(sp), None, false);
    }
    getter(vm, p, "byteLength", ab_byte_length);
    getter(vm, p, "detached", ab_detached);
    getter(vm, p, "resizable", ab_resizable);
    getter(vm, p, "maxByteLength", ab_max_byte_length);
    method(vm, p, "resize", 1, ab_resize);
    method(vm, p, "slice", 2, ab_slice);
    method(vm, p, "transfer", 0, ab_transfer);
    method(vm, p, "transferToFixedLength", 0, ab_transfer_to_fixed_length);
    getter(vm, p, "immutable", ab_immutable);
    method(vm, p, "transferToImmutable", 0, ab_transfer_to_immutable);
    method(vm, p, "sliceToImmutable", 2, ab_slice_to_immutable);
    let tag_sym = vm.realm.sym_to_string_tag;
    vm.heap.get_mut(p).insert_sym(
        tag_sym,
        Property { slot: Slot::Data(Val::str("ArrayBuffer")), enumerable: false, writable: false, configurable: true },
    );
}

fn ab_ctor(vm: &mut Vm, _this: Val, args: &[Val], nt: Option<ObjRef>) -> R {
    if nt.is_none() {
        return Err(vm.type_error_v("Constructor ArrayBuffer requires 'new'"));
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
        return Err(vm.range_error_v("Invalid array buffer maxByteLength"));
    }
    let proto = proto_from(vm, nt, vm.realm.array_buffer_proto)?;
    let len = checked_block_len(vm, len)?;
    let max_byte_length = match max {
        Some(m) => Some(checked_block_len(vm, m)?),
        None => None,
    };
    let o = vm.heap.alloc(Object::new(
        Some(proto),
        ObjectKind::ArrayBuffer { data: vec![0u8; len].into(), detached: false, max_byte_length, shared: false, immutable: false },
    ));
    Ok(Val::Object(o))
}

fn ab_is_view(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let is = matches!(
        arg(args, 0),
        Val::Object(o) if matches!(vm.heap.get(o).kind, ObjectKind::TypedArray { .. } | ObjectKind::DataView { .. })
    );
    Ok(Val::Bool(is))
}

fn this_ab(vm: &mut Vm, this: &Val) -> Result<ObjRef, Val> {
    if let Val::Object(o) = this
        && matches!(vm.heap.get(*o).kind, ObjectKind::ArrayBuffer { shared: false, .. })
    {
        return Ok(*o);
    }
    Err(vm.type_error_v("Method ArrayBuffer.prototype called on incompatible receiver"))
}

fn ab_byte_length(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_ab(vm, &this)?;
    let ObjectKind::ArrayBuffer { data, detached, .. } = &vm.heap.get(o).kind else { unreachable!() };
    Ok(Val::Number(if *detached { 0.0 } else { data.len() as f64 }))
}

fn ab_detached(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_ab(vm, &this)?;
    let ObjectKind::ArrayBuffer { detached, .. } = &vm.heap.get(o).kind else { unreachable!() };
    Ok(Val::Bool(*detached))
}

fn ab_resizable(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_ab(vm, &this)?;
    let ObjectKind::ArrayBuffer { max_byte_length, .. } = &vm.heap.get(o).kind else { unreachable!() };
    Ok(Val::Bool(max_byte_length.is_some()))
}

fn ab_max_byte_length(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_ab(vm, &this)?;
    let ObjectKind::ArrayBuffer { data, detached, max_byte_length, .. } = &vm.heap.get(o).kind else { unreachable!() };
    if *detached {
        return Ok(Val::Number(0.0));
    }
    Ok(Val::Number(max_byte_length.unwrap_or(data.len()) as f64))
}

fn ab_resize(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_ab(vm, &this)?;
    let max_len = match &vm.heap.get(o).kind {
        ObjectKind::ArrayBuffer { max_byte_length: Some(m), immutable: false, .. } => *m,
        ObjectKind::ArrayBuffer { .. } => {
            return Err(vm.type_error_v("Method ArrayBuffer.prototype.resize called on incompatible receiver"));
        }
        _ => unreachable!(),
    };
    let new_len = to_index(vm, &arg(args, 0))?;
    let ObjectKind::ArrayBuffer { data, detached, .. } = &mut vm.heap.get_mut(o).kind else { unreachable!() };
    if *detached {
        return Err(vm.type_error_v("Cannot resize a detached ArrayBuffer"));
    }
    if new_len > max_len {
        return Err(vm.range_error_v("Invalid length parameter for ArrayBuffer.prototype.resize"));
    }
    data.bytes_mut().resize(new_len, 0);
    Ok(Val::Undefined)
}

fn ab_slice(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_ab(vm, &this)?;
    let (len, detached) = match &vm.heap.get(o).kind {
        ObjectKind::ArrayBuffer { data, detached, .. } => (data.len(), *detached),
        _ => unreachable!(),
    };
    if detached {
        return Err(vm.type_error_v("Cannot slice a detached ArrayBuffer"));
    }
    let start = if arg(args, 0).is_undefined() { 0 } else { rel_index(vm.to_number_v(&arg(args, 0))?, len) };
    let end = if arg(args, 1).is_undefined() { len } else { rel_index(vm.to_number_v(&arg(args, 1))?, len) };
    let new_len = end.saturating_sub(start);
    let default = Val::Object(vm.realm.array_buffer_ctor);
    let ctor = vm.species_constructor_v(&this, default.clone())?;
    let out = if crate::value::val_same_value_zero(&ctor, &default) {
        let proto = vm.realm.array_buffer_proto;
        vm.heap.alloc(Object::new(
            Some(proto),
            ObjectKind::ArrayBuffer { data: vec![0u8; new_len].into(), detached: false, max_byte_length: None, shared: false, immutable: false },
        ))
    } else {
        let made = vm.construct_v(&ctor, &[Val::Number(new_len as f64)])?;
        let new_obj = match made {
            Val::Object(n) if matches!(vm.heap.get(n).kind, ObjectKind::ArrayBuffer { shared: false, .. }) => n,
            _ => return Err(vm.type_error_v("ArrayBuffer species constructor did not return an ArrayBuffer")),
        };
        let (n_len, n_detached) = match &vm.heap.get(new_obj).kind {
            ObjectKind::ArrayBuffer { data, detached, .. } => (data.len(), *detached),
            _ => unreachable!(),
        };
        if n_detached {
            return Err(vm.type_error_v("ArrayBuffer species constructor returned a detached buffer"));
        }
        if matches!(vm.heap.get(new_obj).kind, ObjectKind::ArrayBuffer { immutable: true, .. }) {
            return Err(vm.type_error_v("ArrayBuffer species constructor returned an immutable buffer"));
        }
        if new_obj == o {
            return Err(vm.type_error_v("ArrayBuffer species constructor returned the same buffer"));
        }
        if n_len < new_len {
            return Err(vm.type_error_v("ArrayBuffer species constructor returned a buffer that is too small"));
        }
        new_obj
    };
    let src: Vec<u8> = match &vm.heap.get(o).kind {
        ObjectKind::ArrayBuffer { detached: true, .. } => {
            return Err(vm.type_error_v("ArrayBuffer was detached during slice"));
        }
        ObjectKind::ArrayBuffer { data, .. } => {
            let cur = data.len();
            if start < cur { data.bytes()[start..(start + new_len).min(cur)].to_vec() } else { Vec::new() }
        }
        _ => unreachable!(),
    };
    if let ObjectKind::ArrayBuffer { data, .. } = &mut vm.heap.get_mut(out).kind {
        data.bytes_mut()[..src.len()].copy_from_slice(&src);
    }
    Ok(Val::Object(out))
}

/// The three flavours of ArrayBufferCopyAndDetach.
#[derive(Clone, Copy, PartialEq, Eq)]
enum TransferMode {
    /// `transfer`: keeps a resizable buffer resizable.
    PreserveResizability,
    /// `transferToFixedLength`.
    FixedLength,
    /// `transferToImmutable`.
    Immutable,
}

/// ArrayBufferCopyAndDetach(O, newLength, preserveResizability).
fn ab_transfer_impl(vm: &mut Vm, this: Val, args: &[Val], mode: TransferMode) -> R {
    let o = this_ab(vm, &this)?;
    let (cur_len, cur_max) = match &vm.heap.get(o).kind {
        ObjectKind::ArrayBuffer { data, max_byte_length, .. } => (data.len(), *max_byte_length),
        _ => unreachable!(),
    };
    // The length is read first: the checks below see any detach its valueOf did.
    let new_len = if arg(args, 0).is_undefined() { cur_len } else { to_index(vm, &arg(args, 0))? };
    let (detached, immutable) = match &vm.heap.get(o).kind {
        ObjectKind::ArrayBuffer { detached, immutable, .. } => (*detached, *immutable),
        _ => unreachable!(),
    };
    if detached {
        return Err(vm.type_error_v("Cannot transfer a detached ArrayBuffer"));
    }
    if immutable {
        return Err(vm.type_error_v("Cannot transfer an immutable ArrayBuffer"));
    }
    let new_max = if mode == TransferMode::PreserveResizability { cur_max } else { None };
    if let Some(max_len) = new_max
        && new_len > max_len
    {
        return Err(vm.range_error_v("New length exceeds ArrayBuffer maxByteLength"));
    }
    if new_len > MAX_BUFFER_BYTES {
        return Err(vm.range_error_v("Invalid ArrayBuffer transfer length"));
    }
    let mut moved = match &mut vm.heap.get_mut(o).kind {
        ObjectKind::ArrayBuffer { data, detached, .. } => {
            *detached = true;
            std::mem::take(&mut *data.bytes_mut())
        }
        _ => unreachable!(),
    };
    moved.resize(new_len, 0);
    if mode == TransferMode::Immutable {
        moved.shrink_to_fit();
    }
    let out = vm.heap.alloc(Object::new(
        Some(vm.realm.array_buffer_proto),
        ObjectKind::ArrayBuffer {
            data: moved.into(),
            detached: false,
            max_byte_length: new_max,
            shared: false,
            immutable: mode == TransferMode::Immutable,
        },
    ));
    Ok(Val::Object(out))
}

fn ab_transfer(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    ab_transfer_impl(vm, this, args, TransferMode::PreserveResizability)
}

fn ab_transfer_to_fixed_length(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    ab_transfer_impl(vm, this, args, TransferMode::FixedLength)
}

fn ab_transfer_to_immutable(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    ab_transfer_impl(vm, this, args, TransferMode::Immutable)
}

/// get ArrayBuffer.prototype.immutable
fn ab_immutable(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_ab(vm, &this)?;
    Ok(Val::Bool(matches!(vm.heap.get(o).kind, ObjectKind::ArrayBuffer { immutable: true, .. })))
}

/// ArrayBuffer.prototype.sliceToImmutable(start, end): an immutable copy of a range.
/// Unlike `slice` it uses no species constructor, and it tolerates the source being
/// resized by the argument conversions as long as the resolved range is still inside it.
fn ab_slice_to_immutable(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_ab(vm, &this)?;
    let (len, detached) = match &vm.heap.get(o).kind {
        ObjectKind::ArrayBuffer { data, detached, .. } => (data.len(), *detached),
        _ => unreachable!(),
    };
    if detached {
        return Err(vm.type_error_v("Cannot slice a detached ArrayBuffer"));
    }
    let start = if arg(args, 0).is_undefined() { 0 } else { rel_index(vm.to_number_v(&arg(args, 0))?, len) };
    let end = if arg(args, 1).is_undefined() { len } else { rel_index(vm.to_number_v(&arg(args, 1))?, len) };
    let new_len = end.saturating_sub(start);
    let copy = match &vm.heap.get(o).kind {
        ObjectKind::ArrayBuffer { detached: true, .. } => {
            return Err(vm.type_error_v("ArrayBuffer was detached during sliceToImmutable"));
        }
        ObjectKind::ArrayBuffer { data, .. } => {
            if start + new_len > data.len() {
                None
            } else {
                Some(data.bytes()[start..start + new_len].to_vec())
            }
        }
        _ => unreachable!(),
    };
    let Some(copy) = copy else {
        return Err(vm.range_error_v("ArrayBuffer shrank below the requested sliceToImmutable range"));
    };
    let out = vm.heap.alloc(Object::new(
        Some(vm.realm.array_buffer_proto),
        ObjectKind::ArrayBuffer { data: copy.into(), detached: false, max_byte_length: None, shared: false, immutable: true },
    ));
    Ok(Val::Object(out))
}

// ---------------------------------------------------------------------------
// DataView

fn install_data_view(vm: &mut Vm) {
    let p = vm.realm.data_view_proto;
    let c = make_native(vm, "DataView", 1, dv_ctor, true);
    vm.heap.insert_prop(c, Rc::from("prototype"), Property::frozen(Val::Object(p)));
    vm.define_hidden_v(p, "constructor", Val::Object(c));
    let g = vm.global;
    vm.define_hidden_v(g, "DataView", Val::Object(c));

    getter(vm, p, "buffer", dv_buffer);
    getter(vm, p, "byteLength", dv_byte_length);
    getter(vm, p, "byteOffset", dv_byte_offset);

    method(vm, p, "getInt8", 1, dv_get_i8);
    method(vm, p, "getUint8", 1, dv_get_u8);
    method(vm, p, "getInt16", 1, dv_get_i16);
    method(vm, p, "getUint16", 1, dv_get_u16);
    method(vm, p, "getInt32", 1, dv_get_i32);
    method(vm, p, "getUint32", 1, dv_get_u32);
    method(vm, p, "getFloat16", 1, dv_get_f16);
    method(vm, p, "getFloat32", 1, dv_get_f32);
    method(vm, p, "getFloat64", 1, dv_get_f64);
    method(vm, p, "getBigInt64", 1, dv_get_bi64);
    method(vm, p, "getBigUint64", 1, dv_get_bu64);

    method(vm, p, "setInt8", 2, dv_set_i8);
    method(vm, p, "setUint8", 2, dv_set_u8);
    method(vm, p, "setInt16", 2, dv_set_i16);
    method(vm, p, "setUint16", 2, dv_set_u16);
    method(vm, p, "setInt32", 2, dv_set_i32);
    method(vm, p, "setUint32", 2, dv_set_u32);
    method(vm, p, "setFloat16", 2, dv_set_f16);
    method(vm, p, "setFloat32", 2, dv_set_f32);
    method(vm, p, "setFloat64", 2, dv_set_f64);
    method(vm, p, "setBigInt64", 2, dv_set_bi64);
    method(vm, p, "setBigUint64", 2, dv_set_bu64);

    let tag_sym = vm.realm.sym_to_string_tag;
    vm.heap.get_mut(p).insert_sym(
        tag_sym,
        Property { slot: Slot::Data(Val::str("DataView")), enumerable: false, writable: false, configurable: true },
    );
}

/// The DataView constructor (§25.3.2.1). The buffer is checked again after the
/// prototype is read, because a `prototype` getter can detach or resize it.
fn dv_ctor(vm: &mut Vm, _this: Val, args: &[Val], nt: Option<ObjRef>) -> R {
    if nt.is_none() {
        return Err(vm.type_error_v("Constructor DataView requires 'new'"));
    }
    let Val::Object(buf) = arg(args, 0) else {
        return Err(vm.type_error_v("First argument to DataView constructor must be an ArrayBuffer"));
    };
    if !matches!(vm.heap.get(buf).kind, ObjectKind::ArrayBuffer { .. }) {
        return Err(vm.type_error_v("First argument to DataView constructor must be an ArrayBuffer"));
    }
    let byte_offset = to_index(vm, &arg(args, 1))?;
    let buffer_state = |vm: &Vm| match &vm.heap.get(buf).kind {
        ObjectKind::ArrayBuffer { data, detached, max_byte_length, .. } => (data.len(), *detached, max_byte_length.is_some()),
        _ => (0, true, false),
    };
    let (buf_len, detached, resizable) = buffer_state(vm);
    if detached {
        return Err(vm.type_error_v("Cannot construct a DataView on a detached ArrayBuffer"));
    }
    if byte_offset > buf_len {
        return Err(vm.range_error_v("Start offset is outside the bounds of the buffer"));
    }
    let length_given = !arg(args, 2).is_undefined();
    let byte_length = if !length_given {
        if resizable { None } else { Some(buf_len - byte_offset) }
    } else {
        let len = to_index(vm, &arg(args, 2))?;
        if byte_offset.checked_add(len).is_none_or(|end| end > buf_len) {
            return Err(vm.range_error_v("Invalid DataView length"));
        }
        Some(len)
    };
    let proto = proto_from(vm, nt, vm.realm.data_view_proto)?;
    let (buf_len, detached, _) = buffer_state(vm);
    if detached {
        return Err(vm.type_error_v("Cannot construct a DataView on a detached ArrayBuffer"));
    }
    if byte_offset > buf_len {
        return Err(vm.range_error_v("Start offset is outside the bounds of the buffer"));
    }
    if length_given && let Some(len) = byte_length && byte_offset + len > buf_len {
        return Err(vm.range_error_v("Invalid DataView length"));
    }
    let o = vm.heap.alloc(Object::new(Some(proto), ObjectKind::DataView { buffer: buf, byte_offset, byte_length }));
    Ok(Val::Object(o))
}

fn this_dv(vm: &mut Vm, this: &Val) -> Result<(ObjRef, usize, Option<usize>), Val> {
    if let Val::Object(o) = this
        && let ObjectKind::DataView { buffer, byte_offset, byte_length } = vm.heap.get(*o).kind
    {
        return Ok((buffer, byte_offset, byte_length));
    }
    Err(vm.type_error_v("Method DataView.prototype called on incompatible receiver"))
}

fn dv_buffer(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    Ok(Val::Object(this_dv(vm, &this)?.0))
}
fn dv_byte_length(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let (buf, off, raw_len) = this_dv(vm, &this)?;
    // A detached or out-of-bounds view reports 0.
    Ok(Val::Number(vm.data_view_len(buf, off, raw_len).unwrap_or(0) as f64))
}
fn dv_byte_offset(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let (buf, off, raw_len) = this_dv(vm, &this)?;
    if vm.data_view_len(buf, off, raw_len).is_none() {
        return Ok(Val::Number(0.0));
    }
    Ok(Val::Number(off as f64))
}

fn dv_read_bytes<const N: usize>(vm: &mut Vm, this: &Val, args: &[Val]) -> Result<([u8; N], bool), Val> {
    let (buf, base, raw_len) = this_dv(vm, this)?;
    let offset = to_index(vm, &arg(args, 0))?;
    let le = arg(args, 1).truthy();
    let len = vm.data_view_len(buf, base, raw_len).ok_or_else(|| vm.type_error_v("DataView buffer is detached or out of bounds"))?;
    if offset.checked_add(N).is_none_or(|end| end > len) {
        return Err(vm.range_error_v("Offset is outside the bounds of the DataView"));
    }
    let ObjectKind::ArrayBuffer { data, detached, .. } = &vm.heap.get(buf).kind else {
        return Err(vm.type_error_v("Invalid DataView buffer"));
    };
    if *detached || base + offset + N > data.len() {
        return Err(vm.type_error_v("DataView buffer is detached"));
    }
    let mut out = [0u8; N];
    out.copy_from_slice(&data.bytes()[base + offset..base + offset + N]);
    Ok((out, le))
}

fn dv_write_bytes<const N: usize>(vm: &mut Vm, this: &Val, offset: usize, bytes: [u8; N]) -> R {
    let (buf, base, raw_len) = this_dv(vm, this)?;
    let len = vm.data_view_len(buf, base, raw_len).ok_or_else(|| vm.type_error_v("DataView buffer is detached or out of bounds"))?;
    if offset.checked_add(N).is_none_or(|end| end > len) {
        return Err(vm.range_error_v("Offset is outside the bounds of the DataView"));
    }
    let ObjectKind::ArrayBuffer { data, detached, .. } = &mut vm.heap.get_mut(buf).kind else {
        return Err(vm.type_error_v("Invalid DataView buffer"));
    };
    if *detached || base + offset + N > data.len() {
        return Err(vm.type_error_v("DataView buffer is detached"));
    }
    data.bytes_mut()[base + offset..base + offset + N].copy_from_slice(&bytes);
    Ok(Val::Undefined)
}

fn dv_get_i8(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let ([b], _) = dv_read_bytes::<1>(vm, &this, args)?;
    Ok(Val::Number((b as i8) as f64))
}
fn dv_get_u8(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let ([b], _) = dv_read_bytes::<1>(vm, &this, args)?;
    Ok(Val::Number(b as f64))
}
fn dv_get_i16(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (b, le) = dv_read_bytes::<2>(vm, &this, args)?;
    Ok(Val::Number(if le { i16::from_le_bytes(b) } else { i16::from_be_bytes(b) } as f64))
}
fn dv_get_u16(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (b, le) = dv_read_bytes::<2>(vm, &this, args)?;
    Ok(Val::Number(if le { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) } as f64))
}
fn dv_get_i32(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (b, le) = dv_read_bytes::<4>(vm, &this, args)?;
    Ok(Val::Number(if le { i32::from_le_bytes(b) } else { i32::from_be_bytes(b) } as f64))
}
fn dv_get_u32(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (b, le) = dv_read_bytes::<4>(vm, &this, args)?;
    Ok(Val::Number(if le { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) } as f64))
}
fn dv_get_f16(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (b, le) = dv_read_bytes::<2>(vm, &this, args)?;
    let bits = if le { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) };
    Ok(Val::Number(crate::numconv::f16_bits_to_f64(bits)))
}
fn dv_get_f32(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (b, le) = dv_read_bytes::<4>(vm, &this, args)?;
    Ok(Val::Number(if le { f32::from_le_bytes(b) } else { f32::from_be_bytes(b) } as f64))
}
fn dv_get_f64(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (b, le) = dv_read_bytes::<8>(vm, &this, args)?;
    Ok(Val::Number(if le { f64::from_le_bytes(b) } else { f64::from_be_bytes(b) }))
}
fn dv_get_bi64(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (b, le) = dv_read_bytes::<8>(vm, &this, args)?;
    let v = if le { i64::from_le_bytes(b) } else { i64::from_be_bytes(b) };
    Ok(Val::SmallBigInt(v))
}
fn dv_get_bu64(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (b, le) = dv_read_bytes::<8>(vm, &this, args)?;
    let v = if le { u64::from_le_bytes(b) } else { u64::from_be_bytes(b) };
    Ok(Val::from_bigint(BigInt::from_u64(v)))
}

/// SetViewValue on a view of an immutable buffer throws before any argument is read.
fn dv_check_writable(vm: &mut Vm, this: &Val) -> Result<(), Val> {
    if let Val::Object(o) = this
        && matches!(vm.heap.get(*o).kind, ObjectKind::DataView { .. })
        && vm.ta_is_immutable(*o)
    {
        return Err(vm.type_error_v("Cannot write to a DataView backed by an immutable ArrayBuffer"));
    }
    Ok(())
}

fn dv_set_i8(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    dv_check_writable(vm, &this)?;
    let off = to_index(vm, &arg(args, 0))?;
    let v = (to_int32(vm.to_number_v(&arg(args, 1))?) as i8) as u8;
    dv_write_bytes(vm, &this, off, [v])
}
fn dv_set_u8(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    dv_check_writable(vm, &this)?;
    let off = to_index(vm, &arg(args, 0))?;
    let v = to_uint32(vm.to_number_v(&arg(args, 1))?) as u8;
    dv_write_bytes(vm, &this, off, [v])
}
fn dv_set_i16(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    dv_check_writable(vm, &this)?;
    let off = to_index(vm, &arg(args, 0))?;
    let v = to_int32(vm.to_number_v(&arg(args, 1))?) as i16;
    let le = arg(args, 2).truthy();
    dv_write_bytes(vm, &this, off, if le { v.to_le_bytes() } else { v.to_be_bytes() })
}
fn dv_set_u16(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    dv_check_writable(vm, &this)?;
    let off = to_index(vm, &arg(args, 0))?;
    let v = to_uint32(vm.to_number_v(&arg(args, 1))?) as u16;
    let le = arg(args, 2).truthy();
    dv_write_bytes(vm, &this, off, if le { v.to_le_bytes() } else { v.to_be_bytes() })
}
fn dv_set_i32(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    dv_check_writable(vm, &this)?;
    let off = to_index(vm, &arg(args, 0))?;
    let v = to_int32(vm.to_number_v(&arg(args, 1))?);
    let le = arg(args, 2).truthy();
    dv_write_bytes(vm, &this, off, if le { v.to_le_bytes() } else { v.to_be_bytes() })
}
fn dv_set_u32(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    dv_check_writable(vm, &this)?;
    let off = to_index(vm, &arg(args, 0))?;
    let v = to_uint32(vm.to_number_v(&arg(args, 1))?);
    let le = arg(args, 2).truthy();
    dv_write_bytes(vm, &this, off, if le { v.to_le_bytes() } else { v.to_be_bytes() })
}
fn dv_set_f16(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    dv_check_writable(vm, &this)?;
    let off = to_index(vm, &arg(args, 0))?;
    let v = crate::numconv::f64_to_f16_bits(vm.to_number_v(&arg(args, 1))?);
    let le = arg(args, 2).truthy();
    dv_write_bytes(vm, &this, off, if le { v.to_le_bytes() } else { v.to_be_bytes() })
}
fn dv_set_f32(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    dv_check_writable(vm, &this)?;
    let off = to_index(vm, &arg(args, 0))?;
    let v = vm.to_number_v(&arg(args, 1))? as f32;
    let le = arg(args, 2).truthy();
    dv_write_bytes(vm, &this, off, if le { v.to_le_bytes() } else { v.to_be_bytes() })
}
fn dv_set_f64(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    dv_check_writable(vm, &this)?;
    let off = to_index(vm, &arg(args, 0))?;
    let v = vm.to_number_v(&arg(args, 1))?;
    let le = arg(args, 2).truthy();
    dv_write_bytes(vm, &this, off, if le { v.to_le_bytes() } else { v.to_be_bytes() })
}
fn dv_set_bi64(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    dv_check_writable(vm, &this)?;
    let off = to_index(vm, &arg(args, 0))?;
    let v = vm.to_bigint_v(&arg(args, 1))?.to_i64_wrapping();
    let le = arg(args, 2).truthy();
    dv_write_bytes(vm, &this, off, if le { v.to_le_bytes() } else { v.to_be_bytes() })
}
fn dv_set_bu64(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    dv_check_writable(vm, &this)?;
    let off = to_index(vm, &arg(args, 0))?;
    let v = vm.to_bigint_v(&arg(args, 1))?.to_u64_wrapping();
    let le = arg(args, 2).truthy();
    dv_write_bytes(vm, &this, off, if le { v.to_le_bytes() } else { v.to_be_bytes() })
}

// ---------------------------------------------------------------------------
// %TypedArray% and all 11 subclasses

fn install_typed_arrays(vm: &mut Vm) {
    let base_proto = vm.realm.typed_array_proto;
    let base_ctor = make_native(vm, "TypedArray", 0, ta_base_ctor, true);
    vm.heap.insert_prop(base_ctor, Rc::from("prototype"), Property::frozen(Val::Object(base_proto)));
    vm.define_hidden_v(base_proto, "constructor", Val::Object(base_ctor));
    crate::typed_array_proto::install(vm, base_ctor, base_proto);

    let ctors: [(TypedArrayKind, NativeFn); 12] = [
        (TypedArrayKind::Int8, ctor_i8),
        (TypedArrayKind::Uint8, ctor_u8),
        (TypedArrayKind::Uint8Clamped, ctor_u8c),
        (TypedArrayKind::Int16, ctor_i16),
        (TypedArrayKind::Uint16, ctor_u16),
        (TypedArrayKind::Int32, ctor_i32),
        (TypedArrayKind::Uint32, ctor_u32),
        (TypedArrayKind::Float32, ctor_f32),
        (TypedArrayKind::Float64, ctor_f64),
        (TypedArrayKind::BigInt64, ctor_bi64),
        (TypedArrayKind::BigUint64, ctor_bu64),
        (TypedArrayKind::Float16, ctor_f16),
    ];
    let g = vm.global;
    for (kind, f) in ctors {
        let p = vm.realm.typed_array_protos[kind as usize];
        let c = make_native(vm, kind.name(), 3, f, true);
        vm.heap.set_proto(c, Some(base_ctor));
        vm.heap.insert_prop(c, Rc::from("prototype"), Property::frozen(Val::Object(p)));
        vm.heap.insert_prop(c, Rc::from("BYTES_PER_ELEMENT"), Property::frozen(Val::Number(kind.bytes_per_element() as f64)));
        vm.define_hidden_v(p, "constructor", Val::Object(c));
        vm.heap.insert_prop(p, Rc::from("BYTES_PER_ELEMENT"), Property::frozen(Val::Number(kind.bytes_per_element() as f64)));
        vm.define_hidden_v(g, kind.name(), Val::Object(c));
        vm.realm.typed_array_ctors[kind as usize] = c;
    }
}

fn ta_base_ctor(vm: &mut Vm, _this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    Err(vm.type_error_v("Abstract class TypedArray cannot be directly constructed"))
}

fn ctor_i8(vm: &mut Vm, _: Val, a: &[Val], nt: Option<ObjRef>) -> R { construct_ta(vm, TypedArrayKind::Int8, a, nt) }
fn ctor_u8(vm: &mut Vm, _: Val, a: &[Val], nt: Option<ObjRef>) -> R { construct_ta(vm, TypedArrayKind::Uint8, a, nt) }
fn ctor_u8c(vm: &mut Vm, _: Val, a: &[Val], nt: Option<ObjRef>) -> R { construct_ta(vm, TypedArrayKind::Uint8Clamped, a, nt) }
fn ctor_i16(vm: &mut Vm, _: Val, a: &[Val], nt: Option<ObjRef>) -> R { construct_ta(vm, TypedArrayKind::Int16, a, nt) }
fn ctor_u16(vm: &mut Vm, _: Val, a: &[Val], nt: Option<ObjRef>) -> R { construct_ta(vm, TypedArrayKind::Uint16, a, nt) }
fn ctor_i32(vm: &mut Vm, _: Val, a: &[Val], nt: Option<ObjRef>) -> R { construct_ta(vm, TypedArrayKind::Int32, a, nt) }
fn ctor_u32(vm: &mut Vm, _: Val, a: &[Val], nt: Option<ObjRef>) -> R { construct_ta(vm, TypedArrayKind::Uint32, a, nt) }
fn ctor_f32(vm: &mut Vm, _: Val, a: &[Val], nt: Option<ObjRef>) -> R { construct_ta(vm, TypedArrayKind::Float32, a, nt) }
fn ctor_f64(vm: &mut Vm, _: Val, a: &[Val], nt: Option<ObjRef>) -> R { construct_ta(vm, TypedArrayKind::Float64, a, nt) }
fn ctor_bi64(vm: &mut Vm, _: Val, a: &[Val], nt: Option<ObjRef>) -> R { construct_ta(vm, TypedArrayKind::BigInt64, a, nt) }
fn ctor_f16(vm: &mut Vm, _: Val, a: &[Val], nt: Option<ObjRef>) -> R { construct_ta(vm, TypedArrayKind::Float16, a, nt) }
fn ctor_bu64(vm: &mut Vm, _: Val, a: &[Val], nt: Option<ObjRef>) -> R { construct_ta(vm, TypedArrayKind::BigUint64, a, nt) }

pub(crate) fn alloc_ta(vm: &mut Vm, kind: TypedArrayKind, length: usize, proto: ObjRef) -> Result<(ObjRef, ObjRef), Val> {
    let bpe = kind.bytes_per_element();
    let byte_len = length.checked_mul(bpe).ok_or_else(|| vm.range_error_v("Invalid typed array length"))?;
    if byte_len > MAX_BUFFER_BYTES {
        return Err(vm.range_error_v("Invalid typed array length"));
    }
    let buf = vm.heap.alloc(Object::new(
        Some(vm.realm.array_buffer_proto),
        ObjectKind::ArrayBuffer { data: vec![0u8; byte_len].into(), detached: false, max_byte_length: None, shared: false, immutable: false },
    ));
    let o = vm.heap.alloc(Object::new(
        Some(proto),
        ObjectKind::TypedArray { kind, buffer: buf, byte_offset: 0, length: Some(length) },
    ));
    Ok((o, buf))
}

fn construct_ta(vm: &mut Vm, kind: TypedArrayKind, args: &[Val], nt: Option<ObjRef>) -> R {
    if nt.is_none() {
        return Err(vm.type_error_v(&format!("Constructor {} requires 'new'", kind.name())));
    }
    let default_proto = vm.realm.typed_array_protos[kind as usize];
    let first = arg(args, 0);
    if !matches!(first, Val::Object(_)) {
        // The length is converted before the prototype is read from newTarget.
        let len = to_index(vm, &first)?;
        let proto = proto_from(vm, nt, default_proto)?;
        let (o, _) = alloc_ta(vm, kind, len, proto)?;
        return Ok(Val::Object(o));
    }
    let proto = proto_from(vm, nt, default_proto)?;
    let Val::Object(src_obj) = first.clone() else { unreachable!() };
    // 1. Existing ArrayBuffer -> view
    if matches!(vm.heap.get(src_obj).kind, ObjectKind::ArrayBuffer { .. }) {
        // InitializeTypedArrayFromArrayBuffer: both arguments are converted first, and
        // the buffer's state is read only after that (their valueOf may detach it).
        let bpe = kind.bytes_per_element();
        let byte_offset = to_index(vm, &arg(args, 1))?;
        if byte_offset % bpe != 0 {
            return Err(vm.range_error_v(&format!("start offset of {} should be a multiple of {bpe}", kind.name())));
        }
        let explicit_len = if arg(args, 2).is_undefined() { None } else { Some(to_index(vm, &arg(args, 2))?) };
        let ObjectKind::ArrayBuffer { data, detached, max_byte_length, .. } = &vm.heap.get(src_obj).kind else {
            unreachable!()
        };
        if *detached {
            return Err(vm.type_error_v("Cannot construct a TypedArray on a detached ArrayBuffer"));
        }
        let buf_len = data.len();
        let resizable = max_byte_length.is_some();
        if byte_offset > buf_len {
            return Err(vm.range_error_v("Start offset is outside the bounds of the buffer"));
        }
        let length = if let Some(l) = explicit_len {
            if byte_offset.checked_add(l * bpe).is_none_or(|end| end > buf_len) {
                return Err(vm.range_error_v("Invalid typed array length"));
            }
            Some(l)
        } else {
            if resizable {
                None
            } else {
                let rem = buf_len - byte_offset;
                if rem % bpe != 0 {
                    return Err(vm.range_error_v(&format!("byte length of {} should be a multiple of {bpe}", kind.name())));
                }
                Some(rem / bpe)
            }
        };
        let o = vm.heap.alloc(Object::new(
            Some(proto),
            ObjectKind::TypedArray { kind, buffer: src_obj, byte_offset, length },
        ));
        return Ok(Val::Object(o));
    }
    // 2. Another TypedArray -> copy
    if let ObjectKind::TypedArray { kind: src_kind, buffer: src_buf, byte_offset: src_off, length: src_raw_len } =
        vm.heap.get(src_obj).kind
    {
        if src_kind.is_bigint() != kind.is_bigint() {
            return Err(vm.type_error_v("Cannot mix BigInt and other TypedArray types"));
        }
        let src_len = vm
            .typed_array_len(src_kind, src_buf, src_off, src_raw_len)
            .ok_or_else(|| vm.type_error_v("Cannot copy from a detached or out-of-bounds TypedArray"))?;
        let (o, dst_buf) = alloc_ta(vm, kind, src_len, proto)?;
        if src_kind == kind {
            let bytes = match &vm.heap.get(src_buf).kind {
                ObjectKind::ArrayBuffer { data, .. } => data.bytes()[src_off..src_off + src_len * kind.bytes_per_element()].to_vec(),
                _ => Vec::new(),
            };
            if let ObjectKind::ArrayBuffer { data, .. } = &mut vm.heap.get_mut(dst_buf).kind {
                data.bytes_mut().copy_from_slice(&bytes);
            }
        } else {
            for i in 0..src_len {
                let v = read_typed_element(vm, src_kind, src_buf, src_off, i);
                write_typed_element(vm, kind, dst_buf, 0, i, &v)?;
            }
        }
        return Ok(Val::Object(o));
    }
    // 3. Iterable or array-like
    let sym_it = vm.realm.sym_iterator;
    let items = if !vm.get_sym_v(&first, sym_it)?.is_nullish() {
        vm.iterate_to_vec_v(&first)?
    } else {
        let len_val = vm.get_v(&first, "length")?;
        let n = to_index(vm, &len_val)?;
        let mut v = Vec::with_capacity(n.min(crate::vm::CAPACITY_HINT_MAX));
        for i in 0..n {
            v.push(vm.get_v(&first, &i.to_string())?);
        }
        v
    };
    let (o, dst_buf) = alloc_ta(vm, kind, items.len(), proto)?;
    for (i, item) in items.iter().enumerate() {
        write_typed_element(vm, kind, dst_buf, 0, i, item)?;
    }
    Ok(Val::Object(o))
}

pub(crate) fn this_ta_raw(vm: &mut Vm, this: &Val) -> Result<(ObjRef, TypedArrayKind, ObjRef, usize, Option<usize>), Val> {
    if let Val::Object(o) = this
        && let ObjectKind::TypedArray { kind, buffer, byte_offset, length } = vm.heap.get(*o).kind
    {
        return Ok((*o, kind, buffer, byte_offset, length));
    }
    Err(vm.type_error_v("Method %TypedArray%.prototype called on incompatible receiver"))
}

/// The bytes an `ArrayBuffer`, typed array or `DataView` covers (a copy), for hosts
/// that take binary data from scripts. `None` for any other value or a detached buffer.
pub fn bytes_of(vm: &Vm, v: &crate::Value) -> Option<Vec<u8>> {
    let o = v.as_object()?;
    let (buffer, offset, len) = match &vm.heap.get(o).kind {
        ObjectKind::ArrayBuffer { data, detached, .. } => {
            return (!*detached).then(|| data.bytes().clone());
        }
        ObjectKind::TypedArray { kind, buffer, byte_offset, length } => {
            (*buffer, *byte_offset, length.map(|n| n * kind.bytes_per_element()))
        }
        ObjectKind::DataView { buffer, byte_offset, byte_length } => (*buffer, *byte_offset, *byte_length),
        _ => return None,
    };
    let ObjectKind::ArrayBuffer { data, detached, .. } = &vm.heap.get(buffer).kind else { return None };
    if *detached {
        return None;
    }
    let end = len.map_or(data.len(), |l| offset.saturating_add(l)).min(data.len());
    data.bytes().get(offset.min(end)..end).map(<[u8]>::to_vec)
}

/// A new `ArrayBuffer` that owns `data` (for host APIs that hand bytes to scripts).
pub fn new_array_buffer(vm: &mut Vm, data: Vec<u8>) -> crate::Value {
    let proto = vm.realm.array_buffer_proto;
    let o = vm.heap.alloc(Object::new(
        Some(proto),
        ObjectKind::ArrayBuffer { data: data.into(), detached: false, max_byte_length: None, shared: false, immutable: false },
    ));
    crate::Value::Object(o)
}

/// A new `SharedArrayBuffer` over a fresh shared block holding `data` (for host APIs such
/// as a shared `WebAssembly.Memory`, whose `buffer` must be a `SharedArrayBuffer`).
pub fn new_shared_array_buffer(vm: &mut Vm, data: Vec<u8>) -> crate::Value {
    let proto = vm.realm.shared_array_buffer_proto;
    let bytes = BufData::Shared(crate::shared_memory::SharedMemory::new(data));
    let o = vm.heap.alloc(Object::new(
        Some(proto),
        ObjectKind::ArrayBuffer { data: bytes, detached: false, max_byte_length: None, shared: true, immutable: false },
    ));
    crate::Value::Object(o)
}

/// Whether `buf` is a `SharedArrayBuffer`.
pub fn is_shared_array_buffer(vm: &Vm, buf: ObjRef) -> bool {
    matches!(&vm.heap.get(buf).kind, ObjectKind::ArrayBuffer { shared: true, .. })
}

/// The byte length of a live `ArrayBuffer` or `SharedArrayBuffer`; `None` when `buf` is
/// detached or is no buffer.
pub fn buffer_byte_length(vm: &Vm, buf: ObjRef) -> Option<usize> {
    match &vm.heap.get(buf).kind {
        ObjectKind::ArrayBuffer { data, detached, .. } if !*detached => Some(data.len()),
        _ => None,
    }
}

/// Copies the bytes of a live `ArrayBuffer` or `SharedArrayBuffer` into `dst` when the
/// lengths match. Returns whether it copied. Shared bytes are read under their lock.
pub fn copy_buffer_into(vm: &Vm, buf: ObjRef, dst: &mut [u8]) -> bool {
    match &vm.heap.get(buf).kind {
        ObjectKind::ArrayBuffer { data, detached, .. } if !*detached && data.len() == dst.len() => {
            dst.copy_from_slice(&data.bytes());
            true
        }
        _ => false,
    }
}

/// Borrows the backing byte slice of a non-detached `ArrayBuffer` (for host APIs like
/// `WebAssembly.Memory` that synchronize linear memory with live JS views).
pub fn read_array_buffer(vm: &Vm, buf: ObjRef) -> Option<&[u8]> {
    match &vm.heap.get(buf).kind {
        // Shared bytes can't be borrowed: another agent may be writing them.
        ObjectKind::ArrayBuffer { data: BufData::Local(bytes), detached, .. } if !*detached => Some(bytes.as_slice()),
        _ => None,
    }
}

/// Copies `src` into a non-detached `ArrayBuffer` whose byte length matches `src.len()`.
/// Returns `true` if updated in-place, `false` if detached or length changed.
pub fn sync_array_buffer_in_place(vm: &mut Vm, buf: ObjRef, src: &[u8]) -> bool {
    match &mut vm.heap.get_mut(buf).kind {
        ObjectKind::ArrayBuffer { data, detached, .. } if !*detached && data.len() == src.len() => {
            data.bytes_mut().copy_from_slice(src);
            true
        }
        _ => false,
    }
}

/// Detaches an `ArrayBuffer` (e.g. when `WebAssembly.Memory.prototype.grow` reallocates
/// linear memory, per the WebAssembly JS API specification).
pub fn detach_array_buffer(vm: &mut Vm, buf: ObjRef) {
    // A SharedArrayBuffer can never be detached.
    if let ObjectKind::ArrayBuffer { data, detached, shared: false, .. } = &mut vm.heap.get_mut(buf).kind {
        *detached = true;
        data.bytes_mut().clear();
    }
}
