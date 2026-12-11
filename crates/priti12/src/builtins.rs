//! The built-in library: Object, Function, Array, String, Number, Boolean, Math,
//! JSON, the Error family, console and the global functions.

use std::cell::Cell;
use std::cmp::Ordering;
use std::rc::Rc;

use crate::heap::*;
use crate::numconv::*;
use crate::value::*;
use crate::vm::{Hint, Vm, js_pow};

type R = Result<Val, Val>;

#[inline]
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

/// Installs a global constructor linked with its prototype object.
fn constructor(vm: &mut Vm, name: &str, len: u32, f: NativeFn, proto: ObjRef) -> ObjRef {
    let c = make_native(vm, name, len, f, true);
    vm.heap.insert_prop(c, Rc::from("prototype"), Property::frozen(Val::Object(proto)));
    vm.define_hidden_v(proto, "constructor", Val::Object(c));
    let g = vm.global;
    vm.define_hidden_v(g, name, Val::Object(c));
    c
}

fn new_plain(vm: &mut Vm) -> ObjRef {
    vm.heap.alloc(Object::new(Some(vm.realm.object_proto), ObjectKind::Ordinary))
}

/// The prototype for `new X()`: `newTarget.prototype`, or the built-in default.
fn proto_from(vm: &mut Vm, nt: Option<ObjRef>, default: ObjRef) -> Result<ObjRef, Val> {
    if let Some(n) = nt
        && let Val::Object(p) = vm.get_v(&Val::Object(n), "prototype")?
    {
        return Ok(p);
    }
    Ok(default)
}

pub fn install(vm: &mut Vm) {
    let realm = vm.realm;
    let g = vm.global;
    vm.define_hidden_v(g, "globalThis", Val::Object(g));
    vm.heap.insert_prop(g, Rc::from("undefined"), Property::frozen(Val::Undefined));
    vm.heap.insert_prop(g, Rc::from("NaN"), Property::frozen(Val::Number(f64::NAN)));
    vm.heap.insert_prop(g, Rc::from("Infinity"), Property::frozen(Val::Number(f64::INFINITY)));

    install_object(vm, realm);
    install_function(vm, realm);
    install_array(vm, realm);
    install_string(vm, realm);
    install_number(vm, realm);
    install_bigint(vm, realm);
    install_boolean(vm, realm);
    install_regexp(vm, realm);
    install_promise(vm, realm);
    install_errors(vm, realm);
    install_math(vm);
    install_json(vm);
    install_console(vm);
    install_globals(vm);
    crate::collections::install(vm);
    crate::typed_array::install(vm);
    crate::proxy::install(vm);

    let it = realm.builtin_iterator_proto;
    method(vm, it, "next", 0, iterator_next);
    let gp = realm.generator_proto;
    method(vm, gp, "next", 1, generator_next);
    method(vm, gp, "return", 1, generator_return);
    method(vm, gp, "throw", 1, generator_throw);
    let agp = realm.async_generator_proto;
    method(vm, agp, "next", 1, async_generator_next);
    method(vm, agp, "return", 1, async_generator_return);
    method(vm, agp, "throw", 1, async_generator_throw);
    let sym_async_it = realm.sym_async_iterator;
    let self_it = make_native(vm, "[Symbol.asyncIterator]", 0, |_, this, _, _| Ok(this), false);
    if let Some(async_it_proto) = vm.heap.get(agp).proto {
        vm.heap.get_mut(async_it_proto).insert_sym(sym_async_it, Property::hidden(Val::Object(self_it)));
    } else {
        vm.heap.get_mut(agp).insert_sym(sym_async_it, Property::hidden(Val::Object(self_it)));
    }
    let tag_sym = realm.sym_to_string_tag;
    vm.heap.get_mut(gp).insert_sym(
        tag_sym,
        Property { slot: Slot::Data(Val::str("Generator")), enumerable: false, writable: false, configurable: true },
    );
    vm.heap.get_mut(agp).insert_sym(
        tag_sym,
        Property { slot: Slot::Data(Val::str("AsyncGenerator")), enumerable: false, writable: false, configurable: true },
    );
    for (p, tag, inst_proto) in [
        (realm.generator_function_proto, "GeneratorFunction", Some(gp)),
        (realm.async_generator_function_proto, "AsyncGeneratorFunction", Some(agp)),
        (realm.async_function_proto, "AsyncFunction", None),
    ] {
        vm.heap.get_mut(p).insert_sym(
            tag_sym,
            Property { slot: Slot::Data(Val::str(tag)), enumerable: false, writable: false, configurable: true },
        );
        if let Some(ip) = inst_proto {
            vm.heap.insert_prop(p, Rc::from("prototype"), Property { slot: Slot::Data(Val::Object(ip)), enumerable: false, writable: false, configurable: true });
            vm.heap.insert_prop(ip, Rc::from("constructor"), Property { slot: Slot::Data(Val::Object(p)), enumerable: false, writable: false, configurable: true });
        }
    }
}

// ---------------------------------------------------------------------------
// Object

fn install_object(vm: &mut Vm, realm: crate::vm::Realm) {
    let p = realm.object_proto;
    let c = constructor(vm, "Object", 1, object_ctor, p);
    method(vm, c, "keys", 1, object_keys);
    method(vm, c, "values", 1, object_values);
    method(vm, c, "entries", 1, object_entries);
    method(vm, c, "assign", 2, object_assign);
    method(vm, c, "freeze", 1, object_freeze);
    method(vm, c, "isFrozen", 1, object_is_frozen);
    method(vm, c, "preventExtensions", 1, object_prevent_extensions);
    method(vm, c, "isExtensible", 1, object_is_extensible);
    method(vm, c, "create", 2, object_create);
    method(vm, c, "getPrototypeOf", 1, object_get_proto);
    method(vm, c, "setPrototypeOf", 2, object_set_proto);
    install_annex_b_object(vm, p);
    method(vm, c, "defineProperty", 3, object_define_property);
    method(vm, c, "defineProperties", 2, object_define_properties);
    method(vm, c, "getOwnPropertyNames", 1, object_own_names);
    method(vm, c, "getOwnPropertySymbols", 1, object_own_symbols);
    method(vm, c, "getOwnPropertyDescriptor", 2, object_own_descriptor);
    method(vm, c, "is", 2, object_is);
    method(vm, c, "fromEntries", 1, object_from_entries);
    method(vm, p, "hasOwnProperty", 1, object_has_own);
    method(vm, c, "hasOwn", 2, object_has_own_static);
    method(vm, p, "isPrototypeOf", 1, object_is_prototype_of);
    method(vm, p, "propertyIsEnumerable", 1, object_prop_is_enumerable);
    method(vm, p, "toString", 0, object_to_string);
    method(vm, p, "toLocaleString", 0, object_to_string);
    method(vm, p, "valueOf", 0, object_value_of);
}

fn object_ctor(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let v = arg(args, 0);
    if v.is_nullish() {
        return Ok(Val::Object(new_plain(vm)));
    }
    Ok(Val::Object(vm.to_object_v(&v)?))
}

fn object_keys(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object_v(&arg(args, 0))?;
    let keys = vm.own_string_keys_trapped_v(o, true)?.into_iter().map(Val::String).collect();
    Ok(vm.new_array_v(keys))
}

fn object_values(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object_v(&arg(args, 0))?;
    let mut out = Vec::new();
    for k in vm.own_string_keys_trapped_v(o, true)? {
        out.push(vm.get_v(&Val::Object(o), &k)?);
    }
    Ok(vm.new_array_v(out))
}

fn object_entries(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object_v(&arg(args, 0))?;
    let mut out = Vec::new();
    for k in vm.own_string_keys_trapped_v(o, true)? {
        let v = vm.get_v(&Val::Object(o), &k)?;
        out.push(vm.new_array_v(vec![Val::String(k), v]));
    }
    Ok(vm.new_array_v(out))
}

fn object_assign(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let target = vm.to_object_v(&arg(args, 0))?;
    for src in args.iter().skip(1) {
        if src.is_nullish() {
            continue;
        }
        let s = vm.to_object_v(src)?;
        for k in vm.own_string_keys_trapped_v(s, true)? {
            let v = vm.get_v(&Val::Object(s), &k)?;
            vm.set_v(&Val::Object(target), k, v, true)?;
        }
    }
    Ok(Val::Object(target))
}

fn object_freeze(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let v = arg(args, 0);
    if let Val::Object(o) = v {
        vm.heap.freeze_props(o);
    }
    Ok(v)
}

fn object_is_frozen(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let Val::Object(o) = arg(args, 0) else { return Ok(Val::Bool(true)) };
    Ok(Val::Bool(vm.heap.all_props_frozen(o)))
}

fn object_prevent_extensions(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let v = arg(args, 0);
    if let Val::Object(o) = v
        && !vm.prevent_extensions_obj_v(o)?
    {
        return Err(vm.type_error_v("Cannot prevent extensions on object"));
    }
    Ok(v)
}

fn object_is_extensible(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let res = match arg(args, 0) {
        Val::Object(o) => vm.is_extensible_obj_v(o)?,
        _ => false,
    };
    Ok(Val::Bool(res))
}

fn object_create(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let proto = match arg(args, 0) {
        Val::Object(p) => Some(p),
        Val::Null => None,
        _ => return Err(vm.type_error_v("Object prototype may only be an Object or null")),
    };
    let o = vm.heap.alloc(Object::new(proto, ObjectKind::Ordinary));
    let props = arg(args, 1);
    if !props.is_undefined() {
        define_properties(vm, o, &props)?;
    }
    Ok(Val::Object(o))
}

fn object_get_proto(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object_v(&arg(args, 0))?;
    Ok(vm.get_proto_of_v(o)?.map(Val::Object).unwrap_or(Val::Null))
}

fn object_set_proto(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let v = arg(args, 0);
    if let Val::Object(o) = v {
        let proto = match arg(args, 1) {
            Val::Object(p) => Some(p),
            Val::Null => None,
            _ => return Err(vm.type_error_v("Object prototype may only be an Object or null")),
        };
        if !vm.set_proto_of_v(o, proto)? {
            return Err(vm.type_error_v("Could not set prototype of object"));
        }
    }
    Ok(v)
}

/// Annex B.2.2: `Object.prototype.__proto__` and the legacy accessor helpers that
/// older libraries (and transpiled code) still rely on.
fn install_annex_b_object(vm: &mut Vm, proto: ObjRef) {
    let get = make_native(vm, "get __proto__", 0, object_proto_getter, false);
    let set = make_native(vm, "set __proto__", 1, object_proto_setter, false);
    vm.heap.insert_prop(
        proto,
        Rc::from("__proto__"),
        Property { slot: Slot::Accessor { get: Some(get), set: Some(set) }, enumerable: false, writable: true, configurable: true },
    );
    method(vm, proto, "__defineGetter__", 2, object_define_getter);
    method(vm, proto, "__defineSetter__", 2, object_define_setter);
    method(vm, proto, "__lookupGetter__", 1, object_lookup_getter);
    method(vm, proto, "__lookupSetter__", 1, object_lookup_setter);
}

fn object_proto_getter(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object_v(&this)?;
    Ok(vm.get_proto_of_v(o)?.map(Val::Object).unwrap_or(Val::Null))
}

fn object_proto_setter(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    if this.is_nullish() {
        return Err(vm.type_error_v("Object.prototype.__proto__ called on null or undefined"));
    }
    let proto = match arg(args, 0) {
        Val::Object(p) => Some(p),
        Val::Null => None,
        _ => return Ok(Val::Undefined),
    };
    let Val::Object(o) = this else { return Ok(Val::Undefined) };
    if !vm.set_proto_of_v(o, proto)? {
        return Err(vm.type_error_v("Cyclic __proto__ value"));
    }
    Ok(Val::Undefined)
}

fn legacy_define_accessor(vm: &mut Vm, this: Val, args: &[Val], getter: bool) -> R {
    let o = vm.to_object_v(&this)?;
    let f = arg(args, 1);
    if !vm.is_callable_v(&f) {
        let which = if getter { "__defineGetter__" } else { "__defineSetter__" };
        return Err(vm.type_error_v(&format!("Object.prototype.{which}: Expecting function")));
    }
    let key = to_property_key_val(vm, &arg(args, 0))?;
    let desc = new_plain(vm);
    let dv = Val::Object(desc);
    vm.set_v(&dv, Rc::from(if getter { "get" } else { "set" }), f, true)?;
    vm.set_v(&dv, Rc::from("enumerable"), Val::Bool(true), true)?;
    vm.set_v(&dv, Rc::from("configurable"), Val::Bool(true), true)?;
    if !vm.define_own_property_v(o, &key, &dv)? {
        return Err(vm.type_error_v("Cannot redefine property"));
    }
    Ok(Val::Undefined)
}

fn object_define_getter(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    legacy_define_accessor(vm, this, args, true)
}

fn object_define_setter(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    legacy_define_accessor(vm, this, args, false)
}

fn legacy_lookup_accessor(vm: &mut Vm, this: Val, args: &[Val], getter: bool) -> R {
    let mut o = vm.to_object_v(&this)?;
    let key = to_property_key_val(vm, &arg(args, 0))?;
    // Bounded walk: prototype chains are acyclic, but proxies may invent new ones forever.
    for _ in 0..100_000 {
        let d = vm.get_own_property_descriptor_v(o, &key)?;
        if let Val::Object(_) = d {
            let Val::Object(dobj) = d else { unreachable!() };
            let has = vm.has_property_v(dobj, if getter { "get" } else { "set" })?;
            if has {
                return vm.get_v(&d, if getter { "get" } else { "set" });
            }
            return Ok(Val::Undefined);
        }
        match vm.get_proto_of_v(o)? {
            Some(p) => o = p,
            None => return Ok(Val::Undefined),
        }
    }
    Err(vm.range_error_v(crate::stack::STACK_EXCEEDED))
}

fn object_lookup_getter(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    legacy_lookup_accessor(vm, this, args, true)
}

fn object_lookup_setter(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    legacy_lookup_accessor(vm, this, args, false)
}

/// ToPropertyKey, keeping symbols as symbols and turning everything else into a string.
fn to_property_key_val(vm: &mut Vm, v: &Val) -> R {
    let prim = vm.to_primitive_v(v, crate::vm::Hint::String)?;
    if matches!(prim, Val::Symbol(_)) {
        return Ok(prim);
    }
    Ok(Val::String(vm.to_string_v(&prim)?))
}

fn define_properties(vm: &mut Vm, o: ObjRef, props: &Val) -> Result<(), Val> {
    let p = vm.to_object_v(props)?;
    for k in vm.own_keys(p, true) {
        let d = vm.get_v(&Val::Object(p), &k)?;
        if !vm.define_own_property_v(o, &Val::String(k.clone()), &d)? {
            return Err(vm.type_error_v(&format!("Cannot redefine property: {k}")));
        }
    }
    Ok(())
}

fn object_define_property(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let Val::Object(o) = arg(args, 0) else {
        return Err(vm.type_error_v("Object.defineProperty called on non-object"));
    };
    let key = arg(args, 1);
    let desc = arg(args, 2);
    if !vm.define_own_property_v(o, &key, &desc)? {
        return Err(vm.type_error_v("Cannot define property on object"));
    }
    Ok(Val::Object(o))
}

fn object_define_properties(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let Val::Object(o) = arg(args, 0) else {
        return Err(vm.type_error_v("Object.defineProperties called on non-object"));
    };
    define_properties(vm, o, &arg(args, 1))?;
    Ok(Val::Object(o))
}

fn object_own_names(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object_v(&arg(args, 0))?;
    let keys = vm.own_string_keys_trapped_v(o, false)?.into_iter().map(Val::String).collect();
    Ok(vm.new_array_v(keys))
}

fn object_own_descriptor(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object_v(&arg(args, 0))?;
    let key = arg(args, 1);
    vm.get_own_property_descriptor_v(o, &key)
}

fn object_is(_vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    Ok(Val::Bool(val_same_value(&arg(args, 0), &arg(args, 1))))
}

fn object_from_entries(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = new_plain(vm);
    for entry in vm.iterate_to_vec_v(&arg(args, 0))? {
        let k = vm.get_elem_v(&entry, &Val::Number(0.0))?;
        let v = vm.get_elem_v(&entry, &Val::Number(1.0))?;
        let key = vm.to_property_key_v(&k)?;
        vm.define_v(o, key, v);
    }
    Ok(Val::Object(o))
}

fn has_own(vm: &mut Vm, o: ObjRef, key: &Val) -> Result<bool, Val> {
    if let Val::Symbol(sym) = key {
        return Ok(vm.heap.get(o).get_sym(*sym).is_some());
    }
    let key = vm.to_property_key_v(key)?;
    Ok(vm.get_own_property(o, &key).is_some())
}

fn object_has_own(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object_v(&this)?;
    Ok(Val::Bool(has_own(vm, o, &arg(args, 0))?))
}

fn object_has_own_static(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object_v(&arg(args, 0))?;
    Ok(Val::Bool(has_own(vm, o, &arg(args, 1))?))
}

fn object_is_prototype_of(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let Val::Object(mut v) = arg(args, 0) else { return Ok(Val::Bool(false)) };
    let o = vm.to_object_v(&this)?;
    while let Some(p) = vm.heap.get(v).proto {
        if p == o {
            return Ok(Val::Bool(true));
        }
        v = p;
    }
    Ok(Val::Bool(false))
}

fn object_prop_is_enumerable(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object_v(&this)?;
    if let Val::Symbol(sym) = arg(args, 0) {
        return Ok(Val::Bool(vm.heap.get(o).get_sym(sym).is_some_and(|p| p.enumerable)));
    }
    let key = vm.to_property_key_v(&arg(args, 0))?;
    Ok(Val::Bool(vm.get_own_property(o, &key).is_some_and(|p| p.enumerable)))
}

fn object_own_symbols(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object_v(&arg(args, 0))?;
    let syms = vm.heap.get(o).sym_keys().into_iter().map(Val::Symbol).collect();
    Ok(vm.new_array_v(syms))
}

fn object_to_string(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    if matches!(this, Val::Object(_)) {
        let sym = vm.realm.sym_to_string_tag;
        if let Ok(tag_val) = vm.get_sym_v(&this, sym)
            && let Some(custom) = tag_val.flatten_str()
        {
            return Ok(Val::String(Rc::from(format!("[object {custom}]"))));
        }
    }
    let tag = match &this {
        Val::Undefined => "Undefined",
        Val::Null => "Null",
        Val::String(_) | Val::Rope(_) => "String",
        Val::Number(_) => "Number",
        Val::SmallBigInt(_) | Val::BigInt(_) => "BigInt",
        Val::Bool(_) => "Boolean",
        Val::Symbol(_) => "Symbol",
        Val::Object(o) => match &vm.heap.get(*o).kind {
            ObjectKind::Array(_) => "Array",
            ObjectKind::Closure { .. }
            | ObjectKind::Native { .. }
            | ObjectKind::HostFn { .. }
            | ObjectKind::Bound { .. } => "Function",
            ObjectKind::Error => "Error",
            ObjectKind::BooleanBox(_) => "Boolean",
            ObjectKind::NumberBox(_) => "Number",
            ObjectKind::BigIntBox(_) => "BigInt",
            ObjectKind::StringBox(_) => "String",
            ObjectKind::SymbolBox(_) => "Symbol",
            ObjectKind::RegExp(_) => "RegExp",
            ObjectKind::Date(_) => "Date",
            ObjectKind::Map(_) => "Map",
            ObjectKind::Set(_) => "Set",
            ObjectKind::WeakMap(_) => "WeakMap",
            ObjectKind::WeakSet(_) => "WeakSet",
            ObjectKind::Promise(_) => "Promise",
            ObjectKind::Generator(_) => "Generator",
            ObjectKind::PromiseResolver { .. } | ObjectKind::PromiseHelper(_) => "Function",
            _ => "Object",
        },
        Val::Empty => "Undefined",
    };
    Ok(Val::String(Rc::from(format!("[object {tag}]"))))
}

fn object_value_of(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    Ok(Val::Object(vm.to_object_v(&this)?))
}

// ---------------------------------------------------------------------------
// Function

fn install_function(vm: &mut Vm, realm: crate::vm::Realm) {
    let p = realm.function_proto;
    let c = make_native(vm, "Function", 1, function_ctor, true);
    vm.heap.insert_prop(c, Rc::from("prototype"), Property::frozen(Val::Object(p)));
    vm.define_hidden_v(p, "constructor", Val::Object(c));
    let g = vm.global;
    vm.define_hidden_v(g, "Function", Val::Object(c));
    method(vm, p, "call", 1, function_call);
    method(vm, p, "apply", 2, function_apply);
    method(vm, p, "bind", 1, function_bind);
    method(vm, p, "toString", 0, function_to_string);
}

fn function_ctor(vm: &mut Vm, _this: Val, args: &[Val], nt: Option<ObjRef>) -> R {
    let mut params = String::new();
    let body = if args.is_empty() {
        String::new()
    } else {
        for (i, a) in args[..args.len() - 1].iter().enumerate() {
            if i > 0 {
                params.push(',');
            }
            params.push_str(&vm.to_string_v(a)?);
        }
        vm.to_string_v(&args[args.len() - 1])?.to_string()
    };
    // Validate parameter list independently so body syntax cannot leak out of parens.
    let param_check = format!("(function({params}\n){{}})");
    if let Err(e) = crate::parser::parse_script(&param_check) {
        return Err(vm.syntax_error_v(&e.to_string()));
    }
    let src = format!("(function anonymous({params}\n) {{\n{body}\n}})");
    let val = vm.eval_script_v(&src)?;
    if let (Some(n), Val::Object(f)) = (nt, &val) {
        let proto = proto_from(vm, Some(n), vm.realm.function_proto)?;
        vm.heap.set_proto(*f, Some(proto));
    }
    Ok(val)
}

fn function_call(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let rest = if args.is_empty() { &[][..] } else { &args[1..] };
    vm.call_v(&this, arg(args, 0), rest)
}

/// The elements of an array or array-like (`apply`, `Array.from`).
fn list_from_array_like(vm: &mut Vm, v: &Val) -> Result<Vec<Val>, Val> {
    match v {
        Val::Undefined | Val::Null => Ok(Vec::new()),
        Val::Object(o) => {
            if matches!(vm.heap.get(*o).kind, ObjectKind::Array(_)) {
                return Ok(vm.array_values_v(v));
            }
            let n = length_of(vm, *o)?;
            let mut out = Vec::with_capacity(n.min(crate::vm::CAPACITY_HINT_MAX));
            for i in 0..n {
                vm.native_tick()?;
                out.push(vm.get_v(v, &i.to_string())?);
            }
            Ok(out)
        }
        _ => Err(vm.type_error_v("CreateListFromArrayLike called on non-object")),
    }
}

fn function_apply(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let list = list_from_array_like(vm, &arg(args, 1))?;
    vm.call_v(&this, arg(args, 0), &list)
}

