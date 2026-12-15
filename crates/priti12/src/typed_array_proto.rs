//! `%TypedArray%` (the abstract constructor) and `%TypedArray%.prototype` (ECMA-262 §23.2).
//!
//! Every method follows the spec's step order, because scripts can observe it: argument
//! conversions run `valueOf`, which may detach or shrink the buffer, and `@@species` lets a
//! subclass pick the result's constructor. After any such call the view is re-validated,
//! and element reads and writes go through [`ta_get`] / [`ta_set`], which act like
//! `TypedArrayGetElement` / `TypedArraySetElement`: an index that is no longer valid
//! reads `undefined` and drops the write.

use std::rc::Rc;

use crate::heap::*;
use crate::numconv::to_integer_or_infinity;
use crate::typed_array::{
    alloc_ta, arg, encode_typed_value, getter, make_native, method, read_typed_element, rel_index, store_typed_bytes,
    this_ta_raw,
};
use crate::value::{Val, val_same_value_zero, val_strict_equals};
use crate::vm::Vm;

type R = Result<Val, Val>;

// ---------------------------------------------------------------------------
// Views and element access

/// A validated typed array: the view, its element type, buffer, byte offset and the
/// length it had when it was validated.
#[derive(Clone, Copy)]
pub(crate) struct Ta {
    pub o: ObjRef,
    pub kind: TypedArrayKind,
    pub buf: ObjRef,
    pub off: usize,
    pub len: usize,
}

/// The current length of typed array `o`, or None when it is detached or out of bounds.
fn cur_len(vm: &Vm, o: ObjRef) -> Option<usize> {
    match vm.heap.get(o).kind {
        ObjectKind::TypedArray { kind, buffer, byte_offset, length } => vm.typed_array_len(kind, buffer, byte_offset, length),
        _ => None,
    }
}

/// ValidateTypedArray (§23.2.4.4): a typed array that is neither detached nor out of bounds.
pub(crate) fn validate(vm: &mut Vm, v: &Val) -> Result<Ta, Val> {
    let (o, kind, buf, off, raw) = this_ta_raw(vm, v)?;
    let len = vm
        .typed_array_len(kind, buf, off, raw)
        .ok_or_else(|| vm.type_error_v("TypedArray buffer is detached or out of bounds"))?;
    Ok(Ta { o, kind, buf, off, len })
}

/// ValidateTypedArray with write access: also rejects a view of an immutable buffer.
pub(crate) fn validate_writable(vm: &mut Vm, v: &Val) -> Result<Ta, Val> {
    let t = validate(vm, v)?;
    if vm.buffer_is_immutable(t.buf) {
        return Err(vm.type_error_v("Cannot modify a typed array backed by an immutable ArrayBuffer"));
    }
    Ok(t)
}

/// TypedArrayGetElement: element `i` of `o`, or `undefined` if `i` is no longer valid.
pub(crate) fn ta_get(vm: &Vm, o: ObjRef, i: usize) -> Val {
    let ObjectKind::TypedArray { kind, buffer, byte_offset, length } = vm.heap.get(o).kind else {
        return Val::Undefined;
    };
    match vm.typed_array_len(kind, buffer, byte_offset, length) {
        Some(len) if i < len => read_typed_element(vm, kind, buffer, byte_offset, i),
        _ => Val::Undefined,
    }
}

/// TypedArraySetElement: converts `v` (always), then stores it if `i` is still valid.
pub(crate) fn ta_set(vm: &mut Vm, o: ObjRef, i: f64, v: &Val) -> Result<(), Val> {
    let ObjectKind::TypedArray { kind, .. } = vm.heap.get(o).kind else { return Ok(()) };
    let bytes = encode_typed_value(vm, kind, v)?;
    store_encoded(vm, o, i, &bytes);
    Ok(())
}

/// Stores already-converted bytes at index `i` of `o` if `i` is a valid integer index.
fn store_encoded(vm: &mut Vm, o: ObjRef, i: f64, bytes: &[u8; 8]) {
    let ObjectKind::TypedArray { kind, buffer, byte_offset, length } = vm.heap.get(o).kind else { return };
    if i.is_nan() || i.fract() != 0.0 || i < 0.0 || (i == 0.0 && i.is_sign_negative()) {
        return;
    }
    let Some(len) = vm.typed_array_len(kind, buffer, byte_offset, length) else { return };
    if i >= len as f64 {
        return;
    }
    let bpe = kind.bytes_per_element();
    store_typed_bytes(vm, buffer, byte_offset + i as usize * bpe, &bytes[..bpe]);
}

fn callable(vm: &mut Vm, f: &Val, what: &str) -> Result<(), Val> {
    if vm.is_callable_v(f) {
        Ok(())
    } else {
        Err(vm.type_error_v(&format!("%TypedArray%.prototype.{what}: callback is not a function")))
    }
}

/// ToIntegerOrInfinity(ToNumber(v)).
fn to_int(vm: &mut Vm, v: &Val) -> Result<f64, Val> {
    Ok(to_integer_or_infinity(vm.to_number_v(v)?))
}

