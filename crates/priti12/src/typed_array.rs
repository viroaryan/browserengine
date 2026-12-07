//! `ArrayBuffer`, `DataView`, and all 11 ECMAScript `TypedArray` views.
//!
//! Pure Rust (`#![forbid(unsafe_code)]`), backed by `ObjectKind::ArrayBuffer`.

use std::rc::Rc;

use crate::bigint::BigInt;
use crate::heap::*;
use crate::numconv::{to_int32, to_uint32};
use crate::value::{Value, same_value_zero};
use crate::vm::Vm;

type R = Result<Value, Value>;

/// Cap single buffer allocation at 256 MiB to guard against untrusted OOM scripts.
const MAX_BUFFER_BYTES: usize = 256 * 1024 * 1024;

fn arg(args: &[Value], i: usize) -> Value {
    args.get(i).cloned().unwrap_or(Value::Undefined)
}

fn make_native(vm: &mut Vm, name: &str, len: u32, f: NativeFn, ctor: bool) -> ObjRef {
    let o = vm.heap.alloc(Object::new(Some(vm.realm.function_proto), ObjectKind::Native { f, ctor }));
    let ro = |v| Property { slot: Slot::Data(v), enumerable: false, writable: false, configurable: true };
    vm.heap.insert_prop(o, Rc::from("length"), ro(Value::Number(len as f64)));
    vm.heap.insert_prop(o, Rc::from("name"), ro(Value::str(name)));
    o
}

fn method(vm: &mut Vm, target: ObjRef, name: &str, len: u32, f: NativeFn) {
    let m = make_native(vm, name, len, f, false);
    vm.define_hidden(target, name, Value::Object(m));
}

fn getter(vm: &mut Vm, target: ObjRef, name: &str, f: NativeFn) {
    let g = make_native(vm, &format!("get {name}"), 0, f, false);
    vm.heap.insert_prop(
        target,
        Rc::from(name),
        Property { slot: Slot::Accessor { get: Some(g), set: None }, enumerable: false, writable: false, configurable: true },
    );
}

fn proto_from(vm: &mut Vm, nt: Option<ObjRef>, default: ObjRef) -> Result<ObjRef, Value> {
    if let Some(n) = nt
        && let Value::Object(p) = vm.get(&Value::Object(n), "prototype")?
    {
        return Ok(p);
    }
    Ok(default)
}

fn to_index(vm: &mut Vm, v: &Value) -> Result<usize, Value> {
    if v.is_undefined() {
        return Ok(0);
    }
    let n = vm.to_number(v)?;
    if n.is_nan() || n == 0.0 {
        return Ok(0);
    }
    if !n.is_finite() || n < 0.0 || n > (MAX_BUFFER_BYTES as f64) {
        return Err(vm.range_error("Invalid typed array / ArrayBuffer length or offset"));
    }
    Ok(n.trunc() as usize)
}

fn rel_index(idx: f64, len: usize) -> usize {
    if idx.is_nan() {
        return 0;
    }
    let l = len as f64;
    if idx < 0.0 {
        (l + idx.trunc()).max(0.0) as usize
    } else {
        idx.trunc().min(l) as usize
    }
}

// ---------------------------------------------------------------------------
// Element read / write primitives (used by both TypedArray methods and VM indexing)

