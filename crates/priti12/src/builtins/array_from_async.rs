//! `Array.fromAsync(asyncItems [, mapfn [, thisArg]])` (ECMA-262 §23.1.2.2).
//!
//! The spec runs the whole algorithm as an async abstract closure: every step may
//! `Await`, and any abrupt completion rejects the returned promise. This module runs that
//! closure as an explicit state machine. The state lives in one shared record
//! ([`FromAsyncSt`]); each `Await` attaches two built-in continuation functions
//! (`PromiseHelperKind::FromAsync`) that resume the machine at the recorded step.
//!
//! Three sources are handled, in the spec's order:
//! * an object with `@@asyncIterator`: stepped through its own `next`;
//! * an object with `@@iterator`: wrapped in the async-from-sync iterator (§27.1.6),
//!   so yielded promises are awaited and a rejection closes the sync iterator;
//! * anything else: an array-like, each element awaited in index order.
//!
//! A failing `mapfn` call, a rejected mapped value, a failed CreateDataPropertyOrThrow
//! and an index past 2^53 - 1 close the iterator (AsyncIteratorClose with a throw
//! completion: `return()` is called and awaited, then the original error rejects).

use std::cell::RefCell;
use std::rc::Rc;

use super::{arg, create_data_property_or_throw};
use crate::heap::*;
use crate::value::*;
use crate::vm::Vm;

type R = Result<Val, Val>;

/// Where the elements come from.
#[derive(Debug)]
pub(crate) enum FaSource {
    /// An async iterator record: the iterator and its cached `next`.
    Async { iter: Val, next: Val },
    /// A sync iterator record (an engine iterator object), consumed through
    /// CreateAsyncFromSyncIterator.
    Sync(ObjRef),
    /// An array-like object and its length.
    ArrayLike { obj: Val, len: f64 },
}

/// The state of one `Array.fromAsync` run.
#[derive(Debug)]
pub(crate) struct FromAsyncSt {
    /// The promise returned to the caller.
    pub promise: ObjRef,
    pub mapfn: Option<Val>,
    pub this_arg: Val,
    /// The result object `A`.
    pub a: Val,
    /// The next index to fill.
    pub k: f64,
    pub src: FaSource,
    /// The error being propagated while the iterator is closed.
    pub pending: Val,
}

impl FromAsyncSt {
    /// Every value the record keeps alive (for the garbage collector).
    pub(crate) fn for_each_val(&self, mut f: impl FnMut(&Val)) {
        f(&Val::Object(self.promise));
        if let Some(m) = &self.mapfn {
            f(m);
        }
        f(&self.this_arg);
        f(&self.a);
        f(&self.pending);
        match &self.src {
            FaSource::Async { iter, next } => {
                f(iter);
                f(next);
            }
            FaSource::Sync(o) => f(&Val::Object(*o)),
            FaSource::ArrayLike { obj, .. } => f(obj),
        }
    }
}

/// The `Await` point a continuation resumes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FaStep {
    /// The iterator's `next()` result settled.
    Next,
    /// The mapped value of an iterator element settled.
    Mapped,
    /// An array-like element settled.
    KValue,
    /// The mapped value of an array-like element settled.
    LikeMapped,
    /// The awaited `return()` of a closing iterator settled.
    Closed,
}

type St = Rc<RefCell<FromAsyncSt>>;

/// 2^53 - 1: the largest index CreateDataPropertyOrThrow may reach.
const MAX_SAFE: f64 = 9007199254740991.0;

/// `Array.fromAsync` itself: starts the closure and returns its promise.
pub(crate) fn from_async(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let promise = vm.new_promise(None);
    if let Err(e) = start(vm, promise, this, arg(args, 0), arg(args, 1), arg(args, 2)) {
        vm.reject_promise_v(promise, e);
    }
    Ok(Val::Object(promise))
}

/// GetMethod(v, @@sym) (§7.3.11).
fn get_method_sym(vm: &mut Vm, v: &Val, sym: SymId, what: &str) -> Result<Option<Val>, Val> {
    let m = vm.get_sym_v(v, sym)?;
    if m.is_nullish() {
        return Ok(None);
    }
    if !vm.is_callable_v(&m) {
        return Err(vm.type_error_v(&format!("Array.fromAsync: {what} is not a function")));
    }
    Ok(Some(m))
}

