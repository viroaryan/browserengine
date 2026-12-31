//! `Iterator`, its helpers and the iterator proposals that ship in engines today:
//!
//! - the `Iterator` constructor, `Iterator.from` and %WrapForValidIteratorPrototype% (§27.1.3);
//! - the lazy helpers `map`, `filter`, `take`, `drop` and `flatMap`, which return objects
//!   of %IteratorHelperPrototype% (§27.1.2.1);
//! - the eager helpers `reduce`, `toArray`, `forEach`, `some`, `every` and `find`;
//! - `Iterator.concat` (iterator sequencing), `Iterator.zip` and `Iterator.zipKeyed`
//!   (joint iteration), `chunks` and `windows` (iterator chunking), `includes` and `join`;
//! - `Iterator.prototype[Symbol.dispose]`.
//!
//! The spec writes every lazy helper as a generator closure. Here each helper is a state
//! machine: `next` runs the closure up to its next `Yield`, and `return` resumes it with a
//! return completion, which closes the iterators it holds exactly where the closure would.
//! While a step runs, the helper reads as "executing", so re-entering it from a callback
//! throws a TypeError just as re-entering a running generator does.

use std::collections::VecDeque;
use std::rc::Rc;

use crate::heap::*;
use crate::numconv::to_integer_or_infinity;
use crate::value::*;
use crate::vm::Vm;

type R = Result<Val, Val>;

fn arg(args: &[Val], i: usize) -> Val {
    args.get(i).cloned().unwrap_or(Val::Undefined)
}

fn make_native(vm: &mut Vm, name: &str, len: u32, f: NativeFn, ctor: bool) -> ObjRef {
    let o = vm.heap.alloc(Object::new(Some(vm.realm.function_proto), ObjectKind::Native { f, ctor }));
    let ro = |v| Property { slot: Slot::Data(v), enumerable: false, writable: false, configurable: true };
    vm.heap.insert_prop(o, Rc::from("length"), ro(Val::Number(len as f64)));
    vm.heap.insert_prop(o, Rc::from("name"), ro(Val::str(name)));
    o
}

fn method(vm: &mut Vm, target: ObjRef, name: &str, len: u32, f: NativeFn) {
    let m = make_native(vm, name, len, f, false);
    vm.define_hidden_v(target, name, Val::Object(m));
}

// ---------------------------------------------------------------------------
// Iterator records and the abstract operations on them (§7.4)

/// GetIteratorDirect (§7.4.2): reads `next` once and keeps it.
fn get_iterator_direct(vm: &mut Vm, obj: &Val) -> Result<IterRec, Val> {
    let next = vm.get_v(obj, "next")?;
    Ok(IterRec { iter: obj.clone(), next })
}

/// GetMethod (§7.3.10) for a symbol key.
fn get_method_sym(vm: &mut Vm, v: &Val, sym: SymId) -> Result<Option<Val>, Val> {
    let f = vm.get_sym_v(v, sym)?;
    if f.is_nullish() {
        return Ok(None);
    }
    if !vm.is_callable_v(&f) {
        return Err(vm.type_error_v("Symbol.iterator is not a function"));
    }
    Ok(Some(f))
}

/// GetIteratorFlattenable (§7.4.4). `iterate_strings` selects iterate-string-primitives;
/// otherwise every primitive is rejected.
fn get_iterator_flattenable(vm: &mut Vm, obj: &Val, iterate_strings: bool) -> Result<IterRec, Val> {
    if !matches!(obj, Val::Object(_)) && !(iterate_strings && obj.is_str()) {
        return Err(vm.type_error_v("value is not an iterator or iterable object"));
    }
    let sym = vm.realm.sym_iterator;
    let iterator = match get_method_sym(vm, obj, sym)? {
        None => obj.clone(),
        Some(m) => vm.call_v(&m, obj.clone(), &[])?,
    };
    if !matches!(iterator, Val::Object(_)) {
        return Err(vm.type_error_v("iterator is not an object"));
    }
    get_iterator_direct(vm, &iterator)
}

/// GetIterator(obj, sync) (§7.4.3).
fn get_iterator_sync(vm: &mut Vm, obj: &Val) -> Result<IterRec, Val> {
    let sym = vm.realm.sym_iterator;
    let Some(m) = get_method_sym(vm, obj, sym)? else {
        let d = vm.display_v(obj);
        return Err(vm.type_error_v(&format!("{d} is not iterable")));
    };
    let iterator = vm.call_v(&m, obj.clone(), &[])?;
    if !matches!(iterator, Val::Object(_)) {
        return Err(vm.type_error_v("Result of the Symbol.iterator method is not an object"));
    }
    get_iterator_direct(vm, &iterator)
}

/// True when `next` is the shared built-in `next` of %ArrayIteratorPrototype% and friends,
/// so the step can take the interpreter's own fast path without a call.
fn is_builtin_next(vm: &Vm, rec: &IterRec) -> bool {
    let (Val::Object(n), Val::Object(it)) = (&rec.next, &rec.iter) else { return false };
    matches!(vm.heap.get(*it).kind, ObjectKind::Iterator(_))
        && matches!(vm.heap.get(*n).kind, ObjectKind::Native { f, .. } if f as usize == crate::builtins::iterator_next as NativeFn as usize)
}

/// IteratorStepValue (§7.4.8): `Ok(None)` once the iterator reports `done`.
fn step_value(vm: &mut Vm, rec: &IterRec) -> Result<Option<Val>, Val> {
    if is_builtin_next(vm, rec) {
        return vm.iter_next_v(&rec.iter);
    }
    let r = vm.call_v(&rec.next, rec.iter.clone(), &[])?;
    if !matches!(r, Val::Object(_)) {
        let d = vm.display_v(&r);
        return Err(vm.type_error_v(&format!("Iterator result {d} is not an object")));
    }
    if vm.get_v(&r, "done")?.truthy() {
        return Ok(None);
    }
    Ok(Some(vm.get_v(&r, "value")?))
}