fn function_bind(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let Some(target) = this.as_object().filter(|_| vm.is_callable_v(&this)) else {
        return Err(vm.type_error_v("Bind must be called on a function"));
    };
    let bound_args: Vec<Val> = args.iter().skip(1).cloned().collect();
    let target_len = match vm.get_v(&this, "length")? {
        Val::Number(n) => n,
        _ => 0.0,
    };
    let name = vm.get_v(&this, "name")?;
    let name = if name.str_byte_len().is_some() { name } else { Val::str("") };
    // Keep the name as a rope: `f.bind().bind()...` must not copy an ever-growing string.
    let name = crate::value::concat_str_vals(Val::str("bound "), name).unwrap_or_else(|| Val::str("bound "));
    let len = (target_len - bound_args.len() as f64).max(0.0);
    let kind = ObjectKind::Bound { target, this: arg(args, 0), args: bound_args };
    let f = vm.heap.alloc(Object::new(Some(vm.realm.function_proto), kind));
    let ro = |v| Property { slot: Slot::Data(v), enumerable: false, writable: false, configurable: true };
    vm.heap.insert_prop(f, Rc::from("length"), ro(Val::Number(len)));
    vm.heap.insert_prop(f, Rc::from("name"), ro(name));
    Ok(Val::Object(f))
}

fn function_to_string(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    if !vm.is_callable_v(&this) {
        return Err(vm.type_error_v("Function.prototype.toString requires that 'this' be a Function"));
    }
    let name = vm.get_v(&this, "name")?.flatten_str().unwrap_or_else(|| Rc::from(""));
    Ok(Val::String(Rc::from(format!("function {name}() {{ [native code] }}"))))
}

// ---------------------------------------------------------------------------
// Array

fn install_array(vm: &mut Vm, realm: crate::vm::Realm) {
    let p = realm.array_proto;
    let c = constructor(vm, "Array", 1, array_ctor, p);
    method(vm, c, "isArray", 1, array_is_array);
    method(vm, c, "of", 0, array_of);
    method(vm, c, "from", 1, array_from);
    let methods: &[(&str, u32, NativeFn)] = &[
        ("push", 1, array_push),
        ("pop", 0, array_pop),
        ("shift", 0, array_shift),
        ("unshift", 1, array_unshift),
        ("join", 1, array_join),
        ("toString", 0, array_to_string),
        ("indexOf", 1, array_index_of),
        ("lastIndexOf", 1, array_last_index_of),
        ("includes", 1, array_includes),
        ("map", 1, array_map),
        ("forEach", 1, array_for_each),
        ("filter", 1, array_filter),
        ("some", 1, array_some),
        ("every", 1, array_every),
        ("find", 1, array_find),
        ("findIndex", 1, array_find_index),
        ("findLast", 1, array_find_last),
        ("findLastIndex", 1, array_find_last_index),
        ("reduce", 1, array_reduce),
        ("reduceRight", 1, array_reduce_right),
        ("slice", 2, array_slice),
        ("splice", 2, array_splice),
        ("concat", 1, array_concat),
        ("reverse", 0, array_reverse),
        ("sort", 1, array_sort),
        ("fill", 1, array_fill),
        ("flat", 0, array_flat),
        ("flatMap", 1, array_flat_map),
        ("at", 1, array_at),
        ("toReversed", 0, array_to_reversed),
        ("toSorted", 1, array_to_sorted),
        ("toSpliced", 2, array_to_spliced),
        ("with", 2, array_with),
        ("keys", 0, array_keys),
        ("values", 0, array_values_iter),
        ("entries", 0, array_entries),
    ];
    for (name, len, f) in methods {
        method(vm, p, name, *len, *f);
    }
}

#[inline]
fn length_of(vm: &mut Vm, o: ObjRef) -> Result<usize, Val> {
    if let ObjectKind::Array(el) = &vm.heap.get(o).kind {
        return Ok(el.len());
    }
    let l = vm.get_v(&Val::Object(o), "length")?;
    let n = to_integer_or_infinity(vm.to_number_v(&l)?);
    Ok(n.clamp(0.0, 9007199254740991.0) as usize)
}

/// Element `i` of an array or array-like, or None for a hole.
#[inline]
fn elem(vm: &mut Vm, o: ObjRef, i: usize) -> Result<Option<Val>, Val> {
    if let ObjectKind::Array(el) = &vm.heap.get(o).kind {
        return Ok(el.get(i).filter(|v| !matches!(v, Val::Empty)).cloned());
    }
    vm.native_tick()?;
    let k = i.to_string();
    if vm.has_property_v(o, &k)? { Ok(Some(vm.get_v(&Val::Object(o), &k)?)) } else { Ok(None) }
}

fn is_real_array(vm: &Vm, this: &Val) -> bool {
    matches!(this, Val::Object(o) if matches!(vm.heap.get(*o).kind, ObjectKind::Array(_)))
}

/// Runs an array mutator on an array-like object (`{length, 0: ..}`, `arguments`, jQuery
/// collections): copies its elements into a real array, applies `f`, and writes the
/// elements and `length` back, as the generic algorithms in the spec do.
fn generic_mutator(vm: &mut Vm, this: &Val, args: &[Val], f: fn(&mut Vm, Val, &[Val], Option<ObjRef>) -> R) -> R {
    let o = vm.to_object_v(this)?;
    let old_len = length_of(vm, o)?;
    if old_len > 10_000_000 {
        return Err(vm.range_error_v("Invalid array length"));
    }
    let mut items = Vec::with_capacity(old_len);
    for i in 0..old_len {
        items.push(elem(vm, o, i)?.unwrap_or(Val::Empty));
    }
    let tmp = vm.new_array_v(items);
    let result = f(vm, tmp.clone(), args, None)?;
    let Val::Object(t) = tmp else { unreachable!("new_array returns an object") };
    let new_items = match &vm.heap.get(t).kind {
        ObjectKind::Array(el) => el.clone(),
        _ => Vec::new(),
    };
    let target = Val::Object(o);
    for (i, v) in new_items.iter().enumerate() {
        let key: Rc<str> = Rc::from(i.to_string());
        if matches!(v, Val::Empty) {
            vm.delete_property(o, &key);
        } else {
            vm.set_v(&target, key, v.clone(), true)?;
        }
    }
    for i in new_items.len()..old_len {
        vm.native_tick()?;
        vm.delete_property(o, &i.to_string());
    }
    vm.set_v(&target, Rc::from("length"), Val::Number(new_items.len() as f64), true)?;
    Ok(if result.as_object() == Some(t) { target } else { result })
}

/// `Array.prototype.push` on an array-like, per spec: O(arguments), no copy.
fn generic_push(vm: &mut Vm, this: &Val, args: &[Val]) -> R {
    let o = vm.to_object_v(this)?;
    let len = length_of(vm, o)?;
    if len + args.len() > 9_007_199_254_740_991 {
        return Err(vm.type_error_v("Pushing too many elements onto an array-like"));
    }
    let target = Val::Object(o);
    for (i, v) in args.iter().enumerate() {
        vm.set_v(&target, Rc::from((len + i).to_string()), v.clone(), true)?;
    }
    let n = Val::Number((len + args.len()) as f64);
    vm.set_v(&target, Rc::from("length"), n.clone(), true)?;
    Ok(n)
}

/// `Array.prototype.pop` on an array-like, per spec.
fn generic_pop(vm: &mut Vm, this: &Val) -> R {
    let o = vm.to_object_v(this)?;
    let len = length_of(vm, o)?;
    let target = Val::Object(o);
    if len == 0 {
        vm.set_v(&target, Rc::from("length"), Val::Number(0.0), true)?;
        return Ok(Val::Undefined);
    }
    let key = (len - 1).to_string();
    let v = vm.get_v(&target, &key)?;
    vm.delete_property(o, &key);
    vm.set_v(&target, Rc::from("length"), Val::Number((len - 1) as f64), true)?;
    Ok(v)
}

fn array_mut(vm: &mut Vm, this: &Val) -> Result<ObjRef, Val> {
    match this {
        Val::Object(o) if matches!(vm.heap.get(*o).kind, ObjectKind::Array(_)) => Ok(*o),
        _ => Err(vm.type_error_v("Array.prototype method called on a non-array object")),
    }
}

fn elements(vm: &mut Vm, o: ObjRef) -> &mut Vec<Val> {
    match &mut vm.heap.get_mut(o).kind {
        ObjectKind::Array(el) => el,
        _ => unreachable!("checked by array_mut"),
    }
}

/// Resolves a relative index argument (negative counts from the end) into 0..=len.
fn rel_index(vm: &mut Vm, v: &Val, len: usize, default: usize) -> Result<usize, Val> {
    if v.is_undefined() {
        return Ok(default);
    }
    let n = to_integer_or_infinity(vm.to_number_v(v)?);
    let len_f = len as f64;
    Ok(if n < 0.0 { (len_f + n).max(0.0) as usize } else { n.min(len_f) as usize })
}

fn callback(vm: &mut Vm, args: &[Val]) -> Result<Val, Val> {
    let f = arg(args, 0);
    if !vm.is_callable_v(&f) {
        let s = vm.display_v(&f);
        return Err(vm.type_error_v(&format!("{s} is not a function")));
    }
    Ok(f)
}

fn array_ctor(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    if let [Val::Number(n)] = args {
        if *n < 0.0 || n.fract() != 0.0 || *n > 4294967295.0 {
            return Err(vm.range_error_v("Invalid array length"));
        }
        vm.check_dense_len(*n as usize)?;
        return Ok(vm.new_array_v(vec![Val::Empty; *n as usize]));
    }
    Ok(vm.new_array_v(args.to_vec()))
}

fn array_is_array(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    Ok(Val::Bool(vm.is_array_v(&arg(args, 0))?))
}

fn array_of(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    Ok(vm.new_array_v(args.to_vec()))
}

fn array_from(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let src = arg(args, 0);
    let items = match &src {
        Val::Undefined | Val::Null => return Err(vm.type_error_v("Array.from requires an array-like or iterable object")),
        Val::Object(o) if !matches!(vm.heap.get(*o).kind, ObjectKind::Array(_) | ObjectKind::Iterator(_)) => {
            let next = vm.get_v(&src, "next")?;
            if vm.is_callable_v(&next) { vm.iterate_to_vec_v(&src)? } else { list_from_array_like(vm, &src)? }
        }
        Val::Number(_) | Val::Bool(_) => Vec::new(),
        _ => vm.iterate_to_vec_v(&src)?,
    };
    let map = arg(args, 1);
    if map.is_undefined() {
        return Ok(vm.new_array_v(items));
    }
    if !vm.is_callable_v(&map) {
        return Err(vm.type_error_v("Array.from: when provided, the second argument must be a function"));
    }
    let this_arg = arg(args, 2);
    let mut out = Vec::with_capacity(items.len());
    for (i, v) in items.into_iter().enumerate() {
        out.push(vm.call_v(&map, this_arg.clone(), &[v, Val::Number(i as f64)])?);
    }
    Ok(vm.new_array_v(out))
}

fn array_push(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    if !is_real_array(vm, &this) {
        return generic_push(vm, &this, args);
    }
    let o = array_mut(vm, &this)?;
    let el = elements(vm, o);
    el.extend_from_slice(args);
    Ok(Val::Number(el.len() as f64))
}

fn array_pop(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    if !is_real_array(vm, &this) {
        return generic_pop(vm, &this);
    }
    let o = array_mut(vm, &this)?;
    let v = elements(vm, o).pop().unwrap_or(Val::Undefined);
    Ok(if matches!(v, Val::Empty) { Val::Undefined } else { v })
}

fn array_shift(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    if !is_real_array(vm, &this) {
        return generic_mutator(vm, &this, _args, array_shift);
    }
    let o = array_mut(vm, &this)?;
    let el = elements(vm, o);
    if el.is_empty() {
        return Ok(Val::Undefined);
    }
    let v = el.remove(0);
    Ok(if matches!(v, Val::Empty) { Val::Undefined } else { v })
}

fn array_unshift(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    if !is_real_array(vm, &this) {
        return generic_mutator(vm, &this, args, array_unshift);
    }
    let o = array_mut(vm, &this)?;
    let el = elements(vm, o);
    el.splice(0..0, args.iter().cloned());
    Ok(Val::Number(el.len() as f64))
}

fn join(vm: &mut Vm, this: &Val, sep: &str) -> Result<String, Val> {
    let o = vm.to_object_v(this)?;
    let n = length_of(vm, o)?;
    let est = n.min(4096).saturating_mul(sep.len() + 4);
    let mut out = String::with_capacity(est);
    let is_arr = matches!(vm.heap.get(o).kind, ObjectKind::Array(_));
    for i in 0..n {
        if i > 0 {
            out.push_str(sep);
            if out.len() > crate::value::MAX_ROPE_BYTES {
                return Err(vm.range_error_v("Invalid string length"));
            }
        }
        if is_arr && let ObjectKind::Array(el) = &vm.heap.get(o).kind {
            if let Some(v) = el.get(i) {
                match v {
                    Val::Empty | Val::Undefined | Val::Null => {}
                    Val::String(s) => out.push_str(s),
                    Val::Number(num) => write_number_to_string(*num, &mut out),
                    Val::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
                    Val::Object(vo) if *vo == o => continue,
                    _ => {
                        let val = v.clone();
                        out.push_str(&vm.to_string_v(&val)?);
                    }
                }
            }
            continue;
        }
        if let Some(v) = elem(vm, o, i)?
            && !v.is_nullish()
        {
            if v.as_object() == Some(o) {
                continue;
            }
            match &v {
                Val::String(s) => out.push_str(s),
                Val::Number(num) => write_number_to_string(*num, &mut out),
                Val::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
                _ => out.push_str(&vm.to_string_v(&v)?),
            }
        }
    }
    Ok(out)
}

fn array_join(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let sep = match arg(args, 0) {
        Val::Undefined => Rc::from(","),
        v => vm.to_string_v(&v)?,
    };
    Ok(Val::String(Rc::from(join(vm, &this, &sep)?)))
}

fn array_to_string(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    Ok(Val::String(Rc::from(join(vm, &this, ",")?)))
}

fn array_index_of(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object_v(&this)?;
    let n = length_of(vm, o)?;
    let start = rel_index(vm, &arg(args, 1), n, 0)?;
    let target = arg(args, 0);
    for i in start..n {
        if let Some(v) = elem(vm, o, i)?
            && val_strict_equals(&v, &target)
        {
            return Ok(Val::Number(i as f64));
        }
    }
    Ok(Val::Number(-1.0))
}

fn array_last_index_of(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object_v(&this)?;
    let n = length_of(vm, o)?;
    if n == 0 {
        return Ok(Val::Number(-1.0));
    }
    let from = if args.len() > 1 {
        let k = to_integer_or_infinity(vm.to_number_v(&args[1])?);
        if k < 0.0 { n as f64 + k } else { k.min(n as f64 - 1.0) }
    } else {
        n as f64 - 1.0
    };
    let target = arg(args, 0);
    let mut i = from;
    while i >= 0.0 {
        if let Some(v) = elem(vm, o, i as usize)?
            && val_strict_equals(&v, &target)
        {
            return Ok(Val::Number(i));
        }
        i -= 1.0;
    }
    Ok(Val::Number(-1.0))
}

fn array_includes(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object_v(&this)?;
    let n = length_of(vm, o)?;
    let start = rel_index(vm, &arg(args, 1), n, 0)?;
    let target = arg(args, 0);
    for i in start..n {
        let v = elem(vm, o, i)?.unwrap_or(Val::Undefined);
        if val_same_value_zero(&v, &target) {
            return Ok(Val::Bool(true));
        }
    }
    Ok(Val::Bool(false))
}

#[inline]
#[allow(clippy::type_complexity)]
fn call_cb(
    vm: &mut Vm,
    f: &Val,
    this_arg: &Val,
    closure: &Option<(ObjRef, Rc<crate::bytecode::FunctionCode>, Option<crate::heap::CtxRef>, Val)>,
    args: &[Val],
) -> R {
    if let Some((f_obj, code, ctx, eff_this)) = closure {
        if code.pure_leaf {
            return vm.eval_pure_leaf(code, args);
        }
        let mut buf = vm.take_args_buf(args.len());
        buf.extend_from_slice(args);
        vm.call_closure_fast(*f_obj, Rc::clone(code), *ctx, eff_this.clone(), buf)
    } else {
        let mut buf = vm.take_args_buf(args.len());
        buf.extend_from_slice(args);
        vm.call_with_buf_v(f, this_arg.clone(), buf)
    }
}

/// Fast `eval_pure_leaf` call into an `each`-style dense array loop, passing only as many
/// trailing callback args `(el, i, arr)` as `code.leaf_max_arg` actually reads.
#[inline]
fn call_pure_leaf_elem(
    vm: &mut Vm,
    code: &crate::bytecode::FunctionCode,
    v: Val,
    idx: usize,
    arr_obj: ObjRef,
) -> R {
    match code.leaf_max_arg {
        0 => vm.eval_pure_leaf(code, &[]),
        1 => vm.eval_pure_leaf(code, &[v]),
        2 => vm.eval_pure_leaf(code, &[v, Val::Number(idx as f64)]),
        _ => vm.eval_pure_leaf(code, &[v, Val::Number(idx as f64), Val::Object(arr_obj)]),
    }
}

/// Shared pure-leaf dense array traversal for `map`, `filter`, `some`, `every`, and `forEach`.
#[inline]
fn eval_stateless_elem(code: &crate::bytecode::FunctionCode, item: &Val) -> Option<Val> {
    if let Val::Number(x) = *item
        && let Some(res) = Vm::eval_pure_leaf_num(code, x, 0.0)
    {
        return Some(res);
    }
    Vm::eval_pure_leaf_stateless(code, std::slice::from_ref(item))
}

fn each_pure_dense(
    vm: &mut Vm,
    o: ObjRef,
    n: usize,
    code: &Rc<crate::bytecode::FunctionCode>,
    need_elem: bool,
    mut visit: impl FnMut(&mut Vm, usize, Val, Val) -> Result<bool, Val>,
) -> Result<(), Val> {
    if !need_elem && code.leaf_max_arg <= 1 {
        let mut i = 0usize;
        let mut local_out: [Option<Val>; 64] = [const { None }; 64];
        while i < n {
            vm.native_tick()?;
            let end = (i + 1024).min(n);
            while i < end {
                let chunk_end = (i + 64).min(end);
                let mut chunk_len = 0usize;
                let mut stateless_ok = false;
                if let ObjectKind::Array(el) = &vm.heap.get(o).kind {
                    let avail_end = chunk_end.min(el.len());
                    if avail_end == chunk_end {
                        stateless_ok = true;
                        chunk_len = avail_end - i;
                        for (off, item) in el[i..avail_end].iter().enumerate() {
                            if matches!(item, Val::Empty) {
                                local_out[off] = None;
                                continue;
                            }
                            if let Some(res) = eval_stateless_elem(code, item) {
                                local_out[off] = Some(res);
                            } else {
                                stateless_ok = false;
                                break;
                            }
                        }
                    }
                }
                if !stateless_ok {
                    break;
                }
                for (off, slot) in local_out[..chunk_len].iter_mut().enumerate() {
                    if let Some(res) = slot.take()
                        && !visit(vm, i + off, Val::Undefined, res)?
                    {
                        return Ok(());
                    }
                }
                i = chunk_end;
            }
            while i < end {
                let opt_v = match &vm.heap.get(o).kind {
                    ObjectKind::Array(el) => el.get(i).filter(|v| !matches!(v, Val::Empty)).cloned(),
                    _ => None,
                };
                if let Some(v) = opt_v {
                    let r = call_pure_leaf_elem(vm, code, v, i, o)?;
                    if !visit(vm, i, Val::Undefined, r)? {
                        return Ok(());
                    }
                }
                i += 1;
            }
        }
        return Ok(());
    }
    for i in 0..n {
        let opt_v = match &vm.heap.get(o).kind {
            ObjectKind::Array(el) => el.get(i).filter(|v| !matches!(v, Val::Empty)).cloned(),
            _ => None,
        };
        if let Some(v) = opt_v {
            let kept = if need_elem { v.clone() } else { Val::Undefined };
            let r = call_pure_leaf_elem(vm, code, v, i, o)?;
            if !visit(vm, i, kept, r)? {
                break;
            }
        }
    }
    Ok(())
}

/// Runs `f(element, index, array)` over the present elements in order.
fn each(
    vm: &mut Vm,
    this: &Val,
    args: &[Val],
    need_elem: bool,
    mut visit: impl FnMut(&mut Vm, usize, Val, Val) -> Result<bool, Val>,
) -> Result<(), Val> {
    let o = vm.to_object_v(this)?;
    let f = callback(vm, args)?;
    let this_arg = arg(args, 1);
    let n = length_of(vm, o)?;
    let closure = vm.closure_parts(&f, &this_arg);
    if let Some((_, ref code, _, _)) = closure
        && code.pure_leaf
        && matches!(vm.heap.get(o).kind, ObjectKind::Array(_))
    {
        return each_pure_dense(vm, o, n, code, need_elem, visit);
    }
    for i in 0..n {
        if let Some(v) = elem(vm, o, i)? {
            let kept = if need_elem { v.clone() } else { Val::Undefined };
            let r = call_cb(vm, &f, &this_arg, &closure, &[v, Val::Number(i as f64), Val::Object(o)])?;
            if !visit(vm, i, kept, r)? {
                break;
            }
        }
    }
    Ok(())
}

fn array_map(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object_v(&this)?;
    let n = length_of(vm, o)?;
    vm.check_dense_len(n)?;
    let mut out = vec![Val::Empty; n];
    each(vm, &this, args, false, |_, i, _, r| {
        out[i] = r;
        Ok(true)
    })?;
    Ok(vm.new_array_v(out))
}

fn array_for_each(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    each(vm, &this, args, false, |_, _, _, _| Ok(true))?;
    Ok(Val::Undefined)
}

fn array_filter(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object_v(&this)?;
    let f = callback(vm, args)?;
    let this_arg = arg(args, 1);
    let n = length_of(vm, o)?;
    let closure = vm.closure_parts(&f, &this_arg);
    if let Some((_, ref code, _, _)) = closure
        && code.pure_leaf
        && code.leaf_max_arg <= 1
        && matches!(vm.heap.get(o).kind, ObjectKind::Array(_))
    {
        let mut out = Vec::new();
        let mut i = 0usize;
        while i < n {
            vm.native_tick()?;
            if let ObjectKind::Array(el) = &vm.heap.get(o).kind {
                let limit = n.min(el.len());
                while i < limit {
                    let item = &el[i];
                    if !matches!(item, Val::Empty) {
                        if let Some(res) = eval_stateless_elem(code, item) {
                            if res.truthy() {
                                out.push(item.clone());
                            }
                        } else {
                            break;
                        }
                    }
                    i += 1;
                }
                if i >= n {
                    break;
                }
            }
            let opt_v = match &vm.heap.get(o).kind {
                ObjectKind::Array(el) => el.get(i).filter(|v| !matches!(v, Val::Empty)).cloned(),
                _ => None,
            };
            if let Some(v) = opt_v
                && vm.eval_pure_leaf(code, std::slice::from_ref(&v))?.truthy()
            {
                out.push(v);
            }
            i += 1;
        }
        return Ok(vm.new_array_v(out));
    }
    let mut out = Vec::new();
    each(vm, &this, args, true, |_, _, v, r| {
        if r.truthy() {
            out.push(v);
        }
        Ok(true)
    })?;
    Ok(vm.new_array_v(out))
}

fn array_some(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let mut found = false;
    each(vm, &this, args, false, |_, _, _, r| {
        found = r.truthy();
        Ok(!found)
    })?;
    Ok(Val::Bool(found))
}

fn array_every(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let mut all = true;
    each(vm, &this, args, false, |_, _, _, r| {
        all = r.truthy();
        Ok(all)
    })?;
    Ok(Val::Bool(all))
}

