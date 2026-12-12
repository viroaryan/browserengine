//! Generator delegation and the async-from-sync iterator.
//!
//! * `yield*` (ECMA-262 §15.5.5, YieldExpression : `yield *` AssignmentExpression): the
//!   delegation loop forwards each resumption of the outer generator (next, throw,
//!   return) to the inner iterator, re-yields its results, and ends with the inner
//!   iterator's final value, for sync and async generators alike.
//! * %AsyncFromSyncIteratorPrototype% (§27.1.6): the `next` / `return` / `throw` steps
//!   that let `for await`, `yield*` in async generators and `Array.fromAsync` consume a
//!   sync iterator, including closing it when a yielded promise rejects.
//! * AsyncGeneratorUnwrapYieldResumption (§27.6.3.7): `return(value)` on an async
//!   generator suspended at a `yield` awaits the value first, then resumes the body
//!   with a return completion (so `finally` blocks run), or with a throw completion
//!   when the value rejects.
//!
//! The compiler lowers `yield*` to a loop over the `YieldStar*` ops; their native halves
//! are the methods here.

use crate::heap::*;
use crate::value::*;
use crate::vm::{GenResume, Vm};

/// What `YieldStarCall` did with the received completion.
pub(crate) enum Step {
    /// The inner iterator was called: (await and) check this result.
    Result(Val),
    /// A forwarded return found no inner `return` method: return with this value.
    Return(Val),
    /// An async inner iterator has no `throw`: this is its `return()` result, to await
    /// and check before throwing a TypeError.
    Close(Val),
}

/// What `YieldStarCheck` found in an inner result.
pub(crate) enum Check {
    /// Not done: yield this (the result itself for sync, its value for async).
    Continue(Val),
    /// Done after next/throw: the value of the `yield*` expression.
    Done(Val),
    /// Done after a forwarded return: return from the outer generator with it.
    Return(Val),
}

impl Vm {
    /// GetMethod(v, name) (§7.3.11): undefined/null mean "no method"; anything else must
    /// be callable.
    fn get_method_ys(&mut self, v: &Val, name: &str) -> Result<Option<Val>, Val> {
        let m = self.get_v(v, name)?;
        if m.is_nullish() {
            return Ok(None);
        }
        if !self.is_callable_v(&m) {
            return Err(self.type_error_v(&format!("Iterator {name} method is not callable")));
        }
        Ok(Some(m))
    }

    /// The sync iterator record behind an engine iterator object: the script-visible
    /// iterator and its cached `next`, or `None` for `next` when the engine steps the
    /// object itself (built-in iterators and generators).
    fn sync_record(&self, sync: ObjRef) -> (Val, Option<Val>) {
        match &self.heap.get(sync).kind {
            ObjectKind::Iterator(IterState::Script { iterator, next }) => (iterator.clone(), Some(next.clone())),
            _ => (Val::Object(sync), None),
        }
    }

    /// The async-from-sync wrapper's sync iterator, if `it` is one.
    fn async_from_sync_of(&self, it: &Val) -> Option<ObjRef> {
        match it {
            Val::Object(o) => match self.heap.get(*o).kind {
                ObjectKind::Iterator(IterState::AsyncFromSync(sync)) => Some(sync),
                _ => None,
            },
            _ => None,
        }
    }

    /// GetIterator(v, sync|async) for `yield*`: the iterator and its `next` method.
    pub(crate) fn yield_star_init(&mut self, v: &Val, is_async: bool) -> Result<(Val, Val), Val> {
        let it = if is_async { self.get_async_iterator_v(v)? } else { self.get_iterator_v(v)? };
        let Val::Object(io) = it else { return Err(self.type_error_v("Result of the iterator method is not an object")) };
        if self.async_from_sync_of(&it).is_some() {
            return Ok((it, Val::Undefined));
        }
        match &self.heap.get(io).kind {
            ObjectKind::Iterator(IterState::Script { iterator, next }) => Ok((iterator.clone(), next.clone())),
            _ => {
                // GetIterator reads `next` once (§7.4.2). Internal iterators with no
                // script-visible `next` are stepped by the engine instead.
                let next = self.get_v(&it, "next")?;
                if !self.is_callable_v(&next) && matches!(self.heap.get(io).kind, ObjectKind::Iterator(_)) {
                    return Ok((it, Val::Empty));
                }
                Ok((it, next))
            }
        }
    }