/// IteratorStep (§7.4.7): like `step_value` but never reads `value`. Returns `true` on done.
fn step(vm: &mut Vm, rec: &IterRec) -> Result<bool, Val> {
    if is_builtin_next(vm, rec) {
        return Ok(vm.iter_next_v(&rec.iter)?.is_none());
    }
    let r = vm.call_v(&rec.next, rec.iter.clone(), &[])?;
    if !matches!(r, Val::Object(_)) {
        let d = vm.display_v(&r);
        return Err(vm.type_error_v(&format!("Iterator result {d} is not an object")));
    }
    Ok(vm.get_v(&r, "done")?.truthy())
}

/// IteratorClose (§7.4.11). `completion` is the completion the caller is leaving with:
/// a throw completion wins over anything `return` does; a normal or return completion is
/// replaced by an error from `return`, or by a TypeError when `return` gives a primitive.
pub(crate) fn iter_close(vm: &mut Vm, iter: &Val, completion: R) -> R {
    let inner = match vm.get_v(iter, "return") {
        Ok(m) if m.is_nullish() => return completion,
        Ok(m) if !vm.is_callable_v(&m) => Err(vm.type_error_v("iterator.return is not a function")),
        Ok(m) => vm.call_v(&m, iter.clone(), &[]),
        Err(e) => Err(e),
    };
    let completion = completion?;
    let r = inner?;
    if !matches!(r, Val::Object(_)) {
        return Err(vm.type_error_v("iterator.return() returned a non-object value"));
    }
    Ok(completion)
}

/// IteratorCloseAll (joint iteration): closes `iters` in reverse order, threading the
/// completion through each close.
fn iter_close_all(vm: &mut Vm, iters: &[Val], mut completion: R) -> R {
    for it in iters.iter().rev() {
        completion = iter_close(vm, it, completion);
    }
    completion
}

/// Closes `iter` because of `err` and returns the error to throw.
fn close_with(vm: &mut Vm, iter: &Val, err: Val) -> Val {
    match iter_close(vm, iter, Err(err)) {
        Err(e) => e,
        Ok(_) => unreachable!("closing with a throw completion always throws"),
    }
}

fn require_object(vm: &mut Vm, this: &Val, name: &str) -> Result<ObjRef, Val> {
    match this {
        Val::Object(o) => Ok(*o),
        _ => Err(vm.type_error_v(&format!("Iterator.prototype.{name} called on non-object"))),
    }
}

// ---------------------------------------------------------------------------
// Installation

pub fn install(vm: &mut Vm) {
    let realm = vm.realm;
    let proto = realm.iterator_proto;

    // %Iterator%
    let ctor = make_native(vm, "Iterator", 0, iterator_ctor, true);
    vm.heap.insert_prop(ctor, Rc::from("prototype"), Property::frozen(Val::Object(proto)));
    vm.realm.iterator_ctor = ctor;
    let g = vm.global;
    vm.define_hidden_v(g, "Iterator", Val::Object(ctor));
    method(vm, ctor, "from", 1, iterator_from);
    method(vm, ctor, "concat", 0, iterator_concat);
    method(vm, ctor, "zip", 1, iterator_zip);
    method(vm, ctor, "zipKeyed", 1, iterator_zip_keyed);

    // Iterator.prototype.constructor and [Symbol.toStringTag] are accessors whose setters
    // ignore the prototype itself (SetterThatIgnoresPrototypeProperties).
    let get_ctor = make_native(vm, "get constructor", 0, proto_get_constructor, false);
    let set_ctor = make_native(vm, "set constructor", 1, proto_set_constructor, false);
    vm.heap.insert_prop(
        proto,
        Rc::from("constructor"),
        Property { slot: Slot::Accessor { get: Some(get_ctor), set: Some(set_ctor) }, enumerable: false, writable: true, configurable: true },
    );
    let get_tag = make_native(vm, "get [Symbol.toStringTag]", 0, proto_get_tag, false);
    let set_tag = make_native(vm, "set [Symbol.toStringTag]", 1, proto_set_tag, false);
    vm.define_sym_accessor(proto, realm.sym_to_string_tag, Some(get_tag), Some(set_tag), false);

    method(vm, proto, "map", 1, proto_map);
    method(vm, proto, "filter", 1, proto_filter);
    method(vm, proto, "take", 1, proto_take);
    method(vm, proto, "drop", 1, proto_drop);
    method(vm, proto, "flatMap", 1, proto_flat_map);
    method(vm, proto, "reduce", 1, proto_reduce);
    method(vm, proto, "toArray", 0, proto_to_array);
    method(vm, proto, "forEach", 1, proto_for_each);
    method(vm, proto, "some", 1, proto_some);
    method(vm, proto, "every", 1, proto_every);
    method(vm, proto, "find", 1, proto_find);
    method(vm, proto, "includes", 1, proto_includes);
    method(vm, proto, "join", 1, proto_join);
    method(vm, proto, "chunks", 1, proto_chunks);
    method(vm, proto, "windows", 1, proto_windows);
    let dispose = make_native(vm, "[Symbol.dispose]", 0, proto_dispose, false);
    vm.define_sym_hidden_v(proto, realm.sym_dispose, Val::Object(dispose));
    // %AsyncIteratorPrototype%, the prototype of %AsyncGeneratorPrototype%.
    if let Some(async_proto) = vm.heap.get(realm.async_generator_proto).proto {
        let dispose = make_native(vm, "[Symbol.asyncDispose]", 0, async_proto_dispose, false);
        vm.define_sym_hidden_v(async_proto, realm.sym_async_dispose, Val::Object(dispose));
    }

    // %IteratorHelperPrototype%
    let hp = realm.iterator_helper_proto;
    method(vm, hp, "next", 0, helper_next);
    method(vm, hp, "return", 0, helper_return);
    vm.heap.get_mut(hp).insert_sym(
        realm.sym_to_string_tag,
        Property { slot: Slot::Data(Val::str("Iterator Helper")), enumerable: false, writable: false, configurable: true },
    );

    // %WrapForValidIteratorPrototype%
    let wp = realm.wrap_for_valid_iter_proto;
    method(vm, wp, "next", 0, wrap_next);
    method(vm, wp, "return", 0, wrap_return);
}

// ---------------------------------------------------------------------------
// The constructor and its statics