/// A relative start or end argument: `undefined` gives `default`.
fn rel_arg(vm: &mut Vm, v: &Val, len: usize, default: usize) -> Result<usize, Val> {
    if v.is_undefined() { Ok(default) } else { Ok(rel_index(vm.to_number_v(v)?, len)) }
}

// ---------------------------------------------------------------------------
// Creating typed arrays (§23.2.4)

/// TypedArrayCreateFromConstructor(constructor, argumentList).
/// Every caller writes into the result, so a result over an immutable buffer is refused,
/// except for `subarray`, which only makes a view (`write` false).
fn create_from_ctor(vm: &mut Vm, ctor: &Val, args: &[Val]) -> Result<Ta, Val> {
    create_from_ctor_mode(vm, ctor, args, true)
}

fn create_from_ctor_mode(vm: &mut Vm, ctor: &Val, args: &[Val], write: bool) -> Result<Ta, Val> {
    let made = vm.construct_v(ctor, args)?;
    let t = if write { validate_writable(vm, &made)? } else { validate(vm, &made)? };
    if let [Val::Number(n)] = args
        && (t.len as f64) < *n
    {
        return Err(vm.type_error_v("TypedArray constructor returned a typed array that is too short"));
    }
    Ok(t)
}

/// TypedArraySpeciesCreate(exemplar, argumentList).
fn species_create(vm: &mut Vm, exemplar: &Ta, args: &[Val]) -> Result<Ta, Val> {
    species_create_mode(vm, exemplar, args, true)
}

fn species_create_mode(vm: &mut Vm, exemplar: &Ta, args: &[Val], write: bool) -> Result<Ta, Val> {
    let default = Val::Object(vm.realm.typed_array_ctors[exemplar.kind as usize]);
    let ctor = vm.species_constructor_v(&Val::Object(exemplar.o), default)?;
    let result = create_from_ctor_mode(vm, &ctor, args, write)?;
    if result.kind.is_bigint() != exemplar.kind.is_bigint() {
        return Err(vm.type_error_v("TypedArray species constructor returned an array with a different content type"));
    }
    Ok(result)
}

/// TypedArrayCreateSameType(exemplar, «length»).
fn create_same_type(vm: &mut Vm, kind: TypedArrayKind, len: usize) -> Result<Ta, Val> {
    let proto = vm.realm.typed_array_protos[kind as usize];
    let (o, buf) = alloc_ta(vm, kind, len, proto)?;
    Ok(Ta { o, kind, buf, off: 0, len })
}

// ---------------------------------------------------------------------------
// Installation

pub(crate) fn install(vm: &mut Vm, base_ctor: ObjRef, base_proto: ObjRef) {
    method(vm, base_ctor, "from", 1, ta_from);
    method(vm, base_ctor, "of", 0, ta_of);
    let species = vm.realm.sym_species;
    let sp = make_native(vm, "get [Symbol.species]", 0, crate::builtins::species_identity, false);
    vm.define_sym_accessor(base_ctor, species, Some(sp), None, false);

    getter(vm, base_proto, "buffer", ta_buffer);
    getter(vm, base_proto, "byteLength", ta_byte_length);
    getter(vm, base_proto, "byteOffset", ta_byte_offset);
    getter(vm, base_proto, "length", ta_length);

    let methods: &[(&str, u32, NativeFn)] = &[
        ("at", 1, ta_at),
        ("copyWithin", 2, ta_copy_within),
        ("entries", 0, ta_entries),
        ("every", 1, ta_every),
        ("fill", 1, ta_fill),
        ("filter", 1, ta_filter),
        ("find", 1, ta_find),
        ("findIndex", 1, ta_find_index),
        ("findLast", 1, ta_find_last),
        ("findLastIndex", 1, ta_find_last_index),
        ("forEach", 1, ta_for_each),
        ("includes", 1, ta_includes),
        ("indexOf", 1, ta_index_of),
        ("join", 1, ta_join),
        ("keys", 0, ta_keys),
        ("lastIndexOf", 1, ta_last_index_of),
        ("map", 1, ta_map),
        ("reduce", 1, ta_reduce),
        ("reduceRight", 1, ta_reduce_right),
        ("reverse", 0, ta_reverse),
        ("set", 1, ta_set_method),
        ("slice", 2, ta_slice),
        ("some", 1, ta_some),
        ("sort", 1, ta_sort),
        ("subarray", 2, ta_subarray),
        ("toLocaleString", 0, ta_to_locale_string),
        ("toReversed", 0, ta_to_reversed),
        ("toSorted", 1, ta_to_sorted),
        ("values", 0, ta_values),
        ("with", 2, ta_with),
    ];
    for &(name, len, f) in methods {
        method(vm, base_proto, name, len, f);
    }
    // %TypedArray%.prototype.toString is the same function object as Array.prototype.toString.
    let array_proto = vm.realm.array_proto;
    if let Some(Property { slot: Slot::Data(f), .. }) = vm.heap.get_prop(array_proto, "toString") {
        vm.define_hidden_v(base_proto, "toString", f);
    }
    let sym_it = vm.realm.sym_iterator;
    if let Some(Property { slot: Slot::Data(Val::Object(values)), .. }) = vm.heap.get_prop(base_proto, "values") {
        vm.heap.get_mut(base_proto).insert_sym(sym_it, Property::hidden(Val::Object(values)));
        vm.realm.typed_array_values = values;
    }
    let tag_sym = vm.realm.sym_to_string_tag;
    let tag_get = make_native(vm, "get [Symbol.toStringTag]", 0, ta_to_string_tag, false);
    vm.heap.get_mut(base_proto).insert_sym(
        tag_sym,
        Property { slot: Slot::Accessor { get: Some(tag_get), set: None }, enumerable: false, writable: false, configurable: true },
    );
}

