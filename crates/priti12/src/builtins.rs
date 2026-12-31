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
pub(crate) fn proto_from(vm: &mut Vm, nt: Option<ObjRef>, default: ObjRef) -> Result<ObjRef, Val> {
    let Some(n) = nt else { return Ok(default) };
    match vm.get_v(&Val::Object(n), "prototype")? {
        Val::Object(p) => Ok(p),
        _ => vm.intrinsic_in_realm_of(n, default),
    }
}

pub fn install(vm: &mut Vm) {
    let realm = vm.realm;
    let g = vm.global;
    vm.define_hidden_v(g, "globalThis", Val::Object(g));
    vm.heap.insert_prop(g, Rc::from("undefined"), Property::frozen(Val::Undefined));
    crate::intl::install_intl_hooks(vm);
    vm.heap.insert_prop(g, Rc::from("NaN"), Property::frozen(Val::Number(f64::NAN)));
    vm.heap.insert_prop(g, Rc::from("Infinity"), Property::frozen(Val::Number(f64::INFINITY)));

    install_object(vm, realm);
    install_function(vm, realm);
    install_array(vm, realm);
    install_string(vm, realm);
    install_number(vm, realm);
    install_bigint(vm, realm);
    install_boolean(vm, realm);
    regexp_builtins::install_regexp(vm, realm);
    install_promise(vm, realm);
    install_errors(vm, realm);
    install_math(vm);
    install_json(vm);
    install_console(vm);
    install_globals(vm);
    crate::collections::install(vm);
    crate::typed_array::install(vm);
    crate::temporal::install(vm);
    crate::shadow_realm::install(vm);
    crate::proxy::install(vm);
    crate::iterator_helpers::install(vm);
    crate::disposal::install(vm);
    crate::atomics::install(vm);
    function_ctor::install(vm);

    let it = realm.builtin_iterator_proto;
    method(vm, it, "next", 0, iterator_next);
    let sit = realm.string_iterator_proto;
    method(vm, sit, "next", 0, string_iterator_next);
    vm.heap.get_mut(sit).insert_sym(
        realm.sym_to_string_tag,
        Property { slot: Slot::Data(Val::str("String Iterator")), enumerable: false, writable: false, configurable: true },
    );
    let ait = realm.array_iterator_proto;
    method(vm, ait, "next", 0, array_iterator_next);
    if let Some(Property { slot: Slot::Data(Val::Object(f)), .. }) = vm.heap.get_prop(ait, "next") {
        vm.realm.array_iterator_next = f;
    }
    let tag = realm.sym_to_string_tag;
    vm.heap.get_mut(ait).insert_sym(
        tag,
        Property { slot: Slot::Data(Val::str("Array Iterator")), enumerable: false, writable: false, configurable: true },
    );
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
    method(vm, p, "toLocaleString", 0, object_to_locale_string);
    method(vm, p, "valueOf", 0, object_value_of);
}

/// GetPrototypeFromConstructor (§10.1.14): `newTarget.prototype` if it is an object,
/// else the intrinsic default.
fn proto_from_new_target(vm: &mut Vm, nt: ObjRef, default: ObjRef) -> Result<ObjRef, Val> {
    match vm.get_v(&Val::Object(nt), "prototype")? {
        Val::Object(p) => Ok(p),
        _ => vm.intrinsic_in_realm_of(nt, default),
    }
}