fn iterator_ctor(vm: &mut Vm, _this: Val, _args: &[Val], nt: Option<ObjRef>) -> R {
    let ctor = vm.realm.iterator_ctor;
    let Some(nt) = nt.filter(|&n| n != ctor) else {
        return Err(vm.type_error_v("Iterator is an abstract class and cannot be constructed directly"));
    };
    let proto = match vm.get_v(&Val::Object(nt), "prototype")? {
        Val::Object(p) => p,
        _ => {
            let d = vm.realm.iterator_proto;
            vm.intrinsic_in_realm_of(nt, d)?
        }
    };
    Ok(Val::Object(vm.heap.alloc(Object::new(Some(proto), ObjectKind::Ordinary))))
}

/// OrdinaryHasInstance(%Iterator%, v): is %Iterator.prototype% on `v`'s prototype chain?
fn inherits_from_iterator_proto(vm: &mut Vm, v: &Val) -> Result<bool, Val> {
    let Val::Object(mut o) = *v else { return Ok(false) };
    let target = vm.realm.iterator_proto;
    loop {
        match vm.get_proto_of_v(o)? {
            None => return Ok(false),
            Some(p) if p == target => return Ok(true),
            Some(p) => o = p,
        }
    }
}

fn iterator_from(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let rec = get_iterator_flattenable(vm, &arg(args, 0), true)?;
    if inherits_from_iterator_proto(vm, &rec.iter)? {
        return Ok(rec.iter);
    }
    let proto = vm.realm.wrap_for_valid_iter_proto;
    Ok(Val::Object(vm.heap.alloc(Object::new(Some(proto), ObjectKind::WrapForValidIter(rec)))))
}

fn wrapped_record(vm: &mut Vm, this: &Val, name: &str) -> Result<IterRec, Val> {
    if let Val::Object(o) = this
        && let ObjectKind::WrapForValidIter(rec) = &vm.heap.get(*o).kind
    {
        return Ok(rec.clone());
    }
    Err(vm.type_error_v(&format!("%WrapForValidIteratorPrototype%.{name} called on an incompatible receiver")))
}

fn wrap_next(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let rec = wrapped_record(vm, &this, "next")?;
    vm.call_v(&rec.next, rec.iter, &[])
}

fn wrap_return(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let rec = wrapped_record(vm, &this, "return")?;
    let m = vm.get_v(&rec.iter, "return")?;
    if m.is_nullish() {
        return Ok(vm.make_iter_result_v(Val::Undefined, true));
    }
    vm.call_v(&m, rec.iter, &[])
}

/// SetterThatIgnoresPrototypeProperties(this, %Iterator.prototype%, key, v).
fn setter_ignoring_proto(vm: &mut Vm, this: &Val, key: Val, v: Val) -> R {
    let Val::Object(o) = *this else {
        return Err(vm.type_error_v("setter called on non-object"));
    };
    if o == vm.realm.iterator_proto {
        return Err(vm.type_error_v("Cannot assign to read only property of Iterator.prototype"));
    }
    let desc = vm.get_own_property_descriptor_v(o, &key)?;
    if desc.is_undefined() {
        define_data(vm, o, &key, v)?;
    } else {
        vm.set_elem_v(this, &key, v, true)?;
    }
    Ok(Val::Undefined)
}

/// CreateDataPropertyOrThrow(o, key, v) for any property key.
fn define_data(vm: &mut Vm, o: ObjRef, key: &Val, v: Val) -> Result<(), Val> {
    let desc = vm.new_object_v();
    if let Val::Object(d) = &desc {
        vm.define_v(*d, Rc::from("value"), v);
        vm.define_v(*d, Rc::from("writable"), Val::Bool(true));
        vm.define_v(*d, Rc::from("enumerable"), Val::Bool(true));
        vm.define_v(*d, Rc::from("configurable"), Val::Bool(true));
    }
    if !vm.define_own_property_v(o, key, &desc)? {
        return Err(vm.type_error_v("Cannot define property"));
    }
    Ok(())
}

fn proto_get_constructor(vm: &mut Vm, _this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    Ok(Val::Object(vm.realm.iterator_ctor))
}

fn proto_set_constructor(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    setter_ignoring_proto(vm, &this, Val::str("constructor"), arg(args, 0))
}

fn proto_get_tag(_vm: &mut Vm, _this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    Ok(Val::str("Iterator"))
}

fn proto_set_tag(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let key = Val::Symbol(vm.realm.sym_to_string_tag);
    setter_ignoring_proto(vm, &this, key, arg(args, 0))
}

fn proto_dispose(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let m = vm.get_v(&this, "return")?;
    if !m.is_nullish() {
        if !vm.is_callable_v(&m) {
            return Err(vm.type_error_v("iterator.return is not a function"));
        }
        vm.call_v(&m, this, &[])?;
    }
    Ok(Val::Undefined)
}

/// %AsyncIteratorPrototype%[@@asyncDispose]() (explicit resource management, 27.1.3.1):
/// calls `this.return()` if there is one and returns a promise that fulfills with
/// undefined once its result settles. Every abrupt step rejects the promise instead of
/// throwing.
fn async_proto_dispose(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let p = vm.new_promise(None);
    let called = (|| -> Result<Option<Val>, Val> {
        let m = vm.get_v(&this, "return")?;
        if m.is_nullish() {
            return Ok(None);
        }
        if !vm.is_callable_v(&m) {
            return Err(vm.type_error_v("iterator.return is not a function"));
        }
        vm.call_v(&m, this.clone(), &[]).map(Some)
    })()
    .and_then(|r| r.map(|v| vm.promise_resolve_value(v)).transpose());
    match called {
        Err(e) => vm.reject_promise_v(p, e),
        Ok(None) => vm.resolve_promise_v(p, Val::Undefined)?,
        Ok(Some(wrapper)) => {
            let on_ok = vm.alloc_builtin_fn(ObjectKind::PromiseHelper(PromiseHelperKind::ReturnValue(Val::Undefined)), 1);
            vm.attach_promise_reaction(
                wrapper,
                PromiseReaction { on_fulfilled: Some(Val::Object(on_ok)), on_rejected: None, next: Some(Capability::Native(p)), async_resume: None },
            );
        }
    }
    Ok(Val::Object(p))
}

// ---------------------------------------------------------------------------
// Lazy helpers: construction