// ---------------------------------------------------------------------------
// %TypedArray%.from / .of (§23.2.2)

fn ta_from(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let c = this;
    if !vm.is_constructor_v(&c) {
        return Err(vm.type_error_v("%TypedArray%.from: this is not a constructor"));
    }
    let source = arg(args, 0);
    let map_fn = arg(args, 1);
    let this_arg = arg(args, 2);
    let mapping = !map_fn.is_undefined();
    if mapping && !vm.is_callable_v(&map_fn) {
        return Err(vm.type_error_v("%TypedArray%.from: mapFn is not a function"));
    }
    let sym_it = vm.realm.sym_iterator;
    let using_iterator = if source.is_nullish() {
        Val::Undefined
    } else {
        let m = vm.get_sym_v(&source, sym_it)?;
        if !m.is_nullish() && !vm.is_callable_v(&m) {
            return Err(vm.type_error_v("%TypedArray%.from: @@iterator is not a function"));
        }
        m
    };
    if !using_iterator.is_nullish() {
        let values = iterator_to_list(vm, &source, &using_iterator)?;
        let target = create_from_ctor(vm, &c, &[Val::Number(values.len() as f64)])?;
        for (k, v) in values.into_iter().enumerate() {
            let mapped = if mapping { vm.call_v(&map_fn, this_arg.clone(), &[v, Val::Number(k as f64)])? } else { v };
            set_on(vm, target.o, k, &mapped)?;
        }
        return Ok(Val::Object(target.o));
    }
    let array_like = vm.to_object_v(&source)?;
    let len = length_of_array_like(vm, array_like)?;
    let target = create_from_ctor(vm, &c, &[Val::Number(len as f64)])?;
    for k in 0..len {
        let v = vm.get_v(&Val::Object(array_like), &k.to_string())?;
        let mapped = if mapping { vm.call_v(&map_fn, this_arg.clone(), &[v, Val::Number(k as f64)])? } else { v };
        set_on(vm, target.o, k, &mapped)?;
    }
    Ok(Val::Object(target.o))
}

fn ta_of(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    if !vm.is_constructor_v(&this) {
        return Err(vm.type_error_v("%TypedArray%.of: this is not a constructor"));
    }
    let target = create_from_ctor(vm, &this, &[Val::Number(args.len() as f64)])?;
    for (k, v) in args.iter().enumerate() {
        set_on(vm, target.o, k, v)?;
    }
    Ok(Val::Object(target.o))
}

/// `Set(O, k, v, true)` on an object that `create_from_ctor` validated as a typed array.
fn set_on(vm: &mut Vm, o: ObjRef, k: usize, v: &Val) -> Result<(), Val> {
    ta_set(vm, o, k as f64, v)
}

/// IteratorToList(GetIteratorFromMethod(obj, method)).
fn iterator_to_list(vm: &mut Vm, obj: &Val, method: &Val) -> Result<Vec<Val>, Val> {
    if let Val::Object(o) = obj
        && vm.typed_array_iteration_intact(*o)
        && matches!(method, Val::Object(m) if *m == vm.realm.typed_array_values)
    {
        let t = validate(vm, obj)?;
        return Ok((0..t.len).map(|i| read_typed_element(vm, t.kind, t.buf, t.off, i)).collect());
    }
    if let Val::Object(o) = obj
        && vm.array_iteration_intact(*o)
        && matches!(method, Val::Object(m) if *m == vm.realm.array_values)
    {
        return vm.iterate_to_vec_v(obj);
    }
    let iterator = vm.call_v(method, obj.clone(), &[])?;
    if !matches!(iterator, Val::Object(_)) {
        return Err(vm.type_error_v("Result of the Symbol.iterator method is not an object"));
    }
    let next = vm.get_v(&iterator, "next")?;
    let mut out = Vec::new();
    loop {
        let r = vm.call_v(&next, iterator.clone(), &[])?;
        if !matches!(r, Val::Object(_)) {
            return Err(vm.type_error_v("Iterator result is not an object"));
        }
        if vm.get_v(&r, "done")?.truthy() {
            return Ok(out);
        }
        out.push(vm.get_v(&r, "value")?);
    }
}