/// `find` family: visits holes too, front to back or back to front.
fn find(vm: &mut Vm, this: &Val, args: &[Val], reverse: bool) -> Result<Option<(usize, Val)>, Val> {
    let o = vm.to_object_v(this)?;
    let f = callback(vm, args)?;
    let this_arg = arg(args, 1);
    let n = length_of(vm, o)?;
    let closure = vm.closure_parts(&f, &this_arg);
    for k in 0..n {
        let i = if reverse { n - 1 - k } else { k };
        let v = elem(vm, o, i)?.unwrap_or(Val::Undefined);
        let r = call_cb(vm, &f, &this_arg, &closure, &[v.clone(), Val::Number(i as f64), Val::Object(o)])?;
        if r.truthy() {
            return Ok(Some((i, v)));
        }
    }
    Ok(None)
}

fn array_find(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    Ok(find(vm, &this, args, false)?.map(|(_, v)| v).unwrap_or(Val::Undefined))
}

fn array_find_index(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    Ok(Val::Number(find(vm, &this, args, false)?.map(|(i, _)| i as f64).unwrap_or(-1.0)))
}

fn array_find_last(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    Ok(find(vm, &this, args, true)?.map(|(_, v)| v).unwrap_or(Val::Undefined))
}

fn array_find_last_index(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    Ok(Val::Number(find(vm, &this, args, true)?.map(|(i, _)| i as f64).unwrap_or(-1.0)))
}

fn reduce(vm: &mut Vm, this: &Val, args: &[Val], reverse: bool) -> R {
    let o = vm.to_object_v(this)?;
    let f = callback(vm, args)?;
    let n = length_of(vm, o)?;
    let mut k = 0usize;
    let mut acc = if args.len() >= 2 {
        args[1].clone()
    } else {
        loop {
            if k >= n {
                return Err(vm.type_error_v("Reduce of empty array with no initial value"));
            }
            let i = if reverse { n - 1 - k } else { k };
            k += 1;
            if let Some(v) = elem(vm, o, i)? {
                break v;
            }
        }
    };
    let closure = vm.closure_parts(&f, &Val::Undefined);
    if let Some((_, ref code, _, _)) = closure
        && code.pure_leaf
        && matches!(vm.heap.get(o).kind, ObjectKind::Array(_))
    {
        if !reverse && code.leaf_max_arg <= 2 {
            vm.native_tick()?;
            let mut r = k;
            if let ObjectKind::Array(el) = &vm.heap.get(o).kind {
                let limit = n.min(el.len());
                while r < limit {
                    let item = &el[r];
                    if !matches!(item, Val::Empty) {
                        let fast = match (&acc, item) {
                            (Val::Number(a), Val::Number(b)) => Vm::eval_pure_leaf_num(code, *a, *b),
                            _ => None,
                        };
                        if let Some(next_acc) = fast.or_else(|| match code.leaf_max_arg {
                            0 => Vm::eval_pure_leaf_stateless(code, &[]),
                            1 => Vm::eval_pure_leaf_stateless(code, std::slice::from_ref(&acc)),
                            _ => Vm::eval_pure_leaf_stateless(code, &[acc.clone(), item.clone()]),
                        }) {
                            acc = next_acc;
                        } else {
                            break;
                        }
                    }
                    r += 1;
                }
            }
            k = r;
        }
        let mut r = k;
        while r < n {
            let i = if reverse { n - 1 - r } else { r };
            r += 1;
            let opt_v = match &vm.heap.get(o).kind {
                ObjectKind::Array(el) => el.get(i).filter(|v| !matches!(v, Val::Empty)).cloned(),
                _ => None,
            };
            if let Some(v) = opt_v {
                acc = match code.leaf_max_arg {
                    0 => vm.eval_pure_leaf(code, &[])?,
                    1 => vm.eval_pure_leaf(code, &[acc])?,
                    2 => vm.eval_pure_leaf(code, &[acc, v])?,
                    3 => vm.eval_pure_leaf(code, &[acc, v, Val::Number(i as f64)])?,
                    _ => vm.eval_pure_leaf(code, &[acc, v, Val::Number(i as f64), Val::Object(o)])?,
                };
            }
        }
        return Ok(acc);
    }
    while k < n {
        let i = if reverse { n - 1 - k } else { k };
        k += 1;
        if let Some(v) = elem(vm, o, i)? {
            acc = call_cb(vm, &f, &Val::Undefined, &closure, &[acc, v, Val::Number(i as f64), Val::Object(o)])?;
        }
    }
    Ok(acc)
}

fn array_reduce(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    reduce(vm, &this, args, false)
}

fn array_reduce_right(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    reduce(vm, &this, args, true)
}

fn array_slice(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object_v(&this)?;
    let n = length_of(vm, o)?;
    let start = rel_index(vm, &arg(args, 0), n, 0)?;
    let end = rel_index(vm, &arg(args, 1), n, n)?;
    let count = end.saturating_sub(start);
    if count > 4294967295 {
        return Err(vm.range_error_v("Invalid array length"));
    }
    vm.check_dense_len(count)?;
    if let ObjectKind::Array(el) = &vm.heap.get(o).kind {
        let end_clamped = end.max(start);
        let avail_end = end_clamped.min(el.len());
        let mut out = Vec::with_capacity(count.min(crate::vm::CAPACITY_HINT_MAX));
        if start < avail_end {
            out.extend_from_slice(&el[start..avail_end]);
        }
        if out.len() < count {
            out.resize(count, Val::Empty);
        }
        return Ok(vm.new_array_v(out));
    }
    let mut out = Vec::with_capacity(count.min(crate::vm::CAPACITY_HINT_MAX));
    for i in start..end.max(start) {
        out.push(elem(vm, o, i)?.unwrap_or(Val::Empty));
    }
    Ok(vm.new_array_v(out))
}

fn array_splice(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    if !is_real_array(vm, &this) {
        return generic_mutator(vm, &this, args, array_splice);
    }
    let o = array_mut(vm, &this)?;
    let n = elements(vm, o).len();
    let start = rel_index(vm, &arg(args, 0), n, 0)?;
    let count = match args.len() {
        0 => 0,
        1 => n - start,
        _ => {
            let c = to_integer_or_infinity(vm.to_number_v(&args[1])?);
            c.clamp(0.0, (n - start) as f64) as usize
        }
    };
    let items: Vec<Val> = args.iter().skip(2).cloned().collect();
    let removed: Vec<Val> = elements(vm, o).splice(start..start + count, items).collect();
    Ok(vm.new_array_v(removed))
}

fn array_concat(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let mut out = Vec::new();
    let first = Val::Object(vm.to_object_v(&this)?);
    for v in std::iter::once(&first).chain(args.iter()) {
        match v {
            Val::Object(o) if matches!(vm.heap.get(*o).kind, ObjectKind::Array(_)) => {
                if let ObjectKind::Array(el) = &vm.heap.get(*o).kind {
                    out.extend(el.iter().cloned());
                }
            }
            other => out.push(other.clone()),
        }
    }
    Ok(vm.new_array_v(out))
}

fn array_reverse(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    if !is_real_array(vm, &this) {
        return generic_mutator(vm, &this, _args, array_reverse);
    }
    let o = array_mut(vm, &this)?;
    elements(vm, o).reverse();
    Ok(this)
}

fn read_dense_elements(vm: &mut Vm, o: ObjRef, n: usize) -> Result<Vec<Val>, Val> {
    vm.check_dense_len(n)?;
    if let ObjectKind::Array(el) = &vm.heap.get(o).kind {
        let mut out = Vec::with_capacity(n.min(crate::vm::CAPACITY_HINT_MAX));
        for i in 0..n {
            out.push(el.get(i).filter(|v| !matches!(v, Val::Empty)).cloned().unwrap_or(Val::Undefined));
        }
        return Ok(out);
    }
    let mut out = Vec::with_capacity(n.min(crate::vm::CAPACITY_HINT_MAX));
    for i in 0..n {
        out.push(elem(vm, o, i)?.unwrap_or(Val::Undefined));
    }
    Ok(out)
}

fn array_to_reversed(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object_v(&this)?;
    let n = length_of(vm, o)?;
    let mut out = read_dense_elements(vm, o, n)?;
    out.reverse();
    Ok(vm.new_array_v(out))
}

fn array_to_sorted(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let cmp = arg(args, 0);
    if !cmp.is_undefined() && !vm.is_callable_v(&cmp) {
        return Err(vm.type_error_v("Array.prototype.toSorted: comparator must be undefined or a function"));
    }
    let o = vm.to_object_v(&this)?;
    let n = length_of(vm, o)?;
    let items = read_dense_elements(vm, o, n)?;
    if !cmp.is_undefined() {
        let sorted = merge_sort_with_cmp(vm, items, &cmp)?;
        return Ok(vm.new_array_v(sorted));
    }
    let mut undefs = 0usize;
    let mut keyed: Vec<(Rc<str>, Val)> = Vec::new();
    for v in items {
        if v.is_undefined() {
            undefs += 1;
        } else {
            let s = vm.to_string_v(&v)?;
            keyed.push((s, v));
        }
    }
    keyed.sort_by(|(a, _), (b, _)| compare_utf16(a, b));
    let mut out: Vec<Val> = keyed.into_iter().map(|(_, v)| v).collect();
    out.resize(out.len() + undefs, Val::Undefined);
    Ok(vm.new_array_v(out))
}

fn array_to_spliced(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object_v(&this)?;
    let n = length_of(vm, o)?;
    let start = rel_index(vm, &arg(args, 0), n, 0)?;
    let skip = match args.len() {
        0 => 0,
        1 => n - start,
        _ => {
            let c = to_integer_or_infinity(vm.to_number_v(&args[1])?);
            c.clamp(0.0, (n - start) as f64) as usize
        }
    };
    let insert_len = args.len().saturating_sub(2);
    let new_len = n - skip + insert_len;
    vm.check_dense_len(new_len)?;
    let mut out = Vec::with_capacity(new_len.min(crate::vm::CAPACITY_HINT_MAX));
    for i in 0..start {
        out.push(elem(vm, o, i)?.unwrap_or(Val::Undefined));
    }
    for v in args.iter().skip(2) {
        out.push(v.clone());
    }
    for i in (start + skip)..n {
        out.push(elem(vm, o, i)?.unwrap_or(Val::Undefined));
    }
    Ok(vm.new_array_v(out))
}

fn array_with(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object_v(&this)?;
    let n = length_of(vm, o)?;
    let rel = to_integer_or_infinity(vm.to_number_v(&arg(args, 0))?);
    let actual = if rel < 0.0 { n as f64 + rel } else { rel };
    if !actual.is_finite() || actual < 0.0 || actual >= n as f64 {
        return Err(vm.range_error_v("Array.prototype.with: index out of range"));
    }
    let idx = actual as usize;
    let val = arg(args, 1);
    let mut out = read_dense_elements(vm, o, n)?;
    out[idx] = val;
    Ok(vm.new_array_v(out))
}

#[inline]
fn compare_utf16(a: &str, b: &str) -> Ordering {
    if a.is_ascii() && b.is_ascii() {
        a.as_bytes().cmp(b.as_bytes())
    } else {
        a.encode_utf16().cmp(b.encode_utf16())
    }
}

/// Iterative bottom-up stable merge sort reusing two backing buffers.
fn merge_sort_with_cmp(vm: &mut Vm, mut src: Vec<Val>, cmp: &Val) -> Result<Vec<Val>, Val> {
    let n = src.len();
    if n <= 1 {
        return Ok(src);
    }
    let closure = vm.closure_parts(cmp, &Val::Undefined);
    // Fast path for idiomatic numeric comparators `(a, b) => a - b` and `(a, b) => b - a`
    // over dense numeric arrays: avoids millions of VM callback invocations while preserving
    // ECMA-262 stability and exact NaN / signed-zero ordering.
    if let Some((_, ref code, _, _)) = closure {
        use crate::bytecode::Op;
        let ops = code.code.as_slice();
        // Skip standard 2-param prologue (`LoadArg(0), Store[Pop]Local(0), [Pop], LoadArg(1), Store[Pop]Local(1), [Pop]`).
        let body = match ops {
            [Op::LoadArg(0), Op::StoreLocal(0), Op::Pop, Op::LoadArg(1), Op::StoreLocal(1), Op::Pop, rest @ ..]
            | [Op::LoadArg(0), Op::StorePopLocal(0), Op::LoadArg(1), Op::StorePopLocal(1), rest @ ..] => rest,
            other => other,
        };
        let dir = match body {
            [Op::LoadLocal(0), Op::SubLocal(1), Op::Return, ..]
            | [Op::LoadLocal(0), Op::LoadLocal(1), Op::Sub, Op::Return, ..] => Some(1i8),
            [Op::LoadLocal(1), Op::SubLocal(0), Op::Return, ..]
            | [Op::LoadLocal(1), Op::LoadLocal(0), Op::Sub, Op::Return, ..] => Some(-1i8),
            _ => None,
        };
        if let Some(sign) = dir
            && src.iter().all(|v| matches!(v, Val::Number(_)))
        {
            src.sort_by(|va, vb| {
                let (Val::Number(a), Val::Number(b)) = (va, vb) else {
                    return std::cmp::Ordering::Equal;
                };
                let d = if sign > 0 { a - b } else { b - a };
                if d > 0.0 {
                    std::cmp::Ordering::Greater
                } else if d < 0.0 {
                    std::cmp::Ordering::Less
                } else {
                    std::cmp::Ordering::Equal
                }
            });
            return Ok(src);
        }
    }
    const RUN: usize = 16;
    for start in (0..n).step_by(RUN) {
        let end = (start + RUN).min(n);
        for pos in (start + 1)..end {
            let mut cur = pos;
            while cur > start {
                let r = call_cb(vm, cmp, &Val::Undefined, &closure, &[src[cur - 1].clone(), src[cur].clone()])?;
                let num = match r {
                    Val::Number(num) => num,
                    _ => vm.to_number_v(&r)?,
                };
                if num > 0.0 {
                    src.swap(cur - 1, cur);
                    cur -= 1;
                } else {
                    break;
                }
            }
        }
    }
    let mut dst = Vec::with_capacity(n);
    let mut width = RUN;
    while width < n {
        dst.clear();
        let mut start = 0;
        while start < n {
            let mid = (start + width).min(n);
            let end = (start + width * 2).min(n);
            if mid >= end {
                dst.extend_from_slice(&src[start..mid]);
            } else {
                let (mut i, mut j) = (start, mid);
                while i < mid && j < end {
                    let r = call_cb(vm, cmp, &Val::Undefined, &closure, &[src[i].clone(), src[j].clone()])?;
                    let num = match r {
                        Val::Number(num) => num,
                        _ => vm.to_number_v(&r)?,
                    };
                    if num > 0.0 {
                        dst.push(src[j].clone());
                        j += 1;
                    } else {
                        dst.push(src[i].clone());
                        i += 1;
                    }
                }
                if i < mid {
                    dst.extend_from_slice(&src[i..mid]);
                }
                if j < end {
                    dst.extend_from_slice(&src[j..end]);
                }
            }
            start = end;
        }
        std::mem::swap(&mut src, &mut dst);
        width *= 2;
    }
    Ok(src)
}

fn array_sort(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    if !is_real_array(vm, &this) {
        return generic_mutator(vm, &this, args, array_sort);
    }
    let cmp = arg(args, 0);
    if !cmp.is_undefined() && !vm.is_callable_v(&cmp) {
        return Err(vm.type_error_v("The comparison function must be either a function or undefined"));
    }
    let o = array_mut(vm, &this)?;
    let all = std::mem::take(elements(vm, o));
    let mut holes = 0usize;
    let mut undefs = 0usize;
    let mut defined = Vec::with_capacity(all.len());
    for v in all {
        match v {
            Val::Empty => holes += 1,
            Val::Undefined => undefs += 1,
            other => defined.push(other),
        }
    }
    let mut sorted = if cmp.is_undefined() {
        let mut keyed: Vec<(Rc<str>, Val)> = Vec::with_capacity(defined.len());
        for v in defined {
            let s = vm.to_string_v(&v)?;
            keyed.push((s, v));
        }
        keyed.sort_by(|(a, _), (b, _)| compare_utf16(a, b));
        keyed.into_iter().map(|(_, v)| v).collect()
    } else {
        merge_sort_with_cmp(vm, defined, &cmp)?
    };
    sorted.extend(std::iter::repeat_n(Val::Undefined, undefs));
    sorted.extend(std::iter::repeat_n(Val::Empty, holes));
    *elements(vm, o) = sorted;
    Ok(this)
}

fn array_fill(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    if !is_real_array(vm, &this) {
        return generic_mutator(vm, &this, args, array_fill);
    }
    let o = array_mut(vm, &this)?;
    let n = elements(vm, o).len();
    let start = rel_index(vm, &arg(args, 1), n, 0)?;
    let end = rel_index(vm, &arg(args, 2), n, n)?;
    let v = arg(args, 0);
    for x in elements(vm, o).iter_mut().take(end).skip(start) {
        *x = v.clone();
    }
    Ok(this)
}

/// FlattenIntoArray without native recursion: `flat(Infinity)` on a 10^5-deep (or
/// self-referential) array must throw a RangeError, never overflow the stack.
fn flatten_into(vm: &mut Vm, out: &mut Vec<Val>, items: Vec<Val>, depth: f64) -> Result<(), Val> {
    const MAX_FLAT_NESTING: usize = 100_000;
    let mut work: Vec<(std::vec::IntoIter<Val>, f64)> = vec![(items.into_iter(), depth)];
    loop {
        let next = match work.last_mut() {
            None => return Ok(()),
            Some((it, d)) => it.next().map(|v| (v, *d)),
        };
        let Some((v, d)) = next else {
            work.pop();
            continue;
        };
        if d >= 1.0
            && let Val::Object(o) = &v
            && let ObjectKind::Array(el) = &vm.heap.get(*o).kind
        {
            let inner: Vec<Val> = el.iter().filter(|x| !matches!(x, Val::Empty)).cloned().collect();
            if work.len() >= MAX_FLAT_NESTING {
                return Err(vm.range_error_v(crate::stack::STACK_EXCEEDED));
            }
            work.push((inner.into_iter(), d - 1.0));
        } else if !matches!(v, Val::Empty) {
            out.push(v);
        }
    }
}

fn array_flat(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let depth = match arg(args, 0) {
        Val::Undefined => 1.0,
        v => to_integer_or_infinity(vm.to_number_v(&v)?),
    };
    let o = vm.to_object_v(&this)?;
    // Dense arrays keep their holes (`Val::Empty`) so FlattenIntoArray skips them.
    let items = match &vm.heap.get(o).kind {
        ObjectKind::Array(el) => el.clone(),
        _ => list_from_array_like(vm, &Val::Object(o))?,
    };
    let mut out = Vec::new();
    flatten_into(vm, &mut out, items, depth)?;
    Ok(vm.new_array_v(out))
}

fn array_flat_map(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let mapped = array_map(vm, this, args, None)?;
    let items = vm.array_values_v(&mapped);
    let mut out = Vec::new();
    flatten_into(vm, &mut out, items, 1.0)?;
    Ok(vm.new_array_v(out))
}

fn array_at(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object_v(&this)?;
    let n = length_of(vm, o)? as f64;
    let k = to_integer_or_infinity(vm.to_number_v(&arg(args, 0))?);
    let i = if k < 0.0 { n + k } else { k };
    if i < 0.0 || i >= n {
        return Ok(Val::Undefined);
    }
    Ok(elem(vm, o, i as usize)?.unwrap_or(Val::Undefined))
}

fn array_keys(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object_v(&this)?;
    let n = length_of(vm, o)?;
    vm.check_dense_len(n)?;
    let keys = (0..n).map(|i| Val::Number(i as f64)).collect();
    let a = vm.new_array_v(keys);
    let target = a.as_object().expect("array");
    Ok(vm.new_iterator_v(IterState::Array { target, index: 0 }))
}

fn array_values_iter(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let target = vm.to_object_v(&this)?;
    if !matches!(vm.heap.get(target).kind, ObjectKind::Array(_)) {
        let items = list_from_array_like(vm, &this)?;
        let a = vm.new_array_v(items);
        let target = a.as_object().expect("array");
        return Ok(vm.new_iterator_v(IterState::Array { target, index: 0 }));
    }
    Ok(vm.new_iterator_v(IterState::Array { target, index: 0 }))
}

fn array_entries(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object_v(&this)?;
    let items = list_from_array_like(vm, &Val::Object(o))?;
    let mut pairs = Vec::with_capacity(items.len());
    for (i, v) in items.into_iter().enumerate() {
        pairs.push(vm.new_array_v(vec![Val::Number(i as f64), v]));
    }
    let a = vm.new_array_v(pairs);
    let target = a.as_object().expect("array");
    Ok(vm.new_iterator_v(IterState::Array { target, index: 0 }))
}

fn iterator_next(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let next = vm.iter_next_v(&this)?;
    let r = new_plain(vm);
    let done = next.is_none();
    vm.define_v(r, Rc::from("value"), next.unwrap_or(Val::Undefined));
    vm.define_v(r, Rc::from("done"), Val::Bool(done));
    Ok(Val::Object(r))
}

// ---------------------------------------------------------------------------
// String

fn install_string(vm: &mut Vm, realm: crate::vm::Realm) {
    let p = realm.string_proto;
    let c = constructor(vm, "String", 1, string_ctor, p);
    method(vm, c, "fromCharCode", 1, string_from_char_code);
    method(vm, c, "fromCodePoint", 1, string_from_code_point);
    let methods: &[(&str, u32, NativeFn)] = &[
        ("charAt", 1, string_char_at),
        ("charCodeAt", 1, string_char_code_at),
        ("codePointAt", 1, string_code_point_at),
        ("indexOf", 1, string_index_of),
        ("lastIndexOf", 1, string_last_index_of),
        ("includes", 1, string_includes),
        ("startsWith", 1, string_starts_with),
        ("endsWith", 1, string_ends_with),
        ("slice", 2, string_slice),
        ("substring", 2, string_substring),
        ("substr", 2, string_substr),
        ("toUpperCase", 0, string_to_upper),
        ("toLowerCase", 0, string_to_lower),
        ("toLocaleUpperCase", 0, string_to_upper),
        ("toLocaleLowerCase", 0, string_to_lower),
        ("trim", 0, string_trim),
        ("trimStart", 0, string_trim_start),
        ("trimEnd", 0, string_trim_end),
        ("split", 2, string_split),
        ("repeat", 1, string_repeat),
        ("padStart", 2, string_pad_start),
        ("padEnd", 2, string_pad_end),
        ("concat", 1, string_concat),
        ("at", 1, string_at),
        ("replace", 2, string_replace),
        ("replaceAll", 2, string_replace_all),
        ("match", 1, string_match),
        ("matchAll", 1, string_match_all),
        ("search", 1, string_search),
        ("localeCompare", 1, string_locale_compare),
        ("toString", 0, string_value_of),
        ("valueOf", 0, string_value_of),
    ];
    for (name, len, f) in methods {
        method(vm, p, name, *len, *f);
    }
}

fn this_str(vm: &mut Vm, this: &Val) -> Result<Rc<str>, Val> {
    match this {
        Val::String(s) => Ok(s.clone()),
        Val::Rope(r) => Ok(r.flatten()),
        Val::Undefined | Val::Null => Err(vm.type_error_v("String.prototype method called on null or undefined")),
        Val::Object(o) => {
            if let ObjectKind::StringBox(s) = &vm.heap.get(*o).kind {
                return Ok(s.clone());
            }
            vm.to_string_v(this)
        }
        _ => vm.to_string_v(this),
    }
}