fn new_helper(vm: &mut Vm, underlying: Option<IterRec>, kind: HelperKind) -> Val {
    let proto = vm.realm.iterator_helper_proto;
    let data = Box::new(HelperData { underlying, counter: 0.0, finishing: false, kind });
    Val::Object(vm.heap.alloc(Object::new(Some(proto), ObjectKind::IterHelper { state: HelperState::SuspendedStart, data: Some(data) })))
}

fn callable_arg(vm: &mut Vm, this: &Val, f: &Val, name: &str) -> Result<(), Val> {
    if vm.is_callable_v(f) {
        return Ok(());
    }
    let d = vm.display_v(f);
    let e = vm.type_error_v(&format!("Iterator.prototype.{name}: {d} is not a function"));
    Err(close_with(vm, this, e))
}

fn proto_map(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    require_object(vm, &this, "map")?;
    let f = arg(args, 0);
    callable_arg(vm, &this, &f, "map")?;
    let rec = get_iterator_direct(vm, &this)?;
    Ok(new_helper(vm, Some(rec), HelperKind::Map { f }))
}

fn proto_filter(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    require_object(vm, &this, "filter")?;
    let f = arg(args, 0);
    callable_arg(vm, &this, &f, "filter")?;
    let rec = get_iterator_direct(vm, &this)?;
    Ok(new_helper(vm, Some(rec), HelperKind::Filter { f }))
}

fn proto_flat_map(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    require_object(vm, &this, "flatMap")?;
    let f = arg(args, 0);
    callable_arg(vm, &this, &f, "flatMap")?;
    let rec = get_iterator_direct(vm, &this)?;
    Ok(new_helper(vm, Some(rec), HelperKind::FlatMap { f, inner: None }))
}

/// The limit argument of `take` / `drop`: ToNumber, then a RangeError for NaN or a
/// negative integer. Every failure closes the receiver.
fn limit_arg(vm: &mut Vm, this: &Val, v: &Val, name: &str) -> Result<f64, Val> {
    let n = match vm.to_number_v(v) {
        Ok(n) => n,
        Err(e) => return Err(close_with(vm, this, e)),
    };
    if n.is_nan() {
        let e = vm.range_error_v(&format!("Iterator.prototype.{name}: limit must be a number"));
        return Err(close_with(vm, this, e));
    }
    let lim = to_integer_or_infinity(n);
    if lim < 0.0 || (lim.is_finite() && lim > 9_007_199_254_740_991.0) {
        let e = vm.range_error_v(&format!("Iterator.prototype.{name}: limit must be between 0 and 2^53 - 1"));
        return Err(close_with(vm, this, e));
    }
    Ok(lim)
}

fn proto_take(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    require_object(vm, &this, "take")?;
    let remaining = limit_arg(vm, &this, &arg(args, 0), "take")?;
    let rec = get_iterator_direct(vm, &this)?;
    Ok(new_helper(vm, Some(rec), HelperKind::Take { remaining }))
}

fn proto_drop(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    require_object(vm, &this, "drop")?;
    let remaining = limit_arg(vm, &this, &arg(args, 0), "drop")?;
    let rec = get_iterator_direct(vm, &this)?;
    Ok(new_helper(vm, Some(rec), HelperKind::Drop { remaining }))
}

/// The size argument of `chunks` / `windows`: a Number (no coercion), integral, and in
/// 1..=2^32-1. Every failure closes the receiver.
fn size_arg(vm: &mut Vm, this: &Val, v: &Val, name: &str) -> Result<usize, Val> {
    let Val::Number(n) = *v else {
        let e = vm.type_error_v(&format!("Iterator.prototype.{name}: size must be a number"));
        return Err(close_with(vm, this, e));
    };
    if !n.is_finite() || n.trunc() != n {
        let e = vm.type_error_v(&format!("Iterator.prototype.{name}: size must be an integer"));
        return Err(close_with(vm, this, e));
    }
    if !(1.0..=4_294_967_295.0).contains(&n) {
        let e = vm.range_error_v(&format!("Iterator.prototype.{name}: size must be between 1 and 2^32 - 1"));
        return Err(close_with(vm, this, e));
    }
    Ok(n as usize)
}

fn proto_chunks(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    require_object(vm, &this, "chunks")?;
    let size = size_arg(vm, &this, &arg(args, 0), "chunks")?;
    let rec = get_iterator_direct(vm, &this)?;
    Ok(new_helper(vm, Some(rec), HelperKind::Chunks { size, buf: Vec::new() }))
}

fn proto_windows(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    require_object(vm, &this, "windows")?;
    let size = size_arg(vm, &this, &arg(args, 0), "windows")?;
    let partial = match arg(args, 1) {
        Val::Undefined => false,
        v => match v.flatten_str().as_deref() {
            Some("only-full") => false,
            Some("allow-partial") => true,
            _ => {
                let e = vm.type_error_v("Iterator.prototype.windows: undersized must be \"only-full\" or \"allow-partial\"");
                return Err(close_with(vm, &this, e));
            }
        },
    };
    let rec = get_iterator_direct(vm, &this)?;
    Ok(new_helper(vm, Some(rec), HelperKind::Windows { size, partial, buf: VecDeque::new() }))
}

fn iterator_concat(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let sym = vm.realm.sym_iterator;
    let mut items = Vec::with_capacity(args.len());
    for item in args {
        if !matches!(item, Val::Object(_)) {
            let d = vm.display_v(item);
            return Err(vm.type_error_v(&format!("Iterator.concat: {d} is not an object")));
        }
        let Some(m) = get_method_sym(vm, item, sym)? else {
            return Err(vm.type_error_v("Iterator.concat: argument is not iterable"));
        };
        items.push((m, item.clone()));
    }
    Ok(new_helper(vm, None, HelperKind::Concat { items, idx: 0, inner: None }))
}

// ---------------------------------------------------------------------------
// Joint iteration: Iterator.zip / Iterator.zipKeyed