// Compared by address (fast paths), so it must keep a single address.
#[inline(never)]
fn object_ctor(vm: &mut Vm, _this: Val, args: &[Val], nt: Option<ObjRef>) -> R {
    // §20.1.1.1 step 1: a subclass (or Reflect.construct with another newTarget) gets an
    // ordinary object whose prototype comes from newTarget.
    if let Some(n) = nt
        && !matches!(vm.heap.get(n).kind, ObjectKind::Native { f, .. } if std::ptr::fn_addr_eq(f, object_ctor as NativeFn))
    {
        let proto = proto_from_new_target(vm, n, vm.realm.object_proto)?;
        return Ok(Val::Object(vm.heap.alloc(Object::new(Some(proto), ObjectKind::Ordinary))));
    }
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

/// EnumerableOwnProperties(O, value / key+value) (§7.3.23): the string keys are listed
/// once, and each one's descriptor is read again when its turn comes, so a getter that
/// deletes a later key or makes it non-enumerable leaves it out. A proxy sees
/// `ownKeys`, then `getOwnPropertyDescriptor` and `get` per key, in that order.
fn enumerable_own_values(vm: &mut Vm, o: ObjRef, entries: bool) -> Result<Vec<Val>, Val> {
    let ov = Val::Object(o);
    let mut out = Vec::new();
    let push = |vm: &mut Vm, out: &mut Vec<Val>, k: Rc<str>, v: Val| {
        out.push(if entries { vm.new_array_v(vec![Val::String(k), v]) } else { v });
    };
    if vm.heap.get(o).is_module_ns || vm.heap.get(o).deferred_ns {
        for k in vm.own_string_keys_trapped_v(o, true)? {
            let v = vm.get_v(&ov, &k)?;
            push(vm, &mut out, k, v);
        }
        return Ok(out);
    }
    if matches!(vm.heap.get(o).kind, ObjectKind::Proxy(_)) {
        for k in vm.own_all_keys_v(o)? {
            let Val::String(k) = k else { continue };
            let d = vm.get_own_property_descriptor_v(o, &Val::String(k.clone()))?;
            if d.is_undefined() || !vm.get_v(&d, "enumerable")?.truthy() {
                continue;
            }
            let v = vm.get_v(&ov, &k)?;
            push(vm, &mut out, k, v);
        }
        return Ok(out);
    }
    for k in vm.own_keys(o, false) {
        if !vm.get_own_property(o, &k).is_some_and(|p| p.enumerable) {
            continue;
        }
        let v = vm.get_v(&ov, &k)?;
        push(vm, &mut out, k, v);
    }
    Ok(out)
}

fn object_values(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object_v(&arg(args, 0))?;
    let out = enumerable_own_values(vm, o, false)?;
    Ok(vm.new_array_v(out))
}

fn object_entries(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object_v(&arg(args, 0))?;
    let out = enumerable_own_values(vm, o, true)?;
    Ok(vm.new_array_v(out))
}

fn object_assign(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let target = vm.to_object_v(&arg(args, 0))?;
    for src in args.iter().skip(1) {
        if src.is_nullish() {
            continue;
        }
        let s = vm.to_object_v(src)?;
        let from = Val::Object(s);
        let to = Val::Object(target);
        if matches!(vm.heap.get(s).kind, ObjectKind::Proxy(_)) {
            // OwnPropertyKeys through the trap, then [[GetOwnProperty]] per key, in the
            // trap's order (strings and symbols alike).
            for k in vm.own_all_keys_v(s)? {
                let d = vm.get_own_property_descriptor_v(s, &k)?;
                if d.is_undefined() || !vm.get_v(&d, "enumerable")?.truthy() {
                    continue;
                }
                let v = vm.get_elem_v(&from, &k)?;
                vm.set_elem_v(&to, &k, v, true)?;
            }
            continue;
        }
        for k in vm.own_string_keys_trapped_v(s, true)? {
            let v = vm.get_v(&from, &k)?;
            vm.set_v(&to, k, v, true)?;
        }
        // Symbol keys come after the string keys (OrdinaryOwnPropertyKeys); each one's
        // enumerability is read when it is reached, since a getter may change it.
        let syms = vm.heap.get(s).sym_keys();
        for sym in syms {
            let enumerable = vm.heap.get(s).get_sym(sym).is_some_and(|p| p.enumerable);
            if !enumerable {
                continue;
            }
            let k = Val::Symbol(sym);
            let v = vm.get_elem_v(&from, &k)?;
            vm.set_elem_v(&to, &k, v, true)?;
        }
    }
    Ok(Val::Object(target))
}

fn object_freeze(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let v = arg(args, 0);
    if let Val::Object(o) = v {
        // A module namespace refuses to make an export read-only, so freezing one with
        // exports throws; its [[DefineOwnProperty]] is the exotic one.
        if matches!(vm.heap.get(o).kind, ObjectKind::Proxy(_)) || vm.heap.get(o).is_module_ns {
            // SetIntegrityLevel(O, frozen) through the proxy's traps (§7.3.15).
            if !vm.prevent_extensions_obj_v(o)? {
                return Err(vm.type_error_v("Cannot freeze object"));
            }
            let keys = vm.own_all_keys_v(o)?;
            for k in keys {
                let cur = vm.get_own_property_descriptor_v(o, &k)?;
                let Val::Object(cd) = cur else { continue };
                let is_accessor = vm.get_own_property(cd, "get").is_some() || vm.get_own_property(cd, "set").is_some();
                let d = vm.new_object_v();
                let Val::Object(dobj) = d else { unreachable!() };
                vm.define_v(dobj, Rc::from("configurable"), Val::Bool(false));
                if !is_accessor {
                    vm.define_v(dobj, Rc::from("writable"), Val::Bool(false));
                }
                if !vm.define_own_property_v(o, &k, &d)? {
                    return Err(vm.type_error_v("Cannot freeze object"));
                }
            }
            return Ok(v);
        }
        if let ObjectKind::TypedArray { .. } = vm.heap.get(o).kind
            && vm.get_own_property(o, "0").is_some()
        {
            return Err(vm.type_error_v("Cannot freeze array buffer views with elements"));
        }
        vm.args_map_pull(o);
        vm.freeze_array_elements(o);
        vm.heap.freeze_props(o);
        vm.args_map_push(o);
    }
    Ok(v)
}

fn object_is_frozen(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let Val::Object(o) = arg(args, 0) else { return Ok(Val::Bool(true)) };
    if vm.heap.get(o).is_module_ns {
        // TestIntegrityLevel: every export reads as a writable data property (and an
        // uninitialized binding throws), so a namespace with exports is never frozen.
        let keys = vm.own_string_keys_trapped_v(o, true)?;
        return Ok(Val::Bool(keys.is_empty()));
    }
    if let ObjectKind::Array(el) = &vm.heap.get(o).kind
        && el.iter().any(|x| !matches!(x, Val::Empty))
    {
        return Ok(Val::Bool(false));
    }
    if vm.is_array_obj(o) && vm.heap.get_prop(o, "length").is_none_or(|p| p.writable) {
        return Ok(Val::Bool(false));
    }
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
    // §20.1.2.23: RequireObjectCoercible(O), then the prototype's type, then (objects only)
    // [[SetPrototypeOf]].
    let v = arg(args, 0);
    if v.is_nullish() {
        return Err(vm.type_error_v("Object.setPrototypeOf called on null or undefined"));
    }
    let proto = match arg(args, 1) {
        Val::Object(p) => Some(p),
        Val::Null => None,
        _ => return Err(vm.type_error_v("Object prototype may only be an Object or null")),
    };
    if let Val::Object(o) = v
        && !vm.set_proto_of_v(o, proto)?
    {
        return Err(vm.type_error_v("Could not set prototype of object"));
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
pub(crate) fn to_property_key_val(vm: &mut Vm, v: &Val) -> R {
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
    // ToPropertyKey runs before the descriptor is looked at (§20.1.2.4 step 2).
    let key = match arg(args, 1) {
        k @ (Val::Symbol(_) | Val::String(_)) => k,
        k => Val::String(vm.to_property_key_v(&k)?),
    };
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
    // §20.1.2.7 with AddEntriesFromIterable (§24.1.1.2): one entry is read fully before
    // the next step, and any abrupt completion while reading an entry closes the iterator.
    let iterable = arg(args, 0);
    if matches!(iterable, Val::Undefined | Val::Null) {
        return Err(vm.type_error_v("Object.fromEntries requires an iterable"));
    }
    let o = new_plain(vm);
    let it = vm.get_iterator_v(&iterable)?;
    while let Some(entry) = vm.iter_next_v(&it)? {
        let r = (|| -> Result<(), Val> {
            if !matches!(entry, Val::Object(_)) {
                return Err(vm.type_error_v("Iterator value is not an entry object"));
            }
            let k = vm.get_elem_v(&entry, &Val::Number(0.0))?;
            let v = vm.get_elem_v(&entry, &Val::Number(1.0))?;
            let key = property_key_val(vm, &k)?;
            match key {
                Val::Symbol(sym) => vm.heap.get_mut(o).insert_sym(sym, Property::data(v)),
                Val::String(k) => vm.define_v(o, k, v),
                _ => {}
            }
            Ok(())
        })();
        if let Err(e) = r {
            vm.iter_close_on_throw_v(&it);
            return Err(e);
        }
    }
    Ok(Val::Object(o))
}

fn has_own(vm: &mut Vm, o: ObjRef, key: &Val) -> Result<bool, Val> {
    // A namespace's [[GetOwnProperty]] reads the binding (a TDZ ReferenceError).
    if matches!(vm.heap.get(o).kind, ObjectKind::Proxy(_)) || vm.heap.get(o).is_module_ns {
        // HasOwnProperty goes through [[GetOwnProperty]], i.e. the proxy's trap.
        return Ok(!vm.get_own_property_descriptor_v(o, key)?.is_undefined());
    }
    if let Val::Symbol(sym) = key {
        return Ok(vm.heap.get(o).get_sym(*sym).is_some());
    }
    let key = vm.to_property_key_v(key)?;
    Ok(vm.get_own_property(o, &key).is_some())
}

/// ToPropertyKey as a value: a symbol stays a symbol, anything else becomes a string.
fn property_key_val(vm: &mut Vm, k: &Val) -> Result<Val, Val> {
    let k = vm.to_primitive_v(k, crate::vm::Hint::String)?;
    if matches!(k, Val::Symbol(_)) {
        return Ok(k);
    }
    Ok(Val::String(vm.to_property_key_v(&k)?))
}

fn object_has_own(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    // §20.1.3.2: ToPropertyKey(V) comes before ToObject(this value).
    let key = property_key_val(vm, &arg(args, 0))?;
    let o = vm.to_object_v(&this)?;
    Ok(Val::Bool(has_own(vm, o, &key)?))
}

fn object_has_own_static(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object_v(&arg(args, 0))?;
    let key = property_key_val(vm, &arg(args, 1))?;
    Ok(Val::Bool(has_own(vm, o, &key)?))
}

fn object_is_prototype_of(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let Val::Object(mut v) = arg(args, 0) else { return Ok(Val::Bool(false)) };
    let o = vm.to_object_v(&this)?;
    while let Some(p) = vm.get_proto_of_v(v)? {
        if p == o {
            return Ok(Val::Bool(true));
        }
        v = p;
    }
    Ok(Val::Bool(false))
}

fn object_prop_is_enumerable(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    // §20.1.3.4: ToPropertyKey(V), ToObject(this), then [[GetOwnProperty]].
    let key = property_key_val(vm, &arg(args, 0))?;
    let o = vm.to_object_v(&this)?;
    if matches!(vm.heap.get(o).kind, ObjectKind::Proxy(_)) || vm.heap.get(o).is_module_ns {
        let d = vm.get_own_property_descriptor_v(o, &key)?;
        if d.is_undefined() {
            return Ok(Val::Bool(false));
        }
        return Ok(Val::Bool(vm.get_v(&d, "enumerable")?.truthy()));
    }
    if let Val::Symbol(sym) = key {
        return Ok(Val::Bool(vm.heap.get(o).get_sym(sym).is_some_and(|p| p.enumerable)));
    }
    let key = vm.to_property_key_v(&key)?;
    Ok(Val::Bool(vm.get_own_property(o, &key).is_some_and(|p| p.enumerable)))
}

fn object_own_symbols(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object_v(&arg(args, 0))?;
    // GetOwnPropertyKeys(O, symbol): [[OwnPropertyKeys]] (a proxy's ownKeys trap) filtered.
    let syms = vm.own_all_keys_v(o)?.into_iter().filter(|k| matches!(k, Val::Symbol(_))).collect();
    Ok(vm.new_array_v(syms))
}

/// `Object.prototype.toString` (§20.1.3.6).
/// Object.prototype.toLocaleString (§20.1.3.5): `Invoke(this, "toString")`. The receiver
/// stays as given (a primitive is not boxed), so `"x".toLocaleString()` gives "x".
fn object_to_locale_string(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    if this.is_nullish() {
        return Err(vm.type_error_v("Object.prototype.toLocaleString called on null or undefined"));
    }
    let f = vm.get_v(&this, "toString")?;
    if !vm.is_callable_v(&f) {
        return Err(vm.type_error_v("toString is not a function"));
    }
    vm.call_v(&f, this, &[])
}

fn object_to_string(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let builtin = match &this {
        Val::Undefined | Val::Empty => return Ok(Val::str("[object Undefined]")),
        Val::Null => return Ok(Val::str("[object Null]")),
        Val::String(_) | Val::Rope(_) => "String",
        Val::Number(_) => "Number",
        Val::Bool(_) => "Boolean",
        Val::SmallBigInt(_) | Val::BigInt(_) | Val::Symbol(_) => "Object",
        Val::Object(o) => {
            let obj = vm.heap.get(*o);
            let is_proxy = matches!(obj.kind, ObjectKind::Proxy(_));
            let is_arguments = obj.is_arguments;
            let kind_tag = match &obj.kind {
                ObjectKind::Array(_) | ObjectKind::SparseArray(_) => "Array",
                ObjectKind::Error => "Error",
                ObjectKind::BooleanBox(_) => "Boolean",
                ObjectKind::NumberBox(_) => "Number",
                ObjectKind::StringBox(_) => "String",
                ObjectKind::RegExp(_) => "RegExp",
                ObjectKind::Date(_) => "Date",
                _ => "Object",
            };
            if is_arguments {
                "Arguments"
            } else if is_proxy && vm.is_array_v(&this)? {
                "Array"
            } else if kind_tag == "Object" && vm.is_callable_v(&this) {
                "Function"
            } else {
                kind_tag
            }
        }
    };
    let sym = vm.realm.sym_to_string_tag;
    let tag_val = vm.get_sym_v(&this, sym)?;
    if let Some(custom) = tag_val.flatten_str() {
        return Ok(Val::String(Rc::from(format!("[object {custom}]"))));
    }
    let tag = builtin;
    Ok(Val::String(Rc::from(format!("[object {tag}]"))))
}

fn object_value_of(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    Ok(Val::Object(vm.to_object_v(&this)?))
}

// ---------------------------------------------------------------------------
// Function

fn install_function(vm: &mut Vm, realm: crate::vm::Realm) {
    let p = realm.function_proto;
    let c = make_native(vm, "Function", 1, function_ctor::function_ctor, true);
    vm.heap.insert_prop(c, Rc::from("prototype"), Property::frozen(Val::Object(p)));
    vm.define_hidden_v(p, "constructor", Val::Object(c));
    let g = vm.global;
    vm.define_hidden_v(g, "Function", Val::Object(c));
    method(vm, p, "call", 1, function_call);
    method(vm, p, "apply", 2, function_apply);
    method(vm, p, "bind", 1, function_bind);
    method(vm, p, "toString", 0, function_to_string);
}

// Compared by address (fast paths), so it must keep a single address.
#[inline(never)]
pub(crate) fn function_call(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let rest = if args.is_empty() { &[][..] } else { &args[1..] };
    vm.call_v(&this, arg(args, 0), rest)
}

/// The elements of an array or array-like (`apply`, `Array.from`).
pub(crate) fn list_from_array_like(vm: &mut Vm, v: &Val) -> Result<Vec<Val>, Val> {
    match v {
        Val::Undefined | Val::Null => Ok(Vec::new()),
        Val::Object(o) => {
            if matches!(vm.heap.get(*o).kind, ObjectKind::Array(_)) {
                return Ok(vm.array_values_v(v));
            }
            if let Some(list) = vm.arguments_fast_list(*o) {
                return Ok(list);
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

// Compared by address (fast paths), so it must keep a single address.
#[inline(never)]
pub(crate) fn function_apply(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    if !vm.is_callable_v(&this) {
        return Err(vm.type_error_v("Function.prototype.apply was called on a non-function"));
    }
    let list = list_from_array_like(vm, &arg(args, 1))?;
    vm.call_v(&this, arg(args, 0), &list)
}

fn function_bind(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let Some(target) = this.as_object().filter(|_| vm.is_callable_v(&this)) else {
        return Err(vm.type_error_v("Bind must be called on a function"));
    };
    let bound_args: Vec<Val> = args.iter().skip(1).cloned().collect();
    // §20.2.3.2 steps 4-6: only an own `length` counts; ToIntegerOrInfinity of a Number.
    let to_len = |v: Val| match v {
        Val::Number(n) if n == f64::INFINITY => f64::INFINITY,
        Val::Number(n) if n.is_nan() => 0.0,
        Val::Number(n) => n.trunc(),
        _ => 0.0,
    };
    let t = vm.heap.get(target);
    let (target_len, name) = if t.shape == vm.realm.closure_shape
        && matches!(t.kind, ObjectKind::Closure { .. } | ObjectKind::Bound { .. })
    {
        // Fast path: `length` and `name` are still the two own data properties every
        // function starts with (slots 0 and 1 of the shared shape), so reading them runs no
        // code and needs no lookups.
        let slot = |i: usize| match &t.slots[i] {
            Slot::Data(v) => v.clone(),
            _ => Val::Undefined,
        };
        (to_len(slot(0)), slot(1))
    } else {
        let has_len = has_own(vm, target, &Val::str("length"))?;
        let target_len = if has_len { to_len(vm.get_v(&this, "length")?) } else { 0.0 };
        (target_len, vm.get_v(&this, "name")?)
    };
    thread_local! {
        static BOUND_PREFIX: Val = Val::str("bound ");
    }
    let prefix = BOUND_PREFIX.with(Val::clone);
    let name = if name.str_byte_len().is_some() { name } else { Val::str("") };
    // Keep the name as a rope: `f.bind().bind()...` must not copy an ever-growing string.
    let name = crate::value::concat_str_vals(prefix.clone(), name).unwrap_or(prefix);
    let len = (target_len - bound_args.len() as f64).max(0.0);
    let kind = ObjectKind::Bound { target, this: arg(args, 0), args: bound_args };
    // The same `length` then `name` (non-writable, non-enumerable, configurable) that
    // adding them one by one would give: the shared closure shape.
    let mut obj = Object::new(Some(vm.realm.function_proto), kind);
    obj.shape = vm.realm.closure_shape;
    obj.slots = vec![Slot::Data(Val::Number(len)), Slot::Data(name)];
    Ok(Val::Object(vm.heap.alloc(obj)))
}

/// Whether `s` is an IdentifierName (the NativeFunction form only allows a
/// PropertyName there).
fn is_identifier_name(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c == '$' || c == '_' || c.is_alphabetic() => {}
        _ => return false,
    }
    chars.all(|c| c == '$' || c == '_' || c.is_alphanumeric() || c == '\u{200c}' || c == '\u{200d}')
}

fn function_to_string(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    if !vm.is_callable_v(&this) {
        return Err(vm.type_error_v("Function.prototype.toString requires that 'this' be a Function"));
    }
    // §20.2.3.5: the source text of a function written in ECMAScript code, and the
    // NativeFunction form for everything else.
    if let Val::Object(o) = &this
        && let ObjectKind::Closure { code, .. } = &vm.heap.get(*o).kind
        && let Some(text) = code.source_slice()
    {
        return Ok(Val::String(Rc::from(text)));
    }
    let name = match &this {
        Val::Object(o) => match vm.heap.get_prop(*o, "name") {
            Some(Property { slot: Slot::Data(v), .. }) => v.flatten_str().unwrap_or_else(|| Rc::from("")),
            _ => Rc::from(""),
        },
        _ => Rc::from(""),
    };
    // NativeFunction: `get`/`set` then a PropertyName; keep only names that parse.
    let valid = |n: &str| is_identifier_name(n) || (n.starts_with('[') && n.ends_with(']'));
    let name: Rc<str> = match name.strip_prefix("get ").or_else(|| name.strip_prefix("set ")) {
        Some(rest) if valid(rest) => name,
        Some(_) => Rc::from(""),
        None if valid(&name) => name,
        None => Rc::from(""),
    };
    Ok(Val::String(Rc::from(format!("function {name}() {{ [native code] }}"))))
}

// ---------------------------------------------------------------------------
// Array

fn install_array(vm: &mut Vm, realm: crate::vm::Realm) {
    let p = realm.array_proto;
    let c = constructor(vm, "Array", 1, array_ctor, p);
    vm.realm.array_ctor = c;
    method(vm, c, "isArray", 1, array_is_array);
    method(vm, c, "of", 0, array_of);
    method(vm, c, "from", 1, array_from);
    method(vm, c, "fromAsync", 1, array_from_async::from_async);
    let sp = make_native(vm, "get [Symbol.species]", 0, species_identity, false);
    vm.define_sym_accessor(c, realm.sym_species, Some(sp), None, false);
    let methods: &[(&str, u32, NativeFn)] = &[
        ("push", 1, array_push),
        ("pop", 0, array_pop),
        ("shift", 0, array_shift),
        ("unshift", 1, array_unshift),
        ("join", 1, array_join),
        ("toString", 0, array_to_string),
        ("toLocaleString", 0, array_to_locale_string),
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
        ("copyWithin", 2, array_generic::copy_within),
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
    // Array.prototype[@@unscopables] (§23.1.3.41): a null-prototype object naming the
    // methods added after ES5, so `with (arr)` blocks keep resolving the outer bindings.
    let un = vm.heap.alloc(Object::new(None, ObjectKind::Ordinary));
    for name in [
        "at", "copyWithin", "entries", "fill", "find", "findIndex", "findLast", "findLastIndex", "flat", "flatMap",
        "includes", "keys", "toReversed", "toSorted", "toSpliced", "values",
    ] {
        vm.heap.insert_prop(un, Rc::from(name), Property::data(Val::Bool(true)));
    }
    let sym = realm.sym_unscopables;
    vm.heap.get_mut(p).insert_sym(
        sym,
        Property { slot: Slot::Data(Val::Object(un)), enumerable: false, writable: false, configurable: true },
    );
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
        // Present data element: the fast path. A hole (or an index past the current end,
        // after a callback shrank the array) falls through to [[HasProperty]]/[[Get]], which
        // sees accessor elements and indexed properties inherited from the prototype chain.
        if let Some(v) = el.get(i).filter(|v| !matches!(v, Val::Empty)) {
            return Ok(Some(v.clone()));
        }
    }
    vm.native_tick()?;
    let k = i.to_string();
    if vm.has_property_v(o, &k)? { Ok(Some(vm.get_v(&Val::Object(o), &k)?)) } else { Ok(None) }
}

/// A plain array the in-place fast paths may mutate directly: `length` writable, and
/// (when `grows`) extensible, and (when `no_holes`) no holes, since a hole may stand for
/// an accessor, a non-writable element or an inherited index that the spec's
/// Get/Set/DeletePropertyOrThrow steps must see.
fn simple_array(vm: &Vm, this: &Val, grows: bool, no_holes: bool) -> bool {
    let Val::Object(o) = this else { return false };
    let obj = vm.heap.get(*o);
    let ObjectKind::Array(el) = &obj.kind else { return false };
    if grows && (!obj.extensible || !array_generic::protos_index_free(vm, *o)) {
        return false;
    }
    if vm.heap.get_prop(*o, "length").is_some_and(|p| !p.writable) {
        return false;
    }
    !no_holes || !el.iter().any(|v| matches!(v, Val::Empty))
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

/// The `get [Symbol.species]` accessor shared by the built-in constructors: returns `this`.
/// Never inlined, so that every use of it as a function pointer has the one address that
/// `is_species_identity` compares against (small functions otherwise get a copy per
/// codegen unit).
#[inline(never)]
pub(crate) fn species_identity(_vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    Ok(this)
}

pub(crate) fn is_species_identity(vm: &Vm, f: ObjRef) -> bool {
    matches!(vm.heap.get(f).kind, ObjectKind::Native { f, .. } if f as usize == species_identity as NativeFn as usize)
}

/// ArraySpeciesCreate(o, len) (§10.4.2.3). `None` means the result is a plain %Array%,
/// which the caller builds directly (the common case, and what the spec does too when
/// `o` is not an array or its constructor is the intrinsic %Array%).
fn array_species_create(vm: &mut Vm, o: ObjRef, len: f64) -> Result<Option<ObjRef>, Val> {
    if !vm.is_array_v(&Val::Object(o))? {
        return Ok(None);
    }
    let mut c = match vm.inherited_data(&Val::Object(o), "constructor", 0) { Some(c) => c, None => vm.get_v(&Val::Object(o), "constructor")? };
    // Step 4: an %Array% from another realm counts as undefined, so the result is an
    // array of the current realm.
    if let Val::Object(co) = c
        && vm.is_constructor_v(&c)
    {
        let r = vm.heap.function_realm(co);
        if r != vm.current_realm() && vm.realm_record(r).is_some_and(|other| other.array_ctor == co) {
            c = Val::Undefined;
        }
    }
    if let Val::Object(co) = c {
        let sym = vm.realm.sym_species;
        // The intrinsic %Array% whose @@species is still the original native getter: the
        // getter would return %Array% itself, so this is exactly ArrayCreate(len).
        if co == vm.realm.array_ctor
            && let Some(Property { slot: Slot::Accessor { get: Some(g), .. }, .. }) = vm.heap.get(co).get_sym(sym)
            && is_species_identity(vm, *g)
        {
            return Ok(None);
        }
        c = vm.get_sym_v(&c, sym)?;
        if matches!(c, Val::Null) {
            c = Val::Undefined;
        }
    }
    match c {
        Val::Undefined => Ok(None),
        Val::Object(co) if co == vm.realm.array_ctor => Ok(None),
        _ if vm.is_constructor_v(&c) => match vm.construct_v(&c, &[Val::Number(len)])? {
            Val::Object(a) => Ok(Some(a)),
            _ => Err(vm.type_error_v("Array species constructor did not return an object")),
        },
        _ => Err(vm.type_error_v("object.constructor[Symbol.species] is not a constructor")),
    }
}

/// ArrayCreate(len) for the plain case, with the spec's RangeError above 2^32 - 1.
fn array_create_len(vm: &mut Vm, len: f64) -> Result<(), Val> {
    if len > 4294967295.0 {
        return Err(vm.range_error_v("Invalid array length"));
    }
    Ok(())
}

/// Set(o, "length", n, true).
fn set_length(vm: &mut Vm, o: ObjRef, n: f64) -> Result<(), Val> {
    vm.set_v(&Val::Object(o), Rc::from("length"), Val::Number(n), true)
}

fn array_ctor(vm: &mut Vm, _this: Val, args: &[Val], nt: Option<ObjRef>) -> R {
    // §23.1.1.1 step 2: the prototype comes from newTarget (subclasses, Reflect.construct).
    let proto = match nt {
        Some(n) if n != vm.realm.array_ctor => Some(proto_from_new_target(vm, n, vm.realm.array_proto)?),
        _ => None,
    };
    let a = if let [Val::Number(n)] = args {
        if *n < 0.0 || n.fract() != 0.0 || *n > 4294967295.0 {
            return Err(vm.range_error_v("Invalid array length"));
        }
        if *n as usize > crate::vm::MAX_DENSE_ELEMENTS {
            vm.new_sparse_array_v(*n as usize)
        } else {
            vm.new_array_v(vec![Val::Empty; *n as usize])
        }
    } else {
        vm.new_array_v(args.to_vec())
    };
    if let (Some(p), Val::Object(o)) = (proto, &a)
        && p != vm.realm.array_proto
    {
        vm.heap.set_proto(*o, Some(p));
    }
    Ok(a)
}

fn array_is_array(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    Ok(Val::Bool(vm.is_array_v(&arg(args, 0))?))
}

/// CreateDataPropertyOrThrow(o, key, v) (§7.3.7).
fn create_data_property_or_throw(vm: &mut Vm, o: ObjRef, key: &str, v: Val) -> Result<(), Val> {
    // Fast path: overwrite a present plain element, or append at the end of an extensible
    // array whose length is writable. Holes may hide an accessor or a non-writable element
    // in the property map, so they take [[DefineOwnProperty]].
    let fast = match (&vm.heap.get(o).kind, crate::numconv::array_index(key)) {
        (ObjectKind::Array(el), Some(i)) => {
            (i < el.len() && !matches!(el[i], Val::Empty))
                || (i == el.len() && vm.heap.get(o).extensible && vm.heap.get_prop(o, "length").is_none_or(|p| p.writable))
        }
        _ => false,
    };
    if fast && let Some(i) = crate::numconv::array_index(key) {
        if let ObjectKind::Array(el) = &mut vm.heap.get_mut(o).kind {
            if i == el.len() {
                el.push(v);
            } else {
                el[i] = v;
            }
        }
        return Ok(());
    }
    let desc = vm.new_object_v();
    if let Val::Object(d) = &desc {
        vm.define_v(*d, Rc::from("value"), v);
        vm.define_v(*d, Rc::from("writable"), Val::Bool(true));
        vm.define_v(*d, Rc::from("enumerable"), Val::Bool(true));
        vm.define_v(*d, Rc::from("configurable"), Val::Bool(true));
    }
    if !vm.define_own_property_v(o, &Val::String(Rc::from(key)), &desc)? {
        return Err(vm.type_error_v(&format!("Cannot define property {key}")));
    }
    Ok(())
}

/// Calls `iterator.return()` after an abrupt completion, ignoring what it does (§7.4.11).
fn iterator_close_on_throw(vm: &mut Vm, iter: &Val) {
    vm.iter_close_on_throw_v(iter);
}

fn is_intrinsic_array_ctor(vm: &Vm, c: &Val) -> bool {
    matches!(c, Val::Object(o) if *o == vm.realm.array_ctor)
}

/// `Array.of` (§23.1.2.3).
fn array_of(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    if is_intrinsic_array_ctor(vm, &this) || !vm.is_constructor_v(&this) {
        return Ok(vm.new_array_v(args.to_vec()));
    }
    let a = vm.construct_v(&this, &[Val::Number(args.len() as f64)])?;
    let Val::Object(ao) = a else { return Err(vm.type_error_v("Array.of: constructor did not return an object")) };
    for (k, v) in args.iter().enumerate() {
        create_data_property_or_throw(vm, ao, &k.to_string(), v.clone())?;
    }
    vm.set_v(&a, Rc::from("length"), Val::Number(args.len() as f64), true)?;
    Ok(a)
}

/// `Array.from` (§23.1.2.1).
fn array_from(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let items = arg(args, 0);
    let mapfn = arg(args, 1);
    let this_arg = arg(args, 2);
    let mapping = !mapfn.is_undefined();
    if mapping && !vm.is_callable_v(&mapfn) {
        return Err(vm.type_error_v("Array.from: when provided, the second argument must be a function"));
    }
    if items.is_nullish() {
        return Err(vm.type_error_v("Array.from requires an array-like or iterable object"));
    }
    let plain = is_intrinsic_array_ctor(vm, &this) || !vm.is_constructor_v(&this);
    let sym_it = vm.realm.sym_iterator;
    let using = vm.get_sym_v(&items, sym_it)?;
    if !using.is_nullish() {
        if !vm.is_callable_v(&using) {
            return Err(vm.type_error_v("Array.from: @@iterator is not a function"));
        }
        // Fast path: built-in containers and iterators collected into a plain array.
        let builtin_source = match &items {
            Val::String(_) | Val::Rope(_) => true,
            Val::Object(o) => {
                let obj = vm.heap.get(*o);
                matches!(obj.kind, ObjectKind::Array(_) | ObjectKind::Map(_) | ObjectKind::Set(_) | ObjectKind::Iterator(_))
                    && obj.get_sym(sym_it).is_none()
            }
            _ => false,
        };
        if plain && builtin_source && !mapping {
            let v = vm.iterate_to_vec_v(&items)?;
            return Ok(vm.new_array_v(v));
        }
        let a = if plain { vm.new_array_v(Vec::new()) } else { vm.construct_v(&this, &[])? };
        let Val::Object(ao) = a else { return Err(vm.type_error_v("Array.from: constructor did not return an object")) };
        let iter = vm.call_v(&using, items.clone(), &[])?;
        if !matches!(iter, Val::Object(_)) {
            return Err(vm.type_error_v("Result of the Symbol.iterator method is not an object"));
        }
        let next = vm.get_v(&iter, "next")?;
        let mut k = 0usize;
        loop {
            vm.native_tick()?;
            let res = vm.call_v(&next, iter.clone(), &[])?;
            if !matches!(res, Val::Object(_)) {
                return Err(vm.type_error_v("Iterator result is not an object"));
            }
            if vm.get_v(&res, "done")?.truthy() {
                vm.set_v(&a, Rc::from("length"), Val::Number(k as f64), true)?;
                return Ok(a);
            }
            let value = vm.get_v(&res, "value")?;
            let mapped = if mapping {
                match vm.call_v(&mapfn, this_arg.clone(), &[value, Val::Number(k as f64)]) {
                    Ok(v) => v,
                    Err(e) => {
                        iterator_close_on_throw(vm, &iter);
                        return Err(e);
                    }
                }
            } else {
                value
            };
            if let Err(e) = create_data_property_or_throw(vm, ao, &k.to_string(), mapped) {
                iterator_close_on_throw(vm, &iter);
                return Err(e);
            }
            k += 1;
        }
    }
    // Array-like path.
    let obj = vm.to_object_v(&items)?;
    let len = length_of(vm, obj)?;
    let a = if plain {
        if len > u32::MAX as usize {
            return Err(vm.range_error_v("Invalid array length"));
        }
        vm.new_array_v(Vec::with_capacity(len.min(crate::vm::CAPACITY_HINT_MAX)))
    } else {
        vm.construct_v(&this, &[Val::Number(len as f64)])?
    };
    let Val::Object(ao) = a else { return Err(vm.type_error_v("Array.from: constructor did not return an object")) };
    let src = Val::Object(obj);
    for k in 0..len {
        vm.native_tick()?;
        let key = k.to_string();
        let v = vm.get_v(&src, &key)?;
        let mapped = if mapping { vm.call_v(&mapfn, this_arg.clone(), &[v, Val::Number(k as f64)])? } else { v };
        create_data_property_or_throw(vm, ao, &key, mapped)?;
    }
    vm.set_v(&a, Rc::from("length"), Val::Number(len as f64), true)?;
    Ok(a)
}

fn array_push(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    if !simple_array(vm, &this, true, false) {
        return array_generic::push(vm, &this, args);
    }
    let o = array_mut(vm, &this)?;
    let el = elements(vm, o);
    el.extend_from_slice(args);
    Ok(Val::Number(el.len() as f64))
}

fn array_pop(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let last_is_hole = matches!(&this, Val::Object(o) if matches!(&vm.heap.get(*o).kind, ObjectKind::Array(el) if matches!(el.last(), Some(Val::Empty))));
    if last_is_hole || !simple_array(vm, &this, false, false) {
        return array_generic::pop(vm, &this);
    }
    let o = array_mut(vm, &this)?;
    let v = elements(vm, o).pop().unwrap_or(Val::Undefined);
    Ok(if matches!(v, Val::Empty) { Val::Undefined } else { v })
}

fn array_shift(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    if !simple_array(vm, &this, false, true) {
        return array_generic::shift(vm, &this);
    }
    array_shift_fast(vm, this, _args, None)
}

/// The in-place body, for a plain array (or `generic_mutator`'s private copy).
fn array_shift_fast(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = array_mut(vm, &this)?;
    let el = elements(vm, o);
    if el.is_empty() {
        return Ok(Val::Undefined);
    }
    let v = el.remove(0);
    Ok(if matches!(v, Val::Empty) { Val::Undefined } else { v })
}

fn array_unshift(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    if !simple_array(vm, &this, true, true) {
        return array_generic::unshift(vm, &this, args);
    }
    array_unshift_fast(vm, this, args, None)
}

/// The in-place body, for a plain array (or `generic_mutator`'s private copy).
fn array_unshift_fast(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = array_mut(vm, &this)?;
    let el = elements(vm, o);
    el.splice(0..0, args.iter().cloned());
    Ok(Val::Number(el.len() as f64))
}

fn join(vm: &mut Vm, o: ObjRef, n: usize, sep: &str) -> Result<String, Val> {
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
        if is_arr
            && let ObjectKind::Array(el) = &vm.heap.get(o).kind
            && el.get(i).is_some_and(|v| !matches!(v, Val::Empty))
        {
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
    // §23.1.3.18: ToObject, then LengthOfArrayLike, then ToString(separator).
    let o = vm.to_object_v(&this)?;
    let n = length_of(vm, o)?;
    let sep = match arg(args, 0) {
        Val::Undefined => Rc::from(","),
        v => vm.to_string_v(&v)?,
    };
    Ok(Val::String(Rc::from(join(vm, o, n, &sep)?)))
}

/// Array.prototype.toString (§23.1.3.36): calls the object's own `join` when it is
/// callable, and falls back to Object.prototype.toString otherwise.
fn array_to_string(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object_v(&this)?;
    let join_fn = vm.get_v(&Val::Object(o), "join")?;
    if vm.is_callable_v(&join_fn) {
        return vm.call_v(&join_fn, Val::Object(o), &[]);
    }
    object_to_string(vm, Val::Object(o), &[], None)
}

/// Array.prototype.toLocaleString (§23.1.3.32, with ECMA-402's locales and options
/// passed on): each element that is not null or undefined has its own
/// `toLocaleString` invoked; the results are joined with ",".
fn array_to_locale_string(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object_v(&this)?;
    let len = length_of(vm, o)?;
    // ECMA-402 §19.4.1: each element's toLocaleString gets exactly (locales, options).
    let pass = [arg(args, 0), arg(args, 1)];
    let mut out = String::new();
    for k in 0..len {
        if k > 0 {
            out.push(',');
        }
        let v = vm.get_v(&Val::Object(o), &k.to_string())?;
        if v.is_nullish() {
            continue;
        }
        let f = vm.get_v(&v, "toLocaleString")?;
        if !vm.is_callable_v(&f) {
            return Err(vm.type_error_v("toLocaleString is not a function"));
        }
        let r = vm.call_v(&f, v, &pass)?;
        out.push_str(&vm.to_string_v(&r)?);
    }
    Ok(Val::String(Rc::from(out)))
}

fn array_index_of(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object_v(&this)?;
    let n = length_of(vm, o)?;
    if n == 0 {
        return Ok(Val::Number(-1.0));
    }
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
    if n == 0 {
        return Ok(Val::Bool(false));
    }
    let start = rel_index(vm, &arg(args, 1), n, 0)?;
    let target = arg(args, 0);
    // includes uses [[Get]] for every index (holes read as undefined), never HasProperty.
    for i in start..n {
        let v = match &vm.heap.get(o).kind {
            ObjectKind::Array(el) if el.get(i).is_some_and(|v| !matches!(v, Val::Empty)) => el[i].clone(),
            _ => {
                vm.native_tick()?;
                vm.get_v(&Val::Object(o), &i.to_string())?
            }
        };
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

// Kept out of line: its 64-entry result buffer would otherwise sit in the frame of every
// array method on the callback-recursion path (e.g. `children.map(render)`).
#[inline(never)]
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
        // Results of one chunk, computed while the array is borrowed. A pooled buffer: a
        // fixed 64-entry array cost a fill and a 64-slot drop on every call, even for one
        // element.
        let mut local_out = vm.take_args_buf(n.min(64));
        let r = (|| {
            while i < n {
                vm.native_tick()?;
                let end = (i + 1024).min(n);
                while i < end {
                    let chunk_end = (i + 64).min(end);
                    let mut stateless_ok = false;
                    local_out.clear();
                    if let ObjectKind::Array(el) = &vm.heap.get(o).kind {
                        let avail_end = chunk_end.min(el.len());
                        if avail_end == chunk_end {
                            stateless_ok = true;
                            for item in &el[i..avail_end] {
                                if matches!(item, Val::Empty) {
                                    // A hole may be filled by an accessor or the prototype
                                    // chain: the per-element loop below does the full lookup.
                                    stateless_ok = false;
                                    break;
                                }
                                if let Some(res) = eval_stateless_elem(code, item) {
                                    local_out.push(res);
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
                    for (off, res) in local_out.drain(..).enumerate() {
                        if !visit(vm, i + off, Val::Undefined, res)? {
                            return Ok(false);
                        }
                    }
                    i = chunk_end;
                }
                while i < end {
                    if let Some(v) = elem(vm, o, i)? {
                        let r = call_pure_leaf_elem(vm, code, v, i, o)?;
                        if !visit(vm, i, Val::Undefined, r)? {
                            return Ok(false);
                        }
                    }
                    i += 1;
                }
            }
            Ok(true)
        })();
        vm.recycle_buf(local_out);
        r?;
        return Ok(());
    }
    for i in 0..n {
        if let Some(v) = elem(vm, o, i)? {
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
    o: ObjRef,
    n: usize,
    f: Val,
    this_arg: Val,
    need_elem: bool,
    mut visit: impl FnMut(&mut Vm, usize, Val, Val) -> Result<bool, Val>,
) -> Result<(), Val> {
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

/// ToObject(this), LengthOfArrayLike, then the IsCallable check: the order every
/// callback-taking Array method observes (§23.1.3).
fn obj_len_cb(vm: &mut Vm, this: &Val, args: &[Val]) -> Result<(ObjRef, usize, Val), Val> {
    let o = vm.to_object_v(this)?;
    let n = length_of(vm, o)?;
    let f = callback(vm, args)?;
    Ok((o, n, f))
}

fn array_map(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {

    let (o, n, f) = obj_len_cb(vm, &this, args)?;
    if let Some(a) = array_species_create(vm, o, n as f64)? {
        each(vm, o, n, f, arg(args, 1), false, |vm, i, _, r| {
            create_data_property_or_throw(vm, a, &i.to_string(), r)?;
            Ok(true)
        })?;
        return Ok(Val::Object(a));
    }
    array_create_len(vm, n as f64)?;
    vm.check_dense_len(n)?;
    let mut out = vec![Val::Empty; n];
    each(vm, o, n, f, arg(args, 1), false, |_, i, _, r| {
        out[i] = r;
        Ok(true)
    })?;
    Ok(vm.new_array_v(out))
}

fn array_for_each(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (o, n, f) = obj_len_cb(vm, &this, args)?;
    each(vm, o, n, f, arg(args, 1), false, |_, _, _, _| Ok(true))?;
    Ok(Val::Undefined)
}

fn array_filter(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (o, n, f) = obj_len_cb(vm, &this, args)?;
    let this_arg = arg(args, 1);
    if let Some(a) = array_species_create(vm, o, 0.0)? {
        let mut to = 0usize;
        each(vm, o, n, f, this_arg, true, |vm, _, v, r| {
            if r.truthy() {
                create_data_property_or_throw(vm, a, &to.to_string(), v)?;
                to += 1;
            }
            Ok(true)
        })?;
        return Ok(Val::Object(a));
    }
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
                    // Holes go to the full lookup below (accessors, inherited indices).
                    if matches!(item, Val::Empty) {
                        break;
                    }
                    {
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
            let opt_v = elem(vm, o, i)?;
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
    each(vm, o, n, f, this_arg, true, |_, _, v, r| {
        if r.truthy() {
            out.push(v);
        }
        Ok(true)
    })?;
    Ok(vm.new_array_v(out))
}

fn array_some(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let mut found = false;
    let (o, n, f) = obj_len_cb(vm, &this, args)?;
    each(vm, o, n, f, arg(args, 1), false, |_, _, _, r| {
        found = r.truthy();
        Ok(!found)
    })?;
    Ok(Val::Bool(found))
}

fn array_every(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let mut all = true;
    let (o, n, f) = obj_len_cb(vm, &this, args)?;
    each(vm, o, n, f, arg(args, 1), false, |_, _, _, r| {
        all = r.truthy();
        Ok(all)
    })?;
    Ok(Val::Bool(all))
}

/// `find` family: visits holes too, front to back or back to front.
fn find(vm: &mut Vm, this: &Val, args: &[Val], reverse: bool) -> Result<Option<(usize, Val)>, Val> {
    let (o, n, f) = obj_len_cb(vm, this, args)?;
    let this_arg = arg(args, 1);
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
    let (o, n, f) = obj_len_cb(vm, this, args)?;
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
                    if matches!(item, Val::Empty) {
                        break;
                    }
                    {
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
            let opt_v = elem(vm, o, i)?;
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
    if let Some(a) = array_species_create(vm, o, count as f64)? {
        let mut sink = Sink::Obj(a);
        let mut k = 0usize;
        for i in start..end.max(start) {
            if let Some(v) = elem(vm, o, i)? {
                sink.put(vm, k, v)?;
            }
            k += 1;
        }
        return sink.finish(vm, k);
    }
    array_create_len(vm, count as f64)?;
    vm.check_dense_len(count)?;
    if let ObjectKind::Array(el) = &vm.heap.get(o).kind {
        let end_clamped = end.max(start);
        let avail_end = end_clamped.min(el.len());
        if start >= avail_end || !el[start..avail_end].iter().any(|x| matches!(x, Val::Empty)) {
            let mut out = Vec::with_capacity(count.min(crate::vm::CAPACITY_HINT_MAX));
            if start < avail_end {
                out.extend_from_slice(&el[start..avail_end]);
            }
            if out.len() < count {
                out.resize(count, Val::Empty);
            }
            if avail_end == end_clamped {
                return Ok(vm.new_array_v(out));
            }
        }
    }
    let mut out = Vec::with_capacity(count.min(crate::vm::CAPACITY_HINT_MAX));
    for i in start..end.max(start) {
        out.push(elem(vm, o, i)?.unwrap_or(Val::Empty));
    }
    Ok(vm.new_array_v(out))
}

fn array_splice(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    if !simple_array(vm, &this, true, true) {
        return array_generic::splice(vm, &this, args);
    }
    array_splice_fast(vm, this, args, None)
}

/// The in-place body, for a plain array (or `generic_mutator`'s private copy).
fn array_splice_fast(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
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
    let species = array_species_create(vm, o, count as f64)?;
    // The species constructor ran user code: re-clamp against the current elements.
    let cur = elements(vm, o).len();
    let (start, count) = (start.min(cur), count.min(cur.saturating_sub(start.min(cur))));
    let removed: Vec<Val> = elements(vm, o).splice(start..start + count, items).collect();
    if let Some(a) = species {
        let mut sink = Sink::Obj(a);
        for (k, v) in removed.into_iter().enumerate() {
            if !matches!(v, Val::Empty) {
                sink.put(vm, k, v)?;
            }
        }
        return sink.finish(vm, count);
    }
    Ok(vm.new_array_v(removed))
}

/// Where an Array method writes its result: a fresh plain array (built as a vector), or
/// the object a species constructor returned (written with CreateDataPropertyOrThrow).
enum Sink {
    Vec(Vec<Val>),
    Obj(ObjRef),
}

impl Sink {
    fn new(vm: &mut Vm, o: ObjRef, len: f64) -> Result<Sink, Val> {
        Ok(match array_species_create(vm, o, len)? {
            Some(a) => Sink::Obj(a),
            None => {
                array_create_len(vm, len)?;
                Sink::Vec(Vec::new())
            }
        })
    }

    /// Writes `v` at index `i` (always `>=` every index written before).
    fn put(&mut self, vm: &mut Vm, i: usize, v: Val) -> Result<(), Val> {
        match self {
            Sink::Vec(out) => {
                if i >= MAX_DENSE {
                    return Err(vm.range_error_v("Invalid array length: too large for this engine"));
                }
                if out.len() < i {
                    out.resize(i, Val::Empty);
                }
                out.push(v);
                Ok(())
            }
            Sink::Obj(a) => create_data_property_or_throw(vm, *a, &i.to_string(), v),
        }
    }

    /// Finishes with Set(A, "length", n, true).
    fn finish(self, vm: &mut Vm, n: usize) -> R {
        match self {
            Sink::Vec(mut out) => {
                if n > MAX_DENSE {
                    let a = vm.new_array_v(out);
                    if let Val::Object(o) = a {
                        vm.make_sparse(o);
                        set_length(vm, o, n as f64)?;
                    }
                    return Ok(a);
                }
                out.resize(n, Val::Empty);
                Ok(vm.new_array_v(out))
            }
            Sink::Obj(a) => {
                set_length(vm, a, n as f64)?;
                Ok(Val::Object(a))
            }
        }
    }
}

const MAX_DENSE: usize = crate::vm::MAX_DENSE_ELEMENTS;
const MAX_SAFE_LEN: usize = 9007199254740991;

/// IsConcatSpreadable(o) (§23.1.3.2.1).
fn is_concat_spreadable(vm: &mut Vm, v: &Val) -> Result<bool, Val> {
    if !matches!(v, Val::Object(_)) {
        return Ok(false);
    }
    let sym = vm.realm.sym_is_concat_spreadable;
    let s = vm.get_sym_v(v, sym)?;
    if !s.is_undefined() {
        return Ok(s.truthy());
    }
    vm.is_array_v(v)
}

/// `Array.prototype.concat` (§23.1.3.2).
fn array_concat(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object_v(&this)?;
    let mut sink = Sink::new(vm, o, 0.0)?;
    let mut n = 0usize;
    let first = Val::Object(o);
    for e in std::iter::once(&first).chain(args.iter()) {
        if is_concat_spreadable(vm, e)? {
            let Val::Object(eo) = *e else { unreachable!() };
            let len = length_of(vm, eo)?;
            if n + len > MAX_SAFE_LEN {
                return Err(vm.type_error_v("Array.prototype.concat: result length exceeds 2^53 - 1"));
            }
            // Dense fast path: a plain array copied straight into a plain result.
            if let (Sink::Vec(out), ObjectKind::Array(el)) = (&mut sink, &vm.heap.get(eo).kind)
                && el.len() == len
                && !el.iter().any(|x| matches!(x, Val::Empty))
            {
                if out.len() < n {
                    out.resize(n, Val::Empty);
                }
                out.extend(el.iter().cloned());
                n += len;
                continue;
            }
            for k in 0..len {
                if let Some(v) = elem(vm, eo, k)? {
                    sink.put(vm, n, v)?;
                }
                n += 1;
            }
        } else {
            if n >= MAX_SAFE_LEN {
                return Err(vm.type_error_v("Array.prototype.concat: result length exceeds 2^53 - 1"));
            }
            sink.put(vm, n, e.clone())?;
            n += 1;
        }
    }
    sink.finish(vm, n)
}

/// DeletePropertyOrThrow(o, k) (§7.3.10).
fn delete_or_throw(vm: &mut Vm, o: ObjRef, k: usize) -> Result<(), Val> {
    if !vm.delete_key_v(o, &Val::String(Rc::from(k.to_string())))? {
        return Err(vm.type_error_v(&format!("Cannot delete property '{k}'")));
    }
    Ok(())
}

/// `Array.prototype.reverse` on anything but a plain array (§23.1.3.26).
fn generic_reverse(vm: &mut Vm, this: &Val) -> R {
    let o = vm.to_object_v(this)?;
    let len = length_of(vm, o)?;
    let middle = len / 2;
    let target = Val::Object(o);
    for lower in 0..middle {
        vm.native_tick()?;
        let upper = len - lower - 1;
        let (lk, uk) = (lower.to_string(), upper.to_string());
        let lower_exists = vm.has_property_v(o, &lk)?;
        let lower_val = if lower_exists { Some(vm.get_v(&target, &lk)?) } else { None };
        let upper_exists = vm.has_property_v(o, &uk)?;
        let upper_val = if upper_exists { Some(vm.get_v(&target, &uk)?) } else { None };
        match (lower_val, upper_val) {
            (Some(lv), Some(uv)) => {
                vm.set_v(&target, Rc::from(lk), uv, true)?;
                vm.set_v(&target, Rc::from(uk), lv, true)?;
            }
            (None, Some(uv)) => {
                vm.set_v(&target, Rc::from(lk), uv, true)?;
                delete_or_throw(vm, o, upper)?;
            }
            (Some(lv), None) => {
                delete_or_throw(vm, o, lower)?;
                vm.set_v(&target, Rc::from(uk), lv, true)?;
            }
            (None, None) => {}
        }
    }
    Ok(target)
}

fn array_reverse(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    if !simple_array(vm, &this, false, true) {
        return generic_reverse(vm, &this);
    }
    array_reverse_fast(vm, this, _args, None)
}

/// The in-place body, for a plain array (or `generic_mutator`'s private copy).
fn array_reverse_fast(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = array_mut(vm, &this)?;
    elements(vm, o).reverse();
    Ok(this)
}

fn read_dense_elements(vm: &mut Vm, o: ObjRef, n: usize) -> Result<Vec<Val>, Val> {
    vm.check_dense_len(n)?;
    if let ObjectKind::Array(el) = &vm.heap.get(o).kind
        && el.len() >= n
        && !el[..n].iter().any(|v| matches!(v, Val::Empty))
    {
        return Ok(el[..n].to_vec());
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
    if n as f64 > 4294967295.0 {
        return Err(vm.range_error_v("Invalid array length"));
    }
    vm.check_dense_len(n)?;
    // §23.1.3.33: element k of the result is Get(O, len - k - 1), read in that order.
    let mut out = Vec::with_capacity(n.min(crate::vm::CAPACITY_HINT_MAX));
    for k in 0..n {
        let from = n - k - 1;
        let v = match &vm.heap.get(o).kind {
            ObjectKind::Array(el) if el.get(from).is_some_and(|v| !matches!(v, Val::Empty)) => el[from].clone(),
            _ => {
                vm.native_tick()?;
                vm.get_v(&Val::Object(o), &from.to_string())?
            }
        };
        out.push(v);
    }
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
    if new_len > MAX_SAFE_LEN {
        return Err(vm.type_error_v("Array.prototype.toSpliced: result length exceeds 2^53 - 1"));
    }
    array_create_len(vm, new_len as f64)?;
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
    vm.check_dense_len(n)?;
    // Every index but the replaced one is read with [[Get]] (§23.1.3.39).
    let mut out = Vec::with_capacity(n.min(crate::vm::CAPACITY_HINT_MAX));
    for i in 0..n {
        out.push(if i == idx { val.clone() } else { elem(vm, o, i)?.unwrap_or(Val::Undefined) });
    }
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
pub(crate) fn merge_sort_with_cmp(vm: &mut Vm, mut src: Vec<Val>, cmp: &Val) -> Result<Vec<Val>, Val> {
    let n = src.len();
    if n <= 1 {
        return Ok(src);
    }
    let closure = vm.closure_parts(cmp, &Val::Undefined);
    // Fast path for idiomatic numeric comparators `(a, b) => a - b` and `(a, b) => b - a`
    // over dense numeric arrays: avoids millions of VM callback invocations while preserving
    // ECMA-262 stability and exact NaN / signed-zero ordering.
    if let Some((_, ref code, _, _)) = closure {
        let dir = code.numeric_comparator_sign();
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
    let cmp = arg(args, 0);
    if !cmp.is_undefined() && !vm.is_callable_v(&cmp) {
        return Err(vm.type_error_v("The comparison function must be either a function or undefined"));
    }
    // The fast path is only exact when holes cannot inherit values: an indexed property
    // on a prototype would be read by SortIndexedProperties.
    let fast = simple_array(vm, &this, false, false)
        && matches!(&this, Val::Object(o) if !vm.heap.has_index_props(*o)
            && (array_generic::protos_index_free(vm, *o) || simple_array(vm, &this, false, true)));
    if !fast {
        return array_generic::sort(vm, &this, &cmp);
    }
    let o = array_mut(vm, &this)?;
    // SortIndexedProperties reads every element before the comparator runs, so the
    // comparator sees (and may mutate) the array while the sorted list is private.
    let all: Vec<Val> = elements(vm, o).clone();
    let holes = all.iter().filter(|v| matches!(v, Val::Empty)).count();
    let present: Vec<Val> = all.into_iter().filter(|v| !matches!(v, Val::Empty)).collect();
    let mut sorted = array_generic::sort_values(vm, present, &cmp)?;
    sorted.extend(std::iter::repeat_n(Val::Empty, holes));
    let untouched = !vm.heap.has_index_props(o) && vm.heap.get(o).extensible;
    if untouched
        && let ObjectKind::Array(el) = &mut vm.heap.get_mut(o).kind
        && el.len() == sorted.len()
    {
        *el = sorted;
    } else {
        // The comparator resized the array: write back with Set, delete the rest.
        let len = length_of(vm, o)?;
        let target = Val::Object(o);
        let mut j = 0usize;
        for v in sorted.into_iter().filter(|v| !matches!(v, Val::Empty)) {
            vm.set_v(&target, Rc::from(j.to_string()), v, true)?;
            j += 1;
        }
        for k in j..len.max(j) {
            delete_or_throw(vm, o, k)?;
        }
    }
    Ok(this)
}

fn array_fill(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    if !simple_array(vm, &this, false, false) || matches!(&this, Val::Object(o) if vm.heap.has_index_props(*o)) {
        return array_generic::fill(vm, &this, args);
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
/// FlattenIntoArray (§23.1.3.13.1), with the recursion turned into an explicit stack so
/// deeply nested input cannot overflow the native stack.
fn flatten_into_array(
    vm: &mut Vm,
    sink: &mut Sink,
    source: ObjRef,
    source_len: usize,
    depth: f64,
    mapper: Option<(&Val, &Val)>,
) -> Result<usize, Val> {
    const MAX_FLAT_NESTING: usize = 100_000;
    let mut target = 0usize;
    // (source, its length, next index, depth for its elements, apply mapper)
    let mut work: Vec<(ObjRef, usize, usize, f64, bool)> = vec![(source, source_len, 0, depth, mapper.is_some())];
    while let Some(top) = work.last_mut() {
        let (src, len, idx, d, map) = *top;
        if idx >= len {
            work.pop();
            continue;
        }
        top.2 += 1;
        vm.native_tick()?;
        let Some(mut element) = elem(vm, src, idx)? else { continue };
        if map && let Some((f, this_arg)) = mapper {
            element = vm.call_v(f, this_arg.clone(), &[element, Val::Number(idx as f64), Val::Object(src)])?;
        }
        if d > 0.0 && vm.is_array_v(&element)? {
            let Val::Object(eo) = element else { unreachable!() };
            let elen = length_of(vm, eo)?;
            if work.len() >= MAX_FLAT_NESTING {
                return Err(vm.range_error_v(crate::stack::STACK_EXCEEDED));
            }
            let nd = if d == f64::INFINITY { d } else { d - 1.0 };
            work.push((eo, elen, 0, nd, false));
        } else {
            if target >= MAX_SAFE_LEN {
                return Err(vm.type_error_v("Array.prototype.flat: result length exceeds 2^53 - 1"));
            }
            sink.put(vm, target, element)?;
            target += 1;
        }
    }
    Ok(target)
}

fn array_flat(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object_v(&this)?;
    let n = length_of(vm, o)?;
    let depth = match arg(args, 0) {
        Val::Undefined => 1.0,
        v => to_integer_or_infinity(vm.to_number_v(&v)?).max(0.0),
    };
    let mut sink = Sink::new(vm, o, 0.0)?;
    let k = flatten_into_array(vm, &mut sink, o, n, depth, None)?;
    match sink {
        Sink::Vec(out) => Ok(vm.new_array_v(out)),
        Sink::Obj(a) => {
            let _ = k;
            Ok(Val::Object(a))
        }
    }
}

fn array_flat_map(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (o, n, f) = obj_len_cb(vm, &this, args)?;
    let this_arg = arg(args, 1);
    let mut sink = Sink::new(vm, o, 0.0)?;
    flatten_into_array(vm, &mut sink, o, n, 1.0, Some((&f, &this_arg)))?;
    match sink {
        Sink::Vec(out) => Ok(vm.new_array_v(out)),
        Sink::Obj(a) => Ok(Val::Object(a)),
    }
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
    let target = vm.to_object_v(&this)?;
    Ok(vm.new_iterator_v(IterState::Indexed { target, index: 0, mode: IndexedMode::Keys }))
}

fn array_values_iter(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let target = vm.to_object_v(&this)?;
    if !matches!(vm.heap.get(target).kind, ObjectKind::Array(_)) {
        return Ok(vm.new_iterator_v(IterState::Indexed { target, index: 0, mode: IndexedMode::Values }));
    }
    Ok(vm.new_iterator_v(IterState::Array { target, index: 0 }))
}

fn array_entries(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let target = vm.to_object_v(&this)?;
    Ok(vm.new_iterator_v(IterState::Indexed { target, index: 0, mode: IndexedMode::Entries }))
}

/// `%ArrayIteratorPrototype%.next` (§23.1.5.2.1): only for array iterators.
/// True when `next` is one of the engine's own `next` methods for an iterator of this
/// kind (generator or built-in iterator), so the iterator can be stepped internally.
pub(crate) fn is_builtin_next(vm: &Vm, next: &Val, generator: bool) -> bool {
    let Val::Object(f) = next else { return false };
    let ObjectKind::Native { f, .. } = vm.heap.get(*f).kind else { return false };
    if generator {
        std::ptr::fn_addr_eq(f, generator_next as NativeFn)
    } else {
        std::ptr::fn_addr_eq(f, iterator_next as NativeFn) || std::ptr::fn_addr_eq(f, array_iterator_next as NativeFn)
    }
}

// Compared by address (fast paths), so it must keep a single address.
#[inline(never)]
fn array_iterator_next(vm: &mut Vm, this: Val, args: &[Val], nt: Option<ObjRef>) -> R {
    let ok = matches!(
        &this,
        Val::Object(o) if matches!(vm.heap.get(*o).kind, ObjectKind::Iterator(IterState::Array { .. } | IterState::Indexed { .. }))
    );
    if !ok {
        return Err(vm.type_error_v("%ArrayIteratorPrototype%.next called on an object that is not an Array Iterator"));
    }
    iterator_next(vm, this, args, nt)
}

// Compared by address (fast paths), so it must keep a single address.
#[inline(never)]
/// %StringIteratorPrototype%.next (§22.1.5.1.1): only for string iterators.
fn string_iterator_next(vm: &mut Vm, this: Val, args: &[Val], nt: Option<ObjRef>) -> R {
    let ok = matches!(&this, Val::Object(o) if matches!(vm.heap.get(*o).kind, ObjectKind::Iterator(IterState::String { .. })));
    if !ok {
        return Err(vm.type_error_v("%StringIteratorPrototype%.next requires a String Iterator"));
    }
    iterator_next(vm, this, args, nt)
}

pub(crate) fn iterator_next(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let next = vm.iter_next_v(&this)?;
    let done = next.is_none();
    // `{ value, done }` built on the shared result shape: no key strings, no transitions.
    Ok(vm.make_iter_result_v(next.unwrap_or(Val::Undefined), done))
}

// ---------------------------------------------------------------------------
// String

fn install_string(vm: &mut Vm, realm: crate::vm::Realm) {
    let p = realm.string_proto;
    let c = constructor(vm, "String", 1, string_ctor, p);
    method(vm, c, "fromCharCode", 1, string_from_char_code);
    method(vm, c, "fromCodePoint", 1, string_from_code_point);
    method(vm, c, "raw", 1, string_raw);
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
        ("padStart", 1, string_pad_start),
        ("padEnd", 1, string_pad_end),
        ("concat", 1, string_concat),
        ("at", 1, string_at),
        ("replace", 2, string_replace),
        ("replaceAll", 2, string_replace_all),
        ("match", 1, string_match),
        ("matchAll", 1, string_match_all),
        ("search", 1, string_search),
        ("localeCompare", 1, string_locale_compare),
        ("normalize", 0, string_normalize),
        ("isWellFormed", 0, string_is_well_formed),
        ("toWellFormed", 0, string_to_well_formed),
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
    Ok(vm.str_unit_at(&s, i as usize).map(|u| vm.unit_string(u)).unwrap_or(Val::str("")))
}

fn string_char_code_at(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let s = this_str(vm, &this)?;
    let i = pos_arg(vm, args, 0)?;
    if i < 0.0 {
        return Ok(Val::Number(f64::NAN));
    }
    Ok(Val::Number(vm.str_unit_at(&s, i as usize).map(|u| u as f64).unwrap_or(f64::NAN)))
}

fn string_code_point_at(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let s = this_str(vm, &this)?;
    let i = pos_arg(vm, args, 0)?;
    if i < 0.0 {
        return Ok(Val::Undefined);
    }
    let i = i as usize;
    let Some(first) = vm.str_unit_at(&s, i) else { return Ok(Val::Undefined) };
    if (0xD800..0xDC00).contains(&first)
        && let Some(second) = vm.str_unit_at(&s, i + 1)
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
    let s_units = vm.str_units(&raw_s);
    if s_units.is_none() && raw_needle.is_ascii() {
        let from = pos_arg(vm, args, 1)?.clamp(0.0, raw_s.len() as f64) as usize;
        return Ok(Val::Number(
            raw_s[from..].find(&*raw_needle).map(|i| (from + i) as f64).unwrap_or(-1.0),
        ));
    }
    let s: Rc<[u16]> = match s_units {
        Some(u) => u,
        None => raw_s.encode_utf16().collect(),
    };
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

/// §22.1.3.{8,9,24}: `includes`/`startsWith`/`endsWith` reject RegExp-like search strings.
fn reject_regexp_arg(vm: &mut Vm, this: &Val, args: &[Val], name: &str) -> Result<(), Val> {
    if this.is_nullish() {
        return Err(vm.type_error_v(&format!("String.prototype.{name} called on null or undefined")));
    }
    if regexp_builtins::is_regexp(vm, &arg(args, 0))? {
        return Err(vm.type_error_v(&format!("First argument to String.prototype.{name} must not be a regular expression")));
    }
    Ok(())
}

fn string_includes(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    if this.is_nullish() {
        return Err(vm.type_error_v("String.prototype.includes called on null or undefined"));
    }
    let this = Val::String(vm.to_string_v(&this)?);
    reject_regexp_arg(vm, &this, args, "includes")?;
    let r = string_index_of(vm, this, args, None)?;
    Ok(Val::Bool(!matches!(r, Val::Number(n) if n < 0.0)))
}

fn string_starts_with(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let raw_s = this_str(vm, &this)?;
    reject_regexp_arg(vm, &this, args, "startsWith")?;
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
    reject_regexp_arg(vm, &this, args, "endsWith")?;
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
    let n = vm.str_len16(&s);
    let start = rel_index(vm, &arg(args, 0), n, 0)?;
    let end = rel_index(vm, &arg(args, 1), n, n)?;
    Ok(Val::String(vm.str_slice16(&s, start, end.max(start))))
}

fn string_substring(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let s = this_str(vm, &this)?;
    let n = vm.str_len16(&s) as f64;
    let a = pos_arg(vm, args, 0)?.clamp(0.0, n) as usize;
    let b = match arg(args, 1) {
        Val::Undefined => n as usize,
        v => to_integer_or_infinity(vm.to_number_v(&v)?).clamp(0.0, n) as usize,
    };
    Ok(Val::String(vm.str_slice16(&s, a.min(b), a.max(b))))
}

fn string_substr(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let s = this_str(vm, &this)?;
    let n = vm.str_len16(&s);
    let start = rel_index(vm, &arg(args, 0), n, 0)?;
    let len = match arg(args, 1) {
        Val::Undefined => n - start,
        v => to_integer_or_infinity(vm.to_number_v(&v)?).clamp(0.0, (n - start) as f64) as usize,
    };
    Ok(Val::String(vm.str_slice16(&s, start, start + len)))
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
    if matches!(sep, Val::Object(_)) {
        let sym = vm.realm.sym_split;
        let splitter = vm.get_sym_v(&sep, sym)?;
        if !splitter.is_nullish() {
            return vm.call_v(&splitter, sep, &[this, arg(args, 1)]);
        }
    }
    let s = vm.to_string_v(&this)?;
    let limit = match arg(args, 1) {
        Val::Undefined => u32::MAX as usize,
        v => to_uint32(vm.to_number_v(&v)?) as usize,
    };
    let mut out = Vec::new();
    // §22.1.3.23 step 6: ToString(separator) happens before the limit check.
    let sep_s = vm.to_string_v(&sep)?;
    if limit == 0 {
        return Ok(vm.new_array_v(out));
    }
    if sep.is_undefined() {
        return Ok(vm.new_array_v(vec![Val::String(s)]));
    }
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
    let n = vm.str_len16(&s) as f64;
    let k = pos_arg(vm, args, 0)?;
    let i = if k < 0.0 { n + k } else { k };
    if i < 0.0 || i >= n {
        return Ok(Val::Undefined);
    }
    Ok(vm.str_unit_at(&s, i as usize).map(|u| vm.unit_string(u)).unwrap_or(Val::Undefined))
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
    if matches!(search, Val::Object(_)) {
        if all {
            regexp_builtins::require_global_flag(vm, &search, "replaceAll")?;
        }
        let sym = vm.realm.sym_replace;
        let replacer = vm.get_sym_v(&search, sym)?;
        if !replacer.is_nullish() {
            if !vm.is_callable_v(&replacer) {
                return Err(vm.type_error_v("Symbol.replace method of the argument is not callable"));
            }
            return vm.call_v(&replacer, search, &[this, replacement]);
        }
    }
    let s = vm.to_string_v(&this)?;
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

fn string_match(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    string_regexp_method(vm, this, args, "match", vm.realm.sym_match, "")
}

fn string_match_all(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    string_regexp_method(vm, this, args, "matchAll", vm.realm.sym_match_all, "g")
}

fn string_search(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    string_regexp_method(vm, this, args, "search", vm.realm.sym_search, "")
}

/// `String.prototype.match`/`matchAll`/`search` (§22.1.3.13, .14, .23): delegate to the
/// argument's `Symbol.*` method, or wrap the argument in a new RegExp.
fn string_regexp_method(vm: &mut Vm, this: Val, args: &[Val], name: &str, sym: SymId, flags: &str) -> R {
    if this.is_nullish() {
        return Err(vm.type_error_v(&format!("String.prototype.{name} called on null or undefined")));
    }
    let a0 = arg(args, 0);
    if matches!(a0, Val::Object(_)) {
        if name == "matchAll" {
            regexp_builtins::require_global_flag(vm, &a0, name)?;
        }
        let method = vm.get_sym_v(&a0, sym)?;
        if !method.is_nullish() {
            if !vm.is_callable_v(&method) {
                return Err(vm.type_error_v(&format!("{name} method of the argument is not callable")));
            }
            return vm.call_v(&method, a0, &[this]);
        }
    }
    let s = vm.to_string_v(&this)?;
    regexp_builtins::string_regexp_invoke(vm, s, &a0, flags, sym)
}

// ---------------------------------------------------------------------------
// RegExp (see builtins/regexp_builtins.rs)

pub(crate) mod regexp_builtins;
pub(crate) use regexp_builtins::regexp_string_iter_step;

// ---------------------------------------------------------------------------
// Promise, queueMicrotask, and Generator.prototype

mod array_from_async;
mod array_generic;
mod math_sum_precise;
mod function_ctor;
mod promise_builtins;
pub(crate) use function_ctor::is_has_instance_native;
pub(crate) use array_from_async::{FaStep, FromAsyncSt, resume as from_async_resume};
use promise_builtins::install_promise;

// Compared by address (fast paths), so it must keep a single address.
#[inline(never)]
pub(crate) fn generator_next(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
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

/// AsyncGeneratorValidate then AsyncGeneratorEnqueue (§27.6.3.2-3): a `this` that is not an
/// async generator gives a promise rejected with a TypeError, never a thrown error.
fn async_generator_request(vm: &mut Vm, this: Val, kind: crate::vm::GenResume, value: Val, name: &str) -> R {
    match this.as_object() {
        Some(g) if matches!(&vm.heap.get(g).kind, ObjectKind::Generator(gd) if gd.is_async_gen) => {
            Ok(Val::Object(vm.async_gen_enqueue_v(g, kind, value)))
        }
        _ => {
            let p = vm.new_promise(None);
            let e = vm.type_error_v(&format!("AsyncGenerator.prototype.{name} called on an object that is not an async generator"));
            vm.reject_promise_v(p, e);
            Ok(Val::Object(p))
        }
    }
}

fn async_generator_next(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    async_generator_request(vm, this, crate::vm::GenResume::Next, arg(args, 0), "next")
}

fn async_generator_return(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    async_generator_request(vm, this, crate::vm::GenResume::Return, arg(args, 0), "return")
}

fn async_generator_throw(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    async_generator_request(vm, this, crate::vm::GenResume::Throw, arg(args, 0), "throw")
}

fn string_locale_compare(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let a = this_str(vm, &this)?;
    let b = vm.to_string_v(&arg(args, 0))?;
    // Canonically equivalent strings must compare as equal (§22.1.3.12).
    let nfc = crate::normalize::Form::Nfc;
    let (a, b) = (crate::normalize::normalize(&a, nfc), crate::normalize::normalize(&b, nfc));
    let (ua, ub): (Vec<u16>, Vec<u16>) = (a.encode_utf16().collect(), b.encode_utf16().collect());
    Ok(Val::Number(match ua.cmp(&ub) {
        Ordering::Less => -1.0,
        Ordering::Equal => 0.0,
        Ordering::Greater => 1.0,
    }))
}

/// `String.prototype.normalize` (§22.1.3.15).
fn string_normalize(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let s = this_str(vm, &this)?;
    let form = match arg(args, 0) {
        Val::Undefined => crate::normalize::Form::Nfc,
        v => {
            let f = vm.to_string_v(&v)?;
            crate::normalize::Form::parse(&f)
                .ok_or_else(|| vm.range_error_v("The normalization form should be one of NFC, NFD, NFKC, NFKD."))?
        }
    };
    let out = crate::normalize::normalize(&s, form);
    Ok(if *out == *s { Val::String(s) } else { Val::String(Rc::from(out)) })
}

/// `String.prototype.isWellFormed` (§22.1.3.10). Strings are stored as UTF-8, so lone
/// surrogates cannot occur in them and every string is well formed.
fn string_is_well_formed(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    this_str(vm, &this)?;
    Ok(Val::Bool(true))
}

/// `String.prototype.toWellFormed` (§22.1.3.32).
fn string_to_well_formed(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    Ok(Val::String(this_str(vm, &this)?))
}

/// `String.raw` (§22.1.2.4).
fn string_raw(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let cooked = vm.to_object_v(&arg(args, 0))?;
    let raw = vm.get_v(&Val::Object(cooked), "raw")?;
    let literals = Val::Object(vm.to_object_v(&raw)?);
    let len_v = vm.get_v(&literals, "length")?;
    let len = to_integer_or_infinity(vm.to_number_v(&len_v)?).clamp(0.0, 9007199254740991.0);
    let mut out = String::new();
    let subs = args.len().saturating_sub(1);
    let mut i = 0usize;
    while (i as f64) < len {
        let lit = vm.get_v(&literals, &i.to_string())?;
        out.push_str(&vm.to_string_v(&lit)?);
        if (i + 1) as f64 >= len {
            break;
        }
        if i < subs {
            out.push_str(&vm.to_string_v(&args[i + 1])?);
        }
        i += 1;
    }
    Ok(Val::String(Rc::from(out)))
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
    // A constructor (IsConstructor(BigInt) is true) whose [[Construct]] always throws.
    let c = make_native(vm, "BigInt", 1, bigint_ctor, true);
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
    // thisBigIntValue comes first: `BigInt.prototype.toString(1)` is a TypeError.
    if !matches!(this, Val::SmallBigInt(_)) {
        this_bigint(vm, &this)?;
    }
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
    // ToIndex: ToIntegerOrInfinity (NaN is 0, truncate toward zero), then the range.
    let n = vm.to_number_v(v)?;
    let n = if n.is_nan() { 0.0 } else { n.trunc() };
    if n == 0.0 {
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
    let body = fixed_half_up(x.abs(), d as usize);
    Ok(Val::String(Rc::from(if x < 0.0 { format!("-{body}") } else { body })))
}

/// `ax` (finite, non-negative, below 1e21) with `d` digits after the point, rounding an exact
/// tie up as Number.prototype.toFixed requires; Rust's own formatting rounds ties to even.
fn fixed_half_up(ax: f64, d: usize) -> String {
    let near = format!("{:.*}", d, ax);
    // Only a value whose next digit rounds to 5 can sit exactly halfway.
    if !format!("{:.*}", d + 1, ax).ends_with('5') {
        return near;
    }
    // A double's exact decimal expansion has at most 1074 digits after the point.
    let exact = format!("{:.1074}", ax);
    let (int_part, frac) = exact.split_once('.').unwrap_or((&exact, ""));
    let next = frac.as_bytes().get(d).copied().unwrap_or(b'0');
    if next < b'5' {
        return near;
    }
    let mut digits: Vec<u8> = int_part.bytes().chain(frac.bytes().take(d)).collect();
    let mut i = digits.len();
    loop {
        if i == 0 {
            digits.insert(0, b'1');
            break;
        }
        i -= 1;
        if digits[i] == b'9' {
            digits[i] = b'0';
        } else {
            digits[i] += 1;
            break;
        }
    }
    let split = digits.len() - d;
    let mut out = String::from_utf8(digits[..split].to_vec()).unwrap_or_default();
    if d > 0 {
        out.push('.');
        out.push_str(std::str::from_utf8(&digits[split..]).unwrap_or(""));
    }
    out
}

/// Rust's `{:e}` output (`1.5e3`, `2e-7`) in JavaScript's form (`1.5e+3`, `2e-7`).
/// `x` (finite) in Rust's `{:.*e}` form with `d` digits after the point, rounding an exact
/// tie away from zero as toExponential and toPrecision require (both pick the larger `n`);
/// Rust's own formatting rounds ties to even, so `(25).toExponential(0)` came out "2e+1".
fn sci_half_up(x: f64, d: usize) -> String {
    let near = format!("{:.*e}", d, x);
    if x == 0.0 {
        return near;
    }
    // Only a value whose next digit rounds to 5 can sit exactly halfway.
    let probe = format!("{:.*e}", d + 1, x);
    if !probe.split_once('e').is_some_and(|(m, _)| m.ends_with('5')) {
        return near;
    }
    // 800 digits hold the exact decimal expansion of any double.
    let exact = format!("{:.800e}", x.abs());
    let Some((m, e)) = exact.split_once('e') else { return near };
    let Ok(mut exp) = e.parse::<i32>() else { return near };
    let digits: Vec<u8> = m.bytes().filter(u8::is_ascii_digit).collect();
    if digits.get(d + 1) != Some(&b'5') || digits[d + 2..].iter().any(|&b| b != b'0') {
        return near;
    }
    let mut kept = digits[..=d].to_vec();
    let mut i = kept.len();
    loop {
        if i == 0 {
            kept.insert(0, b'1');
            kept.pop();
            exp += 1;
            break;
        }
        i -= 1;
        if kept[i] == b'9' {
            kept[i] = b'0';
        } else {
            kept[i] += 1;
            break;
        }
    }
    let sign = if x < 0.0 { "-" } else { "" };
    let first = kept[0] as char;
    let rest = std::str::from_utf8(&kept[1..]).unwrap_or("");
    if d == 0 { format!("{sign}{first}e{exp}") } else { format!("{sign}{first}.{rest}e{exp}") }
}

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
        Some(d) => sci_half_up(x, d as usize),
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
    let sci = sci_half_up(x, p - 1);
    let e: i32 = sci.split_once('e').and_then(|(_, e)| e.parse().ok()).unwrap_or(0);
    let out = if e < -6 || e >= p as i32 {
        js_exponent(sci)
    } else {
        let body = fixed_half_up(x.abs(), (p as i32 - 1 - e).max(0) as usize);
        if x < 0.0 { format!("-{body}") } else { body }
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
    let list: [(&str, ObjRef, NativeFn); 7] = [
        ("Error", realm.error_proto, error_ctor),
        ("EvalError", realm.eval_error_proto, eval_error_ctor),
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
    let base = base.expect("Error is installed first");
    for (name, proto, len, f) in [
        ("AggregateError", realm.aggregate_error_proto, 2, aggregate_error_ctor as NativeFn),
        ("SuppressedError", realm.suppressed_error_proto, 3, suppressed_error_ctor as NativeFn),
    ] {
        let c = constructor(vm, name, len, f, proto);
        vm.define_hidden_v(proto, "name", Val::str(name));
        vm.define_hidden_v(proto, "message", Val::str(""));
        vm.heap.get_mut(c).proto = Some(base);
        if name == "AggregateError" {
            vm.realm.aggregate_error_ctor = c;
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

/// get Error.prototype.stack (error stack accessor): a string for Error objects,
/// undefined for other objects.
fn error_stack_get(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let Val::Object(o) = this else {
        return Err(vm.type_error_v("Error.prototype.stack getter called on a non-object"));
    };
    Ok(vm.materialize_stack(o).unwrap_or(Val::Undefined))
}

/// set Error.prototype.stack: SetterThatIgnoresPrototypeProperties(this,
/// %Error.prototype%, "stack", v) for a String `v`.
fn error_stack_set(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let Val::Object(o) = this else {
        return Err(vm.type_error_v("Error.prototype.stack setter called on a non-object"));
    };
    let v = arg(args, 0);
    if !matches!(v, Val::String(_) | Val::Rope(_)) {
        return Err(vm.type_error_v("Error.prototype.stack must be set to a string"));
    }
    if o == vm.realm.error_proto {
        return Err(vm.type_error_v("Cannot set stack on Error.prototype"));
    }
    let key = Val::str("stack");
    let desc = vm.get_own_property_descriptor_v(o, &key)?;
    if desc.is_undefined() {
        let d = new_plain(vm);
        for (k, val) in [("value", v), ("writable", Val::Bool(true)), ("enumerable", Val::Bool(true)), ("configurable", Val::Bool(true))] {
            vm.define_v(d, Rc::from(k), val);
        }
        if !vm.define_own_property_v(o, &key, &Val::Object(d))? {
            return Err(vm.type_error_v("Cannot define property stack"));
        }
    } else {
        vm.set_v(&this, Rc::from("stack"), v, true)?;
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

fn eval_error_ctor(vm: &mut Vm, _this: Val, args: &[Val], nt: Option<ObjRef>) -> R {
    let p = vm.realm.eval_error_proto;
    construct_error(vm, args, nt, p)
}

/// `AggregateError(errors, message, options)` (§20.5.7.1.1).
// Compared by address (fast paths), so it must keep a single address.
#[inline(never)]
fn aggregate_error_ctor(vm: &mut Vm, _this: Val, args: &[Val], nt: Option<ObjRef>) -> R {
    let p = vm.realm.aggregate_error_proto;
    let o = construct_error(vm, &[arg(args, 1), arg(args, 2)], nt, p)?;
    let list = vm.iterate_to_vec_v(&arg(args, 0))?;
    let arr = vm.new_array_v(list);
    if let Val::Object(oo) = o {
        vm.define_hidden_v(oo, "errors", arr);
    }
    Ok(o)
}

/// `SuppressedError(error, suppressed, message)` (Explicit Resource Management).
// Compared by address (fast paths), so it must keep a single address.
#[inline(never)]
fn suppressed_error_ctor(vm: &mut Vm, _this: Val, args: &[Val], nt: Option<ObjRef>) -> R {
    let p = vm.realm.suppressed_error_proto;
    let o = construct_error(vm, &[arg(args, 2)], nt, p)?;
    if let Val::Object(oo) = o {
        vm.define_hidden_v(oo, "error", arg(args, 0));
        vm.define_hidden_v(oo, "suppressed", arg(args, 1));
    }
    Ok(o)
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
    let tag_sym = vm.realm.sym_to_string_tag;
    vm.heap.get_mut(m).insert_sym(
        tag_sym,
        Property { slot: Slot::Data(Val::str("Math")), enumerable: false, writable: false, configurable: true },
    );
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
        ("f16round", 1, |vm, _, a, _| unary(vm, a, crate::numconv::f16_round)),
        ("clz32", 1, |vm, _, a, _| unary(vm, a, |x| to_uint32(x).leading_zeros() as f64)),
        ("atan2", 2, |vm, _, a, _| binary(vm, a, f64::atan2)),
        ("pow", 2, |vm, _, a, _| binary(vm, a, js_pow)),
        ("imul", 2, |vm, _, a, _| binary(vm, a, |x, y| to_int32(x).wrapping_mul(to_int32(y)) as f64)),
        ("max", 2, math_max),
        ("min", 2, math_min),
        ("hypot", 2, math_hypot),
        ("sumPrecise", 1, math_sum_precise::sum_precise),
        ("random", 0, math_random),
    ];
    for (name, len, f) in fns {
        method(vm, m, name, *len, *f);
    }
    vm.realm.math_obj = m;
    const T2_MATH: [&str; 12] = [
        "sqrt", "abs", "floor", "ceil", "trunc", "round", "clz32", "fround", "min", "max", "pow",
        "imul",
    ];
    for (idx, name) in T2_MATH.iter().enumerate() {
        if let Some((_, _, Slot::Data(Val::Object(fn_obj)))) = vm.heap.get_prop_slot(m, name) {
            vm.realm.math_fns[idx] = *fn_obj;
        }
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
    if nums.iter().any(|x| x.is_nan()) {
        return Ok(Val::Number(f64::NAN));
    }
    // Scaled by the largest magnitude, so `hypot(1e200, 1e200)` does not overflow and
    // tiny values do not vanish; no arguments (or all zeros) give +0.
    let max = nums.iter().fold(0.0f64, |m, x| m.max(x.abs()));
    if max == 0.0 {
        return Ok(Val::Number(0.0));
    }
    let sum: f64 = nums.iter().map(|x| (x / max) * (x / max)).fold(0.0, |a, b| a + b);
    Ok(Val::Number(sum.sqrt() * max))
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
    method(vm, j, "rawJSON", 1, json_raw_json);
    method(vm, j, "isRawJSON", 1, json_is_raw_json);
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
        if let Val::Object(o2) = v
            && matches!(vm.heap.get(o2).kind, ObjectKind::RawJson)
        {
            // A raw JSON object (§25.5.2.2 step 4): its text, verbatim.
            let raw = vm.get_v(&v, "rawJSON")?;
            out.push_str(&vm.to_string_v(&raw)?);
            return Ok(true);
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
            ObjectKind::Array(_) | ObjectKind::SparseArray(_) => true,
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
/// A JSON Parse Record (JSON.parse source text access): the value a parse node produced,
/// its source text when it is a primitive, and the records of its elements or entries.
enum JsonRec {
    Prim { val: Val, src: Rc<str> },
    Arr { val: Val, elems: Vec<JsonRec> },
    Obj { val: Val, entries: Vec<(Rc<str>, JsonRec)> },
}

impl JsonRec {
    fn val(&self) -> &Val {
        match self {
            JsonRec::Prim { val, .. } | JsonRec::Arr { val, .. } | JsonRec::Obj { val, .. } => val,
        }
    }
}

/// Builds the parse records for already-validated JSON `text` whose parsed value is `val`.
fn json_build_rec(vm: &mut Vm, text: &str, pos: &mut usize, val: Val, guard: &crate::stack::StackGuard) -> Result<JsonRec, Val> {
    if guard.exceeded() {
        return Err(vm.range_error_v(crate::stack::STACK_EXCEEDED));
    }
    let b = text.as_bytes();
    let ws = |pos: &mut usize| {
        while *pos < b.len() && matches!(b[*pos], b' ' | b'\t' | b'\n' | b'\r') {
            *pos += 1;
        }
    };
    let string_end = |mut i: usize| {
        i += 1;
        while i < b.len() && b[i] != b'"' {
            i += if b[i] == b'\\' { 2 } else { 1 };
        }
        i + 1
    };
    ws(pos);
    match b.get(*pos) {
        Some(b'[') => {
            *pos += 1;
            let mut elems = Vec::new();
            loop {
                ws(pos);
                match b.get(*pos) {
                    Some(b']') | None => break,
                    Some(b',') => *pos += 1,
                    _ => {
                        let child = vm.get_v(&val, &elems.len().to_string())?;
                        elems.push(json_build_rec(vm, text, pos, child, guard)?);
                    }
                }
            }
            *pos += 1;
            Ok(JsonRec::Arr { val, elems })
        }
        Some(b'{') => {
            *pos += 1;
            let mut entries: Vec<(Rc<str>, JsonRec)> = Vec::new();
            loop {
                ws(pos);
                match b.get(*pos) {
                    Some(b'}') | None => break,
                    Some(b',') => *pos += 1,
                    _ => {
                        let end = string_end(*pos);
                        let raw = &text[*pos..end];
                        let key: Rc<str> = if raw.contains('\\') {
                            let mut p = JsonParser {
                                s: raw.as_bytes(),
                                src: raw,
                                i: 0,
                                keys: FxHashMap::default(),
                                key_stack: Vec::new(),
                                slot_stack: Vec::new(),
                                guard: crate::stack::StackGuard::new(),
                            };
                            let k = p.value(vm)?;
                            vm.to_string_v(&k)?
                        } else {
                            Rc::from(&raw[1..raw.len() - 1])
                        };
                        *pos = end;
                        ws(pos);
                        *pos += 1; // ':'
                        // Only the last of duplicate keys is in the object.
                        let child = vm.get_v(&val, &key)?;
                        let rec = json_build_rec(vm, text, pos, child, guard)?;
                        entries.retain(|(k, _)| *k != key);
                        entries.push((key, rec));
                    }
                }
            }
            *pos += 1;
            Ok(JsonRec::Obj { val, entries })
        }
        Some(b'"') => {
            let end = string_end(*pos);
            let src = Rc::from(&text[*pos..end]);
            *pos = end;
            Ok(JsonRec::Prim { val, src })
        }
        _ => {
            let start = *pos;
            while *pos < b.len() && !matches!(b[*pos], b',' | b']' | b'}' | b' ' | b'\t' | b'\n' | b'\r') {
                *pos += 1;
            }
            Ok(JsonRec::Prim { val, src: Rc::from(&text[start..*pos]) })
        }
    }
}

/// InternalizeJSONProperty (§25.5.1.1), with the source text access context.
fn json_internalize(vm: &mut Vm, holder: &Val, name: Rc<str>, reviver: &Val, rec: Option<&JsonRec>, guard: &crate::stack::StackGuard) -> R {
    if guard.exceeded() {
        return Err(vm.range_error_v("Maximum call stack size exceeded"));
    }
    let val = vm.get_v(holder, &name)?;
    let context = new_plain(vm);
    let rec = rec.filter(|r| val_same_value(r.val(), &val));
    if let Some(JsonRec::Prim { src, .. }) = rec
        && !matches!(val, Val::Object(_))
    {
        vm.define_v(context, Rc::from("source"), Val::String(Rc::clone(src)));
    }
    if let Val::Object(o) = val {
        let is_array = vm.is_array_v(&val)?;
        let keys: Vec<Rc<str>> = if is_array {
            let len = length_of(vm, o)?;
            (0..len).map(|i| Rc::from(i.to_string())).collect()
        } else {
            vm.own_string_keys_trapped_v(o, true)?
        };
        for (i, k) in keys.into_iter().enumerate() {
            vm.native_tick()?;
            let child = match rec {
                Some(JsonRec::Arr { elems, .. }) if is_array => elems.get(i),
                Some(JsonRec::Obj { entries, .. }) if !is_array => entries.iter().find(|(ek, _)| *ek == k).map(|(_, r)| r),
                _ => None,
            };
            let new_el = json_internalize(vm, &val, Rc::clone(&k), reviver, child, guard)?;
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
    vm.call_v(reviver, holder.clone(), &[Val::String(name), val, Val::Object(context)])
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

pub(crate) fn json_parse(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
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
    let guard = crate::stack::StackGuard::new();
    let mut pos = 0;
    let rec = json_build_rec(vm, &text, &mut pos, v.clone(), &guard)?;
    let root = new_plain(vm);
    vm.define_v(root, Rc::from(""), v);
    json_internalize(vm, &Val::Object(root), Rc::from(""), &reviver, Some(&rec), &guard)
}

/// `JSON.rawJSON(text)`: a frozen, null-prototype object whose `rawJSON` is `text`, which
/// must be one JSON primitive (no object or array, no surrounding whitespace).
fn json_raw_json(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let text = vm.to_string_v(&arg(args, 0))?;
    let bytes = text.as_bytes();
    let edge_ws = |b: u8| matches!(b, b'\t' | b'\n' | b'\r' | b' ');
    if bytes.is_empty() || edge_ws(bytes[0]) || edge_ws(bytes[bytes.len() - 1]) {
        return Err(vm.syntax_error_v("JSON.rawJSON: the text must not be empty or start or end with whitespace"));
    }
    if matches!(bytes[0], b'{' | b'[') {
        return Err(vm.syntax_error_v("JSON.rawJSON: the text must be a JSON primitive, not an object or array"));
    }
    let mut p = JsonParser {
        s: bytes,
        src: &text,
        i: 0,
        keys: FxHashMap::default(),
        key_stack: Vec::new(),
        slot_stack: Vec::new(),
        guard: crate::stack::StackGuard::new(),
    };
    p.value(vm)?;
    p.ws();
    if p.i < p.s.len() {
        return Err(p.fail(vm));
    }
    let o = vm.heap.alloc(Object::new(None, ObjectKind::RawJson));
    vm.define_v(o, Rc::from("rawJSON"), Val::String(text));
    vm.heap.get_mut(o).extensible = false;
    vm.heap.freeze_props(o);
    Ok(Val::Object(o))
}

/// `JSON.isRawJSON(O)`: whether `O` was made by `JSON.rawJSON`.
fn json_is_raw_json(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    Ok(Val::Bool(matches!(arg(args, 0), Val::Object(o) if matches!(vm.heap.get(o).kind, ObjectKind::RawJson))))
}

// ---------------------------------------------------------------------------
// console and globals

fn install_console(vm: &mut Vm) {
    let c = new_plain(vm);
    let g = vm.global;
    vm.define_hidden_v(g, "console", Val::Object(c));
    // The WHATWG Console namespace. Output goes to `vm.console`, one line per call.
    for name in ["log", "info", "warn", "error", "debug", "dir", "dirxml", "table", "trace"] {
        method(vm, c, name, 0, console_log);
    }
    method(vm, c, "assert", 0, console_assert);
    method(vm, c, "group", 0, console_log);
    method(vm, c, "groupCollapsed", 0, console_log);
    method(vm, c, "groupEnd", 0, console_nothing);
    method(vm, c, "clear", 0, console_nothing);
    method(vm, c, "count", 0, console_count);
    method(vm, c, "countReset", 0, console_count_reset);
    method(vm, c, "time", 0, console_time);
    method(vm, c, "timeLog", 0, console_time_log);
    method(vm, c, "timeEnd", 0, console_time_end);
}

fn console_nothing(_vm: &mut Vm, _this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    Ok(Val::Undefined)
}

/// `console.assert(condition, ...data)`: logs "Assertion failed" and the data when the
/// condition is falsy; it never throws.
fn console_assert(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    if arg(args, 0).truthy() {
        return Ok(Val::Undefined);
    }
    let rest: Vec<String> = args.iter().skip(1).map(|a| vm.display_v(a)).collect();
    let line = if rest.is_empty() { "Assertion failed".to_string() } else { format!("Assertion failed: {}", rest.join(" ")) };
    vm.console.push(line);
    Ok(Val::Undefined)
}

fn console_label(vm: &mut Vm, args: &[Val]) -> Result<String, Val> {
    match arg(args, 0) {
        Val::Undefined => Ok("default".to_string()),
        v => vm.to_string_v(&v).map(|s| s.to_string()),
    }
}

fn console_count(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let label = console_label(vm, args)?;
    let n = vm.console_counts.entry(label.clone()).or_insert(0);
    *n += 1;
    let line = format!("{label}: {n}");
    vm.console.push(line);
    Ok(Val::Undefined)
}

fn console_count_reset(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let label = console_label(vm, args)?;
    vm.console_counts.insert(label, 0);
    Ok(Val::Undefined)
}

fn console_time(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let label = console_label(vm, args)?;
    vm.console_timers.entry(label).or_insert_with(std::time::Instant::now);
    Ok(Val::Undefined)
}

fn console_time_report(vm: &mut Vm, args: &[Val], end: bool) -> R {
    let label = console_label(vm, args)?;
    let start = if end { vm.console_timers.remove(&label) } else { vm.console_timers.get(&label).copied() };
    let line = match start {
        Some(t) => format!("{label}: {:.3} ms", t.elapsed().as_secs_f64() * 1000.0),
        None => format!("Timer '{label}' does not exist"),
    };
    vm.console.push(line);
    Ok(Val::Undefined)
}

fn console_time_log(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    console_time_report(vm, args, false)
}

fn console_time_end(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    console_time_report(vm, args, true)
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
    // `Number.parseInt` and `Number.parseFloat` are these same function objects (§21.1.2).
    let number_ctor = match vm.heap.get_prop(g, "Number") {
        Some(Property { slot: Slot::Data(Val::Object(n)), .. }) => Some(n),
        _ => None,
    };
    for (name, len, f) in [("parseInt", 2, global_parse_int as NativeFn), ("parseFloat", 1, global_parse_float as NativeFn)] {
        let shared = number_ctor.and_then(|n| match vm.heap.get_prop(n, name) {
            Some(Property { slot: Slot::Data(v @ Val::Object(_)), .. }) => Some(v),
            _ => None,
        });
        match shared {
            Some(v) => vm.define_hidden_v(g, name, v),
            None => method(vm, g, name, len, f),
        }
    }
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
    vm.indirect_eval_v(&s)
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

/// The regex input encoding of `s`, cached for the last string matched.
#[inline]
fn rx_encoded(vm: &mut Vm, s: &Rc<str>, unicode: bool) -> Rc<crate::regexp::Encoded> {
    match &vm.regex_input {
        Some((k, e)) if Rc::ptr_eq(k, s) && e.unicode == unicode => e.clone(),
        _ => {
            // A long input's ASCII verdict is kept in the engine's per-string cache, which holds
            // many strings at once, so a tokenizer that alternates between a big source and
            // small token strings does not rescan the source on every `exec`.
            let known_ascii = s.len() >= crate::vm::STR_INFO_MIN_LEN && vm.str_is_ascii(s);
            let e = Rc::new(if known_ascii {
                crate::regexp::Encoded::from_ascii_rc(s, unicode)
            } else {
                crate::regexp::Encoded::from_rc(s, unicode)
            });
            vm.regex_input = Some((s.clone(), e.clone()));
            e
        }
    }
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