fn units(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn from_units(u: &[u16]) -> Val {
    Val::String(Rc::from(String::from_utf16_lossy(u)))
}

fn find_units(hay: &[u16], needle: &[u16], from: usize) -> Option<usize> {
    if needle.is_empty() {
        return (from <= hay.len()).then_some(from);
    }
    if needle.len() > hay.len() {
        return None;
    }
    (from..=hay.len() - needle.len()).find(|&i| &hay[i..i + needle.len()] == needle)
}

fn string_ctor(vm: &mut Vm, _this: Val, args: &[Val], nt: Option<ObjRef>) -> R {
    let s = if args.is_empty() {
        Rc::from("")
    } else if nt.is_none()
        && let Val::Symbol(id) = args[0]
    {
        Rc::from(vm.symbol_to_string(id))
    } else {
        vm.to_string_v(&args[0])?
    };
    match nt {
        None => Ok(Val::String(s)),
        Some(_) => {
            let proto = proto_from(vm, nt, vm.realm.string_proto)?;
            Ok(Val::Object(vm.heap.alloc(Object::new(Some(proto), ObjectKind::StringBox(s)))))
        }
    }
}

fn string_from_char_code(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    if args.len() == 1 {
        let code = to_uint32(vm.to_number_v(&args[0])?) as u16;
        if code < 128 {
            return Ok(Val::String(Rc::clone(&vm.ascii_chars[code as usize])));
        }
        return Ok(from_units(&[code]));
    }
    let mut u = Vec::with_capacity(args.len());
    for a in args {
        u.push(to_uint32(vm.to_number_v(a)?) as u16);
    }
    Ok(from_units(&u))
}

fn string_from_code_point(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let mut s = String::new();
    for a in args {
        let n = vm.to_number_v(a)?;
        match (n.fract() == 0.0 && (0.0..=1114111.0).contains(&n)).then(|| char::from_u32(n as u32)) {
            Some(Some(c)) => s.push(c),
            Some(None) => s.push('\u{FFFD}'),
            None => return Err(vm.range_error_v(&format!("Invalid code point {}", number_to_string(n)))),
        }
    }
    Ok(Val::String(Rc::from(s)))
}

fn pos_arg(vm: &mut Vm, args: &[Val], i: usize) -> Result<f64, Val> {
    Ok(to_integer_or_infinity(vm.to_number_v(&arg(args, i))?))
}

fn string_char_at(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let s = this_str(vm, &this)?;
    let i = pos_arg(vm, args, 0)?;
    if i < 0.0 {
        return Ok(Val::str(""));
    }
    Ok(utf16_at(&s, i as usize).map(|u| from_units(&[u])).unwrap_or(Val::str("")))
}

fn string_char_code_at(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let s = this_str(vm, &this)?;
    let i = pos_arg(vm, args, 0)?;
    if i < 0.0 {
        return Ok(Val::Number(f64::NAN));
    }
    Ok(Val::Number(utf16_at(&s, i as usize).map(|u| u as f64).unwrap_or(f64::NAN)))
}

fn string_code_point_at(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let s = this_str(vm, &this)?;
    let i = pos_arg(vm, args, 0)?;
    let u = units(&s);
    if i < 0.0 || i as usize >= u.len() {
        return Ok(Val::Undefined);
    }
    let i = i as usize;
    let first = u[i];
    if (0xD800..0xDC00).contains(&first)
        && let Some(&second) = u.get(i + 1)
        && (0xDC00..0xE000).contains(&second)
    {
        let cp = 0x10000 + ((first as u32 - 0xD800) << 10) + (second as u32 - 0xDC00);
        return Ok(Val::Number(cp as f64));
    }
    Ok(Val::Number(first as f64))
}

fn string_index_of(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let raw_s = this_str(vm, &this)?;
    let raw_needle = vm.to_string_v(&arg(args, 0))?;
    if raw_s.is_ascii() && raw_needle.is_ascii() {
        let from = pos_arg(vm, args, 1)?.clamp(0.0, raw_s.len() as f64) as usize;
        return Ok(Val::Number(
            raw_s[from..].find(&*raw_needle).map(|i| (from + i) as f64).unwrap_or(-1.0),
        ));
    }
    let s = units(&raw_s);
    let needle = units(&raw_needle);
    let from = pos_arg(vm, args, 1)?.clamp(0.0, s.len() as f64) as usize;
    Ok(Val::Number(find_units(&s, &needle, from).map(|i| i as f64).unwrap_or(-1.0)))
}

fn string_last_index_of(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let raw_s = this_str(vm, &this)?;
    let raw_needle = vm.to_string_v(&arg(args, 0))?;
    let n = vm.to_number_v(&arg(args, 1))?;
    let from = if n.is_nan() { f64::INFINITY } else { to_integer_or_infinity(n) };
    if raw_s.is_ascii() && raw_needle.is_ascii() {
        if raw_needle.len() > raw_s.len() {
            return Ok(Val::Number(-1.0));
        }
        let max = from.clamp(0.0, (raw_s.len() - raw_needle.len()) as f64) as usize;
        let found = if raw_needle.is_empty() {
            Some(max)
        } else {
            raw_s[..max + raw_needle.len()].rfind(&*raw_needle)
        };
        return Ok(Val::Number(found.map(|i| i as f64).unwrap_or(-1.0)));
    }
    let s = units(&raw_s);
    let needle = units(&raw_needle);
    if needle.len() > s.len() {
        return Ok(Val::Number(-1.0));
    }
    let max = from.clamp(0.0, (s.len() - needle.len()) as f64) as usize;
    let found = (0..=max).rev().find(|&i| s[i..i + needle.len()] == needle[..]);
    Ok(Val::Number(found.map(|i| i as f64).unwrap_or(-1.0)))
}

fn string_includes(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let r = string_index_of(vm, this, args, None)?;
    Ok(Val::Bool(!matches!(r, Val::Number(n) if n < 0.0)))
}

fn string_starts_with(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let raw_s = this_str(vm, &this)?;
    let raw_needle = vm.to_string_v(&arg(args, 0))?;
    if raw_s.is_ascii() && raw_needle.is_ascii() {
        let from = pos_arg(vm, args, 1)?.clamp(0.0, raw_s.len() as f64) as usize;
        return Ok(Val::Bool(raw_s.as_bytes()[from..].starts_with(raw_needle.as_bytes())));
    }
    let s = units(&raw_s);
    let needle = units(&raw_needle);
    let from = pos_arg(vm, args, 1)?.clamp(0.0, s.len() as f64) as usize;
    Ok(Val::Bool(s[from..].starts_with(&needle)))
}

fn string_ends_with(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let raw_s = this_str(vm, &this)?;
    let raw_needle = vm.to_string_v(&arg(args, 0))?;
    if raw_s.is_ascii() && raw_needle.is_ascii() {
        let end = match arg(args, 1) {
            Val::Undefined => raw_s.len(),
            v => to_integer_or_infinity(vm.to_number_v(&v)?).clamp(0.0, raw_s.len() as f64) as usize,
        };
        return Ok(Val::Bool(raw_s.as_bytes()[..end].ends_with(raw_needle.as_bytes())));
    }
    let s = units(&raw_s);
    let needle = units(&raw_needle);
    let end = match arg(args, 1) {
        Val::Undefined => s.len(),
        v => to_integer_or_infinity(vm.to_number_v(&v)?).clamp(0.0, s.len() as f64) as usize,
    };
    Ok(Val::Bool(s[..end].ends_with(&needle)))
}

fn string_slice(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let s = this_str(vm, &this)?;
    let n = utf16_len(&s);
    let start = rel_index(vm, &arg(args, 0), n, 0)?;
    let end = rel_index(vm, &arg(args, 1), n, n)?;
    Ok(Val::String(Rc::from(utf16_slice(&s, start, end.max(start)))))
}

fn string_substring(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let s = this_str(vm, &this)?;
    let n = utf16_len(&s) as f64;
    let a = pos_arg(vm, args, 0)?.clamp(0.0, n) as usize;
    let b = match arg(args, 1) {
        Val::Undefined => n as usize,
        v => to_integer_or_infinity(vm.to_number_v(&v)?).clamp(0.0, n) as usize,
    };
    Ok(Val::String(Rc::from(utf16_slice(&s, a.min(b), a.max(b)))))
}

fn string_substr(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let s = this_str(vm, &this)?;
    let n = utf16_len(&s);
    let start = rel_index(vm, &arg(args, 0), n, 0)?;
    let len = match arg(args, 1) {
        Val::Undefined => n - start,
        v => to_integer_or_infinity(vm.to_number_v(&v)?).clamp(0.0, (n - start) as f64) as usize,
    };
    Ok(Val::String(Rc::from(utf16_slice(&s, start, start + len))))
}

fn string_to_upper(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let s = this_str(vm, &this)?;
    if s.is_ascii() {
        let mut bytes = s.as_bytes().to_vec();
        bytes.make_ascii_uppercase();
        let out = String::from_utf8(bytes).expect("ascii");
        return Ok(Val::String(Rc::from(out)));
    }
    Ok(Val::String(Rc::from(s.to_uppercase())))
}

fn string_to_lower(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let s = this_str(vm, &this)?;
    if s.is_ascii() {
        let mut bytes = s.as_bytes().to_vec();
        bytes.make_ascii_lowercase();
        let out = String::from_utf8(bytes).expect("ascii");
        return Ok(Val::String(Rc::from(out)));
    }
    Ok(Val::String(Rc::from(s.to_lowercase())))
}

fn string_trim(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    Ok(Val::str(this_str(vm, &this)?.trim_matches(is_js_whitespace)))
}

fn string_trim_start(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    Ok(Val::str(this_str(vm, &this)?.trim_start_matches(is_js_whitespace)))
}

fn string_trim_end(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    Ok(Val::str(this_str(vm, &this)?.trim_end_matches(is_js_whitespace)))
}

fn string_split(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    if this.is_nullish() {
        return Err(vm.type_error_v("String.prototype.split called on null or undefined"));
    }
    let sep = arg(args, 0);
    if !sep.is_nullish() {
        let sym = vm.realm.sym_split;
        let splitter = vm.get_sym_v(&sep, sym)?;
        if !splitter.is_undefined() {
            return vm.call_v(&splitter, sep, &[this, arg(args, 1)]);
        }
    }
    let s = vm.to_string_v(&this)?;
    let limit = match arg(args, 1) {
        Val::Undefined => u32::MAX as usize,
        v => to_uint32(vm.to_number_v(&v)?) as usize,
    };
    let mut out = Vec::new();
    if limit == 0 {
        return Ok(vm.new_array_v(out));
    }
    if sep.is_undefined() {
        return Ok(vm.new_array_v(vec![Val::String(s)]));
    }
    if let Val::Object(ro) = sep
        && let ObjectKind::RegExp(re) = &vm.heap.get(ro).kind
    {
        let re = Rc::clone(re);
        return string_split_regexp(vm, &s, &re, limit);
    }
    let sep_s = vm.to_string_v(&sep)?;
    if s.is_ascii() && sep_s.is_ascii() {
        if sep_s.is_empty() {
            for &b in s.as_bytes().iter().take(limit) {
                out.push(Val::String(Rc::clone(&vm.ascii_chars[b as usize])));
            }
            return Ok(vm.new_array_v(out));
        }
        for part in s.split(&*sep_s).take(limit) {
            let v = if part.len() == 1 {
                Val::String(Rc::clone(&vm.ascii_chars[part.as_bytes()[0] as usize]))
            } else {
                Val::String(Rc::from(part))
            };
            out.push(v);
        }
        return Ok(vm.new_array_v(out));
    }
    let sep = units(&sep_s);
    let u = units(&s);
    if sep.is_empty() {
        out.extend(u.iter().take(limit).map(|c| from_units(&[*c])));
        return Ok(vm.new_array_v(out));
    }
    let mut start = 0;
    while let Some(i) = find_units(&u, &sep, start) {
        out.push(from_units(&u[start..i]));
        if out.len() >= limit {
            return Ok(vm.new_array_v(out));
        }
        start = i + sep.len();
    }
    out.push(from_units(&u[start..]));
    Ok(vm.new_array_v(out))
}

fn string_repeat(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let s = this_str(vm, &this)?;
    let n = pos_arg(vm, args, 0)?;
    if n < 0.0 || n.is_infinite() || n * s.len() as f64 > (1u64 << 29) as f64 {
        return Err(vm.range_error_v(&format!("Invalid count value: {}", number_to_string(n))));
    }
    Ok(Val::String(Rc::from(s.repeat(n as usize))))
}

fn pad(vm: &mut Vm, this: Val, args: &[Val], at_start: bool) -> R {
    let s = this_str(vm, &this)?;
    let target = to_integer_or_infinity(vm.to_number_v(&arg(args, 0))?);
    let len = utf16_len(&s);
    let filler = match arg(args, 1) {
        Val::Undefined => units(" "),
        v => units(&vm.to_string_v(&v)?),
    };
    if target <= len as f64 || filler.is_empty() {
        return Ok(Val::String(s));
    }
    if target > (1u64 << 29) as f64 {
        return Err(vm.range_error_v("Invalid string length"));
    }
    let need = target as usize - len;
    let fill: Vec<u16> = filler.iter().cycle().take(need).copied().collect();
    let fill = String::from_utf16_lossy(&fill);
    Ok(Val::String(Rc::from(if at_start { format!("{fill}{s}") } else { format!("{s}{fill}") })))
}

fn string_pad_start(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    pad(vm, this, args, true)
}

fn string_pad_end(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    pad(vm, this, args, false)
}

fn string_concat(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    if matches!(this, Val::Undefined | Val::Null) {
        return Err(vm.type_error_v("String.prototype.concat called on null or undefined"));
    }
    let mut acc = vm.to_str_val(&this)?;
    for a in args {
        let next = vm.to_str_val(a)?;
        acc = concat_str_vals(acc, next).ok_or_else(|| vm.range_error_v("Invalid string length"))?;
    }
    Ok(acc)
}

fn string_at(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let s = this_str(vm, &this)?;
    let n = utf16_len(&s) as f64;
    let k = pos_arg(vm, args, 0)?;
    let i = if k < 0.0 { n + k } else { k };
    if i < 0.0 || i >= n {
        return Ok(Val::Undefined);
    }
    Ok(utf16_at(&s, i as usize).map(|u| from_units(&[u])).unwrap_or(Val::Undefined))
}

/// Expands `$&`, `$$`, `` $` `` and `$'` in a replacement string.
fn expand_replacement(template: &str, matched: &str, before: &str, after: &str) -> String {
    let mut out = String::new();
    let mut chars = template.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '$' {
            out.push(c);
            continue;
        }
        match chars.peek() {
            Some('$') => {
                out.push('$');
                chars.next();
            }
            Some('&') => {
                out.push_str(matched);
                chars.next();
            }
            Some('`') => {
                out.push_str(before);
                chars.next();
            }
            Some('\'') => {
                out.push_str(after);
                chars.next();
            }
            _ => out.push('$'),
        }
    }
    out
}

fn replace(vm: &mut Vm, this: Val, args: &[Val], all: bool) -> R {
    if this.is_nullish() {
        return Err(vm.type_error_v("String.prototype.replace called on null or undefined"));
    }
    let search = arg(args, 0);
    let replacement = arg(args, 1);
    if !all && !search.is_nullish() {
        let sym = vm.realm.sym_replace;
        let replacer = vm.get_sym_v(&search, sym)?;
        if !replacer.is_undefined() {
            return vm.call_v(&replacer, search, &[this, replacement]);
        }
    }
    let s = vm.to_string_v(&this)?;
    if let Val::Object(ro) = search
        && let ObjectKind::RegExp(re) = &vm.heap.get(ro).kind
    {
        let re = Rc::clone(re);
        if all && !re.flags.global {
            return Err(vm.type_error_v("String.prototype.replaceAll called with a non-global RegExp argument"));
        }
        return string_replace_regexp(vm, &s, ro, &re, &replacement);
    }
    let pattern = vm.to_string_v(&search)?;
    let func = vm.is_callable_v(&replacement);
    let template = if func { Rc::from("") } else { vm.to_string_v(&replacement)? };
    let plain_tpl = !func && !template.contains('$');
    let mut out = String::with_capacity(s.len());
    let mut start = 0;
    // UTF-16 offset of `counted` bytes, advanced incrementally (not re-measured per match).
    let (mut counted, mut pos16) = (0usize, 0usize);
    loop {
        let found = if pattern.is_empty() {
            (start <= s.len()).then_some(start)
        } else {
            s[start..].find(&*pattern).map(|i| i + start)
        };
        let Some(i) = found else { break };
        out.push_str(&s[start..i]);
        let end = i + pattern.len();
        if func {
            pos16 += utf16_len(&s[counted..i]);
            counted = i;
            let pos = pos16 as f64;
            let r = vm.call_v(&replacement, Val::Undefined, &[Val::String(pattern.clone()), Val::Number(pos), Val::String(s.clone())])?;
            out.push_str(&vm.to_string_v(&r)?);
        } else if plain_tpl {
            out.push_str(&template);
        } else {
            out.push_str(&expand_replacement(&template, &pattern, &s[..i], &s[end..]));
        }
        if !all {
            start = end;
            break;
        }
        if pattern.is_empty() {
            match s[end..].chars().next() {
                Some(c) => {
                    out.push(c);
                    start = end + c.len_utf8();
                }
                None => {
                    start = end + 1;
                    break;
                }
            }
        } else {
            start = end;
        }
    }
    if start <= s.len() {
        out.push_str(&s[start..]);
    }
    Ok(Val::String(Rc::from(out)))
}

fn string_replace(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    replace(vm, this, args, false)
}

fn string_replace_all(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    replace(vm, this, args, true)
}

fn expand_regexp_replacement(
    template: &str,
    u: &[u16],
    m: &crate::regexp::MatchResult,
    named: &[(Rc<str>, usize)],
) -> String {
    // Most templates have no `$`: copy them as they are.
    if !template.contains('$') {
        return template.to_string();
    }
    let mut out = String::new();
    let chars: Vec<char> = template.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '$' || i + 1 >= chars.len() {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        match chars[i + 1] {
            '$' => {
                out.push('$');
                i += 2;
            }
            // Each piece is built only when the template uses it: `before`/`after` are
            // as long as the input, and building them for every match was quadratic.
            '&' => {
                out.push_str(&String::from_utf16_lossy(&u[m.start..m.end]));
                i += 2;
            }
            '`' => {
                out.push_str(&String::from_utf16_lossy(&u[..m.start]));
                i += 2;
            }
            '\'' => {
                out.push_str(&String::from_utf16_lossy(&u[m.end..]));
                i += 2;
            }
            '<' if !named.is_empty() => {
                if let Some(close) = chars[i + 2..].iter().position(|&c| c == '>') {
                    let gname: String = chars[i + 2..i + 2 + close].iter().collect();
                    if let Some((_, gidx)) = named.iter().find(|(n, _)| **n == gname)
                        && let Some((a, b)) = m.captures.get(*gidx).copied().flatten()
                    {
                        out.push_str(&String::from_utf16_lossy(&u[a..b]));
                    }
                    i += close + 3;
                } else {
                    out.push('$');
                    i += 1;
                }
            }
            d if d.is_ascii_digit() => {
                let d1 = (d as u8 - b'0') as usize;
                let (mut num, mut used) = (d1, 2);
                if i + 2 < chars.len() && chars[i + 2].is_ascii_digit() {
                    let two = d1 * 10 + (chars[i + 2] as u8 - b'0') as usize;
                    if two >= 1 && two <= m.captures.len() {
                        num = two;
                        used = 3;
                    }
                }
                if num >= 1 && num <= m.captures.len() {
                    if let Some((a, b)) = m.captures[num - 1] {
                        out.push_str(&String::from_utf16_lossy(&u[a..b]));
                    }
                    i += used;
                } else {
                    out.push('$');
                    i += 1;
                }
            }
            _ => {
                out.push('$');
                i += 1;
            }
        }
    }
    out
}

fn string_replace_regexp(
    vm: &mut Vm,
    s: &Rc<str>,
    ro: ObjRef,
    re: &crate::regexp::CompiledRegExp,
    replacement: &Val,
) -> R {
    let func = vm.is_callable_v(replacement);
    let template = if func { Rc::from("") } else { vm.to_string_v(replacement)? };
    let plain_lit = !func && !template.contains('$');
    let global = re.flags.global;
    let ascii = s.is_ascii();
    let mut u: Option<Rc<[u16]>> = if ascii { None } else { Some(units_cached(vm, s)) };
    let len16 = u.as_ref().map_or(s.len(), |x| x.len());
    let mut matches = Vec::new();
    if global {
        vm.set_v(&Val::Object(ro), Rc::from("lastIndex"), Val::Number(0.0), false)?;
        let mut pos = 0usize;
        while pos <= len16 {
            let Some(m) = rx(vm, re, s, pos)? else { break };
            let next_pos = if m.end == m.start {
                if ascii { m.end + 1 } else { re.advance_index(s, m.end) }
            } else {
                m.end
            };
            matches.push(m);
            pos = next_pos;
        }
        vm.set_v(&Val::Object(ro), Rc::from("lastIndex"), Val::Number(0.0), false)?;
    } else if let Some(m) = regexp_exec_raw(vm, ro, re, s)? {
        matches.push(m);
    }

    let mut out = String::with_capacity(s.len());
    let mut cursor = 0usize;
    for m in &matches {
        if m.start >= cursor {
            if let Some(ref uv) = u {
                out.push_str(&String::from_utf16_lossy(&uv[cursor..m.start]));
            } else {
                out.push_str(&s[cursor..m.start]);
            }
            if plain_lit {
                out.push_str(&template);
            } else if func {
                let mut cb_args = Vec::with_capacity(m.captures.len() + 4);
                let slice_val = |a: usize, b: usize| -> Val {
                    if let Some(ref uv) = u {
                        from_units(&uv[a..b])
                    } else {
                        Val::String(Rc::from(&s[a..b]))
                    }
                };
                cb_args.push(slice_val(m.start, m.end));
                for cap in &m.captures {
                    cb_args.push(match cap {
                        Some((a, b)) => slice_val(*a, *b),
                        None => Val::Undefined,
                    });
                }
                cb_args.push(Val::Number(m.start as f64));
                cb_args.push(Val::String(Rc::clone(s)));
                if !re.named_groups.is_empty() {
                    let uv = u.get_or_insert_with(|| units_cached(vm, s));
                    cb_args.push(build_groups_obj(vm, uv, m, &re.named_groups));
                }
                let r = vm.call_v(replacement, Val::Undefined, &cb_args)?;
                out.push_str(&vm.to_string_v(&r)?);
            } else {
                let uv = u.get_or_insert_with(|| units_cached(vm, s));
                out.push_str(&expand_regexp_replacement(&template, uv, m, &re.named_groups));
            }
            cursor = m.end;
        }
    }
    if cursor <= len16 {
        if let Some(ref uv) = u {
            out.push_str(&String::from_utf16_lossy(&uv[cursor..]));
        } else {
            out.push_str(&s[cursor..]);
        }
    }
    Ok(Val::String(Rc::from(out)))
}

