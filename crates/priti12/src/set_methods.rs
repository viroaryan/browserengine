//! ES2025 Set methods (§24.2.4): `union`, `intersection`, `difference`,
//! `symmetricDifference`, `isSubsetOf`, `isSupersetOf` and `isDisjointFrom`.
//!
//! Each method follows the specification step by step: the argument is read through
//! GetSetRecord (`size`, `has`, `keys`, in that order), the receiver is iterated live where
//! the spec iterates `O.[[SetData]]` by index, and the result is a fresh `Set` whose
//! prototype is the realm's `%Set.prototype%` (no species lookup).

use crate::collections::{cursor_entry, method, normalize_zero, this_set};
use crate::heap::*;
use crate::numconv::to_integer_or_infinity;
use crate::value::*;
use crate::vm::Vm;

type R = Result<Val, Val>;

pub(crate) fn install(vm: &mut Vm, set_proto: ObjRef) {
    method(vm, set_proto, "union", 1, union);
    method(vm, set_proto, "intersection", 1, intersection);
    method(vm, set_proto, "difference", 1, difference);
    method(vm, set_proto, "symmetricDifference", 1, symmetric_difference);
    method(vm, set_proto, "isSubsetOf", 1, is_subset_of);
    method(vm, set_proto, "isSupersetOf", 1, is_superset_of);
    method(vm, set_proto, "isDisjointFrom", 1, is_disjoint_from);
}

/// A Set Record (§24.2.1.2).
struct SetRecord {
    obj: Val,
    size: f64,
    has: Val,
    keys: Val,
}

/// GetSetRecord (§24.2.1.3).
fn get_set_record(vm: &mut Vm, obj: &Val) -> Result<SetRecord, Val> {
    if !matches!(obj, Val::Object(_)) {
        return Err(vm.type_error_v("The argument must be a set-like object"));
    }
    let raw_size = vm.get_v(obj, "size")?;
    let num_size = vm.to_number_v(&raw_size)?;
    if num_size.is_nan() {
        return Err(vm.type_error_v("The 'size' property of a set-like object must be a number"));
    }
    let size = to_integer_or_infinity(num_size);
    if size < 0.0 {
        return Err(vm.range_error_v("The 'size' property of a set-like object must not be negative"));
    }
    let has = vm.get_v(obj, "has")?;
    if !vm.is_callable_v(&has) {
        return Err(vm.type_error_v("The 'has' property of a set-like object must be a function"));
    }
    let keys = vm.get_v(obj, "keys")?;
    if !vm.is_callable_v(&keys) {
        return Err(vm.type_error_v("The 'keys' property of a set-like object must be a function"));
    }
    Ok(SetRecord { obj: obj.clone(), size, has, keys })
}

/// An Iterator Record: the iterator object and the `next` method read once.
struct IterRecord {
    iter: Val,
    next: Val,
}

/// GetIteratorFromMethod(rec.obj, rec.keys) (§7.4.4).
fn keys_iterator(vm: &mut Vm, rec: &SetRecord) -> Result<IterRecord, Val> {
    let iter = vm.call_v(&rec.keys, rec.obj.clone(), &[])?;
    if !matches!(iter, Val::Object(_)) {
        return Err(vm.type_error_v("keys() of a set-like object must return an object"));
    }
    let next = vm.get_v(&iter, "next")?;
    Ok(IterRecord { iter, next })
}

/// IteratorStepValue (§7.4.10): `None` when the iterator is done.
fn step_value(vm: &mut Vm, it: &IterRecord) -> Result<Option<Val>, Val> {
    let result = vm.call_v(&it.next, it.iter.clone(), &[])?;
    if !matches!(result, Val::Object(_)) {
        return Err(vm.type_error_v("Iterator result is not an object"));
    }
    let done = vm.get_v(&result, "done")?;
    if done.truthy() {
        return Ok(None);
    }
    vm.get_v(&result, "value").map(Some)
}

/// IteratorClose with a normal completion (§7.4.11).
fn close(vm: &mut Vm, it: &IterRecord) -> Result<(), Val> {
    let ret = vm.get_v(&it.iter, "return")?;
    if ret.is_nullish() {
        return Ok(());
    }
    if !vm.is_callable_v(&ret) {
        return Err(vm.type_error_v("Iterator 'return' is not a function"));
    }
    let r = vm.call_v(&ret, it.iter.clone(), &[])?;
    if !matches!(r, Val::Object(_)) {
        return Err(vm.type_error_v("Iterator 'return' result is not an object"));
    }
    Ok(())
}

fn set_data(vm: &Vm, o: ObjRef) -> &OrderedSet {
    match &vm.heap.get(o).kind {
        ObjectKind::Set(s) => s,
        _ => unreachable!("receiver was checked to be a Set"),
    }
}

fn size_of(vm: &Vm, o: ObjRef) -> f64 {
    set_data(vm, o).len() as f64
}

fn contains(vm: &Vm, o: ObjRef, v: &Val) -> bool {
    set_data(vm, o).contains(v)
}

fn new_set(vm: &mut Vm, data: OrderedSet) -> Val {
    let proto = vm.realm.set_proto;
    Val::Object(vm.heap.alloc(Object::new(Some(proto), ObjectKind::Set(Box::new(data)))))
}

