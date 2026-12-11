//! `Proxy`, `Proxy.revocable`, and `Reflect` (ECMAScript Meta-Object Protocol).
//!
//! Pure Rust (`#![forbid(unsafe_code)]`).

use std::cell::Cell;
use std::rc::Rc;

use crate::heap::*;
use crate::value::Val;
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

pub fn install(vm: &mut Vm) {
    // Proxy (has no `.prototype` property per ES spec!)
    let proxy_ctor = make_native(vm, "Proxy", 2, proxy_construct, true);
    method(vm, proxy_ctor, "revocable", 2, proxy_revocable);
    let g = vm.global;
    vm.define_hidden_v(g, "Proxy", Val::Object(proxy_ctor));

    // Reflect namespace object
    let reflect = vm.heap.alloc(Object::new(Some(vm.realm.object_proto), ObjectKind::Ordinary));
    vm.define_hidden_v(g, "Reflect", Val::Object(reflect));
    let tag_sym = vm.realm.sym_to_string_tag;
    vm.heap.get_mut(reflect).insert_sym(
        tag_sym,
        Property { slot: Slot::Data(Val::str("Reflect")), enumerable: false, writable: false, configurable: true },
    );

    method(vm, reflect, "apply", 3, reflect_apply);
    method(vm, reflect, "construct", 2, reflect_construct);
    method(vm, reflect, "defineProperty", 3, reflect_define_property);
    method(vm, reflect, "deleteProperty", 2, reflect_delete_property);
    method(vm, reflect, "get", 2, reflect_get);
    method(vm, reflect, "getOwnPropertyDescriptor", 2, reflect_get_own_property_descriptor);
    method(vm, reflect, "getPrototypeOf", 1, reflect_get_prototype_of);
    method(vm, reflect, "has", 2, reflect_has);
    method(vm, reflect, "isExtensible", 1, reflect_is_extensible);
    method(vm, reflect, "ownKeys", 1, reflect_own_keys);
    method(vm, reflect, "preventExtensions", 1, reflect_prevent_extensions);
    method(vm, reflect, "set", 3, reflect_set);
    method(vm, reflect, "setPrototypeOf", 2, reflect_set_prototype_of);
}

fn alloc_proxy(vm: &mut Vm, target_val: Val, handler_val: Val) -> Result<(ObjRef, Rc<Cell<bool>>), Val> {
    let (Val::Object(target), Val::Object(handler)) = (target_val, handler_val) else {
        return Err(vm.type_error_v("Cannot create proxy with a non-object as target or handler"));
    };
    if let ObjectKind::Proxy(pd) = &vm.heap.get(target).kind
        && pd.revoked.get()
    {
        return Err(vm.type_error_v("Cannot create proxy with a revoked proxy as target"));
    }
    if let ObjectKind::Proxy(pd) = &vm.heap.get(handler).kind
        && pd.revoked.get()
    {
        return Err(vm.type_error_v("Cannot create proxy with a revoked proxy as handler"));
    }
    let callable = vm.heap.get(target).is_callable();
    let revoked = Rc::new(Cell::new(false));
    let mut obj = Object::new(
        None,
        ObjectKind::Proxy(ProxyData { target, handler, revoked: Rc::clone(&revoked), callable }),
    );
    // Proxies stay in DICT_SHAPE so monomorphic property ICs never bypass traps.
    obj.shape = DICT_SHAPE;
    let p = vm.heap.alloc(obj);
    Ok((p, revoked))
}

fn proxy_construct(vm: &mut Vm, _this: Val, args: &[Val], nt: Option<ObjRef>) -> R {
    if nt.is_none() {
        return Err(vm.type_error_v("Constructor Proxy requires 'new'"));
    }
    let (p, _) = alloc_proxy(vm, arg(args, 0), arg(args, 1))?;
    Ok(Val::Object(p))
}

fn proxy_revocable(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (p, revoked) = alloc_proxy(vm, arg(args, 0), arg(args, 1))?;
    let revoker = vm.heap.alloc(Object::new(Some(vm.realm.function_proto), ObjectKind::ProxyRevoker(revoked)));
    let ro = |v| Property { slot: Slot::Data(v), enumerable: false, writable: false, configurable: true };
    vm.heap.insert_prop(revoker, Rc::from("length"), ro(Val::Number(0.0)));
    vm.heap.insert_prop(revoker, Rc::from("name"), ro(Val::str("")));
    let res = vm.heap.alloc(Object::new(Some(vm.realm.object_proto), ObjectKind::Ordinary));
    vm.define_v(res, Rc::from("proxy"), Val::Object(p));
    vm.define_v(res, Rc::from("revoke"), Val::Object(revoker));
    Ok(Val::Object(res))
}

// ---------------------------------------------------------------------------
// Reflect methods