fn string_split_regexp(vm: &mut Vm, s: &Rc<str>, re: &crate::regexp::CompiledRegExp, limit: usize) -> R {
    let u = units_cached(vm, s);
    if u.is_empty() {
        if rx(vm, re, s, 0)?.is_some() {
            return Ok(vm.new_array_v(Vec::new()));
        }
        return Ok(vm.new_array_v(vec![Val::String(Rc::clone(s))]));
    }
    let mut out = Vec::new();
    let mut p = 0usize;
    let mut q = 0usize;
    while q < u.len() {
        let Some(m) = rx(vm, re, s, q)? else { break };
        if m.end == p {
            q = re.advance_index(s, q);
            continue;
        }
        out.push(from_units(&u[p..m.start]));
        if out.len() >= limit {
            return Ok(vm.new_array_v(out));
        }
        for cap in &m.captures {
            out.push(match cap {
                Some((a, b)) => from_units(&u[*a..*b]),
                None => Val::Undefined,
            });
            if out.len() >= limit {
                return Ok(vm.new_array_v(out));
            }
        }
        p = m.end;
        q = if m.end == m.start { re.advance_index(s, m.end) } else { m.end };
    }
    out.push(from_units(&u[p..]));
    Ok(vm.new_array_v(out))
}

fn to_regexp_obj(vm: &mut Vm, v: &Val, default_flags: &str) -> Result<(ObjRef, Rc<crate::regexp::CompiledRegExp>), Val> {
    if let Val::Object(o) = v
        && let ObjectKind::RegExp(re) = &vm.heap.get(*o).kind
    {
        return Ok((*o, Rc::clone(re)));
    }
    let pat = if v.is_undefined() { Rc::from("") } else { vm.to_string_v(v)? };
    let o = vm.new_regexp_v(&pat, default_flags, None)?;
    let ObjectKind::RegExp(re) = &vm.heap.get(o).kind else { unreachable!() };
    Ok((o, Rc::clone(re)))
}

fn string_match(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    if this.is_nullish() {
        return Err(vm.type_error_v("String.prototype.match called on null or undefined"));
    }
    let a0 = arg(args, 0);
    if !a0.is_nullish() {
        let sym = vm.realm.sym_match;
        let matcher = vm.get_sym_v(&a0, sym)?;
        if !matcher.is_undefined() {
            return vm.call_v(&matcher, a0, &[this]);
        }
    }
    let s = vm.to_string_v(&this)?;
    let (ro, re) = to_regexp_obj(vm, &a0, "")?;
    regexp_match_str(vm, ro, &re, &s)
}

fn regexp_match_str(vm: &mut Vm, ro: ObjRef, re: &crate::regexp::CompiledRegExp, s: &Rc<str>) -> R {
    if !re.flags.global {
        return regexp_exec_on(vm, ro, re, s);
    }
    vm.set_v(&Val::Object(ro), Rc::from("lastIndex"), Val::Number(0.0), false)?;
    let ascii = s.is_ascii();
    let u: Option<Rc<[u16]>> = if ascii { None } else { Some(units_cached(vm, s)) };
    let len16 = u.as_ref().map_or(s.len(), |x| x.len());
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos <= len16 {
        let Some(m) = rx(vm, re, s, pos)? else { break };
        out.push(if let Some(ref uv) = u {
            from_units(&uv[m.start..m.end])
        } else {
            Val::String(Rc::from(&s[m.start..m.end]))
        });
        pos = if m.end == m.start {
            if ascii { m.end + 1 } else { re.advance_index(s, m.end) }
        } else {
            m.end
        };
    }
    vm.set_v(&Val::Object(ro), Rc::from("lastIndex"), Val::Number(0.0), false)?;
    if out.is_empty() {
        Ok(Val::Null)
    } else {
        Ok(vm.new_array_v(out))
    }
}

fn string_match_all(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    if this.is_nullish() {
        return Err(vm.type_error_v("String.prototype.matchAll called on null or undefined"));
    }
    let a0 = arg(args, 0);
    if !a0.is_nullish() {
        if let Val::Object(o) = a0
            && let ObjectKind::RegExp(re) = &vm.heap.get(o).kind
            && !re.flags.global
        {
            return Err(vm.type_error_v("String.prototype.matchAll called with a non-global RegExp argument"));
        }
        let sym = vm.realm.sym_match_all;
        let matcher = vm.get_sym_v(&a0, sym)?;
        if !matcher.is_undefined() {
            return vm.call_v(&matcher, a0, &[this]);
        }
    }
    let s = vm.to_string_v(&this)?;
    let (_, re) = to_regexp_obj(vm, &a0, "g")?;
    regexp_match_all_str(vm, &re, &s)
}

fn regexp_match_all_str(vm: &mut Vm, re: &crate::regexp::CompiledRegExp, s: &Rc<str>) -> R {
    let ascii = s.is_ascii();
    let u: Option<Rc<[u16]>> = if ascii { None } else { Some(units_cached(vm, s)) };
    let len16 = u.as_ref().map_or(s.len(), |x| x.len());
    let mut results = Vec::new();
    let mut pos = 0usize;
    while pos <= len16 {
        let Some(m) = rx(vm, re, s, pos)? else { break };
        let next_pos = if m.end == m.start {
            if ascii { m.end + 1 } else { re.advance_index(s, m.end) }
        } else {
            m.end
        };
        results.push(build_match_array(vm, s, u.as_deref(), &m, &re.named_groups));
        pos = next_pos;
    }
    let Val::Object(arr) = vm.new_array_v(results) else { unreachable!() };
    let it = vm.heap.alloc(Object::new(
        Some(vm.realm.builtin_iterator_proto),
        ObjectKind::Iterator(IterState::Array { target: arr, index: 0 }),
    ));
    Ok(Val::Object(it))
}

fn string_search(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    if this.is_nullish() {
        return Err(vm.type_error_v("String.prototype.search called on null or undefined"));
    }
    let a0 = arg(args, 0);
    if !a0.is_nullish() {
        let sym = vm.realm.sym_search;
        let searcher = vm.get_sym_v(&a0, sym)?;
        if !searcher.is_undefined() {
            return vm.call_v(&searcher, a0, &[this]);
        }
    }
    let s = vm.to_string_v(&this)?;
    let (_, re) = to_regexp_obj(vm, &a0, "")?;
    let idx = rx(vm, &re, &s, 0)?.map(|m| m.start as f64).unwrap_or(-1.0);
    Ok(Val::Number(idx))
}

// ---------------------------------------------------------------------------
// RegExp

fn define_getter(vm: &mut Vm, target: ObjRef, name: &str, f: NativeFn) {
    let g = make_native(vm, &format!("get {name}"), 0, f, false);
    vm.heap.insert_prop(
        target,
        Rc::from(name),
        Property { slot: Slot::Accessor { get: Some(g), set: None }, enumerable: false, writable: true, configurable: true },
    );
}

fn install_regexp(vm: &mut Vm, realm: crate::vm::Realm) {
    let p = realm.regexp_proto;
    let c = constructor(vm, "RegExp", 2, regexp_ctor, p);
    method(vm, c, "escape", 1, regexp_static_escape);
    let sp = make_native(vm, "get [Symbol.species]", 0, |_, this, _, _| Ok(this), false);
    vm.define_sym_accessor(c, realm.sym_species, Some(sp), None, false);
    method(vm, p, "exec", 1, regexp_exec);
    method(vm, p, "test", 1, regexp_test);
    method(vm, p, "toString", 0, regexp_to_string);
    define_getter(vm, p, "source", regexp_get_source);
    define_getter(vm, p, "flags", regexp_get_flags);
    define_getter(vm, p, "global", regexp_get_global);
    define_getter(vm, p, "ignoreCase", regexp_get_ignore_case);
    define_getter(vm, p, "multiline", regexp_get_multiline);
    define_getter(vm, p, "dotAll", regexp_get_dot_all);
    define_getter(vm, p, "unicode", regexp_get_unicode);
    define_getter(vm, p, "sticky", regexp_get_sticky);
    define_getter(vm, p, "hasIndices", regexp_get_has_indices);
    define_getter(vm, p, "unicodeSets", regexp_get_unicode_sets);
    for (sym, label, len, f) in [
        (realm.sym_match, "[Symbol.match]", 1u32, regexp_sym_match as NativeFn),
        (realm.sym_match_all, "[Symbol.matchAll]", 1, regexp_sym_match_all),
        (realm.sym_replace, "[Symbol.replace]", 2, regexp_sym_replace),
        (realm.sym_search, "[Symbol.search]", 1, regexp_sym_search),
        (realm.sym_split, "[Symbol.split]", 2, regexp_sym_split),
    ] {
        let fn_obj = make_native(vm, label, len, f, false);
        vm.define_sym_hidden_v(p, sym, Val::Object(fn_obj));
    }
}

fn regexp_ctor(vm: &mut Vm, _this: Val, args: &[Val], nt: Option<ObjRef>) -> R {
    let pat_arg = arg(args, 0);
    let flags_arg = arg(args, 1);
    if nt.is_none()
        && flags_arg.is_undefined()
        && let Val::Object(o) = pat_arg
        && matches!(vm.heap.get(o).kind, ObjectKind::RegExp(_))
    {
        return Ok(Val::Object(o));
    }
    let (pattern, flags) = if let Val::Object(o) = pat_arg
        && let ObjectKind::RegExp(re) = &vm.heap.get(o).kind
    {
        let src = re.source.to_string();
        let fl = if flags_arg.is_undefined() {
            re.flags.to_canonical_string()
        } else {
            vm.to_string_v(&flags_arg)?.to_string()
        };
        (src, fl)
    } else {
        let src = if pat_arg.is_undefined() { String::new() } else { vm.to_string_v(&pat_arg)?.to_string() };
        let fl = if flags_arg.is_undefined() { String::new() } else { vm.to_string_v(&flags_arg)?.to_string() };
        (src, fl)
    };
    let proto = proto_from(vm, nt, vm.realm.regexp_proto)?;
    let obj = vm.new_regexp_v(&pattern, &flags, Some(proto))?;
    Ok(Val::Object(obj))
}

fn regexp_static_escape(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let s = match arg(args, 0) {
        Val::String(s) => s,
        Val::Rope(r) => r.flatten(),
        _ => return Err(vm.type_error_v("RegExp.escape requires a string argument")),
    };
    let mut out = String::with_capacity(s.len());
    for (idx, c) in s.chars().enumerate() {
        if idx == 0 && c.is_ascii_alphanumeric() {
            out.push_str(&format!("\\x{:02x}", c as u32));
            continue;
        }
        match c {
            '^' | '$' | '\\' | '.' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | '/' => {
                out.push('\\');
                out.push(c);
            }
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\u{000B}' => out.push_str("\\v"),
            '\u{000C}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            ',' | '-' | '=' | '<' | '>' | '#' | '&' | '!' | '%' | ':' | ';' | '@' | '~' | '\'' | '`' | '"' => {
                out.push_str(&format!("\\x{:02x}", c as u32));
            }
            c if c.is_whitespace() || ('\u{0000}'..='\u{001F}').contains(&c) || c == '\u{007F}' => {
                let cp = c as u32;
                if cp < 0x100 {
                    out.push_str(&format!("\\x{:02x}", cp));
                } else {
                    out.push_str(&format!("\\u{:04x}", cp));
                }
            }
            _ => out.push(c),
        }
    }
    Ok(Val::String(Rc::from(out)))
}

fn this_regexp(vm: &mut Vm, this: &Val) -> Result<(ObjRef, Rc<crate::regexp::CompiledRegExp>), Val> {
    if let Val::Object(o) = this
        && let ObjectKind::RegExp(re) = &vm.heap.get(*o).kind
    {
        return Ok((*o, Rc::clone(re)));
    }
    Err(vm.type_error_v("Method RegExp.prototype called on incompatible receiver"))
}

#[inline]
fn rx_encoded(vm: &mut Vm, s: &Rc<str>, unicode: bool) -> Rc<crate::regexp::Encoded> {
    match &vm.regex_input {
        Some((k, e)) if Rc::ptr_eq(k, s) && e.unicode == unicode => e.clone(),
        _ => {
            let e = Rc::new(crate::regexp::Encoded::new(s, unicode));
            vm.regex_input = Some((s.clone(), e.clone()));
            e
        }
    }
}

#[inline]
fn get_regexp_last_index(vm: &mut Vm, ro: ObjRef) -> Result<Val, Val> {
    let obj = vm.heap.get(ro);
    if obj.shape == vm.realm.regexp_shape
        && let Some(Slot::Data(v)) = obj.slots.first()
    {
        return Ok(v.clone());
    }
    vm.get_v(&Val::Object(ro), "lastIndex")
}

#[inline]
fn set_regexp_last_index(vm: &mut Vm, ro: ObjRef, idx: usize) -> Result<(), Val> {
    if vm.heap.get(ro).shape == vm.realm.regexp_shape
        && let Some(Slot::Data(slot)) = vm.heap.get_mut(ro).slots.first_mut()
    {
        *slot = Val::Number(idx as f64);
        return Ok(());
    }
    vm.set_v(&Val::Object(ro), Rc::from("lastIndex"), Val::Number(idx as f64), false)
}

fn regexp_exec_raw_with_meta(
    vm: &mut Vm,
    ro: ObjRef,
    re: &crate::regexp::CompiledRegExp,
    s: &Rc<str>,
) -> Result<(Option<crate::regexp::MatchResult>, bool), Val> {
    let stateful = re.flags.global || re.flags.sticky;
    let last_index = if stateful {
        let li_val = get_regexp_last_index(vm, ro)?;
        if let Val::Number(n) = li_val
            && n >= 0.0
            && n < u32::MAX as f64
        {
            n as usize
        } else {
            let n = to_integer_or_infinity(vm.to_number_v(&li_val)?);
            if n < 0.0 { 0usize } else { n.min(u32::MAX as f64) as usize }
        }
    } else {
        0
    };
    let enc = rx_encoded(vm, s, re.is_unicode());
    let ascii = enc.ascii;
    if stateful && last_index > enc.len_utf16 {
        set_regexp_last_index(vm, ro, 0)?;
        return Ok((None, ascii));
    }
    let m = re
        .exec_encoded(&enc, last_index)
        .map_err(|_| vm.range_error_v("Maximum regular expression backtracking exceeded"))?;
    match m {
        Some(m) => {
            if stateful {
                set_regexp_last_index(vm, ro, m.end)?;
            }
            Ok((Some(m), ascii))
        }
        None => {
            if stateful {
                set_regexp_last_index(vm, ro, 0)?;
            }
            Ok((None, ascii))
        }
    }
}

fn regexp_exec_raw(
    vm: &mut Vm,
    ro: ObjRef,
    re: &crate::regexp::CompiledRegExp,
    s: &Rc<str>,
) -> Result<Option<crate::regexp::MatchResult>, Val> {
    Ok(regexp_exec_raw_with_meta(vm, ro, re, s)?.0)
}

fn build_groups_obj(vm: &mut Vm, u: &[u16], m: &crate::regexp::MatchResult, named: &[(Rc<str>, usize)]) -> Val {
    let g = vm.heap.alloc(Object::new(None, ObjectKind::Ordinary));
    for (name, idx) in named {
        let val = match m.captures.get(*idx).copied().flatten() {
            Some((a, b)) => from_units(&u[a..b]),
            None => Val::Undefined,
        };
        vm.define_v(g, Rc::clone(name), val);
    }
    Val::Object(g)
}

fn build_match_array(
    vm: &mut Vm,
    s: &Rc<str>,
    u: Option<&[u16]>,
    m: &crate::regexp::MatchResult,
    named: &[(Rc<str>, usize)],
) -> Val {
    let slice_val = |a: usize, b: usize| -> Val {
        if let Some(uv) = u {
            from_units(&uv[a..b])
        } else {
            Val::String(Rc::from(&s[a..b]))
        }
    };
    let mut items = Vec::with_capacity(1 + m.captures.len());
    items.push(slice_val(m.start, m.end));
    for cap in &m.captures {
        items.push(match cap {
            Some((a, b)) => slice_val(*a, *b),
            None => Val::Undefined,
        });
    }
    let arr = vm.new_array_v(items);
    if let Val::Object(ao) = arr {
        let groups = if named.is_empty() {
            Val::Undefined
        } else if let Some(uv) = u {
            build_groups_obj(vm, uv, m, named)
        } else {
            let uv = units_cached(vm, s);
            build_groups_obj(vm, &uv, m, named)
        };
        let shape = vm.realm.match_array_shape;
        let obj = vm.heap.get_mut(ao);
        obj.shape = shape;
        obj.slots = vec![
            Slot::Data(Val::Number(m.start as f64)),
            Slot::Data(Val::String(Rc::clone(s))),
            Slot::Data(groups),
        ];
    }
    arr
}

fn regexp_exec_on(vm: &mut Vm, ro: ObjRef, re: &crate::regexp::CompiledRegExp, s: &Rc<str>) -> R {
    let (Some(m), ascii) = regexp_exec_raw_with_meta(vm, ro, re, s)? else {
        return Ok(Val::Null);
    };
    if ascii && re.named_groups.is_empty() {
        return Ok(build_match_array(vm, s, None, &m, &re.named_groups));
    }
    let u = units_cached(vm, s);
    Ok(build_match_array(vm, s, Some(&u), &m, &re.named_groups))
}

fn regexp_exec(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (ro, re) = this_regexp(vm, &this)?;
    let s = vm.to_string_v(&arg(args, 0))?;
    regexp_exec_on(vm, ro, &re, &s)
}

fn regexp_test(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (ro, re) = this_regexp(vm, &this)?;
    let s = vm.to_string_v(&arg(args, 0))?;
    Ok(Val::Bool(regexp_exec_raw(vm, ro, &re, &s)?.is_some()))
}

fn regexp_to_string(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let src = vm.get_v(&this, "source")?;
    let fl = vm.get_v(&this, "flags")?;
    let s = vm.to_string_v(&src)?;
    let f = vm.to_string_v(&fl)?;
    Ok(Val::String(Rc::from(format!("/{s}/{f}"))))
}

fn regexp_get_source(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let Val::Object(o) = this else {
        return Err(vm.type_error_v("RegExp.prototype.source getter called on non-object"));
    };
    if let ObjectKind::RegExp(re) = &vm.heap.get(o).kind {
        return Ok(Val::String(Rc::clone(&re.source)));
    }
    if o == vm.realm.regexp_proto {
        return Ok(Val::str("(?:)"));
    }
    Err(vm.type_error_v("Method get RegExp.prototype.source called on incompatible receiver"))
}

fn regexp_get_flags(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    if !matches!(this, Val::Object(_)) {
        return Err(vm.type_error_v("RegExp.prototype.flags getter called on non-object"));
    }
    let mut out = String::with_capacity(8);
    for (prop, ch) in [
        ("hasIndices", 'd'),
        ("global", 'g'),
        ("ignoreCase", 'i'),
        ("multiline", 'm'),
        ("dotAll", 's'),
        ("unicode", 'u'),
        ("unicodeSets", 'v'),
        ("sticky", 'y'),
    ] {
        if vm.get_v(&this, prop)?.truthy() {
            out.push(ch);
        }
    }
    Ok(Val::String(Rc::from(out)))
}

fn regexp_flag_getter(vm: &mut Vm, this: &Val, extract: impl FnOnce(&crate::regexp::RegExpFlags) -> bool) -> R {
    let Val::Object(o) = *this else {
        return Err(vm.type_error_v("RegExp.prototype getter called on non-object"));
    };
    if let ObjectKind::RegExp(re) = &vm.heap.get(o).kind {
        return Ok(Val::Bool(extract(&re.flags)));
    }
    if o == vm.realm.regexp_proto {
        return Ok(Val::Undefined);
    }
    Err(vm.type_error_v("Method RegExp.prototype called on incompatible receiver"))
}

fn regexp_get_global(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    regexp_flag_getter(vm, &this, |f| f.global)
}
fn regexp_get_ignore_case(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    regexp_flag_getter(vm, &this, |f| f.ignore_case)
}
fn regexp_get_multiline(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    regexp_flag_getter(vm, &this, |f| f.multiline)
}
fn regexp_get_dot_all(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    regexp_flag_getter(vm, &this, |f| f.dot_all)
}
fn regexp_get_unicode(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    regexp_flag_getter(vm, &this, |f| f.unicode)
}
fn regexp_get_sticky(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    regexp_flag_getter(vm, &this, |f| f.sticky)
}
fn regexp_get_has_indices(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    regexp_flag_getter(vm, &this, |f| f.has_indices)
}
fn regexp_get_unicode_sets(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    regexp_flag_getter(vm, &this, |f| f.unicode_sets)
}

fn regexp_sym_match(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let Val::Object(ro) = this else {
        return Err(vm.type_error_v("RegExp.prototype[Symbol.match] called on non-object"));
    };
    let s = vm.to_string_v(&arg(args, 0))?;
    if let ObjectKind::RegExp(re) = &vm.heap.get(ro).kind {
        let re = Rc::clone(re);
        if vm.get_v(&this, "exec").is_ok_and(|f| vm.is_callable_v(&f)) {
            return regexp_match_str(vm, ro, &re, &s);
        }
    }
    let global = vm.get_v(&this, "global")?.truthy();
    let exec_fn = vm.get_v(&this, "exec")?;
    if !global {
        return if vm.is_callable_v(&exec_fn) {
            vm.call_v(&exec_fn, this, &[Val::String(s)])
        } else {
            let (r, re) = this_regexp(vm, &this)?;
            regexp_exec_on(vm, r, &re, &s)
        };
    }
    vm.set_v(&this, Rc::from("lastIndex"), Val::Number(0.0), true)?;
    let mut out = Vec::new();
    let full_u = vm.get_v(&this, "unicode")?.truthy() || vm.get_v(&this, "unicodeSets")?.truthy();
    loop {
        let res = if vm.is_callable_v(&exec_fn) {
            vm.call_v(&exec_fn, this.clone(), &[Val::String(Rc::clone(&s))])?
        } else {
            let (r, re) = this_regexp(vm, &this)?;
            regexp_exec_on(vm, r, &re, &s)?
        };
        if matches!(res, Val::Null) {
            break;
        }
        let m_str = vm.get_v(&res, "0")?;
        let s_str = vm.to_string_v(&m_str)?;
        let empty = s_str.is_empty();
        out.push(Val::String(s_str));
        if empty {
            let li_v = vm.get_v(&this, "lastIndex")?;
            let li = to_integer_or_infinity(vm.to_number_v(&li_v)?).max(0.0) as usize;
            let next_i = advance_string_index(&s, li, full_u);
            vm.set_v(&this, Rc::from("lastIndex"), Val::Number(next_i as f64), true)?;
        }
    }
    Ok(if out.is_empty() { Val::Null } else { vm.new_array_v(out) })
}

fn regexp_sym_match_all(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (ro, re) = this_regexp(vm, &this)?;
    let _ = ro;
    let s = vm.to_string_v(&arg(args, 0))?;
    regexp_match_all_str(vm, &re, &s)
}

fn regexp_sym_replace(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (ro, re) = this_regexp(vm, &this)?;
    let s = vm.to_string_v(&arg(args, 0))?;
    string_replace_regexp(vm, &s, ro, &re, &arg(args, 1))
}

fn regexp_sym_search(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (ro, re) = this_regexp(vm, &this)?;
    let s = vm.to_string_v(&arg(args, 0))?;
    let prev = vm.get_v(&this, "lastIndex")?;
    vm.set_v(&this, Rc::from("lastIndex"), Val::Number(0.0), true)?;
    let res = regexp_exec_raw(vm, ro, &re, &s);
    vm.set_v(&this, Rc::from("lastIndex"), prev, true)?;
    Ok(Val::Number(res?.map(|m| m.start as f64).unwrap_or(-1.0)))
}

fn regexp_sym_split(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (_, re) = this_regexp(vm, &this)?;
    let s = vm.to_string_v(&arg(args, 0))?;
    let limit = match arg(args, 1) {
        Val::Undefined => u32::MAX as usize,
        v => to_uint32(vm.to_number_v(&v)?) as usize,
    };
    if limit == 0 {
        return Ok(vm.new_array_v(Vec::new()));
    }
    string_split_regexp(vm, &s, &re, limit)
}

