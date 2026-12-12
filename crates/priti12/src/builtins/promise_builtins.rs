//! `Promise`, `Promise.prototype` and the promise combinators (ECMA-262 §27.2).
//!
//! Every entry point goes through NewPromiseCapability(C), so subclasses, foreign
//! thenables and overridden `then` / `resolve` methods are observed exactly as the spec
//! orders them. The intrinsic %Promise% takes a fast path that skips the capability
//! executor but is otherwise indistinguishable.

use std::rc::Rc;

use super::*;
use crate::heap::Capability;

pub(super) fn install_promise(vm: &mut Vm, realm: crate::vm::Realm) {
    let p = realm.promise_proto;
    let c = constructor(vm, "Promise", 1, promise_ctor, p);
    vm.realm.promise_ctor = c;
    method(vm, p, "then", 2, promise_proto_then);
    method(vm, p, "catch", 1, promise_proto_catch);
    method(vm, p, "finally", 1, promise_proto_finally);
    method(vm, c, "resolve", 1, promise_static_resolve);
    method(vm, c, "reject", 1, promise_static_reject);
    method(vm, c, "all", 1, promise_static_all);
    method(vm, c, "allSettled", 1, promise_static_all_settled);
    method(vm, c, "race", 1, promise_static_race);
    method(vm, c, "any", 1, promise_static_any);
    method(vm, c, "allKeyed", 1, promise_static_all_keyed);
    method(vm, c, "allSettledKeyed", 1, promise_static_all_settled_keyed);
    method(vm, c, "withResolvers", 0, promise_static_with_resolvers);
    method(vm, c, "try", 1, promise_static_try);
    let sp = make_native(vm, "get [Symbol.species]", 0, crate::builtins::species_identity, false);
    vm.define_sym_accessor(c, realm.sym_species, Some(sp), None, false);
    let tag = realm.sym_to_string_tag;
    vm.heap.get_mut(p).insert_sym(tag, Property { slot: Slot::Data(Val::str("Promise")), enumerable: false, writable: false, configurable: true });
    let g = vm.global;
    method(vm, g, "queueMicrotask", 1, global_queue_microtask);
}

fn global_queue_microtask(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let f = arg(args, 0);
    if !vm.is_callable_v(&f) {
        return Err(vm.type_error_v("queueMicrotask argument is not a function"));
    }
    vm.jobs.push_back(crate::vm::Job::Callback { func: f, this: Val::Undefined, args: Vec::new() });
    Ok(Val::Undefined)
}

/// `new Promise(executor)` (§27.2.3.1).
fn promise_ctor(vm: &mut Vm, _this: Val, args: &[Val], nt: Option<ObjRef>) -> R {
    if nt.is_none() {
        return Err(vm.type_error_v("Promise constructor cannot be invoked without 'new'"));
    }
    let executor = arg(args, 0);
    if !vm.is_callable_v(&executor) {
        return Err(vm.type_error_v("Promise resolver is not a function"));
    }
    let proto = proto_from(vm, nt, vm.realm.promise_proto)?;
    let p = vm.new_promise(Some(proto));
    let (res, rej) = vm.make_promise_resolvers(p);
    if let Err(e) = vm.call_v(&executor, Val::Undefined, &[res, rej.clone()]) {
        if vm.terminating {
            return Err(e);
        }
        vm.call_v(&rej, Val::Undefined, &[e])?;
    }
    Ok(Val::Object(p))
}

fn this_promise(vm: &mut Vm, this: &Val, what: &str) -> Result<ObjRef, Val> {
    if let Val::Object(o) = this
        && matches!(vm.heap.get(*o).kind, ObjectKind::Promise(_))
    {
        return Ok(*o);
    }
    Err(vm.type_error_v(&format!("Method Promise.prototype.{what} called on incompatible receiver")))
}

fn intrinsic_promise(vm: &Vm) -> Val {
    Val::Object(vm.realm.promise_ctor)
}

/// `Promise.prototype.then` (§27.2.5.4).
fn promise_proto_then(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let p = this_promise(vm, &this, "then")?;
    let default = intrinsic_promise(vm);
    let c = vm.species_constructor_v(&this, default)?;
    let cap = vm.new_promise_capability(&c)?;
    let f1 = arg(args, 0);
    let f2 = arg(args, 1);
    let on_ful = vm.is_callable_v(&f1).then_some(f1);
    let on_rej = vm.is_callable_v(&f2).then_some(f2);
    let out = cap.promise_val();
    vm.perform_promise_then(p, on_ful, on_rej, Some(cap));
    Ok(out)
}