/// Reads `mode` and (for "longest") `padding` from the options argument.
fn zip_options(vm: &mut Vm, options: &Val) -> Result<(ZipMode, Val), Val> {
    let opts = match options {
        Val::Undefined => return Ok((ZipMode::Shortest, Val::Undefined)),
        Val::Object(_) => options.clone(),
        _ => return Err(vm.type_error_v("options must be an object")),
    };
    let mode = match vm.get_v(&opts, "mode")? {
        Val::Undefined => ZipMode::Shortest,
        v => match v.flatten_str().as_deref() {
            Some("shortest") => ZipMode::Shortest,
            Some("longest") => ZipMode::Longest,
            Some("strict") => ZipMode::Strict,
            _ => return Err(vm.type_error_v("mode must be \"shortest\", \"longest\" or \"strict\"")),
        },
    };
    let mut padding = Val::Undefined;
    if mode == ZipMode::Longest {
        padding = vm.get_v(&opts, "padding")?;
        if !padding.is_undefined() && !matches!(padding, Val::Object(_)) {
            return Err(vm.type_error_v("padding must be an object"));
        }
    }
    Ok((mode, padding))
}

fn rec_iters(iters: &[IterRec]) -> Vec<Val> {
    iters.iter().map(|r| r.iter.clone()).collect()
}

/// IfAbruptCloseIterators: on error, closes every iterator in `iters` (reverse order)
/// and returns the error to throw.
fn abrupt_close_all(vm: &mut Vm, iters: &[Val], err: Val) -> Val {
    match iter_close_all(vm, iters, Err(err)) {
        Err(e) => e,
        Ok(_) => unreachable!("closing with a throw completion always throws"),
    }
}

fn iterator_zip(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let iterables = arg(args, 0);
    if !matches!(iterables, Val::Object(_)) {
        return Err(vm.type_error_v("Iterator.zip: iterables must be an object"));
    }
    let (mode, padding_opt) = zip_options(vm, &arg(args, 1))?;
    let mut iters: Vec<IterRec> = Vec::new();
    let input = get_iterator_sync(vm, &iterables)?;
    loop {
        vm.native_tick()?;
        let next = match step_value(vm, &input) {
            Ok(v) => v,
            Err(e) => return Err(abrupt_close_all(vm, &rec_iters(&iters), e)),
        };
        let Some(next) = next else { break };
        match get_iterator_flattenable(vm, &next, false) {
            Ok(r) => iters.push(r),
            Err(e) => {
                let mut all = vec![input.iter.clone()];
                all.extend(rec_iters(&iters));
                return Err(abrupt_close_all(vm, &all, e));
            }
        }
    }
    let n = iters.len();
    let mut padding = Vec::new();
    if mode == ZipMode::Longest {
        if padding_opt.is_undefined() {
            padding = vec![Val::Undefined; n];
        } else {
            let pad_iter = match get_iterator_sync(vm, &padding_opt) {
                Ok(r) => r,
                Err(e) => return Err(abrupt_close_all(vm, &rec_iters(&iters), e)),
            };
            let mut using = true;
            for _ in 0..n {
                if using {
                    match step_value(vm, &pad_iter) {
                        Err(e) => return Err(abrupt_close_all(vm, &rec_iters(&iters), e)),
                        Ok(None) => using = false,
                        Ok(Some(v)) => padding.push(v),
                    }
                }
                if !using {
                    padding.push(Val::Undefined);
                }
            }
            if using && let Err(e) = iter_close(vm, &pad_iter.iter, Ok(Val::Undefined)) {
                return Err(abrupt_close_all(vm, &rec_iters(&iters), e));
            }
        }
    }
    Ok(new_zip(vm, iters, mode, padding, None))
}

fn iterator_zip_keyed(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let iterables = arg(args, 0);
    let Val::Object(io) = iterables else {
        return Err(vm.type_error_v("Iterator.zipKeyed: iterables must be an object"));
    };
    let (mode, padding_opt) = zip_options(vm, &arg(args, 1))?;
    let mut iters: Vec<IterRec> = Vec::new();
    let mut keys: Vec<Val> = Vec::new();
    let all_keys = vm.own_all_keys_v(io)?;
    for key in all_keys {
        vm.native_tick()?;
        let desc = match vm.get_own_property_descriptor_v(io, &key) {
            Ok(d) => d,
            Err(e) => return Err(abrupt_close_all(vm, &rec_iters(&iters), e)),
        };
        if desc.is_undefined() {
            continue;
        }
        match vm.get_v(&desc, "enumerable") {
            Ok(v) if v.truthy() => {}
            Ok(_) => continue,
            Err(e) => return Err(abrupt_close_all(vm, &rec_iters(&iters), e)),
        }
        let value = match vm.get_elem_v(&iterables, &key) {
            Ok(v) => v,
            Err(e) => return Err(abrupt_close_all(vm, &rec_iters(&iters), e)),
        };
        if value.is_undefined() {
            continue;
        }
        match get_iterator_flattenable(vm, &value, false) {
            Ok(r) => {
                keys.push(key);
                iters.push(r);
            }
            Err(e) => return Err(abrupt_close_all(vm, &rec_iters(&iters), e)),
        }
    }
    let mut padding = Vec::new();
    if mode == ZipMode::Longest {
        if padding_opt.is_undefined() {
            padding = vec![Val::Undefined; iters.len()];
        } else {
            for key in &keys {
                match vm.get_elem_v(&padding_opt, key) {
                    Ok(v) => padding.push(v),
                    Err(e) => return Err(abrupt_close_all(vm, &rec_iters(&iters), e)),
                }
            }
        }
    }
    Ok(new_zip(vm, iters, mode, padding, Some(keys)))
}

fn new_zip(vm: &mut Vm, iters: Vec<IterRec>, mode: ZipMode, padding: Vec<Val>, keys: Option<Vec<Val>>) -> Val {
    let open = (0..iters.len()).collect();
    let iters = iters.into_iter().map(Some).collect();
    new_helper(vm, None, HelperKind::Zip { iters, open, mode, padding, keys })
}

// ---------------------------------------------------------------------------
// Lazy helpers: next / return

/// The iterators a suspended helper holds open, in the order the spec closes them
/// (IteratorCloseAll goes through this list from the end).
fn open_iterators(data: &HelperData) -> Vec<Val> {
    match &data.kind {
        HelperKind::Zip { iters, open, .. } => {
            open.iter().filter_map(|&i| iters[i].as_ref().map(|r| r.iter.clone())).collect()
        }
        HelperKind::Concat { .. } => Vec::new(),
        _ => data.underlying.iter().map(|r| r.iter.clone()).collect(),
    }
}