/// GetIteratorFromMethod (§7.4.4): the iterator and its `next`.
fn iterator_from_method(vm: &mut Vm, items: &Val, method: &Val) -> Result<(Val, Val), Val> {
    let iter = vm.call_v(method, items.clone(), &[])?;
    if !matches!(iter, Val::Object(_)) {
        return Err(vm.type_error_v("Array.fromAsync: the iterator method did not return an object"));
    }
    let next = vm.get_v(&iter, "next")?;
    Ok((iter, next))
}

/// The synchronous part of the closure, up to the first `Await`.
fn start(vm: &mut Vm, promise: ObjRef, c: Val, items: Val, mapfn: Val, this_arg: Val) -> Result<(), Val> {
    let mapfn = if mapfn.is_undefined() {
        None
    } else if vm.is_callable_v(&mapfn) {
        Some(mapfn)
    } else {
        return Err(vm.type_error_v("Array.fromAsync: when provided, the second argument must be a function"));
    };
    let sym_async = vm.realm.sym_async_iterator;
    let sym_sync = vm.realm.sym_iterator;
    let using_async = get_method_sym(vm, &items, sym_async, "@@asyncIterator")?;
    let using_sync = if using_async.is_none() { get_method_sym(vm, &items, sym_sync, "@@iterator")? } else { None };
    let src = if let Some(m) = using_async {
        let (iter, next) = iterator_from_method(vm, &items, &m)?;
        Some(FaSource::Async { iter, next })
    } else if let Some(m) = using_sync {
        let (iterator, next) = iterator_from_method(vm, &items, &m)?;
        match vm.new_iterator_v(IterState::Script { iterator, next }) {
            Val::Object(o) => Some(FaSource::Sync(o)),
            _ => unreachable!("new_iterator_v returns an object"),
        }
    } else {
        None
    };
    let st = match src {
        Some(src) => {
            let a = if vm.is_constructor_v(&c) { vm.construct_v(&c, &[])? } else { vm.new_array_v(Vec::new()) };
            Rc::new(RefCell::new(FromAsyncSt { promise, mapfn, this_arg, a, k: 0.0, src, pending: Val::Undefined }))
        }
        None => {
            let obj = vm.to_object_v(&items)?;
            let len = super::length_of(vm, obj)? as f64;
            let a = if vm.is_constructor_v(&c) {
                vm.construct_v(&c, &[Val::Number(len)])?
            } else {
                if len > 4294967295.0 {
                    return Err(vm.range_error_v("Invalid array length"));
                }
                let a = vm.new_array_v(Vec::new());
                vm.set_v(&a, Rc::from("length"), Val::Number(len), true)?;
                a
            };
            let src = FaSource::ArrayLike { obj: Val::Object(obj), len };
            let st = Rc::new(RefCell::new(FromAsyncSt { promise, mapfn, this_arg, a, k: 0.0, src, pending: Val::Undefined }));
            like_next(vm, &st);
            return Ok(());
        }
    };
    iter_next(vm, &st);
    Ok(())
}

fn reject(vm: &mut Vm, st: &St, e: Val) {
    let p = st.borrow().promise;
    vm.reject_promise_v(p, e);
}

fn resolve(vm: &mut Vm, st: &St) {
    let (p, a) = {
        let s = st.borrow();
        (s.promise, s.a.clone())
    };
    if let Err(e) = vm.resolve_promise_v(p, a) {
        vm.reject_promise_v(p, e);
    }
}

/// Await(v), resuming at `step`. A throwing PromiseResolve is an abrupt completion of
/// the Await itself, handled like a rejection.
fn await_(vm: &mut Vm, st: &St, step: FaStep, v: Val) {
    match vm.promise_resolve_value(v) {
        Ok(p) => {
            let on_ful = vm.alloc_builtin_fn(ObjectKind::PromiseHelper(PromiseHelperKind::FromAsync { st: st.clone(), step, rejected: false }), 1);
            let on_rej = vm.alloc_builtin_fn(ObjectKind::PromiseHelper(PromiseHelperKind::FromAsync { st: st.clone(), step, rejected: true }), 1);
            vm.perform_promise_then(p, Some(Val::Object(on_ful)), Some(Val::Object(on_rej)), None);
        }
        Err(e) => resume(vm, st.clone(), step, true, e),
    }
}