fn length_of_array_like(vm: &mut Vm, o: ObjRef) -> Result<usize, Val> {
    if let ObjectKind::Array(el) = &vm.heap.get(o).kind {
        return Ok(el.len());
    }
    let l = vm.get_v(&Val::Object(o), "length")?;
    let n = to_int(vm, &l)?;
    Ok(n.clamp(0.0, 9_007_199_254_740_991.0) as usize)
}

// ---------------------------------------------------------------------------
// Accessors

fn ta_to_string_tag(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    if let Val::Object(o) = this
        && let ObjectKind::TypedArray { kind, .. } = vm.heap.get(o).kind
    {
        return Ok(Val::str(kind.name()));
    }
    Ok(Val::Undefined)
}

fn ta_buffer(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    Ok(Val::Object(this_ta_raw(vm, &this)?.2))
}

fn ta_byte_length(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let (_, kind, buf, off, raw_len) = this_ta_raw(vm, &this)?;
    let len = vm.typed_array_len(kind, buf, off, raw_len).unwrap_or(0);
    Ok(Val::Number((len * kind.bytes_per_element()) as f64))
}

fn ta_byte_offset(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let (_, kind, buf, off, raw_len) = this_ta_raw(vm, &this)?;
    if vm.typed_array_len(kind, buf, off, raw_len).is_none() {
        return Ok(Val::Number(0.0));
    }
    Ok(Val::Number(off as f64))
}

fn ta_length(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let (_, kind, buf, off, raw_len) = this_ta_raw(vm, &this)?;
    let len = vm.typed_array_len(kind, buf, off, raw_len).unwrap_or(0);
    Ok(Val::Number(len as f64))
}

// ---------------------------------------------------------------------------
// Element access and search

fn ta_at(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let t = validate(vm, &this)?;
    let rel = to_int(vm, &arg(args, 0))?;
    let k = if rel >= 0.0 { rel } else { t.len as f64 + rel };
    if k < 0.0 || k >= t.len as f64 {
        return Ok(Val::Undefined);
    }
    Ok(ta_get(vm, t.o, k as usize))
}

fn ta_includes(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let t = validate(vm, &this)?;
    if t.len == 0 {
        return Ok(Val::Bool(false));
    }
    let n = to_int(vm, &arg(args, 1))?;
    if n == f64::INFINITY {
        return Ok(Val::Bool(false));
    }
    let start = if n >= 0.0 { n as usize } else { (t.len as f64 + n).max(0.0) as usize };
    let needle = arg(args, 0);
    for k in start..t.len {
        if val_same_value_zero(&ta_get(vm, t.o, k), &needle) {
            return Ok(Val::Bool(true));
        }
    }
    Ok(Val::Bool(false))
}

fn ta_index_of(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let t = validate(vm, &this)?;
    if t.len == 0 {
        return Ok(Val::Number(-1.0));
    }
    let n = to_int(vm, &arg(args, 1))?;
    if n == f64::INFINITY {
        return Ok(Val::Number(-1.0));
    }
    let start = if n >= 0.0 { n as usize } else { (t.len as f64 + n).max(0.0) as usize };
    let needle = arg(args, 0);
    // HasProperty(O, k) is false past the current length, so stop there.
    let end = cur_len(vm, t.o).unwrap_or(0).min(t.len);
    for k in start..end {
        if val_strict_equals(&ta_get(vm, t.o, k), &needle) {
            return Ok(Val::Number(k as f64));
        }
    }
    Ok(Val::Number(-1.0))
}

fn ta_last_index_of(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let t = validate(vm, &this)?;
    if t.len == 0 {
        return Ok(Val::Number(-1.0));
    }
    let n = if args.len() > 1 { to_int(vm, &args[1])? } else { t.len as f64 - 1.0 };
    if n == f64::NEG_INFINITY {
        return Ok(Val::Number(-1.0));
    }
    let k = if n >= 0.0 { n.min(t.len as f64 - 1.0) } else { t.len as f64 + n };
    if k < 0.0 {
        return Ok(Val::Number(-1.0));
    }
    let needle = arg(args, 0);
    let now = cur_len(vm, t.o).unwrap_or(0);
    for k in (0..=k as usize).rev() {
        if k < now && val_strict_equals(&ta_get(vm, t.o, k), &needle) {
            return Ok(Val::Number(k as f64));
        }
    }
    Ok(Val::Number(-1.0))
}

fn ta_join(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let t = validate(vm, &this)?;
    let sep: Rc<str> = if arg(args, 0).is_undefined() { Rc::from(",") } else { vm.to_string_v(&arg(args, 0))? };
    let mut out = String::new();
    for k in 0..t.len {
        if k > 0 {
            out.push_str(&sep);
        }
        let v = ta_get(vm, t.o, k);
        if !v.is_undefined() {
            out.push_str(&vm.to_string_v(&v)?);
        }
    }
    Ok(Val::String(Rc::from(out)))
}

