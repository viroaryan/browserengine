//! `WeakRef` (§26.1) and `FinalizationRegistry` (§26.2).
//!
//! Both hold their targets weakly: the collector clears a `WeakRef` whose target died,
//! and for each registration whose target died it queues the registry's cleanup callback
//! with the held value as a job. A target read through `deref()` is kept alive until the
//! current job queue drains (AddToKeptObjects / ClearKeptObjects).

use crate::collections::{method, proto_from, weak_key};
use crate::heap::*;
use crate::value::*;
use crate::vm::{Realm, Vm};

type R = Result<Val, Val>;

fn arg(args: &[Val], i: usize) -> Val {
    args.get(i).cloned().unwrap_or(Val::Undefined)
}

pub(crate) fn install(vm: &mut Vm, realm: Realm) {
    let p = realm.weak_ref_proto;
    crate::collections::ctor(vm, "WeakRef", 1, weak_ref_ctor, p);
    method(vm, p, "deref", 0, weak_ref_deref);
    tag(vm, realm, p, "WeakRef");

    let p = realm.finalization_registry_proto;
    crate::collections::ctor(vm, "FinalizationRegistry", 1, fin_reg_ctor, p);
    method(vm, p, "register", 2, fin_reg_register);
    method(vm, p, "unregister", 1, fin_reg_unregister);
    tag(vm, realm, p, "FinalizationRegistry");
}

fn tag(vm: &mut Vm, realm: Realm, p: ObjRef, name: &str) {
    vm.heap.get_mut(p).insert_sym(
        realm.sym_to_string_tag,
        Property { slot: Slot::Data(Val::str(name)), enumerable: false, writable: false, configurable: true },
    );
}

/// AddToKeptObjects (§9.10).
fn keep_alive(vm: &mut Vm, k: WeakKey) {
    if let WeakKey::Obj(o) = k
        && !vm.kept_objects.contains(&o)
    {
        vm.kept_objects.push(o);
    }
}

/// §26.1.1.1 WeakRef(target)
fn weak_ref_ctor(vm: &mut Vm, _this: Val, args: &[Val], nt: Option<ObjRef>) -> R {
    if nt.is_none() {
        return Err(vm.type_error_v("Constructor WeakRef requires 'new'"));
    }
    let Some(target) = weak_key(vm, &arg(args, 0)) else {
        return Err(vm.type_error_v("WeakRef: target must be an object or a non-registered symbol"));
    };
    let proto = proto_from(vm, nt, vm.realm.weak_ref_proto)?;
    keep_alive(vm, target);
    Ok(Val::Object(vm.heap.alloc(Object::new(Some(proto), ObjectKind::WeakRef(Some(target))))))
}

/// §26.1.3.2 WeakRef.prototype.deref()
fn weak_ref_deref(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let target = match &this {
        Val::Object(o) => match vm.heap.get(*o).kind {
            ObjectKind::WeakRef(t) => t,
            _ => return Err(vm.type_error_v("WeakRef.prototype.deref called on an object that is not a WeakRef")),
        },
        _ => return Err(vm.type_error_v("WeakRef.prototype.deref called on a non-object")),
    };
    match target {
        Some(t) => {
            keep_alive(vm, t);
            Ok(t.to_val())
        }
        None => Ok(Val::Undefined),
    }
}

/// §26.2.1.1 FinalizationRegistry(cleanupCallback)
fn fin_reg_ctor(vm: &mut Vm, _this: Val, args: &[Val], nt: Option<ObjRef>) -> R {
    if nt.is_none() {
        return Err(vm.type_error_v("Constructor FinalizationRegistry requires 'new'"));
    }
    let cleanup = arg(args, 0);
    if !vm.is_callable_v(&cleanup) {
        return Err(vm.type_error_v("FinalizationRegistry: cleanup must be callable"));
    }
    let proto = proto_from(vm, nt, vm.realm.finalization_registry_proto)?;
    let reg = FinRegistry { cleanup, cells: Vec::new() };
    Ok(Val::Object(vm.heap.alloc(Object::new(Some(proto), ObjectKind::FinalizationRegistry(Box::new(reg))))))
}

fn this_registry(vm: &mut Vm, this: &Val, name: &str) -> Result<ObjRef, Val> {
    if let Val::Object(o) = this
        && matches!(vm.heap.get(*o).kind, ObjectKind::FinalizationRegistry(_))
    {
        return Ok(*o);
    }
    Err(vm.type_error_v(&format!("FinalizationRegistry.prototype.{name} called on an object that is not a FinalizationRegistry")))
}

fn cells(vm: &mut Vm, o: ObjRef) -> &mut Vec<FinCell> {
    match &mut vm.heap.get_mut(o).kind {
        ObjectKind::FinalizationRegistry(r) => &mut r.cells,
        _ => unreachable!("receiver was checked to be a FinalizationRegistry"),
    }
}

/// §26.2.3.2 FinalizationRegistry.prototype.register(target, heldValue [, unregisterToken])
fn fin_reg_register(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_registry(vm, &this, "register")?;
    let (target_v, held, token_v) = (arg(args, 0), arg(args, 1), arg(args, 2));
    let Some(target) = weak_key(vm, &target_v) else {
        return Err(vm.type_error_v("FinalizationRegistry.prototype.register: invalid target"));
    };
    if weak_key(vm, &held) == Some(target) {
        return Err(vm.type_error_v("FinalizationRegistry.prototype.register: target and held value must not be the same"));
    }
    let token = match weak_key(vm, &token_v) {
        Some(t) => Some(t),
        None if matches!(token_v, Val::Undefined) => None,
        None => return Err(vm.type_error_v("FinalizationRegistry.prototype.register: invalid unregister token")),
    };
    cells(vm, o).push(FinCell { target, held, token });
    Ok(Val::Undefined)
}

/// §26.2.3.3 FinalizationRegistry.prototype.unregister(unregisterToken)
fn fin_reg_unregister(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_registry(vm, &this, "unregister")?;
    let Some(token) = weak_key(vm, &arg(args, 0)) else {
        return Err(vm.type_error_v("FinalizationRegistry.prototype.unregister: invalid unregister token"));
    };
    let cells = cells(vm, o);
    let before = cells.len();
    cells.retain(|c| c.token != Some(token));
    Ok(Val::Bool(cells.len() != before))
}