/// Takes the helper out of `this` for a step, leaving it marked as executing.
fn begin(vm: &mut Vm, this: &Val, name: &str) -> Result<Result<Box<HelperData>, HelperState>, Val> {
    if let Val::Object(o) = this
        && let ObjectKind::IterHelper { state, data } = &mut vm.heap.get_mut(*o).kind
    {
        return match *state {
            HelperState::Executing => Err(vm.type_error_v("Iterator helper is already running")),
            HelperState::Completed => Ok(Err(HelperState::Completed)),
            s => {
                let d = data.take().expect("suspended helper keeps its data");
                *state = HelperState::Executing;
                let _ = s;
                Ok(Ok(d))
            }
        };
    }
    Err(vm.type_error_v(&format!("%IteratorHelperPrototype%.{name} called on an incompatible receiver")))
}

fn finish(vm: &mut Vm, o: ObjRef, data: Option<Box<HelperData>>) {
    if let ObjectKind::IterHelper { state, data: slot } = &mut vm.heap.get_mut(o).kind {
        *state = if data.is_some() { HelperState::SuspendedYield } else { HelperState::Completed };
        *slot = data;
    }
}

fn helper_next(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let mut data = match begin(vm, &this, "next")? {
        Ok(d) => d,
        Err(_) => return Ok(vm.make_iter_result_v(Val::Undefined, true)),
    };
    let Val::Object(o) = this else { unreachable!() };
    match run_step(vm, &mut data) {
        Ok(Some(v)) => {
            finish(vm, o, Some(data));
            Ok(vm.make_iter_result_v(v, false))
        }
        Ok(None) => {
            finish(vm, o, None);
            Ok(vm.make_iter_result_v(Val::Undefined, true))
        }
        Err(e) => {
            finish(vm, o, None);
            Err(e)
        }
    }
}

fn helper_return(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let state = match &this {
        Val::Object(o) => match &vm.heap.get(*o).kind {
            ObjectKind::IterHelper { state, .. } => *state,
            _ => return Err(vm.type_error_v("%IteratorHelperPrototype%.return called on an incompatible receiver")),
        },
        _ => return Err(vm.type_error_v("%IteratorHelperPrototype%.return called on an incompatible receiver")),
    };
    let Val::Object(o) = this else { unreachable!() };
    match state {
        HelperState::Executing => Err(vm.type_error_v("Iterator helper is already running")),
        HelperState::Completed => Ok(vm.make_iter_result_v(Val::Undefined, true)),
        HelperState::SuspendedStart => {
            // The helper is marked completed before its iterators are closed, so a
            // `next()` from inside a `return` method sees it finished.
            let data = take_data(vm, o);
            finish(vm, o, None);
            if let Some(d) = data {
                iter_close_all(vm, &open_iterators(&d), Ok(Val::Undefined))?;
            }
            Ok(vm.make_iter_result_v(Val::Undefined, true))
        }
        HelperState::SuspendedYield => {
            // GeneratorResumeAbrupt with a return completion: the helper runs (and reads as
            // executing) while it closes what it holds, then completes.
            let data = take_data(vm, o);
            if let ObjectKind::IterHelper { state, .. } = &mut vm.heap.get_mut(o).kind {
                *state = HelperState::Executing;
            }
            let r = match data {
                Some(d) => close_on_return(vm, *d),
                None => Ok(Val::Undefined),
            };
            finish(vm, o, None);
            r?;
            Ok(vm.make_iter_result_v(Val::Undefined, true))
        }
    }
}

fn take_data(vm: &mut Vm, o: ObjRef) -> Option<Box<HelperData>> {
    if let ObjectKind::IterHelper { data, .. } = &mut vm.heap.get_mut(o).kind { data.take() } else { None }
}

/// What a suspended helper does when it is resumed with a return completion at its
/// `Yield`: close what it holds, innermost first.
fn close_on_return(vm: &mut Vm, data: HelperData) -> R {
    let done = Ok(Val::Undefined);
    if data.finishing {
        // The last partial chunk / window is yielded after the underlying iterator is
        // exhausted; nothing is open any more.
        return done;
    }
    match data.kind {
        HelperKind::FlatMap { inner: Some(inner), .. } => {
            let outer = data.underlying.as_ref().map(|r| r.iter.clone()).unwrap_or(Val::Undefined);
            if let Err(e) = iter_close(vm, &inner.iter, Ok(Val::Undefined)) {
                return Err(close_with(vm, &outer, e));
            }
            iter_close(vm, &outer, done)
        }
        HelperKind::Concat { inner: Some(inner), .. } => iter_close(vm, &inner.iter, done),
        HelperKind::Concat { .. } => done,
        HelperKind::Zip { ref iters, ref open, .. } => {
            let list: Vec<Val> = open.iter().filter_map(|&i| iters[i].as_ref().map(|r| r.iter.clone())).collect();
            iter_close_all(vm, &list, done)
        }
        _ => match &data.underlying {
            Some(u) => iter_close(vm, &u.iter.clone(), done),
            None => done,
        },
    }
}