/// A continuation ran: `v` is the fulfillment value, or the rejection reason when
/// `rejected`.
pub(crate) fn resume(vm: &mut Vm, st: St, step: FaStep, rejected: bool, v: Val) {
    match step {
        FaStep::Closed => {
            // AsyncIteratorClose with a throw completion: whatever `return()` did, the
            // original error wins.
            let e = std::mem::replace(&mut st.borrow_mut().pending, Val::Undefined);
            reject(vm, &st, e);
        }
        FaStep::Next => {
            if rejected {
                return reject(vm, &st, v);
            }
            if let Err(e) = iter_result(vm, &st, &v) {
                reject(vm, &st, e);
            }
        }
        FaStep::Mapped => {
            if rejected {
                close_and_reject(vm, &st, v);
            } else {
                iter_define(vm, &st, v);
            }
        }
        FaStep::KValue => {
            if rejected {
                return reject(vm, &st, v);
            }
            let (mapfn, this_arg, k) = {
                let s = st.borrow();
                (s.mapfn.clone(), s.this_arg.clone(), s.k)
            };
            match mapfn {
                Some(f) => match vm.call_v(&f, this_arg, &[v, Val::Number(k)]) {
                    Ok(m) => await_(vm, &st, FaStep::LikeMapped, m),
                    Err(e) => reject(vm, &st, e),
                },
                None => like_define(vm, &st, v),
            }
        }
        FaStep::LikeMapped => {
            if rejected {
                reject(vm, &st, v);
            } else {
                like_define(vm, &st, v);
            }
        }
    }
}

// ---- iterator sources -------------------------------------------------------------------

/// One loop iteration: call `next()` and await its result.
fn iter_next(vm: &mut Vm, st: &St) {
    if vm.native_tick().is_err() {
        let e = vm.range_error_v("script terminated");
        return reject(vm, st, e);
    }
    if st.borrow().k >= MAX_SAFE {
        let e = vm.type_error_v("Array.fromAsync: too many elements");
        return close_and_reject(vm, st, e);
    }
    let step = match &st.borrow().src {
        FaSource::Async { iter, next } => Ok((Some((iter.clone(), next.clone())), None)),
        FaSource::Sync(o) => Ok((None, Some(*o))),
        FaSource::ArrayLike { .. } => Err(()),
    };
    let r = match step {
        Ok((Some((iter, next)), _)) => vm.call_v(&next, iter, &[]),
        Ok((None, Some(o))) => Ok(vm.async_from_sync_step(o, 0, None)),
        _ => unreachable!("iter_next on an array-like source"),
    };
    match r {
        Ok(v) => await_(vm, st, FaStep::Next, v),
        Err(e) => reject(vm, st, e),
    }
}

/// The awaited `next()` result: finish when done, otherwise map and store its value.
fn iter_result(vm: &mut Vm, st: &St, res: &Val) -> Result<(), Val> {
    if !matches!(res, Val::Object(_)) {
        return Err(vm.type_error_v("Iterator result is not an object"));
    }
    if vm.get_v(res, "done")?.truthy() {
        let (a, k) = {
            let s = st.borrow();
            (s.a.clone(), s.k)
        };
        vm.set_v(&a, Rc::from("length"), Val::Number(k), true)?;
        resolve(vm, st);
        return Ok(());
    }
    let value = vm.get_v(res, "value")?;
    let (mapfn, this_arg, k) = {
        let s = st.borrow();
        (s.mapfn.clone(), s.this_arg.clone(), s.k)
    };
    match mapfn {
        Some(f) => match vm.call_v(&f, this_arg, &[value, Val::Number(k)]) {
            Ok(m) => await_(vm, st, FaStep::Mapped, m),
            Err(e) => close_and_reject(vm, st, e),
        },
        None => iter_define(vm, st, value),
    }
    Ok(())
}

/// CreateDataPropertyOrThrow(A, k, v), closing the iterator if it fails.
fn iter_define(vm: &mut Vm, st: &St, v: Val) {
    match define_at_k(vm, st, v) {
        Ok(()) => iter_next(vm, st),
        Err(e) => close_and_reject(vm, st, e),
    }
}

fn define_at_k(vm: &mut Vm, st: &St, v: Val) -> Result<(), Val> {
    let (a, k) = {
        let s = st.borrow();
        (s.a.clone(), s.k)
    };
    let Val::Object(ao) = a else { return Err(vm.type_error_v("Array.fromAsync: the result is not an object")) };
    create_data_property_or_throw(vm, ao, &crate::numconv::number_to_string(k), v)?;
    st.borrow_mut().k = k + 1.0;
    Ok(())
}