/// `Invoke(v, "then", args)`.
fn invoke_then(vm: &mut Vm, v: &Val, args: &[Val]) -> R {
    let then = match vm.inherited_data(v, "then", 1) {
        Some(t) => t,
        None => vm.get_v(v, "then")?,
    };
    if !vm.is_callable_v(&then) {
        return Err(vm.type_error_v("then is not a function"));
    }
    vm.call_v(&then, v.clone(), args)
}

/// `Promise.prototype.catch` (§27.2.5.1).
fn promise_proto_catch(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    invoke_then(vm, &this, &[Val::Undefined, arg(args, 0)])
}

/// `Promise.prototype.finally` (§27.2.5.3).
fn promise_proto_finally(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    if !matches!(this, Val::Object(_)) {
        return Err(vm.type_error_v("Promise.prototype.finally called on a non-object"));
    }
    let default = intrinsic_promise(vm);
    let c = vm.species_constructor_v(&this, default)?;
    let cb = arg(args, 0);
    let (then_f, catch_f) = if vm.is_callable_v(&cb) {
        let f = vm.alloc_builtin_fn(
            ObjectKind::PromiseHelper(PromiseHelperKind::Finally { on_finally: cb.clone(), ctor: c.clone(), is_reject: false }),
            1,
        );
        let r = vm.alloc_builtin_fn(ObjectKind::PromiseHelper(PromiseHelperKind::Finally { on_finally: cb, ctor: c, is_reject: true }), 1);
        (Val::Object(f), Val::Object(r))
    } else {
        (cb.clone(), cb)
    };
    invoke_then(vm, &this, &[then_f, catch_f])
}

fn require_ctor_object(vm: &mut Vm, this: &Val, what: &str) -> Result<(), Val> {
    if matches!(this, Val::Object(_)) {
        Ok(())
    } else {
        Err(vm.type_error_v(&format!("Promise.{what} called on a non-object")))
    }
}

/// `Promise.resolve` (§27.2.4.7).
fn promise_static_resolve(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    require_ctor_object(vm, &this, "resolve")?;
    vm.promise_resolve_with(&this, arg(args, 0))
}

/// `Promise.reject` (§27.2.4.6).
fn promise_static_reject(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let cap = vm.new_promise_capability(&this)?;
    vm.cap_reject(&cap, arg(args, 0))?;
    Ok(cap.promise_val())
}

/// `Promise.withResolvers` (§27.2.4.9).
fn promise_static_with_resolvers(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let cap = vm.new_promise_capability(&this)?;
    let (promise, resolve, reject) = vm.capability_fns(&cap);
    let obj = new_plain(vm);
    vm.define_v(obj, Rc::from("promise"), promise);
    vm.define_v(obj, Rc::from("resolve"), resolve);
    vm.define_v(obj, Rc::from("reject"), reject);
    Ok(Val::Object(obj))
}

/// `Promise.try` (§27.2.4.8).
fn promise_static_try(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    require_ctor_object(vm, &this, "try")?;
    let cap = vm.new_promise_capability(&this)?;
    let cb = arg(args, 0);
    let call_args = if args.len() > 1 { &args[1..] } else { &[] };
    match vm.call_v(&cb, Val::Undefined, call_args) {
        Ok(v) => {
            // A promise that already belongs to `C` is returned as is, not wrapped.
            if let Val::Object(o) = v
                && matches!(vm.heap.get(o).kind, ObjectKind::Promise(_))
            {
                let vc = match vm.inherited_data(&v, "constructor", 0) { Some(c) => c, None => vm.get_v(&v, "constructor")? };
                if val_same_value(&vc, &this) {
                    return Ok(v);
                }
            }
            vm.cap_resolve(&cap, v)?;
        }
        Err(e) => {
            if vm.terminating {
                return Err(e);
            }
            vm.cap_reject(&cap, e)?;
        }
    }
    Ok(cap.promise_val())
}

// ---------------------------------------------------------------------------
// Combinators

#[derive(Clone, Copy, PartialEq, Eq)]
enum Combinator {
    All,
    AllSettled,
    Race,
    Any,
}