fn advance_string_index(s: &str, idx: usize, unicode: bool) -> usize {
    let u = units(s);
    if !unicode || idx + 1 >= u.len() {
        return idx + 1;
    }
    let first = u[idx];
    let second = u[idx + 1];
    if (0xD800..=0xDBFF).contains(&first) && (0xDC00..=0xDFFF).contains(&second) {
        idx + 2
    } else {
        idx + 1
    }
}

// ---------------------------------------------------------------------------
// Promise, queueMicrotask, and Generator.prototype

fn install_promise(vm: &mut Vm, realm: crate::vm::Realm) {
    let p = realm.promise_proto;
    let c = constructor(vm, "Promise", 1, promise_ctor, p);
    method(vm, p, "then", 2, promise_proto_then);
    method(vm, p, "catch", 1, promise_proto_catch);
    method(vm, p, "finally", 1, promise_proto_finally);
    method(vm, c, "resolve", 1, promise_static_resolve);
    method(vm, c, "reject", 1, promise_static_reject);
    method(vm, c, "all", 1, promise_static_all);
    method(vm, c, "allSettled", 1, promise_static_all_settled);
    method(vm, c, "race", 1, promise_static_race);
    method(vm, c, "any", 1, promise_static_any);
    method(vm, c, "withResolvers", 0, promise_static_with_resolvers);
    method(vm, c, "try", 1, promise_static_try);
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
    if let Err(e) = vm.call_v(&executor, Val::Undefined, &[res, rej]) {
        vm.reject_promise_v(p, e);
    }
    Ok(Val::Object(p))
}

fn this_promise(vm: &mut Vm, this: &Val) -> Result<ObjRef, Val> {
    if let Val::Object(o) = this
        && matches!(vm.heap.get(*o).kind, ObjectKind::Promise(_))
    {
        return Ok(*o);
    }
    Err(vm.type_error_v("Method Promise.prototype called on incompatible receiver"))
}

fn promise_proto_then(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let p = this_promise(vm, &this)?;
    let f1 = arg(args, 0);
    let f2 = arg(args, 1);
    let on_ful = vm.is_callable_v(&f1).then_some(f1);
    let on_rej = vm.is_callable_v(&f2).then_some(f2);
    let next = vm.promise_then(p, on_ful, on_rej);
    Ok(Val::Object(next))
}

fn promise_proto_catch(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let then = vm.get_v(&this, "then")?;
    vm.call_v(&then, this, &[Val::Undefined, arg(args, 0)])
}

fn promise_proto_finally(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let p = this_promise(vm, &this)?;
    let cb = arg(args, 0);
    if !vm.is_callable_v(&cb) {
        let next = vm.promise_then(p, None, None);
        return Ok(Val::Object(next));
    }
    let f_ful = vm.heap.alloc(Object::new(
        Some(vm.realm.function_proto),
        ObjectKind::PromiseHelper(PromiseHelperKind::Finally { on_finally: cb.clone(), is_reject: false }),
    ));
    let f_rej = vm.heap.alloc(Object::new(
        Some(vm.realm.function_proto),
        ObjectKind::PromiseHelper(PromiseHelperKind::Finally { on_finally: cb, is_reject: true }),
    ));
    let next = vm.promise_then(p, Some(Val::Object(f_ful)), Some(Val::Object(f_rej)));
    Ok(Val::Object(next))
}

fn promise_static_resolve(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let p = vm.promise_resolve_value(arg(args, 0))?;
    Ok(Val::Object(p))
}

fn promise_static_reject(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let p = vm.new_promise(None);
    vm.reject_promise_v(p, arg(args, 0));
    Ok(Val::Object(p))
}

fn promise_static_with_resolvers(vm: &mut Vm, _this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let p = vm.new_promise(None);
    let (resolve, reject) = vm.make_promise_resolvers(p);
    let obj = new_plain(vm);
    vm.define_v(obj, Rc::from("promise"), Val::Object(p));
    vm.define_v(obj, Rc::from("resolve"), resolve);
    vm.define_v(obj, Rc::from("reject"), reject);
    Ok(Val::Object(obj))
}

fn promise_static_try(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    if !matches!(this, Val::Object(_)) {
        return Err(vm.type_error_v("Promise.try called on non-object"));
    }
    let cb = arg(args, 0);
    let out_p = vm.new_promise(None);
    let call_args = if args.len() > 1 { &args[1..] } else { &[] };
    match vm.call_v(&cb, Val::Undefined, call_args) {
        Ok(v) => {
            if let Err(e) = vm.resolve_promise_v(out_p, v) {
                vm.reject_promise_v(out_p, e);
            }
        }
        Err(e) => {
            vm.reject_promise_v(out_p, e);
        }
    }
    Ok(Val::Object(out_p))
}

fn promise_static_all(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let out_p = vm.new_promise(None);
    let items = match vm.iterate_to_vec_v(&arg(args, 0)) {
        Ok(v) => v,
        Err(e) => {
            vm.reject_promise_v(out_p, e);
            return Ok(Val::Object(out_p));
        }
    };
    if items.is_empty() {
        let arr = vm.new_array_v(Vec::new());
        vm.resolve_promise_v(out_p, arr)?;
        return Ok(Val::Object(out_p));
    }
    let Val::Object(results) = vm.new_array_v(vec![Val::Undefined; items.len()]) else { unreachable!() };
    let remaining = Rc::new(Cell::new(items.len()));
    let settled = Rc::new(Cell::new(false));
    let rej_fn = vm.heap.alloc(Object::new(
        Some(vm.realm.function_proto),
        ObjectKind::PromiseResolver { promise: out_p, reject: true, settled: Rc::clone(&settled) },
    ));
    for (idx, item) in items.into_iter().enumerate() {
        let p = vm.promise_resolve_value(item)?;
        let on_ful = vm.heap.alloc(Object::new(
            Some(vm.realm.function_proto),
            ObjectKind::PromiseHelper(PromiseHelperKind::AllElement {
                index: idx,
                results,
                remaining: Rc::clone(&remaining),
                promise: out_p,
                settled: Rc::clone(&settled),
            }),
        ));
        vm.attach_promise_reaction(
            p,
            PromiseReaction {
                on_fulfilled: Some(Val::Object(on_ful)),
                on_rejected: Some(Val::Object(rej_fn)),
                next: None,
                async_resume: None,
            },
        );
    }
    Ok(Val::Object(out_p))
}

fn promise_static_all_settled(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let out_p = vm.new_promise(None);
    let items = match vm.iterate_to_vec_v(&arg(args, 0)) {
        Ok(v) => v,
        Err(e) => {
            vm.reject_promise_v(out_p, e);
            return Ok(Val::Object(out_p));
        }
    };
    if items.is_empty() {
        let arr = vm.new_array_v(Vec::new());
        vm.resolve_promise_v(out_p, arr)?;
        return Ok(Val::Object(out_p));
    }
    let Val::Object(results) = vm.new_array_v(vec![Val::Undefined; items.len()]) else { unreachable!() };
    let remaining = Rc::new(Cell::new(items.len()));
    for (idx, item) in items.into_iter().enumerate() {
        let p = vm.promise_resolve_value(item)?;
        let on_ful = vm.heap.alloc(Object::new(
            Some(vm.realm.function_proto),
            ObjectKind::PromiseHelper(PromiseHelperKind::AllSettledElement {
                index: idx,
                results,
                remaining: Rc::clone(&remaining),
                promise: out_p,
                is_reject: false,
            }),
        ));
        let on_rej = vm.heap.alloc(Object::new(
            Some(vm.realm.function_proto),
            ObjectKind::PromiseHelper(PromiseHelperKind::AllSettledElement {
                index: idx,
                results,
                remaining: Rc::clone(&remaining),
                promise: out_p,
                is_reject: true,
            }),
        ));
        vm.attach_promise_reaction(
            p,
            PromiseReaction {
                on_fulfilled: Some(Val::Object(on_ful)),
                on_rejected: Some(Val::Object(on_rej)),
                next: None,
                async_resume: None,
            },
        );
    }
    Ok(Val::Object(out_p))
}

fn promise_static_race(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let out_p = vm.new_promise(None);
    let items = match vm.iterate_to_vec_v(&arg(args, 0)) {
        Ok(v) => v,
        Err(e) => {
            vm.reject_promise_v(out_p, e);
            return Ok(Val::Object(out_p));
        }
    };
    let (res, rej) = vm.make_promise_resolvers(out_p);
    for item in items {
        let p = vm.promise_resolve_value(item)?;
        vm.attach_promise_reaction(
            p,
            PromiseReaction {
                on_fulfilled: Some(res.clone()),
                on_rejected: Some(rej.clone()),
                next: None,
                async_resume: None,
            },
        );
    }
    Ok(Val::Object(out_p))
}

fn promise_static_any(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let out_p = vm.new_promise(None);
    let items = match vm.iterate_to_vec_v(&arg(args, 0)) {
        Ok(v) => v,
        Err(e) => {
            vm.reject_promise_v(out_p, e);
            return Ok(Val::Object(out_p));
        }
    };
    if items.is_empty() {
        let errs = vm.new_array_v(Vec::new());
        let err = vm.make_error_v(vm.realm.error_proto, "All promises were rejected");
        if let Val::Object(eo) = err {
            vm.define_hidden_v(eo, "name", Val::str("AggregateError"));
            vm.define_v(eo, Rc::from("errors"), errs);
        }
        vm.reject_promise_v(out_p, err);
        return Ok(Val::Object(out_p));
    }
    let Val::Object(errors) = vm.new_array_v(vec![Val::Undefined; items.len()]) else { unreachable!() };
    let remaining = Rc::new(Cell::new(items.len()));
    let settled = Rc::new(Cell::new(false));
    let res_fn = vm.heap.alloc(Object::new(
        Some(vm.realm.function_proto),
        ObjectKind::PromiseResolver { promise: out_p, reject: false, settled: Rc::clone(&settled) },
    ));
    for (idx, item) in items.into_iter().enumerate() {
        let p = vm.promise_resolve_value(item)?;
        let on_rej = vm.heap.alloc(Object::new(
            Some(vm.realm.function_proto),
            ObjectKind::PromiseHelper(PromiseHelperKind::AnyReject {
                index: idx,
                errors,
                remaining: Rc::clone(&remaining),
                promise: out_p,
                settled: Rc::clone(&settled),
            }),
        ));
        vm.attach_promise_reaction(
            p,
            PromiseReaction {
                on_fulfilled: Some(Val::Object(res_fn)),
                on_rejected: Some(Val::Object(on_rej)),
                next: None,
                async_resume: None,
            },
        );
    }
    Ok(Val::Object(out_p))
}

fn generator_next(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let Some(g) = this.as_object() else {
        return Err(vm.type_error_v("Generator.prototype.next called on non-object"));
    };
    vm.resume_generator_v(g, crate::vm::GenResume::Next, arg(args, 0))
}

fn generator_return(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let Some(g) = this.as_object() else {
        return Err(vm.type_error_v("Generator.prototype.return called on non-object"));
    };
    vm.resume_generator_v(g, crate::vm::GenResume::Return, arg(args, 0))
}

fn generator_throw(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let Some(g) = this.as_object() else {
        return Err(vm.type_error_v("Generator.prototype.throw called on non-object"));
    };
    vm.resume_generator_v(g, crate::vm::GenResume::Throw, arg(args, 0))
}

fn async_generator_next(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let Some(g) = this.as_object() else {
        return Err(vm.type_error_v("AsyncGenerator.prototype.next called on non-object"));
    };
    Ok(Val::Object(vm.async_gen_enqueue_v(g, crate::vm::GenResume::Next, arg(args, 0))))
}

fn async_generator_return(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let Some(g) = this.as_object() else {
        return Err(vm.type_error_v("AsyncGenerator.prototype.return called on non-object"));
    };
    Ok(Val::Object(vm.async_gen_enqueue_v(g, crate::vm::GenResume::Return, arg(args, 0))))
}

fn async_generator_throw(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let Some(g) = this.as_object() else {
        return Err(vm.type_error_v("AsyncGenerator.prototype.throw called on non-object"));
    };
    Ok(Val::Object(vm.async_gen_enqueue_v(g, crate::vm::GenResume::Throw, arg(args, 0))))
}

fn string_locale_compare(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let a = this_str(vm, &this)?;
    let b = vm.to_string_v(&arg(args, 0))?;
    Ok(Val::Number(match a.cmp(&b) {
        Ordering::Less => -1.0,
        Ordering::Equal => 0.0,
        Ordering::Greater => 1.0,
    }))
}

fn string_value_of(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    match &this {
        Val::String(_) | Val::Rope(_) => Ok(this),
        Val::Object(o) => match &vm.heap.get(*o).kind {
            ObjectKind::StringBox(s) => Ok(Val::String(s.clone())),
            _ => Err(vm.type_error_v("String.prototype.valueOf requires that 'this' be a String")),
        },
        _ => Err(vm.type_error_v("String.prototype.valueOf requires that 'this' be a String")),
    }
}

// ---------------------------------------------------------------------------
// Number and Boolean

fn install_number(vm: &mut Vm, realm: crate::vm::Realm) {
    let p = realm.number_proto;
    let c = constructor(vm, "Number", 1, number_ctor, p);
    let consts = [
        ("MAX_SAFE_INTEGER", 9007199254740991.0),
        ("MIN_SAFE_INTEGER", -9007199254740991.0),
        ("EPSILON", f64::EPSILON),
        ("MAX_VALUE", f64::MAX),
        ("MIN_VALUE", 5e-324),
        ("POSITIVE_INFINITY", f64::INFINITY),
        ("NEGATIVE_INFINITY", f64::NEG_INFINITY),
        ("NaN", f64::NAN),
    ];
    for (k, v) in consts {
        vm.heap.insert_prop(c, Rc::from(k), Property::frozen(Val::Number(v)));
    }
    method(vm, c, "isInteger", 1, number_is_integer);
    method(vm, c, "isSafeInteger", 1, number_is_safe_integer);
    method(vm, c, "isFinite", 1, number_is_finite);
    method(vm, c, "isNaN", 1, number_is_nan);
    method(vm, c, "parseFloat", 1, global_parse_float);
    method(vm, c, "parseInt", 2, global_parse_int);
    method(vm, p, "toString", 1, number_to_string_m);
    method(vm, p, "toLocaleString", 0, number_to_string_m);
    method(vm, p, "toFixed", 1, number_to_fixed);
    method(vm, p, "toExponential", 1, number_to_exponential);
    method(vm, p, "toPrecision", 1, number_to_precision);
    method(vm, p, "valueOf", 0, number_value_of);
}

fn this_number(vm: &mut Vm, this: &Val) -> Result<f64, Val> {
    match this {
        Val::Number(n) => Ok(*n),
        Val::Object(o) => match vm.heap.get(*o).kind {
            ObjectKind::NumberBox(n) => Ok(n),
            _ => Err(vm.type_error_v("Number.prototype method requires that 'this' be a Number")),
        },
        _ => Err(vm.type_error_v("Number.prototype method requires that 'this' be a Number")),
    }
}

fn number_ctor(vm: &mut Vm, _this: Val, args: &[Val], nt: Option<ObjRef>) -> R {
    let n = if args.is_empty() {
        0.0
    } else {
        match vm.to_numeric_v(&args[0])? {
            Val::Number(x) => x,
            Val::SmallBigInt(n) => n as f64,
            Val::BigInt(b) => b.to_f64(),
            _ => unreachable!(),
        }
    };
    match nt {
        None => Ok(Val::Number(n)),
        Some(_) => {
            let proto = proto_from(vm, nt, vm.realm.number_proto)?;
            Ok(Val::Object(vm.heap.alloc(Object::new(Some(proto), ObjectKind::NumberBox(n)))))
        }
    }
}

// ---------------------------------------------------------------------------
// BigInt

fn install_bigint(vm: &mut Vm, realm: crate::vm::Realm) {
    let p = realm.bigint_proto;
    let c = make_native(vm, "BigInt", 1, bigint_ctor, false);
    vm.heap.insert_prop(c, Rc::from("prototype"), Property::frozen(Val::Object(p)));
    vm.define_hidden_v(p, "constructor", Val::Object(c));
    let g = vm.global;
    vm.define_hidden_v(g, "BigInt", Val::Object(c));
    method(vm, c, "asIntN", 2, bigint_as_int_n);
    method(vm, c, "asUintN", 2, bigint_as_uint_n);
    method(vm, p, "toString", 0, bigint_to_string);
    method(vm, p, "toLocaleString", 0, bigint_to_string);
    method(vm, p, "valueOf", 0, bigint_value_of);
    let tag_sym = realm.sym_to_string_tag;
    vm.heap.get_mut(p).insert_sym(
        tag_sym,
        Property { slot: Slot::Data(Val::str("BigInt")), enumerable: false, writable: false, configurable: true },
    );
}

fn bigint_ctor(vm: &mut Vm, _this: Val, args: &[Val], nt: Option<ObjRef>) -> R {
    if nt.is_some() {
        return Err(vm.type_error_v("BigInt is not a constructor"));
    }
    let prim = vm.to_primitive_v(&arg(args, 0), Hint::Number)?;
    match prim {
        Val::Number(n) => crate::bigint::BigInt::from_f64_exact(n)
            .map(Val::from_bigint)
            .map_err(|m| vm.range_error_v(m)),
        _ => vm.to_bigint_v(&prim).map(Val::from_bigint_rc),
    }
}

fn this_bigint(vm: &mut Vm, this: &Val) -> Result<Rc<crate::bigint::BigInt>, Val> {
    match this {
        Val::SmallBigInt(n) => Ok(Rc::new(crate::bigint::BigInt::from_i64(*n))),
        Val::BigInt(b) => Ok(Rc::clone(b)),
        Val::Object(o) => match &vm.heap.get(*o).kind {
            ObjectKind::BigIntBox(b) => Ok(Rc::clone(b)),
            _ => Err(vm.type_error_v("BigInt.prototype method requires a BigInt")),
        },
        _ => Err(vm.type_error_v("BigInt.prototype method requires a BigInt")),
    }
}

fn bigint_to_string(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let radix = if arg(args, 0).is_undefined() {
        10
    } else {
        let r = vm.to_number_v(&arg(args, 0))?.trunc();
        if !(2.0..=36.0).contains(&r) {
            return Err(vm.range_error_v("toString() radix must be between 2 and 36"));
        }
        r as u32
    };
    if let Val::SmallBigInt(n) = this {
        if radix == 10 {
            return Ok(Val::String(Rc::from(n.to_string())));
        }
        return Ok(Val::String(Rc::from(crate::bigint::BigInt::from_i64(n).to_radix_string(radix))));
    }
    let b = this_bigint(vm, &this)?;
    Ok(Val::String(Rc::from(b.to_radix_string(radix))))
}

fn bigint_value_of(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    if let Val::SmallBigInt(n) = this {
        return Ok(Val::SmallBigInt(n));
    }
    Ok(Val::from_bigint_rc(this_bigint(vm, &this)?))
}

fn bigint_bit_index(vm: &mut Vm, v: &Val) -> Result<usize, Val> {
    let n = vm.to_number_v(v)?;
    if n.is_nan() || n == 0.0 {
        return Ok(0);
    }
    if n < 0.0 || !n.is_finite() || n > (crate::bigint::MAX_BIGINT_BITS as f64) {
        return Err(vm.range_error_v("Invalid bit width for BigInt.asIntN / asUintN"));
    }
    Ok(n.trunc() as usize)
}

fn bigint_as_int_n(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let bits = bigint_bit_index(vm, &arg(args, 0))?;
    let b = vm.to_bigint_v(&arg(args, 1))?;
    Ok(Val::from_bigint(b.as_int_n(bits)))
}

fn bigint_as_uint_n(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let bits = bigint_bit_index(vm, &arg(args, 0))?;
    let b = vm.to_bigint_v(&arg(args, 1))?;
    Ok(Val::from_bigint(b.as_uint_n(bits)))
}

fn number_is_integer(_vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    Ok(Val::Bool(matches!(arg(args, 0), Val::Number(n) if n.is_finite() && n.fract() == 0.0)))
}

fn number_is_safe_integer(_vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    Ok(Val::Bool(matches!(arg(args, 0), Val::Number(n) if n.is_finite() && n.fract() == 0.0 && n.abs() <= 9007199254740991.0)))
}

fn number_is_finite(_vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    Ok(Val::Bool(matches!(arg(args, 0), Val::Number(n) if n.is_finite())))
}

fn number_is_nan(_vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    Ok(Val::Bool(matches!(arg(args, 0), Val::Number(n) if n.is_nan())))
}

fn number_to_string_m(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let x = this_number(vm, &this)?;
    let radix = match arg(args, 0) {
        Val::Undefined => 10.0,
        v => to_integer_or_infinity(vm.to_number_v(&v)?),
    };
    if !(2.0..=36.0).contains(&radix) {
        return Err(vm.range_error_v("toString() radix must be between 2 and 36"));
    }
    let s = if radix == 10.0 { number_to_string(x) } else { number_to_string_radix(x, radix as u32) };
    Ok(Val::String(Rc::from(s)))
}

fn number_to_fixed(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let x = this_number(vm, &this)?;
    let d = pos_arg(vm, args, 0)?;
    if !(0.0..=100.0).contains(&d) {
        return Err(vm.range_error_v("toFixed() digits argument must be between 0 and 100"));
    }
    if !x.is_finite() || x.abs() >= 1e21 {
        return Ok(Val::String(Rc::from(number_to_string(x))));
    }
    let x = if x == 0.0 { 0.0 } else { x };
    Ok(Val::String(Rc::from(format!("{:.*}", d as usize, x))))
}

/// Rust's `{:e}` output (`1.5e3`, `2e-7`) in JavaScript's form (`1.5e+3`, `2e-7`).
fn js_exponent(s: String) -> String {
    match s.split_once('e') {
        Some((m, e)) if !e.starts_with('-') => format!("{m}e+{e}"),
        _ => s,
    }
}

fn number_to_exponential(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let x = this_number(vm, &this)?;
    let fd = arg(args, 0);
    let digits = if fd.is_undefined() { None } else { Some(to_integer_or_infinity(vm.to_number_v(&fd)?)) };
    if !x.is_finite() {
        return Ok(Val::String(Rc::from(number_to_string(x))));
    }
    if let Some(d) = digits
        && !(0.0..=100.0).contains(&d)
    {
        return Err(vm.range_error_v("toExponential() argument must be between 0 and 100"));
    }
    let x = if x == 0.0 { 0.0 } else { x };
    let s = match digits {
        Some(d) => format!("{:.*e}", d as usize, x),
        None => format!("{x:e}"),
    };
    Ok(Val::String(Rc::from(js_exponent(s))))
}

fn number_to_precision(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let x = this_number(vm, &this)?;
    let pv = arg(args, 0);
    if pv.is_undefined() {
        return Ok(Val::String(Rc::from(number_to_string(x))));
    }
    let p = to_integer_or_infinity(vm.to_number_v(&pv)?);
    if !x.is_finite() {
        return Ok(Val::String(Rc::from(number_to_string(x))));
    }
    if !(1.0..=100.0).contains(&p) {
        return Err(vm.range_error_v("toPrecision() argument must be between 1 and 100"));
    }
    let p = p as usize;
    let x = if x == 0.0 { 0.0 } else { x };
    // Exponent of the value once rounded to `p` significant digits.
    let sci = format!("{:.*e}", p - 1, x);
    let e: i32 = sci.split_once('e').and_then(|(_, e)| e.parse().ok()).unwrap_or(0);
    let out = if e < -6 || e >= p as i32 {
        js_exponent(sci)
    } else {
        format!("{:.*}", (p as i32 - 1 - e).max(0) as usize, x)
    };
    Ok(Val::String(Rc::from(out)))
}