fn ta_to_locale_string(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let t = validate(vm, &this)?;
    let mut out = String::new();
    for k in 0..t.len {
        if k > 0 {
            out.push(',');
        }
        let v = ta_get(vm, t.o, k);
        if !v.is_nullish() {
            let f = vm.get_v(&v, "toLocaleString")?;
            if !vm.is_callable_v(&f) {
                return Err(vm.type_error_v("toLocaleString is not a function"));
            }
            let r = vm.call_v(&f, v, &args[..args.len().min(2)])?;
            out.push_str(&vm.to_string_v(&r)?);
        }
    }
    Ok(Val::String(Rc::from(out)))
}

// ---------------------------------------------------------------------------
// Callback iteration

/// The shared loop of every / some / find* / forEach: calls `cb(value, k, O)` for each
/// `k` in `order`, stopping when `stop(value, k, result)` yields Some.
fn iterate<F>(vm: &mut Vm, this: &Val, args: &[Val], what: &str, reverse: bool, mut stop: F) -> Result<Option<Val>, Val>
where
    F: FnMut(&Val, usize, bool) -> Option<Val>,
{
    let t = validate(vm, this)?;
    let cb = arg(args, 0);
    callable(vm, &cb, what)?;
    let this_arg = arg(args, 1);
    for i in 0..t.len {
        let k = if reverse { t.len - 1 - i } else { i };
        let v = ta_get(vm, t.o, k);
        let r = vm.call_v(&cb, this_arg.clone(), &[v.clone(), Val::Number(k as f64), Val::Object(t.o)])?;
        if let Some(out) = stop(&v, k, r.truthy()) {
            return Ok(Some(out));
        }
    }
    Ok(None)
}

fn ta_every(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let r = iterate(vm, &this, args, "every", false, |_, _, ok| (!ok).then_some(Val::Bool(false)))?;
    Ok(r.unwrap_or(Val::Bool(true)))
}

fn ta_some(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let r = iterate(vm, &this, args, "some", false, |_, _, ok| ok.then_some(Val::Bool(true)))?;
    Ok(r.unwrap_or(Val::Bool(false)))
}

fn ta_find(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let r = iterate(vm, &this, args, "find", false, |v, _, ok| ok.then(|| v.clone()))?;
    Ok(r.unwrap_or(Val::Undefined))
}

fn ta_find_index(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let r = iterate(vm, &this, args, "findIndex", false, |_, k, ok| ok.then_some(Val::Number(k as f64)))?;
    Ok(r.unwrap_or(Val::Number(-1.0)))
}

fn ta_find_last(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let r = iterate(vm, &this, args, "findLast", true, |v, _, ok| ok.then(|| v.clone()))?;
    Ok(r.unwrap_or(Val::Undefined))
}

fn ta_find_last_index(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let r = iterate(vm, &this, args, "findLastIndex", true, |_, k, ok| ok.then_some(Val::Number(k as f64)))?;
    Ok(r.unwrap_or(Val::Number(-1.0)))
}

fn ta_for_each(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    iterate(vm, &this, args, "forEach", false, |_, _, _| None)?;
    Ok(Val::Undefined)
}

fn ta_map(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let t = validate(vm, &this)?;
    let cb = arg(args, 0);
    callable(vm, &cb, "map")?;
    let this_arg = arg(args, 1);
    let a = species_create(vm, &t, &[Val::Number(t.len as f64)])?;
    for k in 0..t.len {
        let v = ta_get(vm, t.o, k);
        let mapped = vm.call_v(&cb, this_arg.clone(), &[v, Val::Number(k as f64), Val::Object(t.o)])?;
        ta_set(vm, a.o, k as f64, &mapped)?;
    }
    Ok(Val::Object(a.o))
}

fn ta_filter(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let t = validate(vm, &this)?;
    let cb = arg(args, 0);
    callable(vm, &cb, "filter")?;
    let this_arg = arg(args, 1);
    let mut kept = Vec::new();
    for k in 0..t.len {
        let v = ta_get(vm, t.o, k);
        if vm.call_v(&cb, this_arg.clone(), &[v.clone(), Val::Number(k as f64), Val::Object(t.o)])?.truthy() {
            kept.push(v);
        }
    }
    let a = species_create(vm, &t, &[Val::Number(kept.len() as f64)])?;
    for (n, v) in kept.iter().enumerate() {
        ta_set(vm, a.o, n as f64, v)?;
    }
    Ok(Val::Object(a.o))
}

fn reduce_impl(vm: &mut Vm, this: &Val, args: &[Val], right: bool) -> R {
    let t = validate(vm, this)?;
    let cb = arg(args, 0);
    callable(vm, &cb, if right { "reduceRight" } else { "reduce" })?;
    let order: Vec<usize> = if right { (0..t.len).rev().collect() } else { (0..t.len).collect() };
    let mut it = order.into_iter();
    let mut acc = if args.len() >= 2 {
        args[1].clone()
    } else {
        match it.next() {
            Some(k) => ta_get(vm, t.o, k),
            None => return Err(vm.type_error_v("Reduce of empty array with no initial value")),
        }
    };
    for k in it {
        let v = ta_get(vm, t.o, k);
        acc = vm.call_v(&cb, Val::Undefined, &[acc, v, Val::Number(k as f64), Val::Object(t.o)])?;
    }
    Ok(acc)
}