fn require_obj(vm: &mut Vm, v: &Val, fn_name: &str) -> Result<ObjRef, Val> {
    match v {
        Val::Object(o) => Ok(*o),
        _ => Err(vm.type_error_v(&format!("Reflect.{fn_name} called on non-object"))),
    }
}

pub(crate) fn array_like_args(vm: &mut Vm, v: &Val) -> Result<Vec<Val>, Val> {
    let Val::Object(o) = v else {
        return Err(vm.type_error_v("CreateListFromArrayLike called on non-object"));
    };
    let len_v = vm.get_v(&Val::Object(*o), "length")?;
    let n = vm.to_number_v(&len_v)?.max(0.0).trunc() as usize;
    let mut out = Vec::with_capacity(n.min(crate::vm::CAPACITY_HINT_MAX));
    for i in 0..n {
        vm.native_tick()?;
        out.push(vm.get_v(&Val::Object(*o), &i.to_string())?);
    }
    Ok(out)
}

pub(crate) fn reflect_apply(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let target = arg(args, 0);
    if !vm.is_callable_v(&target) {
        return Err(vm.type_error_v("Reflect.apply target is not callable"));
    }
    let this_arg = arg(args, 1);
    let list = array_like_args(vm, &arg(args, 2))?;
    vm.call_v(&target, this_arg, &list)
}

fn reflect_construct(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let target = arg(args, 0);
    if !vm.is_constructor_v(&target) {
        return Err(vm.type_error_v("Reflect.construct target is not a constructor"));
    }
    let nt = if args.len() >= 3 {
        let Some(o) = args[2].as_object().filter(|_| vm.is_constructor_v(&args[2])) else {
            return Err(vm.type_error_v("Reflect.construct newTarget is not a constructor"));
        };
        Some(o)
    } else {
        None
    };
    let list = array_like_args(vm, &arg(args, 1))?;
    vm.construct_with_new_target_v(&target, &list, nt)
}

fn reflect_define_property(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let target = require_obj(vm, &arg(args, 0), "defineProperty")?;
    let key = arg(args, 1);
    let desc = arg(args, 2);
    Ok(Val::Bool(vm.define_own_property_v(target, &key, &desc)?))
}

fn reflect_delete_property(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let target = require_obj(vm, &arg(args, 0), "deleteProperty")?;
    let key = arg(args, 1);
    Ok(Val::Bool(vm.delete_key_v(target, &key)?))
}

fn reflect_get(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let target = require_obj(vm, &arg(args, 0), "get")?;
    let key = arg(args, 1);
    let receiver = if args.len() >= 3 { args[2].clone() } else { Val::Object(target) };
    vm.get_key_with_receiver_v(target, &key, &receiver)
}

fn reflect_get_own_property_descriptor(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let target = require_obj(vm, &arg(args, 0), "getOwnPropertyDescriptor")?;
    let key = arg(args, 1);
    vm.get_own_property_descriptor_v(target, &key)
}

fn reflect_get_prototype_of(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let target = require_obj(vm, &arg(args, 0), "getPrototypeOf")?;
    Ok(vm.get_proto_of_v(target)?.map(Val::Object).unwrap_or(Val::Null))
}

fn reflect_has(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let target = require_obj(vm, &arg(args, 0), "has")?;
    let key = arg(args, 1);
    if let Val::Symbol(sym) = key {
        return Ok(Val::Bool(vm.has_sym_trapped_v(target, sym)?));
    }
    let k = vm.to_property_key_v(&key)?;
    Ok(Val::Bool(vm.has_property_v(target, &k)?))
}

fn reflect_is_extensible(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let target = require_obj(vm, &arg(args, 0), "isExtensible")?;
    Ok(Val::Bool(vm.is_extensible_obj_v(target)?))
}

fn reflect_own_keys(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let target = require_obj(vm, &arg(args, 0), "ownKeys")?;
    let keys = vm.own_all_keys_v(target)?;
    Ok(vm.new_array_v(keys))
}

fn reflect_prevent_extensions(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let target = require_obj(vm, &arg(args, 0), "preventExtensions")?;
    Ok(Val::Bool(vm.prevent_extensions_obj_v(target)?))
}

fn reflect_set(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let target = require_obj(vm, &arg(args, 0), "set")?;
    let key = arg(args, 1);
    let val = arg(args, 2);
    let receiver = if args.len() >= 4 { args[3].clone() } else { Val::Object(target) };
    Ok(Val::Bool(vm.set_key_with_receiver_v(target, &key, val, &receiver)?))
}

fn reflect_set_prototype_of(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let target = require_obj(vm, &arg(args, 0), "setPrototypeOf")?;
    let proto = match arg(args, 1) {
        Val::Object(p) => Some(p),
        Val::Null => None,
        _ => return Err(vm.type_error_v("Object prototype may only be an Object or null")),
    };
    Ok(Val::Bool(vm.set_proto_of_v(target, proto)?))
}
