//! Explicit Resource Management: `DisposableStack`, `AsyncDisposableStack` and the
//! run-time half of `using` / `await using` declarations.
//!
//! The parser lowers a scope that declares `using` bindings into a `try` statement whose
//! hidden helpers (`%Dispose…` intrinsics, see [`call_intrinsic`]) keep the scope's
//! DisposeCapability in a [`DisposeCap`] object. Both the compiled `using` scopes and the
//! stacks share one implementation of AddDisposableResource and DisposeResources, so they
//! dispose in the same order, combine errors into the same `SuppressedError` chains, and
//! await in the same places.
//!
//! DisposeResources may have to await between resources. [`dispose_step`] runs it up to
//! the next await and leaves the value to await in `pending`; the `using` lowering awaits
//! it with a real `await`, and `disposeAsync` awaits it with promise reactions
//! ([`async_step_settled`]).

use std::rc::Rc;

use crate::heap::*;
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

fn method(vm: &mut Vm, target: ObjRef, name: &str, len: u32, f: NativeFn) -> ObjRef {
    let m = make_native(vm, name, len, f, false);
    vm.define_hidden_v(target, name, Val::Object(m));
    m
}

// ---------------------------------------------------------------------------
// The abstract operations

/// GetMethod (§7.3.10) for a symbol key, with the TypeError for a non-callable value.
fn get_dispose_method(vm: &mut Vm, v: &Val, sym: SymId, what: &str) -> Result<Option<Val>, Val> {
    let f = vm.get_sym_v(v, sym)?;
    if f.is_nullish() {
        return Ok(None);
    }
    if !vm.is_callable_v(&f) {
        return Err(vm.type_error_v(&format!("{what} is not a function")));
    }
    Ok(Some(f))
}

/// CreateDisposableResource (§9.4.?) for `using` / `await using` and `stack.use(value)`.
/// `Ok(None)` for `null` / `undefined` under a sync hint: nothing to dispose.
pub(crate) fn create_resource(vm: &mut Vm, v: Val, is_async: bool) -> Result<Option<DisposableResource>, Val> {
    if v.is_nullish() {
        return Ok(is_async.then_some(DisposableResource { value: Val::Undefined, method: Val::Undefined, call: DisposeCall::Null, is_async }));
    }
    if !matches!(v, Val::Object(_)) {
        let shown = vm.display_v(&v);
        return Err(vm.type_error_v(&format!("{shown} is not an object, so it cannot be disposed")));
    }
    let (sym_dispose, sym_async_dispose) = (vm.realm.sym_dispose, vm.realm.sym_async_dispose);
    if is_async {
        if let Some(m) = get_dispose_method(vm, &v, sym_async_dispose, "[Symbol.asyncDispose]")? {
            return Ok(Some(DisposableResource { value: v, method: m, call: DisposeCall::Method, is_async }));
        }
        if let Some(m) = get_dispose_method(vm, &v, sym_dispose, "[Symbol.dispose]")? {
            return Ok(Some(DisposableResource { value: v, method: m, call: DisposeCall::SyncInAsync, is_async }));
        }
        return Err(vm.type_error_v("the value has neither [Symbol.asyncDispose] nor [Symbol.dispose]"));
    }
    match get_dispose_method(vm, &v, sym_dispose, "[Symbol.dispose]")? {
        Some(m) => Ok(Some(DisposableResource { value: v, method: m, call: DisposeCall::Method, is_async })),
        None => Err(vm.type_error_v("the value has no [Symbol.dispose] method")),
    }
}

/// Calls one resource's disposal. The result is what DisposeResources awaits when the
/// resource's hint is async-dispose.
fn call_resource(vm: &mut Vm, r: &DisposableResource) -> R {
    match r.call {
        DisposeCall::Method => vm.call_v(&r.method, r.value.clone(), &[]),
        DisposeCall::SyncInAsync => {
            vm.call_v(&r.method, r.value.clone(), &[])?;
            Ok(Val::Undefined)
        }
        DisposeCall::Adopt => vm.call_v(&r.method, Val::Undefined, std::slice::from_ref(&r.value)),
        DisposeCall::Defer => vm.call_v(&r.method, Val::Undefined, &[]),
        DisposeCall::Null => Ok(Val::Undefined),
    }
}