fn ta_reduce(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    reduce_impl(vm, &this, args, false)
}

fn ta_reduce_right(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    reduce_impl(vm, &this, args, true)
}

// ---------------------------------------------------------------------------
// Iterators

fn ta_keys(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let t = validate(vm, &this)?;
    Ok(vm.new_iterator_v(IterState::Indexed { target: t.o, index: 0, mode: IndexedMode::Keys }))
}

fn ta_values(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let t = validate(vm, &this)?;
    Ok(vm.new_iterator_v(IterState::Indexed { target: t.o, index: 0, mode: IndexedMode::Values }))
}

fn ta_entries(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let t = validate(vm, &this)?;
    Ok(vm.new_iterator_v(IterState::Indexed { target: t.o, index: 0, mode: IndexedMode::Entries }))
}

// ---------------------------------------------------------------------------
// In-place changes

fn ta_fill(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let t = validate_writable(vm, &this)?;
    // The value is converted once, before the start and end arguments.
    let bytes = encode_typed_value(vm, t.kind, &arg(args, 0))?;
    let start = rel_arg(vm, &arg(args, 1), t.len, 0)?;
    let end = rel_arg(vm, &arg(args, 2), t.len, t.len)?;
    let now = cur_len(vm, t.o).ok_or_else(|| vm.type_error_v("TypedArray buffer is detached or out of bounds"))?;
    let end = end.min(now);
    let bpe = t.kind.bytes_per_element();
    if let ObjectKind::TypedArray { buffer, byte_offset, .. } = vm.heap.get(t.o).kind
        && let ObjectKind::ArrayBuffer { data, .. } = &mut vm.heap.get_mut(buffer).kind
    {
        for k in start..end {
            let at = byte_offset + k * bpe;
            if let Some(dst) = data.bytes_mut().get_mut(at..at + bpe) {
                dst.copy_from_slice(&bytes[..bpe]);
            }
        }
    }
    Ok(Val::Object(t.o))
}

fn ta_copy_within(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let t = validate_writable(vm, &this)?;
    let to = rel_index(vm.to_number_v(&arg(args, 0))?, t.len);
    let from = rel_index(vm.to_number_v(&arg(args, 1))?, t.len);
    let fin = rel_arg(vm, &arg(args, 2), t.len, t.len)?;
    let count = fin.saturating_sub(from).min(t.len.saturating_sub(to));
    if count == 0 {
        return Ok(Val::Object(t.o));
    }
    let len = cur_len(vm, t.o).ok_or_else(|| vm.type_error_v("TypedArray buffer is detached or out of bounds"))?;
    let bpe = t.kind.bytes_per_element();
    let limit = len * bpe + t.off;
    let to_b = to * bpe + t.off;
    let from_b = from * bpe + t.off;
    let count_b = count * bpe;
    // The count is clamped to what still fits below the current end of the view, then
    // the bytes move as by memmove (the spec copies backward when the ranges overlap).
    let n = if from_b < limit && to_b < limit { count_b.min(limit - from_b).min(limit - to_b) } else { 0 };
    if n > 0
        && let ObjectKind::ArrayBuffer { data, .. } = &mut vm.heap.get_mut(t.buf).kind
        && from_b + n <= data.len()
        && to_b + n <= data.len()
    {
        data.bytes_mut().copy_within(from_b..from_b + n, to_b);
    }
    Ok(Val::Object(t.o))
}

fn ta_reverse(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let t = validate_writable(vm, &this)?;
    let bpe = t.kind.bytes_per_element();
    if let ObjectKind::ArrayBuffer { data, .. } = &mut vm.heap.get_mut(t.buf).kind
        && let Some(view) = data.bytes_mut().get_mut(t.off..t.off + t.len * bpe)
    {
        for i in 0..t.len / 2 {
            let j = t.len - 1 - i;
            for b in 0..bpe {
                view.swap(i * bpe + b, j * bpe + b);
            }
        }
    }
    Ok(Val::Object(t.o))
}

fn ta_set_method(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (target, _, target_buf, ..) = this_ta_raw(vm, &this)?;
    if vm.buffer_is_immutable(target_buf) {
        return Err(vm.type_error_v("Cannot modify a typed array backed by an immutable ArrayBuffer"));
    }
    let off = to_int(vm, &arg(args, 1))?;
    if off < 0.0 {
        return Err(vm.range_error_v("offset is out of bounds"));
    }
    let source = arg(args, 0);
    if let Val::Object(so) = source
        && matches!(vm.heap.get(so).kind, ObjectKind::TypedArray { .. })
    {
        set_from_typed_array(vm, target, off, so)?;
    } else {
        set_from_array_like(vm, target, off, &source)?;
    }
    Ok(Val::Undefined)
}