/// IfAbruptRejectPromise(e, capability): rejects the capability's promise with `e` and
/// returns it, unless the script is being terminated.
fn reject_with(vm: &mut Vm, cap: &Capability, e: Val) -> R {
    if vm.terminating {
        return Err(e);
    }
    vm.cap_reject(cap, e)?;
    Ok(cap.promise_val())
}

/// NewPromiseCapability(C) with real resolving functions, so the element functions and
/// `capability.[[Reject]]` share one alreadyResolved record even for %Promise%.
fn fn_capability(vm: &mut Vm, c: &Val) -> Result<Capability, Val> {
    let cap = vm.new_promise_capability(c)?;
    let (promise, resolve, reject) = vm.capability_fns(&cap);
    Ok(Capability::custom(promise, resolve, reject))
}

/// GetPromiseResolve(C) (§27.2.4.1.1).
fn get_promise_resolve(vm: &mut Vm, c: &Val) -> Result<Val, Val> {
    let r = vm.get_v(c, "resolve")?;
    if !vm.is_callable_v(&r) {
        return Err(vm.type_error_v("Promise resolve is not a function"));
    }
    Ok(r)
}

fn internal_list(vm: &mut Vm) -> ObjRef {
    let Val::Object(o) = vm.new_array_v(Vec::new()) else { unreachable!("new array is an object") };
    o
}

/// Promise.all / allSettled / race / any (§27.2.4.1 – §27.2.4.5).
fn combinator(vm: &mut Vm, c: Val, iterable: Val, kind: Combinator) -> R {
    let cap = fn_capability(vm, &c)?;
    let promise_resolve = match get_promise_resolve(vm, &c) {
        Ok(r) => r,
        Err(e) => return reject_with(vm, &cap, e),
    };
    let iter = match vm.get_iterator_v(&iterable) {
        Ok(i) => i,
        Err(e) => return reject_with(vm, &cap, e),
    };
    // `done` is true once the iterator itself threw or finished: it is then not closed.
    let mut done = false;
    match perform_combinator(vm, &c, &iter, &cap, &promise_resolve, kind, &mut done) {
        Ok(v) => Ok(v),
        Err(e) => {
            if vm.terminating {
                return Err(e);
            }
            if !done {
                vm.iter_close_on_throw_v(&iter);
            }
            reject_with(vm, &cap, e)
        }
    }
}

fn perform_combinator(
    vm: &mut Vm,
    c: &Val,
    iter: &Val,
    cap: &Capability,
    promise_resolve: &Val,
    kind: Combinator,
    done: &mut bool,
) -> R {
    let list = internal_list(vm);
    let remaining = Rc::new(Cell::new(1usize));
    let (_, cap_resolve, cap_reject) = vm.capability_fns(cap);
    let mut index = 0usize;
    loop {
        let next = match vm.iter_next_v(iter) {
            Ok(Some(v)) => v,
            Ok(None) => {
                *done = true;
                break;
            }
            Err(e) => {
                *done = true;
                return Err(e);
            }
        };
        if kind != Combinator::Race {
            vm.promise_list_push(list, Val::Undefined);
        }
        let next_promise = vm.call_v(promise_resolve, c.clone(), &[next])?;
        let (on_ful, on_rej) = match kind {
            Combinator::Race => (cap_resolve.clone(), cap_reject.clone()),
            Combinator::All => {
                let f = PromiseHelperKind::AllElement {
                    index,
                    values: list,
                    remaining: Rc::clone(&remaining),
                    cap: cap.clone(),
                    called: Rc::new(Cell::new(false)),
                    keys: None,
                };
                (Val::Object(vm.alloc_builtin_fn(ObjectKind::PromiseHelper(f), 1)), cap_reject.clone())
            }
            Combinator::AllSettled => settled_pair(vm, index, list, &remaining, cap, None),
            Combinator::Any => {
                let f = PromiseHelperKind::AnyReject {
                    index,
                    errors: list,
                    remaining: Rc::clone(&remaining),
                    cap: cap.clone(),
                    called: Rc::new(Cell::new(false)),
                };
                (cap_resolve.clone(), Val::Object(vm.alloc_builtin_fn(ObjectKind::PromiseHelper(f), 1)))
            }
        };
        if kind != Combinator::Race {
            remaining.set(remaining.get() + 1);
        }
        invoke_then(vm, &next_promise, &[on_ful, on_rej])?;
        index += 1;
    }
    if kind != Combinator::Race {
        let rem = remaining.get() - 1;
        remaining.set(rem);
        if rem == 0 {
            if kind == Combinator::Any {
                return Err(vm.make_aggregate_error_v(list)?);
            }
            let result = vm.combinator_result_v(list, None)?;
            vm.cap_resolve(cap, result)?;
        }
    }
    Ok(cap.promise_val())
}