/// A new SuppressedError whose `error` is the new error and `suppressed` the earlier one.
pub(crate) fn suppressed_error(vm: &mut Vm, error: Val, suppressed: Val) -> Val {
    let proto = vm.realm.suppressed_error_proto;
    let o = vm.heap.alloc(Object::new(Some(proto), ObjectKind::Error));
    vm.define_hidden_v(o, "error", error);
    vm.define_hidden_v(o, "suppressed", suppressed);
    vm.attach_stack(o);
    Val::Object(o)
}

/// Adds a thrown `e` to the completion so far: the first error stands alone, each later
/// one wraps the earlier ones in a SuppressedError.
fn combine(vm: &mut Vm, prev: Option<Val>, e: Val) -> Val {
    match prev {
        None => e,
        Some(s) => suppressed_error(vm, e, s),
    }
}

fn cap_mut(vm: &mut Vm, cap: ObjRef) -> &mut DisposeCap {
    match &mut vm.heap.get_mut(cap).kind {
        ObjectKind::DisposeCapability(c) => c,
        _ => unreachable!("not a DisposeCapability"),
    }
}

fn new_cap(vm: &mut Vm, resources: Vec<DisposableResource>, promise: Option<ObjRef>) -> ObjRef {
    let cap = DisposeCap { resources, promise, ..DisposeCap::default() };
    vm.heap.alloc(Object::new(None, ObjectKind::DisposeCapability(Box::new(cap))))
}

fn record_error(vm: &mut Vm, cap: ObjRef, e: Val) {
    let prev = cap_mut(vm, cap).error.take();
    let combined = combine(vm, prev, e);
    cap_mut(vm, cap).error = Some(combined);
}

/// Runs DisposeResources (§9.4.?) up to its next Await. Returns `true` when it stopped
/// at an await, with the value to await in `pending`, and `false` once every resource is
/// disposed. Resources are taken from the capability one at a time, so everything still
/// waiting stays reachable from the heap.
pub(crate) fn dispose_step(vm: &mut Vm, cap: ObjRef) -> bool {
    loop {
        let c = cap_mut(vm, cap);
        let Some(r) = c.resources.pop() else {
            if c.needs_await && !c.has_awaited {
                c.needs_await = false;
                c.has_awaited = true;
                c.pending = Val::Undefined;
                return true;
            }
            return false;
        };
        if !r.is_async && c.needs_await && !c.has_awaited {
            // A sync resource after `await using x = null`: await once before it.
            c.needs_await = false;
            c.pending = Val::Undefined;
            c.resources.push(r);
            return true;
        }
        if r.call == DisposeCall::Null {
            c.needs_await = true;
            continue;
        }
        match call_resource(vm, &r) {
            Ok(v) if r.is_async => {
                let c = cap_mut(vm, cap);
                c.has_awaited = true;
                c.pending = v;
                return true;
            }
            Ok(_) => {}
            Err(e) => record_error(vm, cap, e),
        }
    }
}