/// AsyncIteratorClose(iteratorRecord, ThrowCompletion(err)) (§7.4.13), then reject.
fn close_and_reject(vm: &mut Vm, st: &St, err: Val) {
    let src = match &st.borrow().src {
        FaSource::Async { iter, .. } => Ok(iter.clone()),
        FaSource::Sync(o) => Err(Some(*o)),
        FaSource::ArrayLike { .. } => Err(None),
    };
    let inner = match src {
        Ok(iter) => {
            let ret = match vm.get_v(&iter, "return") {
                Ok(r) => r,
                Err(_) => return reject(vm, st, err),
            };
            if ret.is_nullish() {
                return reject(vm, st, err);
            }
            match vm.call_v(&ret, iter, &[]) {
                Ok(r) => r,
                Err(_) => return reject(vm, st, err),
            }
        }
        // %AsyncFromSyncIteratorPrototype%.return() of the wrapper.
        Err(Some(o)) => vm.async_from_sync_step(o, 2, None),
        Err(None) => return reject(vm, st, err),
    };
    st.borrow_mut().pending = err;
    await_(vm, st, FaStep::Closed, inner);
}

// ---- array-like source ------------------------------------------------------------------

/// Read and await element `k`, or finish when all `len` elements are stored.
fn like_next(vm: &mut Vm, st: &St) {
    if vm.native_tick().is_err() {
        let e = vm.range_error_v("script terminated");
        return reject(vm, st, e);
    }
    let (obj, len, k, a) = {
        let s = st.borrow();
        let FaSource::ArrayLike { obj, len } = &s.src else { unreachable!("like_next on an iterator source") };
        (obj.clone(), *len, s.k, s.a.clone())
    };
    if k < len {
        match vm.get_v(&obj, &crate::numconv::number_to_string(k)) {
            Ok(v) => await_(vm, st, FaStep::KValue, v),
            Err(e) => reject(vm, st, e),
        }
    } else {
        match vm.set_v(&a, Rc::from("length"), Val::Number(len), true) {
            Ok(()) => resolve(vm, st),
            Err(e) => reject(vm, st, e),
        }
    }
}

fn like_define(vm: &mut Vm, st: &St, v: Val) {
    match define_at_k(vm, st, v) {
        Ok(()) => like_next(vm, st),
        Err(e) => reject(vm, st, e),
    }
}

#[cfg(test)]
mod tests {
    use crate::vm::Vm;

    fn run(src: &str) -> String {
        let mut vm = Vm::new();
        let code = format!(
            "var out = 'pending'; (async function () {{ try {{ {src} }} catch (e) {{ out = 'threw ' + e.name; }} }})(); out"
        );
        let _ = vm.eval_v(&code);
        match vm.eval_v("out") {
            Ok(v) => vm.to_string_v(&v).map(|s| s.to_string()).unwrap_or_else(|_| "ERR".into()),
            Err(e) => format!("ERR {e}"),
        }
    }

    #[test]
    fn array_like_and_iterables() {
        assert_eq!(run("out = String(await Array.fromAsync({length: 3, 0: 1, 1: Promise.resolve(2), 2: 3}));"), "1,2,3");
        assert_eq!(run("out = String(await Array.fromAsync([1, Promise.resolve(2)], x => x * 10));"), "10,20");
        assert_eq!(
            run("async function* g() { yield 1; yield 2; } out = String(await Array.fromAsync(g(), async x => x + 1));"),
            "2,3"
        );
    }

    #[test]
    fn errors_reject() {
        assert_eq!(run("await Array.fromAsync([], 5);"), "threw TypeError");
        assert_eq!(run("await Array.fromAsync(null);"), "threw TypeError");
        assert_eq!(run("await Array.fromAsync.call({}, {length: 4294967296});"), "threw RangeError");
    }

    #[test]
    fn closes_sync_iterator_on_define_failure() {
        let src = "var closed = false; function C() { Object.defineProperty(this, 0, {value: 0}); } \
                   var it = { next() { return {value: 1, done: false}; }, return() { closed = true; return {}; }, [Symbol.iterator]() { return this; } }; \
                   try { await Array.fromAsync.call(C, it); } catch (e) { out = e.name + ' ' + closed; }";
        assert_eq!(run(src), "TypeError true");
    }
}