pub fn read_typed_element(vm: &Vm, kind: TypedArrayKind, buffer: ObjRef, byte_offset: usize, index: usize) -> Value {
    let ObjectKind::ArrayBuffer { data, detached } = &vm.heap.get(buffer).kind else {
        return Value::Undefined;
    };
    if *detached {
        return Value::Undefined;
    }
    let bpe = kind.bytes_per_element();
    let start = byte_offset + index * bpe;
    let Some(bytes) = data.get(start..start + bpe) else {
        return Value::Undefined;
    };
    match kind {
        TypedArrayKind::Int8 => Value::Number((bytes[0] as i8) as f64),
        TypedArrayKind::Uint8 | TypedArrayKind::Uint8Clamped => Value::Number(bytes[0] as f64),
        TypedArrayKind::Int16 => Value::Number(i16::from_ne_bytes([bytes[0], bytes[1]]) as f64),
        TypedArrayKind::Uint16 => Value::Number(u16::from_ne_bytes([bytes[0], bytes[1]]) as f64),
        TypedArrayKind::Int32 => Value::Number(i32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f64),
        TypedArrayKind::Uint32 => Value::Number(u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f64),
        TypedArrayKind::Float32 => Value::Number(f32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f64),
        TypedArrayKind::Float64 => {
            let arr: [u8; 8] = bytes.try_into().expect("8 bytes");
            Value::Number(f64::from_ne_bytes(arr))
        }
        TypedArrayKind::BigInt64 => {
            let arr: [u8; 8] = bytes.try_into().expect("8 bytes");
            Value::BigInt(Rc::new(BigInt::from_i64(i64::from_ne_bytes(arr))))
        }
        TypedArrayKind::BigUint64 => {
            let arr: [u8; 8] = bytes.try_into().expect("8 bytes");
            Value::BigInt(Rc::new(BigInt::from_u64(u64::from_ne_bytes(arr))))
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
    } else if diff > 0.5 {
        (f + 1.0) as u8
    } else if (f as u32) & 1 == 1 {
        (f + 1.0) as u8
    } else {
        f as u8
    }
}

pub fn write_typed_element(
    vm: &mut Vm,
    kind: TypedArrayKind,
    buffer: ObjRef,
    byte_offset: usize,
    index: usize,
    val: &Value,
) -> Result<(), Value> {
    // Coerce BEFORE borrowing buffer mutably (coercion can run JS code / valueOf).
    let mut encoded = [0u8; 8];
    let bpe = kind.bytes_per_element();
    match kind {
        TypedArrayKind::BigInt64 => {
            let bi = vm.to_bigint(val)?;
            encoded[..8].copy_from_slice(&bi.to_i64_wrapping().to_ne_bytes());
        }
        TypedArrayKind::BigUint64 => {
            let bi = vm.to_bigint(val)?;
            encoded[..8].copy_from_slice(&bi.to_u64_wrapping().to_ne_bytes());
        }
        TypedArrayKind::Int8 => encoded[0] = (to_int32(vm.to_number(val)?) as i8) as u8,
        TypedArrayKind::Uint8 => encoded[0] = to_uint32(vm.to_number(val)?) as u8,
        TypedArrayKind::Uint8Clamped => encoded[0] = clamp_u8(vm.to_number(val)?),
        TypedArrayKind::Int16 => encoded[..2].copy_from_slice(&(to_int32(vm.to_number(val)?) as i16).to_ne_bytes()),
        TypedArrayKind::Uint16 => encoded[..2].copy_from_slice(&(to_uint32(vm.to_number(val)?) as u16).to_ne_bytes()),
        TypedArrayKind::Int32 => encoded[..4].copy_from_slice(&to_int32(vm.to_number(val)?).to_ne_bytes()),
        TypedArrayKind::Uint32 => encoded[..4].copy_from_slice(&to_uint32(vm.to_number(val)?).to_ne_bytes()),
        TypedArrayKind::Float32 => encoded[..4].copy_from_slice(&(vm.to_number(val)? as f32).to_ne_bytes()),
        TypedArrayKind::Float64 => encoded[..8].copy_from_slice(&vm.to_number(val)?.to_ne_bytes()),
    }
    let start = byte_offset + index * bpe;
    if let ObjectKind::ArrayBuffer { data, detached } = &mut vm.heap.get_mut(buffer).kind
        && !*detached
        && start + bpe <= data.len()
    {
        data[start..start + bpe].copy_from_slice(&encoded[..bpe]);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Installation

pub fn install(vm: &mut Vm) {
    install_array_buffer(vm);
    install_data_view(vm);
    install_typed_arrays(vm);
}

fn install_array_buffer(vm: &mut Vm) {
    let p = vm.realm.array_buffer_proto;
    let c = make_native(vm, "ArrayBuffer", 1, ab_ctor, true);
    vm.heap.insert_prop(c, Rc::from("prototype"), Property::frozen(Value::Object(p)));
    vm.define_hidden(p, "constructor", Value::Object(c));
    let g = vm.global;
    vm.define_hidden(g, "ArrayBuffer", Value::Object(c));

    method(vm, c, "isView", 1, ab_is_view);
    getter(vm, p, "byteLength", ab_byte_length);
    getter(vm, p, "detached", ab_detached);
    method(vm, p, "slice", 2, ab_slice);
    method(vm, p, "transfer", 0, ab_transfer);
    let tag_sym = vm.realm.sym_to_string_tag;
    vm.heap.get_mut(p).insert_sym(
        tag_sym,
        Property { slot: Slot::Data(Value::str("ArrayBuffer")), enumerable: false, writable: false, configurable: true },
    );
}

fn ab_ctor(vm: &mut Vm, _this: Value, args: &[Value], nt: Option<ObjRef>) -> R {
    if nt.is_none() {
        return Err(vm.type_error("Constructor ArrayBuffer requires 'new'"));
    }
    let len = to_index(vm, &arg(args, 0))?;
    let proto = proto_from(vm, nt, vm.realm.array_buffer_proto)?;
    let o = vm.heap.alloc(Object::new(Some(proto), ObjectKind::ArrayBuffer { data: vec![0u8; len], detached: false }));
    Ok(Value::Object(o))
}

fn ab_is_view(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let is = matches!(
        arg(args, 0),
        Value::Object(o) if matches!(vm.heap.get(o).kind, ObjectKind::TypedArray { .. } | ObjectKind::DataView { .. })
    );
    Ok(Value::Bool(is))
}

fn this_ab(vm: &mut Vm, this: &Value) -> Result<ObjRef, Value> {
    if let Value::Object(o) = this
        && matches!(vm.heap.get(*o).kind, ObjectKind::ArrayBuffer { .. })
    {
        return Ok(*o);
    }
    Err(vm.type_error("Method ArrayBuffer.prototype called on incompatible receiver"))
}

fn ab_byte_length(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    let o = this_ab(vm, &this)?;
    let ObjectKind::ArrayBuffer { data, detached } = &vm.heap.get(o).kind else { unreachable!() };
    Ok(Value::Number(if *detached { 0.0 } else { data.len() as f64 }))
}

fn ab_detached(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    let o = this_ab(vm, &this)?;
    let ObjectKind::ArrayBuffer { detached, .. } = &vm.heap.get(o).kind else { unreachable!() };
    Ok(Value::Bool(*detached))
}

fn ab_slice(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let o = this_ab(vm, &this)?;
    let (len, detached) = match &vm.heap.get(o).kind {
        ObjectKind::ArrayBuffer { data, detached } => (data.len(), *detached),
        _ => unreachable!(),
    };
    if detached {
        return Err(vm.type_error("Cannot slice a detached ArrayBuffer"));
    }
    let start = if arg(args, 0).is_undefined() { 0 } else { rel_index(vm.to_number(&arg(args, 0))?, len) };
    let end = if arg(args, 1).is_undefined() { len } else { rel_index(vm.to_number(&arg(args, 1))?, len) };
    let new_slice = if end > start {
        match &vm.heap.get(o).kind {
            ObjectKind::ArrayBuffer { data, detached } if !*detached => data[start..end].to_vec(),
            _ => return Err(vm.type_error("ArrayBuffer was detached during slice")),
        }
    } else {
        Vec::new()
    };
    let out = vm.heap.alloc(Object::new(
        Some(vm.realm.array_buffer_proto),
        ObjectKind::ArrayBuffer { data: new_slice, detached: false },
    ));
    Ok(Value::Object(out))
}

fn ab_transfer(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let o = this_ab(vm, &this)?;
    let (cur_len, detached) = match &vm.heap.get(o).kind {
        ObjectKind::ArrayBuffer { data, detached } => (data.len(), *detached),
        _ => unreachable!(),
    };
    if detached {
        return Err(vm.type_error("Cannot transfer a detached ArrayBuffer"));
    }
    let new_len = if arg(args, 0).is_undefined() { cur_len } else { to_index(vm, &arg(args, 0))? };
    let mut moved = match &mut vm.heap.get_mut(o).kind {
        ObjectKind::ArrayBuffer { data, detached } => {
            *detached = true;
            std::mem::take(data)
        }
        _ => unreachable!(),
    };
    moved.resize(new_len, 0);
    let out = vm.heap.alloc(Object::new(
        Some(vm.realm.array_buffer_proto),
        ObjectKind::ArrayBuffer { data: moved, detached: false },
    ));
    Ok(Value::Object(out))
}

// ---------------------------------------------------------------------------
// DataView

fn install_data_view(vm: &mut Vm) {
    let p = vm.realm.data_view_proto;
    let c = make_native(vm, "DataView", 1, dv_ctor, true);
    vm.heap.insert_prop(c, Rc::from("prototype"), Property::frozen(Value::Object(p)));
    vm.define_hidden(p, "constructor", Value::Object(c));
    let g = vm.global;
    vm.define_hidden(g, "DataView", Value::Object(c));

    getter(vm, p, "buffer", dv_buffer);
    getter(vm, p, "byteLength", dv_byte_length);
    getter(vm, p, "byteOffset", dv_byte_offset);

    method(vm, p, "getInt8", 1, dv_get_i8);
    method(vm, p, "getUint8", 1, dv_get_u8);
    method(vm, p, "getInt16", 1, dv_get_i16);
    method(vm, p, "getUint16", 1, dv_get_u16);
    method(vm, p, "getInt32", 1, dv_get_i32);
    method(vm, p, "getUint32", 1, dv_get_u32);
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
    method(vm, p, "setFloat32", 2, dv_set_f32);
    method(vm, p, "setFloat64", 2, dv_set_f64);
    method(vm, p, "setBigInt64", 2, dv_set_bi64);
    method(vm, p, "setBigUint64", 2, dv_set_bu64);

    let tag_sym = vm.realm.sym_to_string_tag;
    vm.heap.get_mut(p).insert_sym(
        tag_sym,
        Property { slot: Slot::Data(Value::str("DataView")), enumerable: false, writable: false, configurable: true },
    );
}

fn dv_ctor(vm: &mut Vm, _this: Value, args: &[Value], nt: Option<ObjRef>) -> R {
    if nt.is_none() {
        return Err(vm.type_error("Constructor DataView requires 'new'"));
    }
    let Value::Object(buf) = arg(args, 0) else {
        return Err(vm.type_error("First argument to DataView constructor must be an ArrayBuffer"));
    };
    let (buf_len, detached) = match &vm.heap.get(buf).kind {
        ObjectKind::ArrayBuffer { data, detached } => (data.len(), *detached),
        _ => return Err(vm.type_error("First argument to DataView constructor must be an ArrayBuffer")),
    };
    if detached {
        return Err(vm.type_error("Cannot construct a DataView on a detached ArrayBuffer"));
    }
    let byte_offset = to_index(vm, &arg(args, 1))?;
    if byte_offset > buf_len {
        return Err(vm.range_error("Start offset is outside the bounds of the buffer"));
    }
    let byte_length = if arg(args, 2).is_undefined() {
        buf_len - byte_offset
    } else {
        let len = to_index(vm, &arg(args, 2))?;
        if byte_offset.checked_add(len).is_none_or(|end| end > buf_len) {
            return Err(vm.range_error("Invalid DataView length"));
        }
        len
    };
    let proto = proto_from(vm, nt, vm.realm.data_view_proto)?;
    let o = vm.heap.alloc(Object::new(Some(proto), ObjectKind::DataView { buffer: buf, byte_offset, byte_length }));
    Ok(Value::Object(o))
}

fn this_dv(vm: &mut Vm, this: &Value) -> Result<(ObjRef, usize, usize), Value> {
    if let Value::Object(o) = this
        && let ObjectKind::DataView { buffer, byte_offset, byte_length } = vm.heap.get(*o).kind
    {
        return Ok((buffer, byte_offset, byte_length));
    }
    Err(vm.type_error("Method DataView.prototype called on incompatible receiver"))
}

fn dv_buffer(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    Ok(Value::Object(this_dv(vm, &this)?.0))
}
fn dv_byte_length(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    let (buf, _, len) = this_dv(vm, &this)?;
    if matches!(vm.heap.get(buf).kind, ObjectKind::ArrayBuffer { detached: true, .. }) {
        return Err(vm.type_error("DataView buffer is detached"));
    }
    Ok(Value::Number(len as f64))
}
fn dv_byte_offset(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    let (buf, off, _) = this_dv(vm, &this)?;
    if matches!(vm.heap.get(buf).kind, ObjectKind::ArrayBuffer { detached: true, .. }) {
        return Err(vm.type_error("DataView buffer is detached"));
    }
    Ok(Value::Number(off as f64))
}

fn dv_read_bytes<const N: usize>(vm: &mut Vm, this: &Value, args: &[Value]) -> Result<([u8; N], bool), Value> {
    let (buf, base, len) = this_dv(vm, this)?;
    let offset = to_index(vm, &arg(args, 0))?;
    let le = arg(args, 1).truthy();
    if offset.checked_add(N).is_none_or(|end| end > len) {
        return Err(vm.range_error("Offset is outside the bounds of the DataView"));
    }
    let ObjectKind::ArrayBuffer { data, detached } = &vm.heap.get(buf).kind else {
        return Err(vm.type_error("Invalid DataView buffer"));
    };
    if *detached || base + offset + N > data.len() {
        return Err(vm.type_error("DataView buffer is detached"));
    }
    let mut out = [0u8; N];
    out.copy_from_slice(&data[base + offset..base + offset + N]);
    Ok((out, le))
}

fn dv_write_bytes<const N: usize>(vm: &mut Vm, this: &Value, offset: usize, bytes: [u8; N]) -> R {
    let (buf, base, len) = this_dv(vm, this)?;
    if offset.checked_add(N).is_none_or(|end| end > len) {
        return Err(vm.range_error("Offset is outside the bounds of the DataView"));
    }
    let ObjectKind::ArrayBuffer { data, detached } = &mut vm.heap.get_mut(buf).kind else {
        return Err(vm.type_error("Invalid DataView buffer"));
    };
    if *detached || base + offset + N > data.len() {
        return Err(vm.type_error("DataView buffer is detached"));
    }
    data[base + offset..base + offset + N].copy_from_slice(&bytes);
    Ok(Value::Undefined)
}

fn dv_get_i8(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let ([b], _) = dv_read_bytes::<1>(vm, &this, args)?;
    Ok(Value::Number((b as i8) as f64))
}
fn dv_get_u8(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let ([b], _) = dv_read_bytes::<1>(vm, &this, args)?;
    Ok(Value::Number(b as f64))
}
fn dv_get_i16(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let (b, le) = dv_read_bytes::<2>(vm, &this, args)?;
    Ok(Value::Number(if le { i16::from_le_bytes(b) } else { i16::from_be_bytes(b) } as f64))
}
fn dv_get_u16(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let (b, le) = dv_read_bytes::<2>(vm, &this, args)?;
    Ok(Value::Number(if le { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) } as f64))
}
fn dv_get_i32(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let (b, le) = dv_read_bytes::<4>(vm, &this, args)?;
    Ok(Value::Number(if le { i32::from_le_bytes(b) } else { i32::from_be_bytes(b) } as f64))
}
fn dv_get_u32(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let (b, le) = dv_read_bytes::<4>(vm, &this, args)?;
    Ok(Value::Number(if le { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) } as f64))
}
fn dv_get_f32(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let (b, le) = dv_read_bytes::<4>(vm, &this, args)?;
    Ok(Value::Number(if le { f32::from_le_bytes(b) } else { f32::from_be_bytes(b) } as f64))
}
fn dv_get_f64(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let (b, le) = dv_read_bytes::<8>(vm, &this, args)?;
    Ok(Value::Number(if le { f64::from_le_bytes(b) } else { f64::from_be_bytes(b) }))
}
fn dv_get_bi64(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let (b, le) = dv_read_bytes::<8>(vm, &this, args)?;
    let v = if le { i64::from_le_bytes(b) } else { i64::from_be_bytes(b) };
    Ok(Value::BigInt(Rc::new(BigInt::from_i64(v))))
}
fn dv_get_bu64(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let (b, le) = dv_read_bytes::<8>(vm, &this, args)?;
    let v = if le { u64::from_le_bytes(b) } else { u64::from_be_bytes(b) };
    Ok(Value::BigInt(Rc::new(BigInt::from_u64(v))))
}

fn dv_set_i8(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let off = to_index(vm, &arg(args, 0))?;
    let v = (to_int32(vm.to_number(&arg(args, 1))?) as i8) as u8;
    dv_write_bytes(vm, &this, off, [v])
}
fn dv_set_u8(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let off = to_index(vm, &arg(args, 0))?;
    let v = to_uint32(vm.to_number(&arg(args, 1))?) as u8;
    dv_write_bytes(vm, &this, off, [v])
}
fn dv_set_i16(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let off = to_index(vm, &arg(args, 0))?;
    let v = to_int32(vm.to_number(&arg(args, 1))?) as i16;
    let le = arg(args, 2).truthy();
    dv_write_bytes(vm, &this, off, if le { v.to_le_bytes() } else { v.to_be_bytes() })
}
fn dv_set_u16(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let off = to_index(vm, &arg(args, 0))?;
    let v = to_uint32(vm.to_number(&arg(args, 1))?) as u16;
    let le = arg(args, 2).truthy();
    dv_write_bytes(vm, &this, off, if le { v.to_le_bytes() } else { v.to_be_bytes() })
}
fn dv_set_i32(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let off = to_index(vm, &arg(args, 0))?;
    let v = to_int32(vm.to_number(&arg(args, 1))?);
    let le = arg(args, 2).truthy();
    dv_write_bytes(vm, &this, off, if le { v.to_le_bytes() } else { v.to_be_bytes() })
}
fn dv_set_u32(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let off = to_index(vm, &arg(args, 0))?;
    let v = to_uint32(vm.to_number(&arg(args, 1))?);
    let le = arg(args, 2).truthy();
    dv_write_bytes(vm, &this, off, if le { v.to_le_bytes() } else { v.to_be_bytes() })
}
fn dv_set_f32(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let off = to_index(vm, &arg(args, 0))?;
    let v = vm.to_number(&arg(args, 1))? as f32;
    let le = arg(args, 2).truthy();
    dv_write_bytes(vm, &this, off, if le { v.to_le_bytes() } else { v.to_be_bytes() })
}
fn dv_set_f64(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let off = to_index(vm, &arg(args, 0))?;
    let v = vm.to_number(&arg(args, 1))?;
    let le = arg(args, 2).truthy();
    dv_write_bytes(vm, &this, off, if le { v.to_le_bytes() } else { v.to_be_bytes() })
}
fn dv_set_bi64(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let off = to_index(vm, &arg(args, 0))?;
    let v = vm.to_bigint(&arg(args, 1))?.to_i64_wrapping();
    let le = arg(args, 2).truthy();
    dv_write_bytes(vm, &this, off, if le { v.to_le_bytes() } else { v.to_be_bytes() })
}
fn dv_set_bu64(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let off = to_index(vm, &arg(args, 0))?;
    let v = vm.to_bigint(&arg(args, 1))?.to_u64_wrapping();
    let le = arg(args, 2).truthy();
    dv_write_bytes(vm, &this, off, if le { v.to_le_bytes() } else { v.to_be_bytes() })
}

// ---------------------------------------------------------------------------
// %TypedArray% and all 11 subclasses

fn install_typed_arrays(vm: &mut Vm) {
    let base_proto = vm.realm.typed_array_proto;
    let base_ctor = make_native(vm, "TypedArray", 0, ta_base_ctor, true);
    vm.heap.insert_prop(base_ctor, Rc::from("prototype"), Property::frozen(Value::Object(base_proto)));
    vm.define_hidden(base_proto, "constructor", Value::Object(base_ctor));
    method(vm, base_ctor, "from", 1, ta_from);
    method(vm, base_ctor, "of", 0, ta_of);

    getter(vm, base_proto, "buffer", ta_buffer);
    getter(vm, base_proto, "byteLength", ta_byte_length);
    getter(vm, base_proto, "byteOffset", ta_byte_offset);
    getter(vm, base_proto, "length", ta_length);

    method(vm, base_proto, "set", 1, ta_set);
    method(vm, base_proto, "subarray", 2, ta_subarray);
    method(vm, base_proto, "slice", 2, ta_slice);
    method(vm, base_proto, "fill", 1, ta_fill);
    method(vm, base_proto, "copyWithin", 2, ta_copy_within);
    method(vm, base_proto, "at", 1, ta_at);
    method(vm, base_proto, "indexOf", 1, ta_index_of);
    method(vm, base_proto, "lastIndexOf", 1, ta_last_index_of);
    method(vm, base_proto, "includes", 1, ta_includes);
    method(vm, base_proto, "join", 1, ta_join);
    method(vm, base_proto, "toString", 0, ta_to_string);
    method(vm, base_proto, "reverse", 0, ta_reverse);
    method(vm, base_proto, "toReversed", 0, ta_to_reversed);
    method(vm, base_proto, "sort", 1, ta_sort);
    method(vm, base_proto, "toSorted", 1, ta_to_sorted);
    method(vm, base_proto, "forEach", 1, ta_for_each);
    method(vm, base_proto, "map", 1, ta_map);
    method(vm, base_proto, "filter", 1, ta_filter);
    method(vm, base_proto, "reduce", 1, ta_reduce);
    method(vm, base_proto, "reduceRight", 1, ta_reduce_right);
    method(vm, base_proto, "every", 1, ta_every);
    method(vm, base_proto, "some", 1, ta_some);
    method(vm, base_proto, "find", 1, ta_find);
    method(vm, base_proto, "findIndex", 1, ta_find_index);
    method(vm, base_proto, "findLast", 1, ta_find_last);
    method(vm, base_proto, "findLastIndex", 1, ta_find_last_index);
    method(vm, base_proto, "keys", 0, ta_keys);
    method(vm, base_proto, "values", 0, ta_values);
    method(vm, base_proto, "entries", 0, ta_entries);

    let sym_it = vm.realm.sym_iterator;
    let values_fn = vm.get(&Value::Object(base_proto), "values").unwrap_or(Value::Undefined);
    vm.heap.get_mut(base_proto).insert_sym(sym_it, Property::hidden(values_fn));

    let tag_sym = vm.realm.sym_to_string_tag;
    let tag_get = make_native(vm, "get [Symbol.toStringTag]", 0, ta_to_string_tag, false);
    vm.heap.get_mut(base_proto).insert_sym(
        tag_sym,
        Property { slot: Slot::Accessor { get: Some(tag_get), set: None }, enumerable: false, writable: false, configurable: true },
    );

    let ctors: [(TypedArrayKind, NativeFn); 11] = [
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
    ];
    let g = vm.global;
    for (kind, f) in ctors {
        let p = vm.realm.typed_array_protos[kind as usize];
        let c = make_native(vm, kind.name(), 3, f, true);
        vm.heap.set_proto(c, Some(base_ctor));
        vm.heap.insert_prop(c, Rc::from("prototype"), Property::frozen(Value::Object(p)));
        vm.heap.insert_prop(c, Rc::from("BYTES_PER_ELEMENT"), Property::frozen(Value::Number(kind.bytes_per_element() as f64)));
        vm.define_hidden(p, "constructor", Value::Object(c));
        vm.heap.insert_prop(p, Rc::from("BYTES_PER_ELEMENT"), Property::frozen(Value::Number(kind.bytes_per_element() as f64)));
        vm.define_hidden(g, kind.name(), Value::Object(c));
    }
}

fn ta_base_ctor(vm: &mut Vm, _this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    Err(vm.type_error("Abstract class TypedArray cannot be directly constructed"))
}

fn ctor_i8(vm: &mut Vm, _: Value, a: &[Value], nt: Option<ObjRef>) -> R { construct_ta(vm, TypedArrayKind::Int8, a, nt) }
fn ctor_u8(vm: &mut Vm, _: Value, a: &[Value], nt: Option<ObjRef>) -> R { construct_ta(vm, TypedArrayKind::Uint8, a, nt) }
fn ctor_u8c(vm: &mut Vm, _: Value, a: &[Value], nt: Option<ObjRef>) -> R { construct_ta(vm, TypedArrayKind::Uint8Clamped, a, nt) }
fn ctor_i16(vm: &mut Vm, _: Value, a: &[Value], nt: Option<ObjRef>) -> R { construct_ta(vm, TypedArrayKind::Int16, a, nt) }
fn ctor_u16(vm: &mut Vm, _: Value, a: &[Value], nt: Option<ObjRef>) -> R { construct_ta(vm, TypedArrayKind::Uint16, a, nt) }
fn ctor_i32(vm: &mut Vm, _: Value, a: &[Value], nt: Option<ObjRef>) -> R { construct_ta(vm, TypedArrayKind::Int32, a, nt) }
fn ctor_u32(vm: &mut Vm, _: Value, a: &[Value], nt: Option<ObjRef>) -> R { construct_ta(vm, TypedArrayKind::Uint32, a, nt) }
fn ctor_f32(vm: &mut Vm, _: Value, a: &[Value], nt: Option<ObjRef>) -> R { construct_ta(vm, TypedArrayKind::Float32, a, nt) }
fn ctor_f64(vm: &mut Vm, _: Value, a: &[Value], nt: Option<ObjRef>) -> R { construct_ta(vm, TypedArrayKind::Float64, a, nt) }
fn ctor_bi64(vm: &mut Vm, _: Value, a: &[Value], nt: Option<ObjRef>) -> R { construct_ta(vm, TypedArrayKind::BigInt64, a, nt) }
fn ctor_bu64(vm: &mut Vm, _: Value, a: &[Value], nt: Option<ObjRef>) -> R { construct_ta(vm, TypedArrayKind::BigUint64, a, nt) }

fn alloc_ta(vm: &mut Vm, kind: TypedArrayKind, length: usize, proto: ObjRef) -> Result<(ObjRef, ObjRef), Value> {
    let bpe = kind.bytes_per_element();
    let byte_len = length.checked_mul(bpe).ok_or_else(|| vm.range_error("Invalid typed array length"))?;
    if byte_len > MAX_BUFFER_BYTES {
        return Err(vm.range_error("Invalid typed array length"));
    }
    let buf = vm.heap.alloc(Object::new(
        Some(vm.realm.array_buffer_proto),
        ObjectKind::ArrayBuffer { data: vec![0u8; byte_len], detached: false },
    ));
    let o = vm.heap.alloc(Object::new(
        Some(proto),
        ObjectKind::TypedArray { kind, buffer: buf, byte_offset: 0, length },
    ));
    Ok((o, buf))
}

fn construct_ta(vm: &mut Vm, kind: TypedArrayKind, args: &[Value], nt: Option<ObjRef>) -> R {
    if nt.is_none() {
        return Err(vm.type_error(&format!("Constructor {} requires 'new'", kind.name())));
    }
    let default_proto = vm.realm.typed_array_protos[kind as usize];
    let proto = proto_from(vm, nt, default_proto)?;
    let first = arg(args, 0);
    if !matches!(first, Value::Object(_)) {
        let len = to_index(vm, &first)?;
        let (o, _) = alloc_ta(vm, kind, len, proto)?;
        return Ok(Value::Object(o));
    }
    let Value::Object(src_obj) = first.clone() else { unreachable!() };
    // 1. Existing ArrayBuffer -> view
    if let ObjectKind::ArrayBuffer { data, detached } = &vm.heap.get(src_obj).kind {
        if *detached {
            return Err(vm.type_error("Cannot construct a TypedArray on a detached ArrayBuffer"));
        }
        let buf_len = data.len();
        let bpe = kind.bytes_per_element();
        let byte_offset = to_index(vm, &arg(args, 1))?;
        if byte_offset % bpe != 0 {
            return Err(vm.range_error(&format!("start offset of {} should be a multiple of {bpe}", kind.name())));
        }
        if byte_offset > buf_len {
            return Err(vm.range_error("Start offset is outside the bounds of the buffer"));
        }
        let length = if arg(args, 2).is_undefined() {
            let rem = buf_len - byte_offset;
            if rem % bpe != 0 {
                return Err(vm.range_error(&format!("byte length of {} should be a multiple of {bpe}", kind.name())));
            }
            rem / bpe
        } else {
            let l = to_index(vm, &arg(args, 2))?;
            if byte_offset.checked_add(l * bpe).is_none_or(|end| end > buf_len) {
                return Err(vm.range_error("Invalid typed array length"));
            }
            l
        };
        let o = vm.heap.alloc(Object::new(
            Some(proto),
            ObjectKind::TypedArray { kind, buffer: src_obj, byte_offset, length },
        ));
        return Ok(Value::Object(o));
    }
    // 2. Another TypedArray -> copy
    if let ObjectKind::TypedArray { kind: src_kind, buffer: src_buf, byte_offset: src_off, length: src_len } =
        vm.heap.get(src_obj).kind
    {
        if src_kind.is_bigint() != kind.is_bigint() {
            return Err(vm.type_error("Cannot mix BigInt and other TypedArray types"));
        }
        if matches!(vm.heap.get(src_buf).kind, ObjectKind::ArrayBuffer { detached: true, .. }) {
            return Err(vm.type_error("Cannot copy from a detached ArrayBuffer"));
        }
        let (o, dst_buf) = alloc_ta(vm, kind, src_len, proto)?;
        if src_kind == kind {
            let bytes = match &vm.heap.get(src_buf).kind {
                ObjectKind::ArrayBuffer { data, .. } => data[src_off..src_off + src_len * kind.bytes_per_element()].to_vec(),
                _ => Vec::new(),
            };
            if let ObjectKind::ArrayBuffer { data, .. } = &mut vm.heap.get_mut(dst_buf).kind {
                data.copy_from_slice(&bytes);
            }
        } else {
            for i in 0..src_len {
                let v = read_typed_element(vm, src_kind, src_buf, src_off, i);
                write_typed_element(vm, kind, dst_buf, 0, i, &v)?;
            }
        }
        return Ok(Value::Object(o));
    }
    // 3. Iterable or array-like
    let sym_it = vm.realm.sym_iterator;
    let items = if !vm.get_sym(&first, sym_it)?.is_nullish() {
        vm.iterate_to_vec(&first)?
    } else {
        let len_val = vm.get(&first, "length")?;
        let n = to_index(vm, &len_val)?;
        let mut v = Vec::with_capacity(n);
        for i in 0..n {
            v.push(vm.get(&first, &i.to_string())?);
        }
        v
    };
    let (o, dst_buf) = alloc_ta(vm, kind, items.len(), proto)?;
    for (i, item) in items.iter().enumerate() {
        write_typed_element(vm, kind, dst_buf, 0, i, item)?;
    }
    Ok(Value::Object(o))
}

fn this_ta(vm: &mut Vm, this: &Value) -> Result<(ObjRef, TypedArrayKind, ObjRef, usize, usize), Value> {
    if let Value::Object(o) = this
        && let ObjectKind::TypedArray { kind, buffer, byte_offset, length } = vm.heap.get(*o).kind
    {
        return Ok((*o, kind, buffer, byte_offset, length));
    }
    Err(vm.type_error("Method %TypedArray%.prototype called on incompatible receiver"))
}

fn check_not_detached(vm: &mut Vm, buf: ObjRef) -> Result<(), Value> {
    if matches!(vm.heap.get(buf).kind, ObjectKind::ArrayBuffer { detached: true, .. }) {
        return Err(vm.type_error("TypedArray buffer is detached"));
    }
    Ok(())
}

fn ta_to_string_tag(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    if let Value::Object(o) = this
        && let ObjectKind::TypedArray { kind, .. } = vm.heap.get(o).kind
    {
        return Ok(Value::str(kind.name()));
    }
    Ok(Value::Undefined)
}

fn ta_buffer(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    Ok(Value::Object(this_ta(vm, &this)?.2))
}
fn ta_byte_length(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    let (_, kind, buf, _, len) = this_ta(vm, &this)?;
    if matches!(vm.heap.get(buf).kind, ObjectKind::ArrayBuffer { detached: true, .. }) {
        return Ok(Value::Number(0.0));
    }
    Ok(Value::Number((len * kind.bytes_per_element()) as f64))
}
fn ta_byte_offset(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    let (_, _, buf, off, _) = this_ta(vm, &this)?;
    if matches!(vm.heap.get(buf).kind, ObjectKind::ArrayBuffer { detached: true, .. }) {
        return Ok(Value::Number(0.0));
    }
    Ok(Value::Number(off as f64))
}
fn ta_length(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    let (_, _, buf, _, len) = this_ta(vm, &this)?;
    if matches!(vm.heap.get(buf).kind, ObjectKind::ArrayBuffer { detached: true, .. }) {
        return Ok(Value::Number(0.0));
    }
    Ok(Value::Number(len as f64))
}

fn ta_from(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let source = arg(args, 0);
    let map_fn = arg(args, 1);
    let this_arg = arg(args, 2);
    if !map_fn.is_undefined() && !vm.is_callable(&map_fn) {
        return Err(vm.type_error("TypedArray.from mapFn is not a function"));
    }
    let sym_it = vm.realm.sym_iterator;
    let items = if !vm.get_sym(&source, sym_it)?.is_nullish() {
        vm.iterate_to_vec(&source)?
    } else {
        let len_v = vm.get(&source, "length")?;
        let l = to_index(vm, &len_v)?;
        let mut out = Vec::with_capacity(l);
        for i in 0..l {
            out.push(vm.get(&source, &i.to_string())?);
        }
        out
    };
    let obj = vm.construct(&this, &[Value::Number(items.len() as f64)])?;
    let (_, kind, buf, off, _) = this_ta(vm, &obj)?;
    for (i, item) in items.into_iter().enumerate() {
        let v = if !map_fn.is_undefined() {
            vm.call(&map_fn, this_arg.clone(), &[item, Value::Number(i as f64)])?
        } else {
            item
        };
        write_typed_element(vm, kind, buf, off, i, &v)?;
    }
    Ok(obj)
}

fn ta_of(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let obj = vm.construct(&this, &[Value::Number(args.len() as f64)])?;
    let (_, kind, buf, off, _) = this_ta(vm, &obj)?;
    for (i, v) in args.iter().enumerate() {
        write_typed_element(vm, kind, buf, off, i, v)?;
    }
    Ok(obj)
}

fn ta_set(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let (_, kind, buf, off, len) = this_ta(vm, &this)?;
    check_not_detached(vm, buf)?;
    let source = arg(args, 0);
    let offset = to_index(vm, &arg(args, 1))?;
    if let Value::Object(so) = source.clone()
        && let ObjectKind::TypedArray { kind: sk, buffer: sb, byte_offset: soff, length: slen } = vm.heap.get(so).kind
    {
        check_not_detached(vm, sb)?;
        if offset.checked_add(slen).is_none_or(|end| end > len) {
            return Err(vm.range_error("offset is out of bounds"));
        }
        if sk.is_bigint() != kind.is_bigint() {
            return Err(vm.type_error("Cannot mix BigInt and other TypedArray types"));
        }
        // Snapshot source values first so overlapping views on the same buffer behave like memmove.
        let vals: Vec<Value> = (0..slen).map(|i| read_typed_element(vm, sk, sb, soff, i)).collect();
        for (i, v) in vals.iter().enumerate() {
            write_typed_element(vm, kind, buf, off, offset + i, v)?;
        }
        return Ok(Value::Undefined);
    }
    let src_obj = vm.to_object(&source)?;
    let slen_v = vm.get(&Value::Object(src_obj), "length")?;
    let slen = to_index(vm, &slen_v)?;
    if offset.checked_add(slen).is_none_or(|end| end > len) {
        return Err(vm.range_error("offset is out of bounds"));
    }
    for i in 0..slen {
        let v = vm.get(&Value::Object(src_obj), &i.to_string())?;
        write_typed_element(vm, kind, buf, off, offset + i, &v)?;
    }
    Ok(Value::Undefined)
}

fn ta_subarray(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let (_, kind, buf, off, len) = this_ta(vm, &this)?;
    let start = if arg(args, 0).is_undefined() { 0 } else { rel_index(vm.to_number(&arg(args, 0))?, len) };
    let end = if arg(args, 1).is_undefined() { len } else { rel_index(vm.to_number(&arg(args, 1))?, len) };
    let new_len = end.saturating_sub(start);
    let new_off = off + start * kind.bytes_per_element();
    let proto = vm.realm.typed_array_protos[kind as usize];
    let o = vm.heap.alloc(Object::new(
        Some(proto),
        ObjectKind::TypedArray { kind, buffer: buf, byte_offset: new_off, length: new_len },
    ));
    Ok(Value::Object(o))
}

fn ta_slice(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let (_, kind, buf, off, len) = this_ta(vm, &this)?;
    check_not_detached(vm, buf)?;
    let start = if arg(args, 0).is_undefined() { 0 } else { rel_index(vm.to_number(&arg(args, 0))?, len) };
    let end = if arg(args, 1).is_undefined() { len } else { rel_index(vm.to_number(&arg(args, 1))?, len) };
    let new_len = end.saturating_sub(start);
    let proto = vm.realm.typed_array_protos[kind as usize];
    let (out, dst_buf) = alloc_ta(vm, kind, new_len, proto)?;
    for i in 0..new_len {
        let v = read_typed_element(vm, kind, buf, off, start + i);
        write_typed_element(vm, kind, dst_buf, 0, i, &v)?;
    }
    Ok(Value::Object(out))
}

fn ta_fill(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let (o, kind, buf, off, len) = this_ta(vm, &this)?;
    check_not_detached(vm, buf)?;
    let val = arg(args, 0);
    let start = if arg(args, 1).is_undefined() { 0 } else { rel_index(vm.to_number(&arg(args, 1))?, len) };
    let end = if arg(args, 2).is_undefined() { len } else { rel_index(vm.to_number(&arg(args, 2))?, len) };
    for i in start..end {
        write_typed_element(vm, kind, buf, off, i, &val)?;
    }
    Ok(Value::Object(o))
}

fn ta_copy_within(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let (o, kind, buf, off, len) = this_ta(vm, &this)?;
    check_not_detached(vm, buf)?;
    let to = rel_index(vm.to_number(&arg(args, 0))?, len);
    let from = rel_index(vm.to_number(&arg(args, 1))?, len);
    let end = if arg(args, 2).is_undefined() { len } else { rel_index(vm.to_number(&arg(args, 2))?, len) };
    let count = end.saturating_sub(from).min(len.saturating_sub(to));
    let bpe = kind.bytes_per_element();
    if count > 0
        && let ObjectKind::ArrayBuffer { data, detached } = &mut vm.heap.get_mut(buf).kind
        && !*detached
    {
        let src_start = off + from * bpe;
        let dst_start = off + to * bpe;
        data.copy_within(src_start..src_start + count * bpe, dst_start);
    }
    Ok(Value::Object(o))
}

fn ta_at(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let (_, kind, buf, off, len) = this_ta(vm, &this)?;
    check_not_detached(vm, buf)?;
    let n = vm.to_number(&arg(args, 0))?;
    let i = if n.is_nan() { 0i64 } else { n.trunc() as i64 };
    let k = if i < 0 { len as i64 + i } else { i };
    if k < 0 || (k as usize) >= len {
        return Ok(Value::Undefined);
    }
    Ok(read_typed_element(vm, kind, buf, off, k as usize))
}

fn ta_index_of(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let (_, kind, buf, off, len) = this_ta(vm, &this)?;
    check_not_detached(vm, buf)?;
    let needle = arg(args, 0);
    let from = if arg(args, 1).is_undefined() { 0 } else { rel_index(vm.to_number(&arg(args, 1))?, len) };
    for i in from..len {
        let v = read_typed_element(vm, kind, buf, off, i);
        if crate::value::strict_equals(&v, &needle) {
            return Ok(Value::Number(i as f64));
        }
    }
    Ok(Value::Number(-1.0))
}

fn ta_last_index_of(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let (_, kind, buf, off, len) = this_ta(vm, &this)?;
    check_not_detached(vm, buf)?;
    if len == 0 {
        return Ok(Value::Number(-1.0));
    }
    let needle = arg(args, 0);
    let from = if arg(args, 1).is_undefined() {
        len - 1
    } else {
        let n = vm.to_number(&arg(args, 1))?;
        if n.is_nan() {
            0
        } else if n < 0.0 {
            let k = len as f64 + n.trunc();
            if k < 0.0 {
                return Ok(Value::Number(-1.0));
            }
            k as usize
        } else {
            (n.trunc() as usize).min(len - 1)
        }
    };
    for i in (0..=from).rev() {
        let v = read_typed_element(vm, kind, buf, off, i);
        if crate::value::strict_equals(&v, &needle) {
            return Ok(Value::Number(i as f64));
        }
    }
    Ok(Value::Number(-1.0))
}

fn ta_includes(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let (_, kind, buf, off, len) = this_ta(vm, &this)?;
    check_not_detached(vm, buf)?;
    let needle = arg(args, 0);
    let from = if arg(args, 1).is_undefined() { 0 } else { rel_index(vm.to_number(&arg(args, 1))?, len) };
    for i in from..len {
        let v = read_typed_element(vm, kind, buf, off, i);
        if same_value_zero(&v, &needle) {
            return Ok(Value::Bool(true));
        }
    }
    Ok(Value::Bool(false))
}

fn ta_join(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let (_, kind, buf, off, len) = this_ta(vm, &this)?;
    check_not_detached(vm, buf)?;
    let sep = if arg(args, 0).is_undefined() { Rc::from(",") } else { vm.to_string(&arg(args, 0))? };
    let mut out = String::new();
    for i in 0..len {
        if i > 0 {
            out.push_str(&sep);
        }
        let v = read_typed_element(vm, kind, buf, off, i);
        out.push_str(&vm.to_string(&v)?);
    }
    Ok(Value::String(Rc::from(out)))
}

fn ta_to_string(vm: &mut Vm, this: Value, _args: &[Value], nt: Option<ObjRef>) -> R {
    ta_join(vm, this, &[], nt)
}

fn ta_reverse(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    let (o, kind, buf, off, len) = this_ta(vm, &this)?;
    check_not_detached(vm, buf)?;
    for i in 0..len / 2 {
        let j = len - 1 - i;
        let a = read_typed_element(vm, kind, buf, off, i);
        let b = read_typed_element(vm, kind, buf, off, j);
        write_typed_element(vm, kind, buf, off, i, &b)?;
        write_typed_element(vm, kind, buf, off, j, &a)?;
    }
    Ok(Value::Object(o))
}

fn ta_to_reversed(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    let (_, kind, buf, off, len) = this_ta(vm, &this)?;
    check_not_detached(vm, buf)?;
    let proto = vm.realm.typed_array_protos[kind as usize];
    let (out, dst_buf) = alloc_ta(vm, kind, len, proto)?;
    for i in 0..len {
        let v = read_typed_element(vm, kind, buf, off, len - 1 - i);
        write_typed_element(vm, kind, dst_buf, 0, i, &v)?;
    }
    Ok(Value::Object(out))
}

fn ta_sort_values(vm: &mut Vm, vals: &mut [Value], cmp: &Value) -> Result<(), Value> {
    if !cmp.is_undefined() && !vm.is_callable(cmp) {
        return Err(vm.type_error("The comparison function must be either a function or undefined"));
    }
    // Simple stable merge-like / insertion sort when comparator can throw, or fast sort_by for numeric default.
    if cmp.is_undefined() {
        vals.sort_by(|a, b| match (a, b) {
            (Value::Number(x), Value::Number(y)) => {
                if x.is_nan() && y.is_nan() {
                    std::cmp::Ordering::Equal
                } else if x.is_nan() {
                    std::cmp::Ordering::Greater
                } else if y.is_nan() {
                    std::cmp::Ordering::Less
                } else if *x == 0.0 && *y == 0.0 {
                    x.is_sign_positive().cmp(&y.is_sign_positive())
                } else {
                    x.partial_cmp(y).unwrap_or(std::cmp::Ordering::Equal)
                }
            }
            (Value::BigInt(x), Value::BigInt(y)) => x.cmp(y),
            _ => std::cmp::Ordering::Equal,
        });
        return Ok(());
    }
    // Fallible stable insertion sort for custom JS comparators.
    for i in 1..vals.len() {
        let key = vals[i].clone();
        let mut j = i;
        while j > 0 {
            let r = vm.call(cmp, Value::Undefined, &[vals[j - 1].clone(), key.clone()])?;
            let ord = vm.to_number(&r)?;
            if ord > 0.0 {
                vals[j] = vals[j - 1].clone();
                j -= 1;
            } else {
                break;
            }
        }
        vals[j] = key;
    }
    Ok(())
}

fn ta_sort(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let (o, kind, buf, off, len) = this_ta(vm, &this)?;
    check_not_detached(vm, buf)?;
    let mut vals: Vec<Value> = (0..len).map(|i| read_typed_element(vm, kind, buf, off, i)).collect();
    ta_sort_values(vm, &mut vals, &arg(args, 0))?;
    for (i, v) in vals.iter().enumerate() {
        write_typed_element(vm, kind, buf, off, i, v)?;
    }
    Ok(Value::Object(o))
}

fn ta_to_sorted(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let (_, kind, buf, off, len) = this_ta(vm, &this)?;
    check_not_detached(vm, buf)?;
    let mut vals: Vec<Value> = (0..len).map(|i| read_typed_element(vm, kind, buf, off, i)).collect();
    ta_sort_values(vm, &mut vals, &arg(args, 0))?;
    let proto = vm.realm.typed_array_protos[kind as usize];
    let (out, dst_buf) = alloc_ta(vm, kind, len, proto)?;
    for (i, v) in vals.iter().enumerate() {
        write_typed_element(vm, kind, dst_buf, 0, i, v)?;
    }
    Ok(Value::Object(out))
}

fn ta_for_each(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let (o, kind, buf, off, len) = this_ta(vm, &this)?;
    check_not_detached(vm, buf)?;
    let cb = arg(args, 0);
    let this_arg = arg(args, 1);
    for i in 0..len {
        let v = read_typed_element(vm, kind, buf, off, i);
        vm.call(&cb, this_arg.clone(), &[v, Value::Number(i as f64), Value::Object(o)])?;
    }
    Ok(Value::Undefined)
}

fn ta_map(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let (o, kind, buf, off, len) = this_ta(vm, &this)?;
    check_not_detached(vm, buf)?;
    let cb = arg(args, 0);
    let this_arg = arg(args, 1);
    let proto = vm.realm.typed_array_protos[kind as usize];
    let (out, dst_buf) = alloc_ta(vm, kind, len, proto)?;
    for i in 0..len {
        let v = read_typed_element(vm, kind, buf, off, i);
        let mapped = vm.call(&cb, this_arg.clone(), &[v, Value::Number(i as f64), Value::Object(o)])?;
        write_typed_element(vm, kind, dst_buf, 0, i, &mapped)?;
    }
    Ok(Value::Object(out))
}

fn ta_filter(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let (o, kind, buf, off, len) = this_ta(vm, &this)?;
    check_not_detached(vm, buf)?;
    let cb = arg(args, 0);
    let this_arg = arg(args, 1);
    let mut kept = Vec::new();
    for i in 0..len {
        let v = read_typed_element(vm, kind, buf, off, i);
        if vm.call(&cb, this_arg.clone(), &[v.clone(), Value::Number(i as f64), Value::Object(o)])?.truthy() {
            kept.push(v);
        }
    }
    let proto = vm.realm.typed_array_protos[kind as usize];
    let (out, dst_buf) = alloc_ta(vm, kind, kept.len(), proto)?;
    for (i, v) in kept.iter().enumerate() {
        write_typed_element(vm, kind, dst_buf, 0, i, v)?;
    }
    Ok(Value::Object(out))
}

fn ta_reduce(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let (o, kind, buf, off, len) = this_ta(vm, &this)?;
    check_not_detached(vm, buf)?;
    let cb = arg(args, 0);
    let (mut acc, start) = if args.len() >= 2 {
        (args[1].clone(), 0)
    } else if len > 0 {
        (read_typed_element(vm, kind, buf, off, 0), 1)
    } else {
        return Err(vm.type_error("Reduce of empty typed array with no initial value"));
    };
    for i in start..len {
        let v = read_typed_element(vm, kind, buf, off, i);
        acc = vm.call(&cb, Value::Undefined, &[acc, v, Value::Number(i as f64), Value::Object(o)])?;
    }
    Ok(acc)
}

fn ta_reduce_right(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let (o, kind, buf, off, len) = this_ta(vm, &this)?;
    check_not_detached(vm, buf)?;
    let cb = arg(args, 0);
    let (mut acc, end) = if args.len() >= 2 {
        (args[1].clone(), len)
    } else if len > 0 {
        (read_typed_element(vm, kind, buf, off, len - 1), len - 1)
    } else {
        return Err(vm.type_error("Reduce of empty typed array with no initial value"));
    };
    for i in (0..end).rev() {
        let v = read_typed_element(vm, kind, buf, off, i);
        acc = vm.call(&cb, Value::Undefined, &[acc, v, Value::Number(i as f64), Value::Object(o)])?;
    }
    Ok(acc)
}

fn ta_every(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let (o, kind, buf, off, len) = this_ta(vm, &this)?;
    check_not_detached(vm, buf)?;
    let cb = arg(args, 0);
    let this_arg = arg(args, 1);
    for i in 0..len {
        let v = read_typed_element(vm, kind, buf, off, i);
        if !vm.call(&cb, this_arg.clone(), &[v, Value::Number(i as f64), Value::Object(o)])?.truthy() {
            return Ok(Value::Bool(false));
        }
    }
    Ok(Value::Bool(true))
}

fn ta_some(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let (o, kind, buf, off, len) = this_ta(vm, &this)?;
    check_not_detached(vm, buf)?;
    let cb = arg(args, 0);
    let this_arg = arg(args, 1);
    for i in 0..len {
        let v = read_typed_element(vm, kind, buf, off, i);
        if vm.call(&cb, this_arg.clone(), &[v, Value::Number(i as f64), Value::Object(o)])?.truthy() {
            return Ok(Value::Bool(true));
        }
    }
    Ok(Value::Bool(false))
}

fn ta_find(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let (o, kind, buf, off, len) = this_ta(vm, &this)?;
    check_not_detached(vm, buf)?;
    let cb = arg(args, 0);
    let this_arg = arg(args, 1);
    for i in 0..len {
        let v = read_typed_element(vm, kind, buf, off, i);
        if vm.call(&cb, this_arg.clone(), &[v.clone(), Value::Number(i as f64), Value::Object(o)])?.truthy() {
            return Ok(v);
        }
    }
    Ok(Value::Undefined)
}

fn ta_find_index(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let (o, kind, buf, off, len) = this_ta(vm, &this)?;
    check_not_detached(vm, buf)?;
    let cb = arg(args, 0);
    let this_arg = arg(args, 1);
    for i in 0..len {
        let v = read_typed_element(vm, kind, buf, off, i);
        if vm.call(&cb, this_arg.clone(), &[v, Value::Number(i as f64), Value::Object(o)])?.truthy() {
            return Ok(Value::Number(i as f64));
        }
    }
    Ok(Value::Number(-1.0))
}

fn ta_find_last(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let (o, kind, buf, off, len) = this_ta(vm, &this)?;
    check_not_detached(vm, buf)?;
    let cb = arg(args, 0);
    let this_arg = arg(args, 1);
    for i in (0..len).rev() {
        let v = read_typed_element(vm, kind, buf, off, i);
        if vm.call(&cb, this_arg.clone(), &[v.clone(), Value::Number(i as f64), Value::Object(o)])?.truthy() {
            return Ok(v);
        }
    }
    Ok(Value::Undefined)
}

fn ta_find_last_index(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let (o, kind, buf, off, len) = this_ta(vm, &this)?;
    check_not_detached(vm, buf)?;
    let cb = arg(args, 0);
    let this_arg = arg(args, 1);
    for i in (0..len).rev() {
        let v = read_typed_element(vm, kind, buf, off, i);
        if vm.call(&cb, this_arg.clone(), &[v, Value::Number(i as f64), Value::Object(o)])?.truthy() {
            return Ok(Value::Number(i as f64));
        }
    }
    Ok(Value::Number(-1.0))
}

fn ta_keys(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    let (_, _, buf, _, len) = this_ta(vm, &this)?;
    check_not_detached(vm, buf)?;
    let keys: Vec<Value> = (0..len).map(|i| Value::Number(i as f64)).collect();
    let arr = vm.heap.alloc(Object::new(Some(vm.realm.array_proto), ObjectKind::Array(keys)));
    Ok(vm.new_iterator(IterState::Array { target: arr, index: 0 }))
}

fn ta_values(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    let (o, _, buf, _, _) = this_ta(vm, &this)?;
    check_not_detached(vm, buf)?;
    Ok(vm.new_iterator(IterState::TypedArray { target: o, index: 0 }))
}

fn ta_entries(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    let (_, kind, buf, off, len) = this_ta(vm, &this)?;
    check_not_detached(vm, buf)?;
    let mut pairs = Vec::with_capacity(len);
    for i in 0..len {
        let v = read_typed_element(vm, kind, buf, off, i);
        pairs.push(vm.new_array(vec![Value::Number(i as f64), v]));
    }
    let arr = vm.heap.alloc(Object::new(Some(vm.realm.array_proto), ObjectKind::Array(pairs)));
    Ok(vm.new_iterator(IterState::Array { target: arr, index: 0 }))
}