/// Runs one helper up to its next `Yield`. `Ok(Some(v))` yields `v`; `Ok(None)` means the
/// closure returned; `Err` means it threw (and has already closed what the spec closes).
fn run_step(vm: &mut Vm, data: &mut HelperData) -> Result<Option<Val>, Val> {
    if data.finishing {
        return Ok(None);
    }
    let under = data.underlying.clone();
    match &mut data.kind {
        HelperKind::Map { f } => {
            let u = under.expect("map has an underlying iterator");
            let Some(v) = step_value(vm, &u)? else { return Ok(None) };
            let counter = Val::Number(data.counter);
            data.counter += 1.0;
            match vm.call_v(f, Val::Undefined, &[v, counter]) {
                Ok(m) => Ok(Some(m)),
                Err(e) => Err(close_with(vm, &u.iter, e)),
            }
        }
        HelperKind::Filter { f } => {
            let u = under.expect("filter has an underlying iterator");
            loop {
                let Some(v) = step_value(vm, &u)? else { return Ok(None) };
                let counter = Val::Number(data.counter);
                data.counter += 1.0;
                match vm.call_v(f, Val::Undefined, &[v.clone(), counter]) {
                    Ok(sel) if sel.truthy() => return Ok(Some(v)),
                    Ok(_) => vm.native_tick()?,
                    Err(e) => return Err(close_with(vm, &u.iter, e)),
                }
            }
        }
        HelperKind::Take { remaining } => {
            let u = under.expect("take has an underlying iterator");
            if *remaining == 0.0 {
                iter_close(vm, &u.iter, Ok(Val::Undefined))?;
                return Ok(None);
            }
            if *remaining != f64::INFINITY {
                *remaining -= 1.0;
            }
            step_value(vm, &u)
        }
        HelperKind::Drop { remaining } => {
            let u = under.expect("drop has an underlying iterator");
            while *remaining > 0.0 {
                if *remaining != f64::INFINITY {
                    *remaining -= 1.0;
                }
                if step(vm, &u)? {
                    return Ok(None);
                }
                vm.native_tick()?;
            }
            step_value(vm, &u)
        }
        HelperKind::FlatMap { f, inner } => {
            let u = under.expect("flatMap has an underlying iterator");
            loop {
                if let Some(rec) = inner {
                    match step_value(vm, rec) {
                        Ok(Some(v)) => return Ok(Some(v)),
                        Ok(None) => {
                            *inner = None;
                            data.counter += 1.0;
                        }
                        Err(e) => return Err(close_with(vm, &u.iter, e)),
                    }
                    vm.native_tick()?;
                    continue;
                }
                let Some(v) = step_value(vm, &u)? else { return Ok(None) };
                let mapped = match vm.call_v(f, Val::Undefined, &[v, Val::Number(data.counter)]) {
                    Ok(m) => m,
                    Err(e) => return Err(close_with(vm, &u.iter, e)),
                };
                match get_iterator_flattenable(vm, &mapped, false) {
                    Ok(r) => *inner = Some(r),
                    Err(e) => return Err(close_with(vm, &u.iter, e)),
                }
            }
        }
        HelperKind::Chunks { size, buf } => {
            let u = under.expect("chunks has an underlying iterator");
            loop {
                let Some(v) = step_value(vm, &u)? else {
                    if buf.is_empty() {
                        return Ok(None);
                    }
                    data.finishing = true;
                    let items = std::mem::take(buf);
                    return Ok(Some(vm.new_array_v(items)));
                };
                buf.push(v);
                if buf.len() == *size {
                    let items = std::mem::take(buf);
                    return Ok(Some(vm.new_array_v(items)));
                }
                vm.native_tick()?;
            }
        }
        HelperKind::Windows { size, partial, buf } => {
            let u = under.expect("windows has an underlying iterator");
            loop {
                let Some(v) = step_value(vm, &u)? else {
                    if *partial && !buf.is_empty() && buf.len() < *size {
                        data.finishing = true;
                        let items: Vec<Val> = buf.iter().cloned().collect();
                        return Ok(Some(vm.new_array_v(items)));
                    }
                    return Ok(None);
                };
                if buf.len() == *size {
                    buf.pop_front();
                }
                buf.push_back(v);
                if buf.len() == *size {
                    let items: Vec<Val> = buf.iter().cloned().collect();
                    return Ok(Some(vm.new_array_v(items)));
                }
                vm.native_tick()?;
            }
        }
        HelperKind::Concat { items, idx, inner } => loop {
            if let Some(rec) = inner {
                match step_value(vm, rec)? {
                    Some(v) => return Ok(Some(v)),
                    None => *inner = None,
                }
                continue;
            }
            if *idx >= items.len() {
                return Ok(None);
            }
            let (m, iterable) = items[*idx].clone();
            *idx += 1;
            let it = vm.call_v(&m, iterable, &[])?;
            if !matches!(it, Val::Object(_)) {
                return Err(vm.type_error_v("Iterator.concat: iterator is not an object"));
            }
            *inner = Some(get_iterator_direct(vm, &it)?);
        },
        HelperKind::Zip { iters, open, mode, padding, keys } => {
            let n = iters.len();
            if n == 0 {
                return Ok(None);
            }
            let open_list =
                |iters: &Vec<Option<IterRec>>, open: &Vec<usize>| -> Vec<Val> { open.iter().filter_map(|&i| iters[i].as_ref().map(|r| r.iter.clone())).collect() };
            let mut results = Vec::with_capacity(n);
            for i in 0..n {
                let Some(rec) = iters[i].clone() else {
                    results.push(padding[i].clone());
                    continue;
                };
                let r = step_value(vm, &rec);
                let v = match r {
                    Err(e) => {
                        open.retain(|&k| k != i);
                        return Err(iter_close_all(vm, &open_list(iters, open), Err(e)).unwrap_err());
                    }
                    Ok(v) => v,
                };
                let Some(v) = v else {
                    open.retain(|&k| k != i);
                    match mode {
                        ZipMode::Shortest => {
                            iter_close_all(vm, &open_list(iters, open), Ok(Val::Undefined))?;
                            return Ok(None);
                        }
                        ZipMode::Strict => {
                            if i != 0 {
                                let e = vm.type_error_v("Iterator.zip: iterators have different lengths (strict mode)");
                                return Err(iter_close_all(vm, &open_list(iters, open), Err(e)).unwrap_err());
                            }
                            for k in 1..n {
                                let rk = iters[k].clone().expect("strict zip keeps every iterator");
                                match step(vm, &rk) {
                                    Err(e) => {
                                        open.retain(|&x| x != k);
                                        return Err(iter_close_all(vm, &open_list(iters, open), Err(e)).unwrap_err());
                                    }
                                    Ok(true) => open.retain(|&x| x != k),
                                    Ok(false) => {
                                        let e = vm.type_error_v("Iterator.zip: iterators have different lengths (strict mode)");
                                        return Err(iter_close_all(vm, &open_list(iters, open), Err(e)).unwrap_err());
                                    }
                                }
                            }
                            return Ok(None);
                        }
                        ZipMode::Longest => {
                            if open.is_empty() {
                                return Ok(None);
                            }
                            iters[i] = None;
                            results.push(padding[i].clone());
                            continue;
                        }
                    }
                };
                results.push(v);
            }
            let out = match keys {
                None => vm.new_array_v(results),
                Some(keys) => {
                    let o = vm.heap.alloc(Object::new(None, ObjectKind::Ordinary));
                    for (k, v) in keys.iter().zip(results) {
                        define_data(vm, o, k, v)?;
                    }
                    Val::Object(o)
                }
            };
            Ok(Some(out))
        }
    }
}