/// SetTypedArrayFromTypedArray (§23.2.3.26.1).
fn set_from_typed_array(vm: &mut Vm, target: ObjRef, off: f64, source: ObjRef) -> Result<(), Val> {
    let t = validate(vm, &Val::Object(target))?;
    let s = validate(vm, &Val::Object(source))?;
    if t.kind.is_bigint() != s.kind.is_bigint() {
        return Err(vm.type_error_v("Cannot mix BigInt and other TypedArray types"));
    }
    if off == f64::INFINITY || s.len as f64 + off > t.len as f64 {
        return Err(vm.range_error_v("offset is out of bounds"));
    }
    let off = off as usize;
    let s_bpe = s.kind.bytes_per_element();
    // A snapshot of the source bytes, so overlapping views copy like memmove.
    let src: Vec<u8> = match &vm.heap.get(s.buf).kind {
        ObjectKind::ArrayBuffer { data, .. } => data.bytes().get(s.off..s.off + s.len * s_bpe).map(<[u8]>::to_vec).unwrap_or_default(),
        _ => Vec::new(),
    };
    let t_bpe = t.kind.bytes_per_element();
    if s.kind == t.kind {
        store_typed_bytes(vm, t.buf, t.off + off * t_bpe, &src);
        return Ok(());
    }
    let tmp = vm.heap.alloc(Object::new(
        None,
        ObjectKind::ArrayBuffer { data: src.into(), detached: false, max_byte_length: None, shared: false, immutable: false },
    ));
    for i in 0..s.len {
        let v = read_typed_element(vm, s.kind, tmp, 0, i);
        let bytes = encode_typed_value(vm, t.kind, &v)?;
        store_typed_bytes(vm, t.buf, t.off + (off + i) * t_bpe, &bytes[..t_bpe]);
    }
    Ok(())
}