    /// One step of the delegation loop: forwards the received completion to the inner
    /// iterator (§15.5.5 steps 7.a-c).
    pub(crate) fn yield_star_call(&mut self, it: &Val, next: &Val, received: Val, kind: u8, is_async: bool) -> Result<Step, Val> {
        if is_async && let Some(sync) = self.async_from_sync_of(it) {
            // The wrapper always has next, throw and return.
            return Ok(Step::Result(self.async_from_sync_step(sync, kind, Some(received))));
        }
        match kind {
            0 => {
                if matches!(next, Val::Empty) {
                    // An internal iterator stepped by the engine.
                    if let Val::Object(g) = it
                        && matches!(self.heap.get(*g).kind, ObjectKind::Generator(_))
                    {
                        return Ok(Step::Result(self.resume_generator_v(*g, GenResume::Next, received)?));
                    }
                    let r = match self.iter_next_v(it)? {
                        Some(v) => self.make_iter_result_v(v, false),
                        None => self.make_iter_result_v(Val::Undefined, true),
                    };
                    return Ok(Step::Result(r));
                }
                // Fast-path unmodified `Generator.prototype.next` on a generator so recursive
                // `yield*` delegation avoids an extra `call_v` -> `prepare_call` native frame.
                if let (Val::Object(g), Val::Object(nf)) = (it, next)
                    && matches!(self.heap.get(*g).kind, ObjectKind::Generator(_))
                    && matches!(self.heap.get(*nf).kind, ObjectKind::Native { f, .. } if std::ptr::fn_addr_eq(f, crate::builtins::generator_next as NativeFn))
                {
                    return Ok(Step::Result(self.resume_generator_v(*g, GenResume::Next, received)?));
                }
                Ok(Step::Result(self.call_v(next, it.clone(), &[received])?))
            }
            1 => {
                if let Some(throw) = self.get_method_ys(it, "throw")? {
                    return Ok(Step::Result(self.call_v(&throw, it.clone(), &[received])?));
                }
                // No `throw`: close the inner iterator, then report the protocol error.
                if is_async {
                    return match self.get_method_ys(it, "return")? {
                        Some(ret) => Ok(Step::Close(self.call_v(&ret, it.clone(), &[])?)),
                        None => Err(self.type_error_v("The iterator does not provide a 'throw' method")),
                    };
                }
                if let Some(ret) = self.get_method_ys(it, "return")? {
                    let r = self.call_v(&ret, it.clone(), &[])?;
                    if !matches!(r, Val::Object(_)) {
                        return Err(self.type_error_v("Iterator result is not an object"));
                    }
                }
                Err(self.type_error_v("The iterator does not provide a 'throw' method"))
            }
            _ => match self.get_method_ys(it, "return")? {
                Some(ret) => Ok(Step::Result(self.call_v(&ret, it.clone(), &[received])?)),
                None => Ok(Step::Return(received)),
            },
        }
    }

    /// Checks an (awaited) inner result (§15.5.5 steps 7.a.iii-vi and friends).
    pub(crate) fn yield_star_check(&mut self, res: &Val, kind: u8, is_async: bool) -> Result<Check, Val> {
        if !matches!(res, Val::Object(_)) {
            return Err(self.type_error_v("Iterator result is not an object"));
        }
        let done = self.get_v(res, "done")?.truthy();
        if done {
            let v = self.get_v(res, "value")?;
            return Ok(if kind == 2 { Check::Return(v) } else { Check::Done(v) });
        }
        if is_async {
            return Ok(Check::Continue(self.get_v(res, "value")?));
        }
        Ok(Check::Continue(res.clone()))
    }

    /// %AsyncFromSyncIteratorPrototype%.next / .throw / .return (kind 0 / 1 / 2) on the
    /// wrapper of `sync`: always returns a promise for the iterator result.
    pub(crate) fn async_from_sync_step(&mut self, sync: ObjRef, kind: u8, value: Option<Val>) -> Val {
        let p = self.new_promise(None);
        if let Err(e) = self.async_from_sync_inner(sync, kind, value, p) {
            self.reject_promise_v(p, e);
        }
        Val::Object(p)
    }