fn number_value_of(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    Ok(Val::Number(this_number(vm, &this)?))
}

fn install_boolean(vm: &mut Vm, realm: crate::vm::Realm) {
    let p = realm.boolean_proto;
    constructor(vm, "Boolean", 1, boolean_ctor, p);
    method(vm, p, "toString", 0, boolean_to_string);
    method(vm, p, "valueOf", 0, boolean_value_of);
}

fn this_bool(vm: &mut Vm, this: &Val) -> Result<bool, Val> {
    match this {
        Val::Bool(b) => Ok(*b),
        Val::Object(o) => match vm.heap.get(*o).kind {
            ObjectKind::BooleanBox(b) => Ok(b),
            _ => Err(vm.type_error_v("Boolean.prototype method requires that 'this' be a Boolean")),
        },
        _ => Err(vm.type_error_v("Boolean.prototype method requires that 'this' be a Boolean")),
    }
}

fn boolean_ctor(vm: &mut Vm, _this: Val, args: &[Val], nt: Option<ObjRef>) -> R {
    let b = arg(args, 0).truthy();
    match nt {
        None => Ok(Val::Bool(b)),
        Some(_) => {
            let proto = proto_from(vm, nt, vm.realm.boolean_proto)?;
            Ok(Val::Object(vm.heap.alloc(Object::new(Some(proto), ObjectKind::BooleanBox(b)))))
        }
    }
}

fn boolean_to_string(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    Ok(Val::str(if this_bool(vm, &this)? { "true" } else { "false" }))
}

fn boolean_value_of(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    Ok(Val::Bool(this_bool(vm, &this)?))
}

// ---------------------------------------------------------------------------
// Errors

fn install_errors(vm: &mut Vm, realm: crate::vm::Realm) {
    let list: [(&str, ObjRef, NativeFn); 6] = [
        ("Error", realm.error_proto, error_ctor),
        ("TypeError", realm.type_error_proto, type_error_ctor),
        ("RangeError", realm.range_error_proto, range_error_ctor),
        ("ReferenceError", realm.reference_error_proto, reference_error_ctor),
        ("SyntaxError", realm.syntax_error_proto, syntax_error_ctor),
        ("URIError", realm.uri_error_proto, uri_error_ctor),
    ];
    let mut base = None;
    for (name, proto, f) in list {
        let c = constructor(vm, name, 1, f, proto);
        vm.define_hidden_v(proto, "name", Val::str(name));
        vm.define_hidden_v(proto, "message", Val::str(""));
        match base {
            None => {
                method(vm, c, "isError", 1, error_static_is_error);
                base = Some(c);
            }
            // Subclass constructors inherit from Error.
            Some(b) => vm.heap.get_mut(c).proto = Some(b),
        }
    }
    method(vm, realm.error_proto, "toString", 0, error_to_string);
    // `stack` is formatted on first read from the frames captured at creation or throw.
    let get = make_native(vm, "get stack", 0, error_stack_get, false);
    let set = make_native(vm, "set stack", 1, error_stack_set, false);
    vm.heap.insert_prop(
        realm.error_proto,
        Rc::from("stack"),
        Property { slot: Slot::Accessor { get: Some(get), set: Some(set) }, enumerable: false, writable: true, configurable: true },
    );
}

fn error_static_is_error(_vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let v = arg(args, 0);
    let is_err = if let Val::Object(o) = v {
        matches!(_vm.heap.get(o).kind, ObjectKind::Error)
    } else {
        false
    };
    Ok(Val::Bool(is_err))
}

fn error_stack_get(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let Val::Object(o) = this else { return Ok(Val::Undefined) };
    Ok(vm.materialize_stack(o).unwrap_or(Val::Undefined))
}

fn error_stack_set(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    if let Val::Object(o) = this {
        vm.define_hidden_v(o, "stack", arg(args, 0));
    }
    Ok(Val::Undefined)
}

fn construct_error(vm: &mut Vm, args: &[Val], nt: Option<ObjRef>, default: ObjRef) -> R {
    let proto = proto_from(vm, nt, default)?;
    let o = vm.heap.alloc(Object::new(Some(proto), ObjectKind::Error));
    let msg = arg(args, 0);
    if !msg.is_undefined() {
        let m = vm.to_string_v(&msg)?;
        vm.define_hidden_v(o, "message", Val::String(m));
    }
    if let Val::Object(opts) = arg(args, 1)
        && vm.has_property_v(opts, "cause")?
    {
        let cause = vm.get_v(&Val::Object(opts), "cause")?;
        vm.define_hidden_v(o, "cause", cause);
    }
    vm.attach_stack(o);
    Ok(Val::Object(o))
}

fn error_ctor(vm: &mut Vm, _this: Val, args: &[Val], nt: Option<ObjRef>) -> R {
    let p = vm.realm.error_proto;
    construct_error(vm, args, nt, p)
}

fn type_error_ctor(vm: &mut Vm, _this: Val, args: &[Val], nt: Option<ObjRef>) -> R {
    let p = vm.realm.type_error_proto;
    construct_error(vm, args, nt, p)
}

fn range_error_ctor(vm: &mut Vm, _this: Val, args: &[Val], nt: Option<ObjRef>) -> R {
    let p = vm.realm.range_error_proto;
    construct_error(vm, args, nt, p)
}

fn reference_error_ctor(vm: &mut Vm, _this: Val, args: &[Val], nt: Option<ObjRef>) -> R {
    let p = vm.realm.reference_error_proto;
    construct_error(vm, args, nt, p)
}

fn syntax_error_ctor(vm: &mut Vm, _this: Val, args: &[Val], nt: Option<ObjRef>) -> R {
    let p = vm.realm.syntax_error_proto;
    construct_error(vm, args, nt, p)
}

fn uri_error_ctor(vm: &mut Vm, _this: Val, args: &[Val], nt: Option<ObjRef>) -> R {
    let p = vm.realm.uri_error_proto;
    construct_error(vm, args, nt, p)
}

fn error_to_string(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    if !matches!(this, Val::Object(_)) {
        return Err(vm.type_error_v("Error.prototype.toString called on non-object"));
    }
    let name = match vm.get_v(&this, "name")? {
        Val::Undefined => Rc::from("Error"),
        v => vm.to_string_v(&v)?,
    };
    let msg = match vm.get_v(&this, "message")? {
        Val::Undefined => Rc::from(""),
        v => vm.to_string_v(&v)?,
    };
    Ok(Val::String(Rc::from(match (name.is_empty(), msg.is_empty()) {
        (_, true) => name.to_string(),
        (true, false) => msg.to_string(),
        _ => format!("{name}: {msg}"),
    })))
}

// ---------------------------------------------------------------------------
// Math

fn install_math(vm: &mut Vm) {
    let m = new_plain(vm);
    let g = vm.global;
    vm.define_hidden_v(g, "Math", Val::Object(m));
    let consts = [
        ("PI", std::f64::consts::PI),
        ("E", std::f64::consts::E),
        ("LN2", std::f64::consts::LN_2),
        ("LN10", std::f64::consts::LN_10),
        ("LOG2E", std::f64::consts::LOG2_E),
        ("LOG10E", std::f64::consts::LOG10_E),
        ("SQRT2", std::f64::consts::SQRT_2),
        ("SQRT1_2", std::f64::consts::FRAC_1_SQRT_2),
    ];
    for (k, v) in consts {
        vm.heap.insert_prop(m, Rc::from(k), Property::frozen(Val::Number(v)));
    }
    let fns: &[(&str, u32, NativeFn)] = &[
        ("abs", 1, |vm, _, a, _| unary(vm, a, f64::abs)),
        ("floor", 1, |vm, _, a, _| unary(vm, a, f64::floor)),
        ("ceil", 1, |vm, _, a, _| unary(vm, a, f64::ceil)),
        ("round", 1, |vm, _, a, _| unary(vm, a, js_round)),
        ("trunc", 1, |vm, _, a, _| unary(vm, a, f64::trunc)),
        ("sign", 1, |vm, _, a, _| unary(vm, a, |x| if x.is_nan() || x == 0.0 { x } else { x.signum() })),
        ("sqrt", 1, |vm, _, a, _| unary(vm, a, f64::sqrt)),
        ("cbrt", 1, |vm, _, a, _| unary(vm, a, f64::cbrt)),
        ("exp", 1, |vm, _, a, _| unary(vm, a, f64::exp)),
        ("expm1", 1, |vm, _, a, _| unary(vm, a, f64::exp_m1)),
        ("log", 1, |vm, _, a, _| unary(vm, a, f64::ln)),
        ("log1p", 1, |vm, _, a, _| unary(vm, a, f64::ln_1p)),
        ("log2", 1, |vm, _, a, _| unary(vm, a, f64::log2)),
        ("log10", 1, |vm, _, a, _| unary(vm, a, f64::log10)),
        ("sin", 1, |vm, _, a, _| unary(vm, a, f64::sin)),
        ("cos", 1, |vm, _, a, _| unary(vm, a, f64::cos)),
        ("tan", 1, |vm, _, a, _| unary(vm, a, f64::tan)),
        ("asin", 1, |vm, _, a, _| unary(vm, a, f64::asin)),
        ("acos", 1, |vm, _, a, _| unary(vm, a, f64::acos)),
        ("atan", 1, |vm, _, a, _| unary(vm, a, f64::atan)),
        ("sinh", 1, |vm, _, a, _| unary(vm, a, f64::sinh)),
        ("cosh", 1, |vm, _, a, _| unary(vm, a, f64::cosh)),
        ("tanh", 1, |vm, _, a, _| unary(vm, a, f64::tanh)),
        ("asinh", 1, |vm, _, a, _| unary(vm, a, f64::asinh)),
        ("acosh", 1, |vm, _, a, _| unary(vm, a, f64::acosh)),
        ("atanh", 1, |vm, _, a, _| unary(vm, a, f64::atanh)),
        ("fround", 1, |vm, _, a, _| unary(vm, a, |x| x as f32 as f64)),
        ("clz32", 1, |vm, _, a, _| unary(vm, a, |x| to_uint32(x).leading_zeros() as f64)),
        ("atan2", 2, |vm, _, a, _| binary(vm, a, f64::atan2)),
        ("pow", 2, |vm, _, a, _| binary(vm, a, js_pow)),
        ("imul", 2, |vm, _, a, _| binary(vm, a, |x, y| to_int32(x).wrapping_mul(to_int32(y)) as f64)),
        ("max", 2, math_max),
        ("min", 2, math_min),
        ("hypot", 2, math_hypot),
        ("random", 0, math_random),
    ];
    for (name, len, f) in fns {
        method(vm, m, name, *len, *f);
    }
}

fn unary(vm: &mut Vm, args: &[Val], f: fn(f64) -> f64) -> R {
    let x = vm.to_number_v(&arg(args, 0))?;
    Ok(Val::Number(f(x)))
}

fn binary(vm: &mut Vm, args: &[Val], f: fn(f64, f64) -> f64) -> R {
    let x = vm.to_number_v(&arg(args, 0))?;
    let y = vm.to_number_v(&arg(args, 1))?;
    Ok(Val::Number(f(x, y)))
}

/// `Math.round`: halves round up, and results in (-0.5, 0] are -0.
fn js_round(x: f64) -> f64 {
    if !x.is_finite() || x.fract() == 0.0 {
        return x;
    }
    if (-0.5..0.0).contains(&x) {
        return -0.0;
    }
    let f = x.floor();
    if x - f >= 0.5 { f + 1.0 } else { f }
}

fn math_max(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let mut r = f64::NEG_INFINITY;
    let mut nan = false;
    for a in args {
        let x = vm.to_number_v(a)?;
        if x.is_nan() {
            nan = true;
        } else if x > r || (x == 0.0 && r == 0.0 && r.is_sign_negative()) {
            r = x;
        }
    }
    Ok(Val::Number(if nan { f64::NAN } else { r }))
}

fn math_min(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let mut r = f64::INFINITY;
    let mut nan = false;
    for a in args {
        let x = vm.to_number_v(a)?;
        if x.is_nan() {
            nan = true;
        } else if x < r || (x == 0.0 && r == 0.0 && x.is_sign_negative()) {
            r = x;
        }
    }
    Ok(Val::Number(if nan { f64::NAN } else { r }))
}

fn math_hypot(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let mut nums = Vec::with_capacity(args.len());
    for a in args {
        nums.push(vm.to_number_v(a)?);
    }
    if nums.iter().any(|x| x.is_infinite()) {
        return Ok(Val::Number(f64::INFINITY));
    }
    Ok(Val::Number(nums.iter().map(|x| x * x).sum::<f64>().sqrt()))
}

thread_local! {
    static RNG: Cell<u64> = Cell::new({
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0);
        t | 1
    });
}

/// xorshift64*: fast and good enough for `Math.random` (not for cryptography).
fn math_random(_vm: &mut Vm, _this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let r = RNG.with(|s| {
        let mut x = s.get();
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        s.set(x);
        x.wrapping_mul(0x2545F4914F6CDD1D)
    });
    Ok(Val::Number((r >> 11) as f64 / (1u64 << 53) as f64))
}

// ---------------------------------------------------------------------------
// JSON

fn install_json(vm: &mut Vm) {
    let j = new_plain(vm);
    let g = vm.global;
    vm.define_hidden_v(g, "JSON", Val::Object(j));
    method(vm, j, "stringify", 3, json_stringify);
    method(vm, j, "parse", 2, json_parse);
    let tag_sym = vm.realm.sym_to_string_tag;
    vm.heap.get_mut(j).insert_sym(
        tag_sym,
        Property { slot: Slot::Data(Val::str("JSON")), enumerable: false, writable: false, configurable: true },
    );
}

#[inline]
fn json_quote(s: &str, out: &mut String) {
    let bytes = s.as_bytes();
    if !bytes.iter().any(|&b| b == b'"' || b == b'\\' || b < 0x20) {
        out.push('"');
        out.push_str(s);
        out.push('"');
        return;
    }
    out.push('"');
    let mut last = 0usize;
    for (idx, &b) in bytes.iter().enumerate() {
        let esc = match b {
            b'"' => "\\\"",
            b'\\' => "\\\\",
            0x08 => "\\b",
            0x0C => "\\f",
            b'\n' => "\\n",
            b'\r' => "\\r",
            b'\t' => "\\t",
            0..=0x1F => {
                out.push_str(&s[last..idx]);
                let _ = std::fmt::Write::write_fmt(out, format_args!("\\u{b:04x}"));
                last = idx + 1;
                continue;
            }
            _ => continue,
        };
        out.push_str(&s[last..idx]);
        out.push_str(esc);
        last = idx + 1;
    }
    out.push_str(&s[last..]);
    out.push('"');
}

fn obj_has_own_to_json(vm: &Vm, id: ObjRef) -> bool {
    let obj = vm.heap.get(id);
    if obj.shape == DICT_SHAPE {
        obj.dict.as_ref().is_some_and(|d| d.get("toJSON").is_some())
    } else {
        vm.heap.shape(obj.shape).lookup("toJSON").is_some()
    }
}

fn has_custom_to_json(vm: &Vm, o: ObjRef, clean_builtin_protos: bool) -> bool {
    let obj_proto = vm.realm.object_proto;
    let arr_proto = vm.realm.array_proto;
    let mut cur = Some(o);
    let mut depth = 0usize;
    while let Some(id) = cur {
        if clean_builtin_protos && (id == obj_proto || id == arr_proto) {
            return false;
        }
        if depth > 16 {
            return true;
        }
        if obj_has_own_to_json(vm, id) {
            return true;
        }
        let obj = vm.heap.get(id);
        if matches!(obj.kind, ObjectKind::Proxy(_)) {
            return true;
        }
        cur = obj.proto;
        depth += 1;
    }
    false
}

struct JsonWriter {
    gap: String,
    stack: Vec<ObjRef>,
    /// ReplacerFunction: called as `replacer.call(holder, key, value)` for every property.
    replacer: Option<Val>,
    /// PropertyList from an array replacer: only these keys are serialised, in this order.
    props: Option<Vec<Rc<str>>>,
    /// True when Object.prototype and Array.prototype have no `toJSON` property at stringify start.
    clean_builtin_protos: bool,
    /// Deeply nested structures throw a RangeError instead of overflowing the native stack.
    guard: crate::stack::StackGuard,
}

impl JsonWriter {
    #[inline]
    fn write_primitive(vm: &mut Vm, v: &Val, out: &mut String) -> Result<Option<bool>, Val> {
        match v {
            Val::Null => out.push_str("null"),
            Val::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Val::Number(n) if n.is_finite() => write_number_to_string(*n, out),
            Val::Number(_) => out.push_str("null"),
            Val::SmallBigInt(_) | Val::BigInt(_) => {
                return Err(vm.type_error_v("Do not know how to serialize a BigInt"));
            }
            Val::String(s) => json_quote(s, out),
            Val::Rope(r) => json_quote(&r.flatten(), out),
            Val::Object(_) => return Ok(None),
            _ => return Ok(Some(false)),
        }
        Ok(Some(true))
    }

    #[inline]
    fn write_sep(&self, wrote_any: bool, inner: &str, out: &mut String) {
        if wrote_any {
            out.push(',');
        }
        if !self.gap.is_empty() {
            out.push('\n');
            out.push_str(inner);
        }
    }

    /// SerializeJSONProperty: `v` is `holder[key]`.
    fn write(&mut self, vm: &mut Vm, holder: &Val, key: &str, mut v: Val, indent: &str, out: &mut String) -> Result<bool, Val> {
        if self.guard.exceeded() {
            return Err(vm.range_error_v(crate::stack::STACK_EXCEEDED));
        }
        let wants_to_json = match v {
            Val::Object(o) => has_custom_to_json(vm, o, self.clean_builtin_protos),
            Val::SmallBigInt(_) | Val::BigInt(_) => true,
            _ => false,
        };
        if wants_to_json {
            let to_json = vm.get_v(&v, "toJSON")?;
            if vm.is_callable_v(&to_json) {
                v = vm.call_v(&to_json, v, &[Val::str(key)])?;
            }
        }
        if let Some(r) = self.replacer.clone() {
            v = vm.call_v(&r, holder.clone(), &[Val::str(key), v])?;
        }
        {
            if let Val::Object(o2) = v {
                match vm.heap.get(o2).kind {
                    ObjectKind::NumberBox(_) => v = Val::Number(vm.to_number_v(&v)?),
                    ObjectKind::BigIntBox(ref b) => v = Val::BigInt(Rc::clone(b)),
                    ObjectKind::StringBox(_) => v = Val::String(vm.to_string_v(&v)?),
                    ObjectKind::BooleanBox(b) => v = Val::Bool(b),
                    _ => {}
                }
            }
        }
        if let Some(res) = Self::write_primitive(vm, &v, out)? {
            return Ok(res);
        }
        let Val::Object(o) = v else { unreachable!() };
        if vm.is_callable_v(&v) {
            return Ok(false);
        }
        if self.stack.contains(&o) {
            return Err(vm.type_error_v("Converting circular structure to JSON"));
        }
        self.stack.push(o);
        let inner_owned;
        let inner: &str = if self.gap.is_empty() {
            ""
        } else {
            inner_owned = format!("{indent}{}", self.gap);
            &inner_owned
        };
        let is_array = match &vm.heap.get(o).kind {
            ObjectKind::Array(_) => true,
            ObjectKind::Proxy(_) => vm.is_array_v(&v)?,
            _ => false,
        };
        let plain = self.replacer.is_none() && self.props.is_none();
        out.push(if is_array { '[' } else { '{' });
        let mut wrote_any = false;
        if is_array {
            let n = length_of(vm, o)?;
            for i in 0..n {
                if (i & 63) == 0 {
                    vm.native_tick()?;
                }
                self.write_sep(i > 0, inner, out);
                wrote_any = true;
                let fast_item = match &vm.heap.get(o).kind {
                    ObjectKind::Array(el) => el.get(i).cloned(),
                    _ => None,
                };
                match fast_item {
                    Some(Val::Empty) | None => {
                        let k = i.to_string();
                        let item = vm.get_v(&v, &k)?;
                        if !self.write(vm, &v, &k, item, inner, out)? {
                            out.push_str("null");
                        }
                    }
                    Some(item @ (Val::Object(_) | Val::SmallBigInt(_) | Val::BigInt(_))) => {
                        let k = i.to_string();
                        if !self.write(vm, &v, &k, item, inner, out)? {
                            out.push_str("null");
                        }
                    }
                    Some(item) if !plain => {
                        let k = i.to_string();
                        if !self.write(vm, &v, &k, item, inner, out)? {
                            out.push_str("null");
                        }
                    }
                    Some(prim) => {
                        if matches!(Self::write_primitive(vm, &prim, out)?, Some(false)) {
                            out.push_str("null");
                        }
                    }
                }
            }
        } else {
            let shape_id = {
                let obj = vm.heap.get(o);
                if plain && matches!(obj.kind, ObjectKind::Ordinary) && obj.shape != DICT_SHAPE {
                    let s = vm.heap.shape(obj.shape);
                    let fast_shape = !s.entries.iter().any(|(k, a)| {
                        a.is_accessor || k.bytes().next().is_some_and(|b| b.is_ascii_digit())
                    });
                    if fast_shape { Some((obj.shape, s.entries.len())) } else { None }
                } else {
                    None
                }
            };
            if let Some((saved_shape, len)) = shape_id {
                for idx in 0..len {
                    let obj = vm.heap.get(o);
                    if obj.shape != saved_shape {
                        // Shape mutated mid-walk by nested `toJSON`; finish remaining keys safely.
                        let already: Vec<Rc<str>> =
                            vm.heap.shape(saved_shape).entries[..idx].iter().map(|(k, _)| Rc::clone(k)).collect();
                        for k in vm.own_keys(o, true) {
                            if already.contains(&k) {
                                continue;
                            }
                            let item = vm.get_v(&v, &k)?;
                            let revert = out.len();
                            self.write_sep(wrote_any, inner, out);
                            json_quote(&k, out);
                            out.push(':');
                            if !self.gap.is_empty() {
                                out.push(' ');
                            }
                            if self.write(vm, &v, &k, item, inner, out)? {
                                wrote_any = true;
                            } else {
                                out.truncate(revert);
                            }
                        }
                        break;
                    }
                    let (k, attrs) = {
                        let e = &vm.heap.shape(saved_shape).entries[idx];
                        if !e.1.enumerable {
                            continue;
                        }
                        (Rc::clone(&e.0), e.1)
                    };
                    if attrs.is_accessor {
                        let item = vm.get_v(&v, &k)?;
                        let revert = out.len();
                        self.write_sep(wrote_any, inner, out);
                        json_quote(&k, out);
                        out.push(':');
                        if !self.gap.is_empty() {
                            out.push(' ');
                        }
                        if self.write(vm, &v, &k, item, inner, out)? {
                            wrote_any = true;
                        } else {
                            out.truncate(revert);
                        }
                        continue;
                    }
                    let Slot::Data(slot_val) = &vm.heap.get(o).slots[idx] else { continue };
                    match slot_val {
                        Val::Undefined | Val::Symbol(_) | Val::Empty => continue,
                        Val::Null | Val::Bool(_) | Val::Number(_) | Val::String(_) | Val::Rope(_) => {
                            let val = slot_val.clone();
                            self.write_sep(wrote_any, inner, out);
                            json_quote(&k, out);
                            out.push(':');
                            if !self.gap.is_empty() {
                                out.push(' ');
                            }
                            Self::write_primitive(vm, &val, out)?;
                            wrote_any = true;
                        }
                        Val::SmallBigInt(_) | Val::BigInt(_) => {
                            return Err(vm.type_error_v("Do not know how to serialize a BigInt"));
                        }
                        Val::Object(_) => {
                            let item = slot_val.clone();
                            let revert = out.len();
                            self.write_sep(wrote_any, inner, out);
                            json_quote(&k, out);
                            out.push(':');
                            if !self.gap.is_empty() {
                                out.push(' ');
                            }
                            if self.write(vm, &v, &k, item, inner, out)? {
                                wrote_any = true;
                            } else {
                                out.truncate(revert);
                            }
                        }
                    }
                }
            } else {
                let keys = match &self.props {
                    Some(p) => p.clone(),
                    None => vm.own_string_keys_trapped_v(o, true)?,
                };
                for k in keys {
                    let item = vm.get_v(&v, &k)?;
                    let revert = out.len();
                    self.write_sep(wrote_any, inner, out);
                    json_quote(&k, out);
                    out.push(':');
                    if !self.gap.is_empty() {
                        out.push(' ');
                    }
                    if self.write(vm, &v, &k, item, inner, out)? {
                        wrote_any = true;
                    } else {
                        out.truncate(revert);
                    }
                }
            }
        }
        self.stack.pop();
        if wrote_any && !self.gap.is_empty() {
            out.push('\n');
            out.push_str(indent);
        }
        out.push(if is_array { ']' } else { '}' });
        Ok(true)
    }
}