/// The resolve and reject element functions of Promise.allSettled, sharing one
/// alreadyCalled record.
fn settled_pair(vm: &mut Vm, index: usize, values: ObjRef, remaining: &Rc<Cell<usize>>, cap: &Capability, keys: Option<ObjRef>) -> (Val, Val) {
    let called = Rc::new(Cell::new(false));
    let mk = |vm: &mut Vm, is_reject: bool| {
        let k = PromiseHelperKind::AllSettledElement {
            index,
            values,
            remaining: Rc::clone(remaining),
            cap: cap.clone(),
            called: Rc::clone(&called),
            is_reject,
            keys,
        };
        Val::Object(vm.alloc_builtin_fn(ObjectKind::PromiseHelper(k), 1))
    };
    (mk(vm, false), mk(vm, true))
}

fn promise_static_all(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    combinator(vm, this, arg(args, 0), Combinator::All)
}

fn promise_static_all_settled(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    combinator(vm, this, arg(args, 0), Combinator::AllSettled)
}

fn promise_static_race(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    combinator(vm, this, arg(args, 0), Combinator::Race)
}

fn promise_static_any(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    combinator(vm, this, arg(args, 0), Combinator::Any)
}

// ---------------------------------------------------------------------------
// Keyed combinators (await-dictionary proposal): Promise.allKeyed / allSettledKeyed

fn promise_static_all_keyed(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    keyed_combinator(vm, this, arg(args, 0), false)
}

fn promise_static_all_settled_keyed(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    keyed_combinator(vm, this, arg(args, 0), true)
}

fn keyed_combinator(vm: &mut Vm, c: Val, promises: Val, settled: bool) -> R {
    let cap = fn_capability(vm, &c)?;
    let promise_resolve = match get_promise_resolve(vm, &c) {
        Ok(r) => r,
        Err(e) => return reject_with(vm, &cap, e),
    };
    let Val::Object(po) = promises else {
        let e = vm.type_error_v("Promise keyed combinator argument must be an object");
        return reject_with(vm, &cap, e);
    };
    match perform_keyed(vm, &c, po, &cap, &promise_resolve, settled) {
        Ok(v) => Ok(v),
        Err(e) => reject_with(vm, &cap, e),
    }
}

/// PerformPromiseAllKeyed (await-dictionary proposal).
fn perform_keyed(vm: &mut Vm, c: &Val, promises: ObjRef, cap: &Capability, promise_resolve: &Val, settled: bool) -> R {
    let all_keys = vm.own_all_keys_v(promises)?;
    let keys = internal_list(vm);
    let values = internal_list(vm);
    let remaining = Rc::new(Cell::new(1usize));
    let (_, _, cap_reject) = vm.capability_fns(cap);
    let mut index = 0usize;
    for key in all_keys {
        let desc = vm.get_own_property_descriptor_v(promises, &key)?;
        if desc.is_undefined() || !vm.get_v(&desc, "enumerable")?.truthy() {
            continue;
        }
        vm.promise_list_push(keys, key.clone());
        let value = vm.get_elem_v(&Val::Object(promises), &key)?;
        vm.promise_list_push(values, Val::Undefined);
        let next_promise = vm.call_v(promise_resolve, c.clone(), &[value])?;
        let (on_ful, on_rej) = if settled {
            settled_pair(vm, index, values, &remaining, cap, Some(keys))
        } else {
            let f = PromiseHelperKind::AllElement {
                index,
                values,
                remaining: Rc::clone(&remaining),
                cap: cap.clone(),
                called: Rc::new(Cell::new(false)),
                keys: Some(keys),
            };
            (Val::Object(vm.alloc_builtin_fn(ObjectKind::PromiseHelper(f), 1)), cap_reject.clone())
        };
        remaining.set(remaining.get() + 1);
        invoke_then(vm, &next_promise, &[on_ful, on_rej])?;
        index += 1;
    }
    let rem = remaining.get() - 1;
    remaining.set(rem);
    if rem == 0 {
        let result = vm.combinator_result_v(values, Some(keys))?;
        vm.cap_resolve(cap, result)?;
    }
    Ok(cap.promise_val())
}