    fn async_from_sync_inner(&mut self, sync: ObjRef, kind: u8, value: Option<Val>, p: ObjRef) -> Result<(), Val> {
        let (raw, next) = self.sync_record(sync);
        let args: Vec<Val> = value.iter().cloned().collect();
        let (result, close_on_rejection) = match kind {
            0 => {
                let r = match next {
                    Some(n) => self.call_v(&n, raw.clone(), &args)?,
                    None => {
                        if let Val::Object(g) = raw
                            && matches!(self.heap.get(g).kind, ObjectKind::Generator(_))
                        {
                            self.resume_generator_v(g, GenResume::Next, value.unwrap_or(Val::Undefined))?
                        } else {
                            match self.iter_next_v(&raw)? {
                                Some(v) => self.make_iter_result_v(v, false),
                                None => self.make_iter_result_v(Val::Undefined, true),
                            }
                        }
                    }
                };
                if !matches!(r, Val::Object(_)) {
                    return Err(self.type_error_v("Iterator result is not an object"));
                }
                (r, true)
            }
            1 => {
                let Some(throw) = self.get_method_ys(&raw, "throw")? else {
                    // §27.1.6.2.3 step 7: close the sync iterator, then reject.
                    if let Some(ret) = self.get_method_ys(&raw, "return")? {
                        let r = self.call_v(&ret, raw.clone(), &[])?;
                        if !matches!(r, Val::Object(_)) {
                            return Err(self.type_error_v("Iterator result is not an object"));
                        }
                    }
                    return Err(self.type_error_v("The iterator does not provide a 'throw' method"));
                };
                let r = self.call_v(&throw, raw.clone(), &args)?;
                if !matches!(r, Val::Object(_)) {
                    return Err(self.type_error_v("Iterator result is not an object"));
                }
                (r, true)
            }
            _ => {
                let Some(ret) = self.get_method_ys(&raw, "return")? else {
                    let r = self.make_iter_result_v(value.unwrap_or(Val::Undefined), true);
                    self.resolve_promise_v(p, r)?;
                    return Ok(());
                };
                let r = self.call_v(&ret, raw.clone(), &args)?;
                if !matches!(r, Val::Object(_)) {
                    return Err(self.type_error_v("Iterator result is not an object"));
                }
                (r, false)
            }
        };
        // AsyncFromSyncIteratorContinuation (§27.1.6.4).
        let done = self.get_v(&result, "done")?.truthy();
        let v = self.get_v(&result, "value")?;
        let wrapper = match self.promise_resolve_value(v) {
            Ok(w) => w,
            Err(e) => {
                if !done && close_on_rejection {
                    self.iter_close_on_throw_v(&raw);
                }
                return Err(e);
            }
        };
        let on_ful = self.alloc_builtin_fn(ObjectKind::PromiseHelper(PromiseHelperKind::WrapIterResult(done)), 1);
        let on_rej = if done || !close_on_rejection {
            None
        } else {
            Some(Val::Object(self.alloc_builtin_fn(ObjectKind::PromiseHelper(PromiseHelperKind::CloseSyncIterator(raw)), 1)))
        };
        self.perform_promise_then(wrapper, Some(Val::Object(on_ful)), on_rej, Some(crate::heap::Capability::Native(p)));
        Ok(())
    }

    /// `return(value)` reached an async generator suspended at a `yield`: Await(value)
    /// first, then resume (§27.6.3.7 AsyncGeneratorUnwrapYieldResumption).
    pub(crate) fn async_gen_return_at_yield(&mut self, gen_obj: ObjRef, value: Val) {
        match self.promise_resolve_value(value) {
            Ok(p) => {
                let on_ful = self.alloc_builtin_fn(ObjectKind::PromiseHelper(PromiseHelperKind::AsyncGenReturn { generator: gen_obj, rejected: false }), 1);
                let on_rej = self.alloc_builtin_fn(ObjectKind::PromiseHelper(PromiseHelperKind::AsyncGenReturn { generator: gen_obj, rejected: true }), 1);
                self.perform_promise_then(p, Some(Val::Object(on_ful)), Some(Val::Object(on_rej)), None);
            }
            Err(e) => self.async_gen_resume_settled(gen_obj, true, e),
        }
    }

    /// The awaited value of a pending `return(value)` settled: resume the generator body
    /// with a return completion (or a throw completion when it rejected). Yielding,
    /// completing and throwing all settle the request's promise and pump the queue.
    pub(crate) fn async_gen_resume_settled(&mut self, gen_obj: ObjRef, rejected: bool, v: Val) {
        let kind = if rejected { GenResume::Throw } else { GenResume::Return };
        let res = self.resume_generator_v(gen_obj, kind, v);
        let (completed, active) = match &mut self.heap.get_mut(gen_obj).kind {
            ObjectKind::Generator(gd) => {
                let completed = gd.state == GenState::Completed;
                (completed, if completed || res.is_err() { gd.active_promise.take() } else { None })
            }
            _ => (true, None),
        };
        if let Some(p) = active {
            match res {
                Ok(r) => {
                    let _ = self.resolve_promise_v(p, r);
                }
                Err(e) => self.reject_promise_v(p, e),
            }
        }
        if completed {
            self.async_gen_drain_done(gen_obj);
        } else if active.is_some() {
            self.async_gen_pump(gen_obj);
        }
    }
}