fn json_stringify(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let rep = arg(args, 1);
    let mut replacer = None;
    let mut props = None;
    if vm.is_callable_v(&rep) {
        replacer = Some(rep);
    } else if vm.is_array_v(&rep)? {
        let Val::Object(ro) = rep else { unreachable!() };
        let len = length_of(vm, ro)?;
        let mut list: Vec<Rc<str>> = Vec::new();
        for i in 0..len {
            let item = vm.get_v(&rep, &i.to_string())?;
            let key = match &item {
                Val::String(s) => Some(Rc::clone(s)),
                Val::Rope(r) => Some(r.flatten()),
                Val::Number(_) => Some(vm.to_string_v(&item)?),
                Val::Object(o) if matches!(vm.heap.get(*o).kind, ObjectKind::StringBox(_) | ObjectKind::NumberBox(_)) => {
                    Some(vm.to_string_v(&item)?)
                }
                _ => None,
            };
            if let Some(k) = key
                && !list.contains(&k)
            {
                list.push(k);
            }
        }
        props = Some(list);
    }
    let mut space = arg(args, 2);
    if let Val::Object(o) = space {
        match vm.heap.get(o).kind {
            ObjectKind::NumberBox(_) => space = Val::Number(vm.to_number_v(&space)?),
            ObjectKind::StringBox(_) => space = Val::String(vm.to_string_v(&space)?),
            _ => {}
        }
    }
    let gap = match space {
        Val::Number(n) => {
            let n = to_integer_or_infinity(n).clamp(0.0, 10.0);
            " ".repeat(n as usize)
        }
        Val::String(s) => s.chars().take(10).collect(),
        Val::Rope(r) => r.flatten().chars().take(10).collect(),
        _ => String::new(),
    };
    let value = arg(args, 0);
    let holder = if replacer.is_some() {
        let w = new_plain(vm);
        vm.define_v(w, Rc::from(""), value.clone());
        Val::Object(w)
    } else {
        Val::Undefined
    };
    let clean_builtin_protos = !has_custom_to_json(vm, vm.realm.object_proto, false)
        && !has_custom_to_json(vm, vm.realm.array_proto, false);
    let mut w = JsonWriter { gap, stack: Vec::new(), replacer, props, clean_builtin_protos, guard: crate::stack::StackGuard::new() };
    let mut out = String::with_capacity(1024);
    if w.write(vm, &holder, "", value, "", &mut out)? {
        Ok(Val::String(Rc::from(out)))
    } else {
        Ok(Val::Undefined)
    }
}

/// InternalizeJSONProperty(holder, name, reviver).
fn json_internalize(vm: &mut Vm, holder: &Val, name: Rc<str>, reviver: &Val, guard: &crate::stack::StackGuard) -> R {
    if guard.exceeded() {
        return Err(vm.range_error_v("Maximum call stack size exceeded"));
    }
    let val = vm.get_v(holder, &name)?;
    if let Val::Object(o) = val {
        let keys: Vec<Rc<str>> = if vm.is_array_v(&val)? {
            let len = length_of(vm, o)?;
            (0..len).map(|i| Rc::from(i.to_string())).collect()
        } else {
            vm.own_string_keys_trapped_v(o, true)?
        };
        for k in keys {
            vm.native_tick()?;
            let new_el = json_internalize(vm, &val, Rc::clone(&k), reviver, guard)?;
            let key_v = Val::String(Rc::clone(&k));
            if new_el.is_undefined() {
                vm.delete_key_v(o, &key_v)?;
            } else {
                let desc = new_plain(vm);
                vm.define_v(desc, Rc::from("value"), new_el);
                vm.define_v(desc, Rc::from("writable"), Val::Bool(true));
                vm.define_v(desc, Rc::from("enumerable"), Val::Bool(true));
                vm.define_v(desc, Rc::from("configurable"), Val::Bool(true));
                vm.define_own_property_v(o, &key_v, &Val::Object(desc))?;
            }
        }
    }
    vm.call_v(reviver, holder.clone(), &[Val::String(name), val])
}

struct JsonParser<'a> {
    s: &'a [u8],
    src: &'a str,
    i: usize,
    keys: FxHashMap<&'a str, Rc<str>>,
    key_stack: Vec<Rc<str>>,
    slot_stack: Vec<Slot>,
    guard: crate::stack::StackGuard,
}

impl<'a> JsonParser<'a> {
    #[inline]
    fn ws(&mut self) {
        while self.i < self.s.len() && matches!(self.s[self.i], b' ' | b'\t' | b'\n' | b'\r') {
            self.i += 1;
        }
    }

    fn fail(&self, vm: &mut Vm) -> Val {
        match self.src[self.i.min(self.src.len())..].chars().next() {
            Some(c) => vm.syntax_error_v(&format!("Unexpected token '{c}' in JSON at position {}", self.i)),
            None => vm.syntax_error_v("Unexpected end of JSON input"),
        }
    }

    fn value(&mut self, vm: &mut Vm) -> R {
        if self.guard.exceeded() {
            return Err(vm.range_error_v(crate::stack::STACK_EXCEEDED));
        }
        self.ws();
        let Some(&c) = self.s.get(self.i) else { return Err(self.fail(vm)) };
        match c {
            b'{' => {
                self.i += 1;
                self.ws();
                if self.s.get(self.i) == Some(&b'}') {
                    self.i += 1;
                    return Ok(Val::Object(new_plain(vm)));
                }
                let key_base = self.key_stack.len();
                let slot_base = self.slot_stack.len();
                let mut shape = ROOT_SHAPE;
                let mut fallback_obj: Option<ObjRef> = None;
                loop {
                    self.ws();
                    if self.s.get(self.i) != Some(&b'"') {
                        self.key_stack.truncate(key_base);
                        self.slot_stack.truncate(slot_base);
                        return Err(self.fail(vm));
                    }
                    let k = match self.string_key(vm) {
                        Ok(k) => k,
                        Err(e) => {
                            self.key_stack.truncate(key_base);
                            self.slot_stack.truncate(slot_base);
                            return Err(e);
                        }
                    };
                    self.ws();
                    if self.s.get(self.i) != Some(&b':') {
                        self.key_stack.truncate(key_base);
                        self.slot_stack.truncate(slot_base);
                        return Err(self.fail(vm));
                    }
                    self.i += 1;
                    let v = match self.value(vm) {
                        Ok(v) => v,
                        Err(e) => {
                            self.key_stack.truncate(key_base);
                            self.slot_stack.truncate(slot_base);
                            return Err(e);
                        }
                    };
                    if let Some(o) = fallback_obj {
                        vm.heap.insert_prop(o, k, Property::data(v));
                    } else if &*k == "__proto__" || shape == DICT_SHAPE {
                        let o = vm.heap.alloc_object_from_slice_drain(
                            Some(vm.realm.object_proto),
                            shape,
                            &mut self.slot_stack,
                            slot_base,
                        );
                        self.key_stack.truncate(key_base);
                        vm.heap.insert_prop(o, k, Property::data(v));
                        fallback_obj = Some(o);
                    } else if let Some(pos) = self.key_stack[key_base..].iter().position(|prev| *prev == k) {
                        self.slot_stack[slot_base + pos] = Slot::Data(v);
                    } else {
                        shape = vm.heap.transition_data_shape(shape, &k);
                        if shape == DICT_SHAPE {
                            let o = vm.heap.alloc(Object::new(Some(vm.realm.object_proto), ObjectKind::Ordinary));
                            for (pk, ps) in self.key_stack.drain(key_base..).zip(self.slot_stack.drain(slot_base..)) {
                                if let Slot::Data(pv) = ps {
                                    vm.heap.insert_prop(o, pk, Property::data(pv));
                                }
                            }
                            vm.heap.insert_prop(o, k, Property::data(v));
                            fallback_obj = Some(o);
                        } else {
                            self.key_stack.push(k);
                            self.slot_stack.push(Slot::Data(v));
                        }
                    }
                    self.ws();
                    match self.s.get(self.i) {
                        Some(b',') => self.i += 1,
                        Some(b'}') => {
                            self.i += 1;
                            self.key_stack.truncate(key_base);
                            return Ok(Val::Object(match fallback_obj {
                                Some(o) => o,
                                None => vm.heap.alloc_object_from_slice_drain(
                                    Some(vm.realm.object_proto),
                                    shape,
                                    &mut self.slot_stack,
                                    slot_base,
                                ),
                            }));
                        }
                        _ => {
                            self.key_stack.truncate(key_base);
                            self.slot_stack.truncate(slot_base);
                            return Err(self.fail(vm));
                        }
                    }
                }
            }
            b'[' => {
                self.i += 1;
                let mut items = Vec::new();
                self.ws();
                if self.s.get(self.i) == Some(&b']') {
                    self.i += 1;
                    return Ok(vm.new_array_v(items));
                }
                loop {
                    items.push(self.value(vm)?);
                    self.ws();
                    match self.s.get(self.i) {
                        Some(b',') => self.i += 1,
                        Some(b']') => {
                            self.i += 1;
                            return Ok(vm.new_array_v(items));
                        }
                        _ => return Err(self.fail(vm)),
                    }
                }
            }
            b'"' => Ok(Val::String(self.string(vm)?)),
            b't' if self.s[self.i..].starts_with(b"true") => {
                self.i += 4;
                Ok(Val::Bool(true))
            }
            b'f' if self.s[self.i..].starts_with(b"false") => {
                self.i += 5;
                Ok(Val::Bool(false))
            }
            b'n' if self.s[self.i..].starts_with(b"null") => {
                self.i += 4;
                Ok(Val::Null)
            }
            b'-' | b'0'..=b'9' => self.number(vm),
            _ => Err(self.fail(vm)),
        }
    }

    fn number(&mut self, vm: &mut Vm) -> R {
        let start = self.i;
        let neg = self.s[self.i] == b'-';
        if neg {
            self.i += 1;
        }
        let mut int_acc = 0u64;
        let mut int_len = 0usize;
        match self.s.get(self.i) {
            Some(b'0') => {
                self.i += 1;
                int_len = 1;
            }
            Some(b'1'..=b'9') => {
                let st = self.i;
                while self.i < self.s.len() && self.s[self.i].is_ascii_digit() {
                    if int_len < 15 {
                        int_acc = int_acc * 10 + (self.s[self.i] - b'0') as u64;
                    }
                    int_len += 1;
                    self.i += 1;
                }
                debug_assert_eq!(self.i - st, int_len);
            }
            _ => return Err(self.fail(vm)),
        }
        let next = self.s.get(self.i).copied();
        if int_len <= 15 && !matches!(next, Some(b'.' | b'e' | b'E')) {
            let v = int_acc as f64;
            return Ok(Val::Number(if neg { -v } else { v }));
        }
        let digits = |p: &mut Self| {
            let st = p.i;
            while p.i < p.s.len() && p.s[p.i].is_ascii_digit() {
                p.i += 1;
            }
            p.i - st
        };
        if next == Some(b'.') {
            self.i += 1;
            if digits(self) == 0 {
                return Err(self.fail(vm));
            }
        }
        if matches!(self.s.get(self.i), Some(b'e' | b'E')) {
            self.i += 1;
            if matches!(self.s.get(self.i), Some(b'+' | b'-')) {
                self.i += 1;
            }
            if digits(self) == 0 {
                return Err(self.fail(vm));
            }
        }
        Ok(Val::Number(self.src[start..self.i].parse().unwrap_or(f64::NAN)))
    }

    #[inline]
    fn scan_unescaped(&mut self) -> Result<&'a str, usize> {
        let start = self.i;
        let bytes = self.s;
        let mut p = start;
        while p < bytes.len() {
            let b = bytes[p];
            if b == b'"' {
                self.i = p + 1;
                return Ok(&self.src[start..p]);
            }
            if b == b'\\' || b < 0x20 {
                return Err(p);
            }
            p += 1;
        }
        Err(p)
    }

    fn string_key(&mut self, vm: &mut Vm) -> Result<Rc<str>, Val> {
        self.i += 1;
        let start = self.i;
        match self.scan_unescaped() {
            Ok(slice) => {
                if let Some(k) = self.keys.get(slice) {
                    return Ok(Rc::clone(k));
                }
                let rc: Rc<str> = Rc::from(slice);
                if self.keys.len() < 4096 {
                    self.keys.insert(slice, Rc::clone(&rc));
                }
                Ok(rc)
            }
            Err(p) => self.string_slow(vm, start, p),
        }
    }

    fn string(&mut self, vm: &mut Vm) -> Result<Rc<str>, Val> {
        self.i += 1;
        let start = self.i;
        match self.scan_unescaped() {
            Ok(slice) => {
                if slice.len() == 1 && slice.as_bytes()[0] < 128 {
                    Ok(Rc::clone(&vm.ascii_chars[slice.as_bytes()[0] as usize]))
                } else {
                    Ok(Rc::from(slice))
                }
            }
            Err(p) => self.string_slow(vm, start, p),
        }
    }

    fn string_slow(&mut self, vm: &mut Vm, start: usize, prefix_end: usize) -> Result<Rc<str>, Val> {
        let mut u: Vec<u16> = self.src[start..prefix_end].encode_utf16().collect();
        self.i = prefix_end;
        loop {
            let Some(&c) = self.s.get(self.i) else { return Err(self.fail(vm)) };
            match c {
                b'"' => {
                    self.i += 1;
                    return Ok(Rc::from(String::from_utf16_lossy(&u)));
                }
                b'\\' => {
                    self.i += 1;
                    let Some(&e) = self.s.get(self.i) else { return Err(self.fail(vm)) };
                    self.i += 1;
                    match e {
                        b'"' => u.push(0x22),
                        b'\\' => u.push(0x5C),
                        b'/' => u.push(0x2F),
                        b'b' => u.push(0x08),
                        b'f' => u.push(0x0C),
                        b'n' => u.push(0x0A),
                        b'r' => u.push(0x0D),
                        b't' => u.push(0x09),
                        b'u' => {
                            let hex = self.src.get(self.i..self.i + 4).and_then(|h| u16::from_str_radix(h, 16).ok());
                            match hex {
                                Some(h) => {
                                    u.push(h);
                                    self.i += 4;
                                }
                                None => return Err(self.fail(vm)),
                            }
                        }
                        _ => {
                            self.i -= 1;
                            return Err(self.fail(vm));
                        }
                    }
                }
                c if c < 0x20 => return Err(self.fail(vm)),
                _ => {
                    let ch = self.src[self.i..].chars().next().expect("char");
                    let mut buf = [0u16; 2];
                    u.extend_from_slice(ch.encode_utf16(&mut buf));
                    self.i += ch.len_utf8();
                }
            }
        }
    }
}

fn json_parse(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let text = vm.to_string_v(&arg(args, 0))?;
    let mut p = JsonParser {
        s: text.as_bytes(),
        src: &text,
        i: 0,
        keys: FxHashMap::default(),
        key_stack: Vec::with_capacity(16),
        slot_stack: Vec::with_capacity(16),
        guard: crate::stack::StackGuard::new(),
    };
    let v = p.value(vm)?;
    p.ws();
    if p.i < p.s.len() {
        return Err(p.fail(vm));
    }
    let reviver = arg(args, 1);
    if !vm.is_callable_v(&reviver) {
        return Ok(v);
    }
    let root = new_plain(vm);
    vm.define_v(root, Rc::from(""), v);
    json_internalize(vm, &Val::Object(root), Rc::from(""), &reviver, &crate::stack::StackGuard::new())
}

// ---------------------------------------------------------------------------
// console and globals

fn install_console(vm: &mut Vm) {
    let c = new_plain(vm);
    let g = vm.global;
    vm.define_hidden_v(g, "console", Val::Object(c));
    for name in ["log", "info", "warn", "error", "debug"] {
        method(vm, c, name, 0, console_log);
    }
}

fn console_log(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let parts: Vec<String> = args.iter().map(|a| vm.display_v(a)).collect();
    vm.console.push(parts.join(" "));
    Ok(Val::Undefined)
}

fn install_globals(vm: &mut Vm) {
    let g = vm.global;
    let eval_fn = make_native(vm, "eval", 1, global_eval, false);
    vm.realm.eval_fn = eval_fn;
    vm.define_hidden_v(g, "eval", Val::Object(eval_fn));
    method(vm, g, "parseInt", 2, global_parse_int);
    method(vm, g, "parseFloat", 1, global_parse_float);
    method(vm, g, "isNaN", 1, global_is_nan);
    method(vm, g, "isFinite", 1, global_is_finite);
    method(vm, g, "encodeURI", 1, global_encode_uri);
    method(vm, g, "decodeURI", 1, global_decode_uri);
    method(vm, g, "encodeURIComponent", 1, global_encode_uri_component);
    method(vm, g, "decodeURIComponent", 1, global_decode_uri_component);
}

fn global_eval(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let v = arg(args, 0);
    let Some(s) = v.flatten_str() else {
        return Ok(v);
    };
    vm.eval_script_v(&s)
}

fn is_uri_unescaped(b: u8, full_uri: bool) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(b, b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')')
        || (full_uri && matches!(b, b';' | b',' | b'/' | b'?' | b':' | b'@' | b'&' | b'=' | b'+' | b'$' | b'#'))
}

fn uri_encode(s: &str, full_uri: bool) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        let mut buf = [0u8; 4];
        let bytes = ch.encode_utf8(&mut buf).as_bytes();
        if bytes.len() == 1 && is_uri_unescaped(bytes[0], full_uri) {
            out.push(ch);
        } else {
            for &b in bytes {
                out.push('%');
                out.push(HEX[(b >> 4) as usize] as char);
                out.push(HEX[(b & 0xF) as usize] as char);
            }
        }
    }
    out
}

fn uri_decode(vm: &mut Vm, s: &str, reserve_uri: bool) -> Result<String, Val> {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    let hex_val = |b: u8| -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    };
    let read_pct = |pos: usize| -> Option<u8> {
        if pos + 2 >= bytes.len() || bytes[pos] != b'%' {
            return None;
        }
        Some((hex_val(bytes[pos + 1])? << 4) | hex_val(bytes[pos + 2])?)
    };
    while i < bytes.len() {
        if bytes[i] != b'%' {
            let ch = s[i..].chars().next().expect("utf8");
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        let Some(first) = read_pct(i) else {
            return Err(vm.uri_error_v("URI malformed"));
        };
        if first < 0x80 {
            if reserve_uri
                && matches!(first, b';' | b',' | b'/' | b'?' | b':' | b'@' | b'&' | b'=' | b'+' | b'$' | b'#')
            {
                out.push_str(&s[i..i + 3]);
            } else {
                out.push(first as char);
            }
            i += 3;
        } else {
            let seq_len = if first & 0xE0 == 0xC0 {
                2
            } else if first & 0xF0 == 0xE0 {
                3
            } else if first & 0xF8 == 0xF0 {
                4
            } else {
                return Err(vm.uri_error_v("URI malformed"));
            };
            let mut utf8 = [0u8; 4];
            utf8[0] = first;
            for (j, slot) in utf8.iter_mut().enumerate().take(seq_len).skip(1) {
                let Some(b) = read_pct(i + j * 3) else {
                    return Err(vm.uri_error_v("URI malformed"));
                };
                if b & 0xC0 != 0x80 {
                    return Err(vm.uri_error_v("URI malformed"));
                }
                *slot = b;
            }
            let Ok(piece) = std::str::from_utf8(&utf8[..seq_len]) else {
                return Err(vm.uri_error_v("URI malformed"));
            };
            out.push_str(piece);
            i += seq_len * 3;
        }
    }
    Ok(out)
}

fn global_encode_uri(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let s = vm.to_string_v(&arg(args, 0))?;
    Ok(Val::String(Rc::from(uri_encode(&s, true))))
}

fn global_decode_uri(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let s = vm.to_string_v(&arg(args, 0))?;
    Ok(Val::String(Rc::from(uri_decode(vm, &s, true)?)))
}

fn global_encode_uri_component(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let s = vm.to_string_v(&arg(args, 0))?;
    Ok(Val::String(Rc::from(uri_encode(&s, false))))
}

fn global_decode_uri_component(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let s = vm.to_string_v(&arg(args, 0))?;
    Ok(Val::String(Rc::from(uri_decode(vm, &s, false)?)))
}

fn global_parse_int(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let s = vm.to_string_v(&arg(args, 0))?;
    let radix = to_int32(vm.to_number_v(&arg(args, 1))?);
    Ok(Val::Number(parse_int(&s, radix)))
}

fn global_parse_float(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let s = vm.to_string_v(&arg(args, 0))?;
    Ok(Val::Number(parse_float(&s)))
}

fn global_is_nan(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    Ok(Val::Bool(vm.to_number_v(&arg(args, 0))?.is_nan()))
}

fn global_is_finite(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    Ok(Val::Bool(vm.to_number_v(&arg(args, 0))?.is_finite()))
}

/// Runs a regex search, turning a blown backtracking budget into a catchable error.
fn rx(
    vm: &mut Vm,
    re: &crate::regexp::CompiledRegExp,
    s: &Rc<str>,
    pos: usize,
) -> Result<Option<crate::regexp::MatchResult>, Val> {
    let enc = rx_encoded(vm, s, re.is_unicode());
    re.exec_encoded(&enc, pos).map_err(|_| vm.range_error_v("Maximum regular expression backtracking exceeded"))
}

/// The UTF-16 units of `s`, cached for the last string asked for.
fn units_cached(vm: &mut Vm, s: &Rc<str>) -> Rc<[u16]> {
    if let Some((k, u)) = &vm.utf16_units
        && Rc::ptr_eq(k, s)
    {
        return u.clone();
    }
    let u: Rc<[u16]> = s.encode_utf16().collect();
    vm.utf16_units = Some((s.clone(), u.clone()));
    u
}
