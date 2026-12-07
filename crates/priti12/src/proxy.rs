//! `Proxy`, `Proxy.revocable`, and `Reflect` (ECMAScript Meta-Object Protocol).
//!
//! Pure Rust (`#![forbid(unsafe_code)]`).

use std::cell::Cell;
use std::rc::Rc;

use crate::heap::*;
use crate::value::Value;
use crate::vm::Vm;

type R = Result<Value, Value>;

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

pub fn install(vm: &mut Vm) {
    // Proxy (has no `.prototype` property per ES spec!)
    let proxy_ctor = make_native(vm, "Proxy", 2, proxy_construct, true);
    method(vm, proxy_ctor, "revocable", 2, proxy_revocable);
    let g = vm.global;
    vm.define_hidden(g, "Proxy", Value::Object(proxy_ctor));

    // Reflect namespace object
    let reflect = vm.heap.alloc(Object::new(Some(vm.realm.object_proto), ObjectKind::Ordinary));
    vm.define_hidden(g, "Reflect", Value::Object(reflect));
    let tag_sym = vm.realm.sym_to_string_tag;
    vm.heap.get_mut(reflect).insert_sym(
        tag_sym,
        Property { slot: Slot::Data(Value::str("Reflect")), enumerable: false, writable: false, configurable: true },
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

fn alloc_proxy(vm: &mut Vm, target_val: Value, handler_val: Value) -> Result<(ObjRef, Rc<Cell<bool>>), Value> {
    let (Value::Object(target), Value::Object(handler)) = (target_val, handler_val) else {
        return Err(vm.type_error("Cannot create proxy with a non-object as target or handler"));
    };
    if let ObjectKind::Proxy(pd) = &vm.heap.get(target).kind
        && pd.revoked.get()
    {
        return Err(vm.type_error("Cannot create proxy with a revoked proxy as target"));
    }
    if let ObjectKind::Proxy(pd) = &vm.heap.get(handler).kind
        && pd.revoked.get()
    {
        return Err(vm.type_error("Cannot create proxy with a revoked proxy as handler"));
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

fn proxy_construct(vm: &mut Vm, _this: Value, args: &[Value], nt: Option<ObjRef>) -> R {
    if nt.is_none() {
        return Err(vm.type_error("Constructor Proxy requires 'new'"));
    }
    let (p, _) = alloc_proxy(vm, arg(args, 0), arg(args, 1))?;
    Ok(Value::Object(p))
}

fn proxy_revocable(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let (p, revoked) = alloc_proxy(vm, arg(args, 0), arg(args, 1))?;
    let revoker = vm.heap.alloc(Object::new(Some(vm.realm.function_proto), ObjectKind::ProxyRevoker(revoked)));
    let ro = |v| Property { slot: Slot::Data(v), enumerable: false, writable: false, configurable: true };
    vm.heap.insert_prop(revoker, Rc::from("length"), ro(Value::Number(0.0)));
    vm.heap.insert_prop(revoker, Rc::from("name"), ro(Value::str("")));
    let res = vm.heap.alloc(Object::new(Some(vm.realm.object_proto), ObjectKind::Ordinary));
    vm.define(res, Rc::from("proxy"), Value::Object(p));
    vm.define(res, Rc::from("revoke"), Value::Object(revoker));
    Ok(Value::Object(res))
}

// ---------------------------------------------------------------------------
// Reflect methods

fn require_obj(vm: &mut Vm, v: &Value, fn_name: &str) -> Result<ObjRef, Value> {
    match v {
        Value::Object(o) => Ok(*o),
        _ => Err(vm.type_error(&format!("Reflect.{fn_name} called on non-object"))),
    }
}

fn array_like_args(vm: &mut Vm, v: &Value) -> Result<Vec<Value>, Value> {
    let Value::Object(o) = v else {
        return Err(vm.type_error("CreateListFromArrayLike called on non-object"));
    };
    let len_v = vm.get(&Value::Object(*o), "length")?;
    let n = vm.to_number(&len_v)?.max(0.0).trunc() as usize;
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        out.push(vm.get(&Value::Object(*o), &i.to_string())?);
    }
    Ok(out)
}

fn reflect_apply(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let target = arg(args, 0);
    if !vm.is_callable(&target) {
        return Err(vm.type_error("Reflect.apply target is not callable"));
    }
    let this_arg = arg(args, 1);
    let list = array_like_args(vm, &arg(args, 2))?;
    vm.call(&target, this_arg, &list)
}

fn reflect_construct(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let target = arg(args, 0);
    let list = array_like_args(vm, &arg(args, 1))?;
    let nt = if args.len() >= 3 && !args[2].is_undefined() {
        let Some(o) = args[2].as_object().filter(|_| vm.is_callable(&args[2])) else {
            return Err(vm.type_error("Reflect.construct newTarget is not a constructor"));
        };
        Some(o)
    } else {
        None
    };
    vm.construct_with_new_target(&target, &list, nt)
}

fn reflect_define_property(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let target = require_obj(vm, &arg(args, 0), "defineProperty")?;
    let key = arg(args, 1);
    let desc = arg(args, 2);
    Ok(Value::Bool(vm.define_own_property(target, &key, &desc)?))
}

fn reflect_delete_property(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let target = require_obj(vm, &arg(args, 0), "deleteProperty")?;
    let key = arg(args, 1);
    Ok(Value::Bool(vm.delete_key(target, &key)?))
}

fn reflect_get(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let target = require_obj(vm, &arg(args, 0), "get")?;
    let key = arg(args, 1);
    let receiver = if args.len() >= 3 { args[2].clone() } else { Value::Object(target) };
    vm.get_key_with_receiver(target, &key, &receiver)
}

fn reflect_get_own_property_descriptor(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let target = require_obj(vm, &arg(args, 0), "getOwnPropertyDescriptor")?;
    let key = arg(args, 1);
    vm.get_own_property_descriptor_val(target, &key)
}

fn reflect_get_prototype_of(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let target = require_obj(vm, &arg(args, 0), "getPrototypeOf")?;
    Ok(vm.get_proto_of(target)?.map(Value::Object).unwrap_or(Value::Null))
}

fn reflect_has(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let target = require_obj(vm, &arg(args, 0), "has")?;
    let key = arg(args, 1);
    if let Value::Symbol(sym) = key {
        return Ok(Value::Bool(vm.has_sym_trapped(target, sym)?));
    }
    let k = vm.to_property_key(&key)?;
    Ok(Value::Bool(vm.has_property(target, &k)?))
}

fn reflect_is_extensible(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let target = require_obj(vm, &arg(args, 0), "isExtensible")?;
    Ok(Value::Bool(vm.is_extensible_obj(target)?))
}

fn reflect_own_keys(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let target = require_obj(vm, &arg(args, 0), "ownKeys")?;
    let keys = vm.own_all_keys(target)?;
    Ok(vm.new_array(keys))
}

fn reflect_prevent_extensions(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let target = require_obj(vm, &arg(args, 0), "preventExtensions")?;
    Ok(Value::Bool(vm.prevent_extensions_obj(target)?))
}

fn reflect_set(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let target = require_obj(vm, &arg(args, 0), "set")?;
    let key = arg(args, 1);
    let val = arg(args, 2);
    let receiver = if args.len() >= 4 { args[3].clone() } else { Value::Object(target) };
    Ok(Value::Bool(vm.set_key_with_receiver(target, &key, val, &receiver)?))
}

fn reflect_set_prototype_of(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let target = require_obj(vm, &arg(args, 0), "setPrototypeOf")?;
    let proto = match arg(args, 1) {
        Value::Object(p) => Some(p),
        Value::Null => None,
        _ => return Err(vm.type_error("Object prototype may only be an Object or null")),
    };
    Ok(Value::Bool(vm.set_proto_of(target, proto)?))
}