/// The end of DisposeResources: the completion, which is the first error of the scope
/// wrapped in every later one, or normal.
fn finish(vm: &mut Vm, cap: ObjRef) -> Result<(), Val> {
    match cap_mut(vm, cap).error.take() {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// DisposeResources with a sync hint everywhere: runs every disposal, then completes.
fn dispose_all_sync(vm: &mut Vm, cap: ObjRef) -> Result<(), Val> {
    loop {
        let Some(r) = cap_mut(vm, cap).resources.pop() else { break };
        if let Err(e) = call_resource(vm, &r) {
            record_error(vm, cap, e);
        }
    }
    finish(vm, cap)
}

// ---------------------------------------------------------------------------
// The `using` lowering's intrinsics

/// The hidden helpers a lowered `using` scope calls, by name. Returns `None` for a name
/// that is not one of them, else the intrinsic's number and argument count.
pub fn intrinsic_id(name: &str) -> Option<(u16, u8)> {
    Some(match name {
        "%DisposeNew" => (0, 0),
        "%DisposeAddSync" => (1, 2),
        "%DisposeAddAsync" => (2, 2),
        "%DisposeSetError" => (3, 2),
        "%DisposeAllSync" => (4, 1),
        "%DisposeStep" => (5, 1),
        "%DisposeTakePending" => (6, 1),
        "%DisposeFinish" => (7, 1),
        _ => return None,
    })
}

fn cap_arg(vm: &mut Vm, v: &Val) -> Result<ObjRef, Val> {
    match v {
        Val::Object(o) if matches!(vm.heap.get(*o).kind, ObjectKind::DisposeCapability(_)) => Ok(*o),
        _ => Err(vm.type_error_v("internal error: not a dispose capability")),
    }
}

/// Runs intrinsic `id` (from [`intrinsic_id`]) on `args`.
pub(crate) fn call_intrinsic(vm: &mut Vm, id: u16, args: &[Val]) -> R {
    match id {
        0 => Ok(Val::Object(new_cap(vm, Vec::new(), None))),
        1 | 2 => {
            let cap = cap_arg(vm, &arg(args, 0))?;
            let v = arg(args, 1);
            if let Some(r) = create_resource(vm, v.clone(), id == 2)? {
                cap_mut(vm, cap).resources.push(r);
            }
            Ok(v)
        }
        3 => {
            let cap = cap_arg(vm, &arg(args, 0))?;
            record_error(vm, cap, arg(args, 1));
            Ok(Val::Undefined)
        }
        4 => {
            let cap = cap_arg(vm, &arg(args, 0))?;
            dispose_all_sync(vm, cap)?;
            Ok(Val::Undefined)
        }
        5 => {
            let cap = cap_arg(vm, &arg(args, 0))?;
            Ok(Val::Bool(dispose_step(vm, cap)))
        }
        6 => {
            let cap = cap_arg(vm, &arg(args, 0))?;
            Ok(std::mem::replace(&mut cap_mut(vm, cap).pending, Val::Undefined))
        }
        7 => {
            let cap = cap_arg(vm, &arg(args, 0))?;
            finish(vm, cap)?;
            Ok(Val::Undefined)
        }
        _ => Err(vm.type_error_v("internal error: unknown intrinsic")),
    }
}

// ---------------------------------------------------------------------------
// disposeAsync: DisposeResources driven by promise reactions

/// Runs disposal until it must await, then waits on the pending value; once nothing is
/// left, settles the run's promise with the completion.
fn async_drive(vm: &mut Vm, cap: ObjRef) {
    loop {
        if !dispose_step(vm, cap) {
            let promise = cap_mut(vm, cap).promise.take();
            let done = finish(vm, cap);
            if let Some(p) = promise {
                match done {
                    Ok(()) => {
                        let _ = vm.resolve_promise_v(p, Val::Undefined);
                    }
                    Err(e) => vm.reject_promise_v(p, e),
                }
            }
            return;
        }
        let pending = std::mem::replace(&mut cap_mut(vm, cap).pending, Val::Undefined);
        match vm.promise_resolve_value(pending) {
            Ok(p) => {
                let on_ful = vm.alloc_builtin_fn(ObjectKind::PromiseHelper(PromiseHelperKind::AsyncDisposeStep { cap, rejected: false }), 1);
                let on_rej = vm.alloc_builtin_fn(ObjectKind::PromiseHelper(PromiseHelperKind::AsyncDisposeStep { cap, rejected: true }), 1);
                vm.perform_promise_then(p, Some(Val::Object(on_ful)), Some(Val::Object(on_rej)), None);
                return;
            }
            // Await's PromiseResolve threw (a poisoned `constructor` getter): that is the
            // disposal's completion.
            Err(e) => record_error(vm, cap, e),
        }
    }
}

/// An awaited disposal of a `disposeAsync` run settled with `v`.
pub(crate) fn async_step_settled(vm: &mut Vm, cap: ObjRef, rejected: bool, v: Val) {
    if rejected {
        record_error(vm, cap, v);
    }
    async_drive(vm, cap);
}

// ---------------------------------------------------------------------------
// DisposableStack and AsyncDisposableStack

pub fn install(vm: &mut Vm) {
    let realm = vm.realm;
    let g = vm.global;
    let to_string_tag = realm.sym_to_string_tag;

    // DisposableStack
    let proto = realm.disposable_stack_proto;
    let ctor = make_native(vm, "DisposableStack", 0, disposable_stack_ctor, true);
    vm.heap.insert_prop(ctor, Rc::from("prototype"), Property::frozen(Val::Object(proto)));
    vm.define_hidden_v(proto, "constructor", Val::Object(ctor));
    vm.define_hidden_v(g, "DisposableStack", Val::Object(ctor));
    method(vm, proto, "adopt", 2, stack_adopt);
    method(vm, proto, "defer", 1, stack_defer);
    let dispose = method(vm, proto, "dispose", 0, stack_dispose);
    vm.define_sym_hidden_v(proto, realm.sym_dispose, Val::Object(dispose));
    method(vm, proto, "move", 0, stack_move);
    method(vm, proto, "use", 1, stack_use);
    let getter = make_native(vm, "get disposed", 0, stack_get_disposed, false);
    vm.heap.insert_prop(
        proto,
        Rc::from("disposed"),
        Property { slot: Slot::Accessor { get: Some(getter), set: None }, enumerable: false, writable: false, configurable: true },
    );
    vm.heap.get_mut(proto).insert_sym(
        to_string_tag,
        Property { slot: Slot::Data(Val::str("DisposableStack")), enumerable: false, writable: false, configurable: true },
    );

    // AsyncDisposableStack
    let proto = realm.async_disposable_stack_proto;
    let ctor = make_native(vm, "AsyncDisposableStack", 0, async_disposable_stack_ctor, true);
    vm.heap.insert_prop(ctor, Rc::from("prototype"), Property::frozen(Val::Object(proto)));
    vm.define_hidden_v(proto, "constructor", Val::Object(ctor));
    vm.define_hidden_v(g, "AsyncDisposableStack", Val::Object(ctor));
    method(vm, proto, "adopt", 2, async_stack_adopt);
    method(vm, proto, "defer", 1, async_stack_defer);
    let dispose = method(vm, proto, "disposeAsync", 0, async_stack_dispose);
    vm.define_sym_hidden_v(proto, realm.sym_async_dispose, Val::Object(dispose));
    method(vm, proto, "move", 0, async_stack_move);
    method(vm, proto, "use", 1, async_stack_use);
    let getter = make_native(vm, "get disposed", 0, async_stack_get_disposed, false);
    vm.heap.insert_prop(
        proto,
        Rc::from("disposed"),
        Property { slot: Slot::Accessor { get: Some(getter), set: None }, enumerable: false, writable: false, configurable: true },
    );
    vm.heap.get_mut(proto).insert_sym(
        to_string_tag,
        Property { slot: Slot::Data(Val::str("AsyncDisposableStack")), enumerable: false, writable: false, configurable: true },
    );
}

fn class_name(is_async: bool) -> &'static str {
    if is_async { "AsyncDisposableStack" } else { "DisposableStack" }
}

fn new_stack(vm: &mut Vm, proto: ObjRef, is_async: bool, resources: Vec<DisposableResource>) -> ObjRef {
    vm.heap.alloc(Object::new(Some(proto), ObjectKind::DisposableStack { disposed: false, is_async, resources }))
}

fn construct(vm: &mut Vm, nt: Option<ObjRef>, is_async: bool) -> R {
    let Some(nt) = nt else {
        return Err(vm.type_error_v(&format!("Constructor {} requires 'new'", class_name(is_async))));
    };
    let default = if is_async { vm.realm.async_disposable_stack_proto } else { vm.realm.disposable_stack_proto };
    let proto = crate::builtins::proto_from(vm, Some(nt), default)?;
    Ok(Val::Object(new_stack(vm, proto, is_async, Vec::new())))
}

fn disposable_stack_ctor(vm: &mut Vm, _this: Val, _args: &[Val], nt: Option<ObjRef>) -> R {
    construct(vm, nt, false)
}

fn async_disposable_stack_ctor(vm: &mut Vm, _this: Val, _args: &[Val], nt: Option<ObjRef>) -> R {
    construct(vm, nt, true)
}

/// RequireInternalSlot(this, [[DisposableState]] / [[AsyncDisposableState]]).
fn this_stack(vm: &mut Vm, this: &Val, is_async: bool, name: &str) -> Result<ObjRef, Val> {
    if let Val::Object(o) = this
        && matches!(vm.heap.get(*o).kind, ObjectKind::DisposableStack { is_async: a, .. } if a == is_async)
    {
        return Ok(*o);
    }
    let class = class_name(is_async);
    Err(vm.type_error_v(&format!("{class}.prototype.{name} called on an object that is not a {class}")))
}

fn stack_state(vm: &mut Vm, o: ObjRef) -> (&mut bool, &mut Vec<DisposableResource>) {
    match &mut vm.heap.get_mut(o).kind {
        ObjectKind::DisposableStack { disposed, resources, .. } => (disposed, resources),
        _ => unreachable!("not a DisposableStack"),
    }
}

/// The ReferenceError every mutating method throws once the stack is disposed.
fn check_live(vm: &mut Vm, o: ObjRef, is_async: bool) -> Result<(), Val> {
    if *stack_state(vm, o).0 {
        return Err(vm.reference_error_v(&format!("{} already disposed", class_name(is_async))));
    }
    Ok(())
}

fn do_use(vm: &mut Vm, this: Val, args: &[Val], is_async: bool) -> R {
    let o = this_stack(vm, &this, is_async, "use")?;
    check_live(vm, o, is_async)?;
    let v = arg(args, 0);
    if let Some(r) = create_resource(vm, v.clone(), is_async)? {
        stack_state(vm, o).1.push(r);
    }
    Ok(v)
}

fn do_adopt(vm: &mut Vm, this: Val, args: &[Val], is_async: bool) -> R {
    let o = this_stack(vm, &this, is_async, "adopt")?;
    check_live(vm, o, is_async)?;
    let (value, on_dispose) = (arg(args, 0), arg(args, 1));
    if !vm.is_callable_v(&on_dispose) {
        return Err(vm.type_error_v("onDispose is not a function"));
    }
    stack_state(vm, o).1.push(DisposableResource { value: value.clone(), method: on_dispose, call: DisposeCall::Adopt, is_async });
    Ok(value)
}

fn do_defer(vm: &mut Vm, this: Val, args: &[Val], is_async: bool) -> R {
    let o = this_stack(vm, &this, is_async, "defer")?;
    check_live(vm, o, is_async)?;
    let on_dispose = arg(args, 0);
    if !vm.is_callable_v(&on_dispose) {
        return Err(vm.type_error_v("onDispose is not a function"));
    }
    stack_state(vm, o).1.push(DisposableResource { value: Val::Undefined, method: on_dispose, call: DisposeCall::Defer, is_async });
    Ok(Val::Undefined)
}

fn do_move(vm: &mut Vm, this: Val, is_async: bool) -> R {
    let o = this_stack(vm, &this, is_async, "move")?;
    check_live(vm, o, is_async)?;
    let (disposed, resources) = stack_state(vm, o);
    *disposed = true;
    let moved = std::mem::take(resources);
    let proto = if is_async { vm.realm.async_disposable_stack_proto } else { vm.realm.disposable_stack_proto };
    Ok(Val::Object(new_stack(vm, proto, is_async, moved)))
}

fn do_get_disposed(vm: &mut Vm, this: Val, is_async: bool) -> R {
    let o = this_stack(vm, &this, is_async, "disposed")?;
    Ok(Val::Bool(*stack_state(vm, o).0))
}

fn stack_use(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    do_use(vm, this, args, false)
}

fn stack_adopt(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    do_adopt(vm, this, args, false)
}

fn stack_defer(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    do_defer(vm, this, args, false)
}

fn stack_move(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    do_move(vm, this, false)
}

fn stack_get_disposed(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    do_get_disposed(vm, this, false)
}

fn stack_dispose(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_stack(vm, &this, false, "dispose")?;
    let (disposed, resources) = stack_state(vm, o);
    if *disposed {
        return Ok(Val::Undefined);
    }
    *disposed = true;
    let list = std::mem::take(resources);
    let cap = new_cap(vm, list, None);
    dispose_all_sync(vm, cap)?;
    Ok(Val::Undefined)
}

fn async_stack_use(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    do_use(vm, this, args, true)
}

fn async_stack_adopt(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    do_adopt(vm, this, args, true)
}

fn async_stack_defer(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    do_defer(vm, this, args, true)
}

fn async_stack_move(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    do_move(vm, this, true)
}

fn async_stack_get_disposed(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    do_get_disposed(vm, this, true)
}

/// `AsyncDisposableStack.prototype.disposeAsync()`: always returns a promise; a wrong
/// receiver rejects it rather than throwing.
fn async_stack_dispose(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let promise = vm.new_promise(None);
    let o = match this_stack(vm, &this, true, "disposeAsync") {
        Ok(o) => o,
        Err(e) => {
            vm.reject_promise_v(promise, e);
            return Ok(Val::Object(promise));
        }
    };
    let (disposed, resources) = stack_state(vm, o);
    if *disposed {
        vm.resolve_promise_v(promise, Val::Undefined)?;
        return Ok(Val::Object(promise));
    }
    *disposed = true;
    let list = std::mem::take(resources);
    let cap = new_cap(vm, list, Some(promise));
    async_drive(vm, cap);
    Ok(Val::Object(promise))
}