// ---------------------------------------------------------------------------
// Eager helpers

fn proto_reduce(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    require_object(vm, &this, "reduce")?;
    let f = arg(args, 0);
    callable_arg(vm, &this, &f, "reduce")?;
    let rec = get_iterator_direct(vm, &this)?;
    let (mut acc, mut counter) = if args.len() < 2 {
        match step_value(vm, &rec)? {
            Some(v) => (v, 1.0),
            None => return Err(vm.type_error_v("Reduce of empty iterator with no initial value")),
        }
    } else {
        (args[1].clone(), 0.0)
    };
    while let Some(v) = step_value(vm, &rec)? {
        acc = match vm.call_v(&f, Val::Undefined, &[acc, v, Val::Number(counter)]) {
            Ok(a) => a,
            Err(e) => return Err(close_with(vm, &this, e)),
        };
        counter += 1.0;
        vm.native_tick()?;
    }
    Ok(acc)
}

fn proto_to_array(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    require_object(vm, &this, "toArray")?;
    let rec = get_iterator_direct(vm, &this)?;
    let mut items = Vec::new();
    while let Some(v) = step_value(vm, &rec)? {
        items.push(v);
        if items.len() > crate::vm::MAX_DENSE_ELEMENTS {
            return Err(vm.range_error_v("Invalid array length"));
        }
        vm.native_tick()?;
    }
    Ok(vm.new_array_v(items))
}

fn proto_for_each(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    require_object(vm, &this, "forEach")?;
    let f = arg(args, 0);
    callable_arg(vm, &this, &f, "forEach")?;
    let rec = get_iterator_direct(vm, &this)?;
    let mut counter = 0.0;
    while let Some(v) = step_value(vm, &rec)? {
        if let Err(e) = vm.call_v(&f, Val::Undefined, &[v, Val::Number(counter)]) {
            return Err(close_with(vm, &this, e));
        }
        counter += 1.0;
        vm.native_tick()?;
    }
    Ok(Val::Undefined)
}

#[derive(Clone, Copy)]
enum Search {
    Some,
    Every,
    Find,
}

fn search(vm: &mut Vm, this: Val, args: &[Val], which: Search, name: &str) -> R {
    require_object(vm, &this, name)?;
    let f = arg(args, 0);
    callable_arg(vm, &this, &f, name)?;
    let rec = get_iterator_direct(vm, &this)?;
    let mut counter = 0.0;
    while let Some(v) = step_value(vm, &rec)? {
        let r = match vm.call_v(&f, Val::Undefined, &[v.clone(), Val::Number(counter)]) {
            Ok(r) => r.truthy(),
            Err(e) => return Err(close_with(vm, &this, e)),
        };
        match which {
            Search::Some if r => return iter_close(vm, &this, Ok(Val::Bool(true))),
            Search::Every if !r => return iter_close(vm, &this, Ok(Val::Bool(false))),
            Search::Find if r => return iter_close(vm, &this, Ok(v)),
            _ => {}
        }
        counter += 1.0;
        vm.native_tick()?;
    }
    Ok(match which {
        Search::Some => Val::Bool(false),
        Search::Every => Val::Bool(true),
        Search::Find => Val::Undefined,
    })
}

fn proto_some(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    search(vm, this, args, Search::Some, "some")
}

fn proto_every(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    search(vm, this, args, Search::Every, "every")
}

fn proto_find(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    search(vm, this, args, Search::Find, "find")
}

fn proto_includes(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    require_object(vm, &this, "includes")?;
    let target = arg(args, 0);
    let to_skip = match arg(args, 1) {
        Val::Undefined => 0.0,
        Val::Number(n) if n.is_infinite() || (n.is_finite() && n.trunc() == n) => n,
        _ => {
            let e = vm.type_error_v("Iterator.prototype.includes: skippedElements must be an integer or Infinity");
            return Err(close_with(vm, &this, e));
        }
    };
    if to_skip < 0.0 {
        let e = vm.range_error_v("Iterator.prototype.includes: skippedElements must not be negative");
        return Err(close_with(vm, &this, e));
    }
    if to_skip.is_finite() && to_skip > 9_007_199_254_740_991.0 {
        let e = vm.range_error_v("Iterator.prototype.includes: skippedElements is too large");
        return Err(close_with(vm, &this, e));
    }
    let rec = get_iterator_direct(vm, &this)?;
    let mut skipped = 0.0;
    while let Some(v) = step_value(vm, &rec)? {
        if skipped < to_skip {
            skipped += 1.0;
        } else if val_same_value_zero(&v, &target) {
            return iter_close(vm, &this, Ok(Val::Bool(true)));
        }
        vm.native_tick()?;
    }
    Ok(Val::Bool(false))
}

fn proto_join(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    require_object(vm, &this, "join")?;
    let sep: Rc<str> = match arg(args, 0) {
        Val::Undefined => Rc::from(","),
        s => match vm.to_string_v(&s) {
            Ok(s) => s,
            Err(e) => return Err(close_with(vm, &this, e)),
        },
    };
    let rec = get_iterator_direct(vm, &this)?;
    let mut out = String::new();
    let mut first = true;
    while let Some(v) = step_value(vm, &rec)? {
        if !first {
            out.push_str(&sep);
        }
        first = false;
        if !v.is_nullish() {
            match vm.to_string_v(&v) {
                Ok(s) => out.push_str(&s),
                Err(e) => return Err(close_with(vm, &this, e)),
            }
        }
        if out.len() > (1 << 30) {
            return Err(vm.range_error_v("Invalid string length"));
        }
        vm.native_tick()?;
    }
    Ok(Val::str(&out))
}