/// Calls `rec.has(e)` and converts the answer with ToBoolean.
fn other_has(vm: &mut Vm, rec: &SetRecord, e: &Val) -> Result<bool, Val> {
    Ok(vm.call_v(&rec.has, rec.obj.clone(), std::slice::from_ref(e))?.truthy())
}

/// Visits the receiver's elements live, by position: elements added while visiting are
/// visited, removed ones are skipped. `f` returns `false` to stop early.
fn each_live(vm: &mut Vm, o: ObjRef, mut f: impl FnMut(&mut Vm, Val) -> Result<bool, Val>) -> Result<bool, Val> {
    let (mut seq, mut hint) = (0u64, 0usize);
    while let Some((i, s, (e, _))) = cursor_entry(vm, o, seq, hint) {
        seq = s + 1;
        hint = i + 1;
        if !f(vm, e)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// §24.2.4.20 Set.prototype.union
fn union(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_set(vm, &this)?;
    let rec = get_set_record(vm, &args.first().cloned().unwrap_or(Val::Undefined))?;
    let it = keys_iterator(vm, &rec)?;
    let mut result = set_data(vm, o).clone();
    while let Some(next) = step_value(vm, &it)? {
        result.insert(normalize_zero(next));
    }
    Ok(new_set(vm, result))
}

/// §24.2.4.9 Set.prototype.intersection
fn intersection(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_set(vm, &this)?;
    let rec = get_set_record(vm, &args.first().cloned().unwrap_or(Val::Undefined))?;
    let mut result = OrderedSet::default();
    if size_of(vm, o) <= rec.size {
        each_live(vm, o, |vm, e| {
            if other_has(vm, &rec, &e)? {
                result.insert(e);
            }
            Ok(true)
        })?;
    } else {
        let it = keys_iterator(vm, &rec)?;
        while let Some(next) = step_value(vm, &it)? {
            let next = normalize_zero(next);
            if contains(vm, o, &next) {
                result.insert(next);
            }
        }
    }
    Ok(new_set(vm, result))
}

/// §24.2.4.5 Set.prototype.difference
fn difference(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_set(vm, &this)?;
    let rec = get_set_record(vm, &args.first().cloned().unwrap_or(Val::Undefined))?;
    let mut result = set_data(vm, o).clone();
    if size_of(vm, o) <= rec.size {
        // The spec walks the copy, so later changes to O do not matter.
        for e in result.to_vec() {
            if result.contains(&e) && other_has(vm, &rec, &e)? {
                result.remove(&e);
            }
        }
    } else {
        let it = keys_iterator(vm, &rec)?;
        while let Some(next) = step_value(vm, &it)? {
            result.remove(&normalize_zero(next));
        }
    }
    Ok(new_set(vm, result))
}

/// §24.2.4.15 Set.prototype.symmetricDifference
fn symmetric_difference(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_set(vm, &this)?;
    let rec = get_set_record(vm, &args.first().cloned().unwrap_or(Val::Undefined))?;
    let it = keys_iterator(vm, &rec)?;
    let mut result = set_data(vm, o).clone();
    while let Some(next) = step_value(vm, &it)? {
        let next = normalize_zero(next);
        let already = result.contains(&next);
        if contains(vm, o, &next) {
            if already {
                result.remove(&next);
            }
        } else if !already {
            result.insert(next);
        }
    }
    Ok(new_set(vm, result))
}

/// §24.2.4.11 Set.prototype.isSubsetOf
fn is_subset_of(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_set(vm, &this)?;
    let rec = get_set_record(vm, &args.first().cloned().unwrap_or(Val::Undefined))?;
    if size_of(vm, o) > rec.size {
        return Ok(Val::Bool(false));
    }
    let all = each_live(vm, o, |vm, e| other_has(vm, &rec, &e))?;
    Ok(Val::Bool(all))
}

/// §24.2.4.12 Set.prototype.isSupersetOf
fn is_superset_of(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_set(vm, &this)?;
    let rec = get_set_record(vm, &args.first().cloned().unwrap_or(Val::Undefined))?;
    if size_of(vm, o) < rec.size {
        return Ok(Val::Bool(false));
    }
    let it = keys_iterator(vm, &rec)?;
    while let Some(next) = step_value(vm, &it)? {
        if !contains(vm, o, &next) {
            close(vm, &it)?;
            return Ok(Val::Bool(false));
        }
    }
    Ok(Val::Bool(true))
}

/// §24.2.4.10 Set.prototype.isDisjointFrom
fn is_disjoint_from(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_set(vm, &this)?;
    let rec = get_set_record(vm, &args.first().cloned().unwrap_or(Val::Undefined))?;
    if size_of(vm, o) <= rec.size {
        let disjoint = each_live(vm, o, |vm, e| Ok(!other_has(vm, &rec, &e)?))?;
        return Ok(Val::Bool(disjoint));
    }
    let it = keys_iterator(vm, &rec)?;
    while let Some(next) = step_value(vm, &it)? {
        if contains(vm, o, &next) {
            close(vm, &it)?;
            return Ok(Val::Bool(false));
        }
    }
    Ok(Val::Bool(true))
}