/// SetTypedArrayFromArrayLike (§23.2.3.26.2).
fn set_from_array_like(vm: &mut Vm, target: ObjRef, off: f64, source: &Val) -> Result<(), Val> {
    let t = validate(vm, &Val::Object(target))?;
    let src = vm.to_object_v(source)?;
    let src_len = length_of_array_like(vm, src)?;
    if off == f64::INFINITY || src_len as f64 + off > t.len as f64 {
        return Err(vm.range_error_v("offset is out of bounds"));
    }
    let off = off as usize;
    // Fast path: a plain dense array of numbers into a non-BigInt view.
    if !t.kind.is_bigint()
        && let ObjectKind::Array(el) = &vm.heap.get(src).kind
        && el.len() == src_len
        && el.iter().all(|v| matches!(v, Val::Number(_)))
    {
        let nums: Vec<Val> = el.clone();
        for (k, v) in nums.iter().enumerate() {
            ta_set(vm, target, (off + k) as f64, v)?;
        }
        return Ok(());
    }
    for k in 0..src_len {
        let v = vm.get_v(&Val::Object(src), &k.to_string())?;
        ta_set(vm, target, (off + k) as f64, &v)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Sorting

/// The default typed-array order: numeric, -0 before +0, NaN last.
fn default_cmp(a: &Val, b: &Val) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match (a, b) {
        (Val::Number(x), Val::Number(y)) => {
            if x.is_nan() {
                return if y.is_nan() { Ordering::Equal } else { Ordering::Greater };
            }
            if y.is_nan() {
                return Ordering::Less;
            }
            if *x == 0.0 && *y == 0.0 {
                return x.is_sign_positive().cmp(&y.is_sign_positive());
            }
            x.partial_cmp(y).unwrap_or(Ordering::Equal)
        }
        (Val::SmallBigInt(x), Val::SmallBigInt(y)) => x.cmp(y),
        (Val::BigInt(x), Val::BigInt(y)) => x.cmp(y),
        // A heap BigInt never fits in i64, so its sign alone orders it against a small one.
        (Val::SmallBigInt(_), Val::BigInt(y)) => if y.is_neg() { Ordering::Greater } else { Ordering::Less },
        (Val::BigInt(x), Val::SmallBigInt(_)) => if x.is_neg() { Ordering::Less } else { Ordering::Greater },
        _ => Ordering::Equal,
    }
}

/// The elements of `t` sorted by `cmp` (or the default order); `cmp` was checked callable.
fn sorted_values(vm: &mut Vm, t: &Ta, cmp: &Val) -> Result<Vec<Val>, Val> {
    let mut vals: Vec<Val> = (0..t.len).map(|k| ta_get(vm, t.o, k)).collect();
    if cmp.is_undefined() {
        vals.sort_by(default_cmp);
        return Ok(vals);
    }
    crate::builtins::merge_sort_with_cmp(vm, vals, cmp)
}

fn check_comparator(vm: &mut Vm, cmp: &Val) -> Result<(), Val> {
    if !cmp.is_undefined() && !vm.is_callable_v(cmp) {
        return Err(vm.type_error_v("The comparison function must be either a function or undefined"));
    }
    Ok(())
}

fn ta_sort(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let cmp = arg(args, 0);
    check_comparator(vm, &cmp)?;
    let t = validate_writable(vm, &this)?;
    let vals = sorted_values(vm, &t, &cmp)?;
    for (k, v) in vals.iter().enumerate() {
        ta_set(vm, t.o, k as f64, v)?;
    }
    Ok(Val::Object(t.o))
}

fn ta_to_sorted(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let cmp = arg(args, 0);
    check_comparator(vm, &cmp)?;
    let t = validate(vm, &this)?;
    let a = create_same_type(vm, t.kind, t.len)?;
    let vals = sorted_values(vm, &t, &cmp)?;
    for (k, v) in vals.iter().enumerate() {
        ta_set(vm, a.o, k as f64, v)?;
    }
    Ok(Val::Object(a.o))
}

// ---------------------------------------------------------------------------
// Copies

fn ta_slice(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let t = validate(vm, &this)?;
    let start = rel_arg(vm, &arg(args, 0), t.len, 0)?;
    let end = rel_arg(vm, &arg(args, 1), t.len, t.len)?;
    let count = end.saturating_sub(start);
    let a = species_create(vm, &t, &[Val::Number(count as f64)])?;
    if count == 0 {
        return Ok(Val::Object(a.o));
    }
    let now = cur_len(vm, t.o).ok_or_else(|| vm.type_error_v("TypedArray buffer is detached or out of bounds"))?;
    let end = end.min(now);
    let count = end.saturating_sub(start);
    if t.kind == a.kind {
        // Byte copy, forward one byte at a time as the spec orders it (the result may
        // share the source's buffer).
        let bpe = t.kind.bytes_per_element();
        let (a_buf, a_off) = match vm.heap.get(a.o).kind {
            ObjectKind::TypedArray { buffer, byte_offset, .. } => (buffer, byte_offset),
            _ => return Ok(Val::Object(a.o)),
        };
        let src_b = start * bpe + t.off;
        let n = count * bpe;
        if a_buf == t.buf {
            if let ObjectKind::ArrayBuffer { data, .. } = &mut vm.heap.get_mut(t.buf).kind {
                let mut data = data.bytes_mut();
                for i in 0..n {
                    if let (Some(&b), true) = (data.get(src_b + i), a_off + i < data.len()) {
                        data[a_off + i] = b;
                    }
                }
            }
        } else {
            let bytes: Vec<u8> = match &vm.heap.get(t.buf).kind {
                ObjectKind::ArrayBuffer { data, .. } => {
                    // One guard at a time: `len` locks a shared buffer's block too.
                    let have = data.len();
                    data.bytes().get(src_b..(src_b + n).min(have)).map(<[u8]>::to_vec).unwrap_or_default()
                }
                _ => Vec::new(),
            };
            store_typed_bytes(vm, a_buf, a_off, &bytes);
        }
    } else {
        for (n, k) in (start..end).enumerate() {
            let v = ta_get(vm, t.o, k);
            ta_set(vm, a.o, n as f64, &v)?;
        }
    }
    Ok(Val::Object(a.o))
}

fn ta_subarray(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (o, kind, buf, off, raw_len) = this_ta_raw(vm, &this)?;
    let src_len = vm.typed_array_len(kind, buf, off, raw_len).unwrap_or(0);
    let start = rel_arg(vm, &arg(args, 0), src_len, 0)?;
    let begin = off + start * kind.bytes_per_element();
    let end_arg = arg(args, 1);
    let t = Ta { o, kind, buf, off, len: src_len };
    let args_list = if raw_len.is_none() && end_arg.is_undefined() {
        vec![Val::Object(buf), Val::Number(begin as f64)]
    } else {
        let end = rel_arg(vm, &end_arg, src_len, src_len)?;
        let new_len = end.saturating_sub(start);
        vec![Val::Object(buf), Val::Number(begin as f64), Val::Number(new_len as f64)]
    };
    let a = species_create_mode(vm, &t, &args_list, false)?;
    Ok(Val::Object(a.o))
}

fn ta_to_reversed(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let t = validate(vm, &this)?;
    let a = create_same_type(vm, t.kind, t.len)?;
    for k in 0..t.len {
        let v = ta_get(vm, t.o, t.len - 1 - k);
        ta_set(vm, a.o, k as f64, &v)?;
    }
    Ok(Val::Object(a.o))
}

fn ta_with(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let t = validate(vm, &this)?;
    let rel = to_int(vm, &arg(args, 0))?;
    let actual = if rel >= 0.0 { rel } else { t.len as f64 + rel };
    let value = if t.kind.is_bigint() {
        Val::from_bigint_rc(vm.to_bigint_v(&arg(args, 1))?)
    } else {
        Val::Number(vm.to_number_v(&arg(args, 1))?)
    };
    let now = cur_len(vm, t.o).unwrap_or(0);
    if actual < 0.0 || actual >= now as f64 {
        return Err(vm.range_error_v("Invalid typed array index"));
    }
    let actual = actual as usize;
    let a = create_same_type(vm, t.kind, t.len)?;
    for k in 0..t.len {
        let v = if k == actual { value.clone() } else { ta_get(vm, t.o, k) };
        ta_set(vm, a.o, k as f64, &v)?;
    }
    Ok(Val::Object(a.o))
}
