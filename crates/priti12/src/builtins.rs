//! The built-in library: Object, Function, Array, String, Number, Boolean, Math,
//! JSON, the Error family, console and the global functions.

use std::cell::Cell;
use std::cmp::Ordering;
use std::rc::Rc;

use crate::heap::*;
use crate::numconv::*;
use crate::value::*;
use crate::vm::{Hint, Vm, js_pow};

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

/// Installs a global constructor linked with its prototype object.
fn constructor(vm: &mut Vm, name: &str, len: u32, f: NativeFn, proto: ObjRef) -> ObjRef {
    let c = make_native(vm, name, len, f, true);
    vm.heap.insert_prop(c, Rc::from("prototype"), Property::frozen(Value::Object(proto)));
    vm.define_hidden(proto, "constructor", Value::Object(c));
    let g = vm.global;
    vm.define_hidden(g, name, Value::Object(c));
    c
}

fn new_plain(vm: &mut Vm) -> ObjRef {
    vm.heap.alloc(Object::new(Some(vm.realm.object_proto), ObjectKind::Ordinary))
}

/// The prototype for `new X()`: `newTarget.prototype`, or the built-in default.
fn proto_from(vm: &mut Vm, nt: Option<ObjRef>, default: ObjRef) -> Result<ObjRef, Value> {
    if let Some(n) = nt
        && let Value::Object(p) = vm.get(&Value::Object(n), "prototype")?
    {
        return Ok(p);
    }
    Ok(default)
}

pub fn install(vm: &mut Vm) {
    let realm = vm.realm;
    let g = vm.global;
    vm.define_hidden(g, "globalThis", Value::Object(g));
    vm.heap.insert_prop(g, Rc::from("undefined"), Property::frozen(Value::Undefined));
    vm.heap.insert_prop(g, Rc::from("NaN"), Property::frozen(Value::Number(f64::NAN)));
    vm.heap.insert_prop(g, Rc::from("Infinity"), Property::frozen(Value::Number(f64::INFINITY)));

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

    let it = realm.iterator_proto;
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
    vm.heap.get_mut(agp).insert_sym(sym_async_it, Property::hidden(Value::Object(self_it)));
    let tag_sym = realm.sym_to_string_tag;
    vm.heap.get_mut(agp).insert_sym(
        tag_sym,
        Property { slot: Slot::Data(Value::str("AsyncGenerator")), enumerable: false, writable: false, configurable: true },
    );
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

fn object_ctor(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let v = arg(args, 0);
    if v.is_nullish() {
        return Ok(Value::Object(new_plain(vm)));
    }
    Ok(Value::Object(vm.to_object(&v)?))
}

fn object_keys(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object(&arg(args, 0))?;
    let keys = vm.own_string_keys_trapped(o, true)?.into_iter().map(Value::String).collect();
    Ok(vm.new_array(keys))
}

fn object_values(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object(&arg(args, 0))?;
    let mut out = Vec::new();
    for k in vm.own_string_keys_trapped(o, true)? {
        out.push(vm.get(&Value::Object(o), &k)?);
    }
    Ok(vm.new_array(out))
}

fn object_entries(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object(&arg(args, 0))?;
    let mut out = Vec::new();
    for k in vm.own_string_keys_trapped(o, true)? {
        let v = vm.get(&Value::Object(o), &k)?;
        out.push(vm.new_array(vec![Value::String(k), v]));
    }
    Ok(vm.new_array(out))
}

fn object_assign(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let target = vm.to_object(&arg(args, 0))?;
    for src in args.iter().skip(1) {
        if src.is_nullish() {
            continue;
        }
        let s = vm.to_object(src)?;
        for k in vm.own_string_keys_trapped(s, true)? {
            let v = vm.get(&Value::Object(s), &k)?;
            vm.set(&Value::Object(target), k, v, true)?;
        }
    }
    Ok(Value::Object(target))
}

fn object_freeze(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let v = arg(args, 0);
    if let Value::Object(o) = v {
        vm.heap.freeze_props(o);
    }
    Ok(v)
}

fn object_is_frozen(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let Value::Object(o) = arg(args, 0) else { return Ok(Value::Bool(true)) };
    Ok(Value::Bool(vm.heap.all_props_frozen(o)))
}

fn object_prevent_extensions(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let v = arg(args, 0);
    if let Value::Object(o) = v
        && !vm.prevent_extensions_obj(o)?
    {
        return Err(vm.type_error("Cannot prevent extensions on object"));
    }
    Ok(v)
}

fn object_is_extensible(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let res = match arg(args, 0) {
        Value::Object(o) => vm.is_extensible_obj(o)?,
        _ => false,
    };
    Ok(Value::Bool(res))
}

fn object_create(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let proto = match arg(args, 0) {
        Value::Object(p) => Some(p),
        Value::Null => None,
        _ => return Err(vm.type_error("Object prototype may only be an Object or null")),
    };
    let o = vm.heap.alloc(Object::new(proto, ObjectKind::Ordinary));
    let props = arg(args, 1);
    if !props.is_undefined() {
        define_properties(vm, o, &props)?;
    }
    Ok(Value::Object(o))
}

fn object_get_proto(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object(&arg(args, 0))?;
    Ok(vm.get_proto_of(o)?.map(Value::Object).unwrap_or(Value::Null))
}

fn object_set_proto(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let v = arg(args, 0);
    if let Value::Object(o) = v {
        let proto = match arg(args, 1) {
            Value::Object(p) => Some(p),
            Value::Null => None,
            _ => return Err(vm.type_error("Object prototype may only be an Object or null")),
        };
        if !vm.set_proto_of(o, proto)? {
            return Err(vm.type_error("Could not set prototype of object"));
        }
    }
    Ok(v)
}

fn to_descriptor(vm: &mut Vm, existing: Option<Property>, desc: &Value) -> Result<Property, Value> {
    if !matches!(desc, Value::Object(_)) {
        return Err(vm.type_error("Property description must be an object"));
    }
    let field = |vm: &mut Vm, k: &str| -> Result<Option<Value>, Value> {
        let d = desc.as_object().expect("object");
        if vm.has_property(d, k)? { Ok(Some(vm.get(desc, k)?)) } else { Ok(None) }
    };
    let get = field(vm, "get")?;
    let set = field(vm, "set")?;
    let value = field(vm, "value")?;
    let writable = field(vm, "writable")?.map(|v| v.truthy());
    let enumerable = field(vm, "enumerable")?.map(|v| v.truthy());
    let configurable = field(vm, "configurable")?.map(|v| v.truthy());
    let base = existing.unwrap_or(Property { slot: Slot::Data(Value::Undefined), enumerable: false, writable: false, configurable: false });
    let callable_or_none = |vm: &mut Vm, v: Option<Value>| -> Result<Option<Option<ObjRef>>, Value> {
        match v {
            None => Ok(None),
            Some(Value::Undefined) => Ok(Some(None)),
            Some(f) if vm.is_callable(&f) => Ok(Some(f.as_object())),
            Some(_) => Err(vm.type_error("Getter and setter must be functions")),
        }
    };
    let slot = if get.is_some() || set.is_some() {
        if value.is_some() || writable.is_some() {
            return Err(vm.type_error("Invalid property descriptor. Cannot both specify accessors and a value or writable attribute"));
        }
        let (old_g, old_s) = match base.slot {
            Slot::Accessor { get, set } => (get, set),
            _ => (None, None),
        };
        let g = callable_or_none(vm, get)?.unwrap_or(old_g);
        let s = callable_or_none(vm, set)?.unwrap_or(old_s);
        Slot::Accessor { get: g, set: s }
    } else {
        match (value, base.slot) {
            (Some(v), _) => Slot::Data(v),
            (None, Slot::Data(v)) => Slot::Data(v),
            (None, Slot::Accessor { .. }) => Slot::Data(Value::Undefined),
        }
    };
    Ok(Property {
        slot,
        enumerable: enumerable.unwrap_or(base.enumerable),
        writable: writable.unwrap_or(base.writable),
        configurable: configurable.unwrap_or(base.configurable),
    })
}

fn define_property(vm: &mut Vm, o: ObjRef, key: Rc<str>, desc: &Value) -> Result<(), Value> {
    let existing = vm.heap.get_prop(o, &key);
    if let Some(e) = &existing
        && !e.configurable
    {
        return Err(vm.type_error(&format!("Cannot redefine property: {key}")));
    }
    let prop = to_descriptor(vm, existing, desc)?;
    if matches!(vm.heap.get(o).kind, ObjectKind::Array(_)) && (array_index(&key).is_some() || &*key == "length") {
        if let Slot::Data(v) = prop.slot {
            vm.set(&Value::Object(o), key, v, true)?;
        }
        return Ok(());
    }
    vm.heap.insert_prop(o, key, prop);
    Ok(())
}

fn define_properties(vm: &mut Vm, o: ObjRef, props: &Value) -> Result<(), Value> {
    let p = vm.to_object(props)?;
    for k in vm.own_keys(p, true) {
        let d = vm.get(&Value::Object(p), &k)?;
        define_property(vm, o, k, &d)?;
    }
    Ok(())
}

fn object_define_property(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let Value::Object(o) = arg(args, 0) else {
        return Err(vm.type_error("Object.defineProperty called on non-object"));
    };
    let key = arg(args, 1);
    let desc = arg(args, 2);
    if !vm.define_own_property(o, &key, &desc)? {
        return Err(vm.type_error("Cannot define property on object"));
    }
    Ok(Value::Object(o))
}

fn object_define_properties(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let Value::Object(o) = arg(args, 0) else {
        return Err(vm.type_error("Object.defineProperties called on non-object"));
    };
    define_properties(vm, o, &arg(args, 1))?;
    Ok(Value::Object(o))
}

fn object_own_names(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object(&arg(args, 0))?;
    let keys = vm.own_string_keys_trapped(o, false)?.into_iter().map(Value::String).collect();
    Ok(vm.new_array(keys))
}

fn object_own_descriptor(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object(&arg(args, 0))?;
    let key = arg(args, 1);
    vm.get_own_property_descriptor_val(o, &key)
}

fn object_is(_vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    Ok(Value::Bool(same_value(&arg(args, 0), &arg(args, 1))))
}

fn object_from_entries(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let o = new_plain(vm);
    for entry in vm.iterate_to_vec(&arg(args, 0))? {
        let k = vm.get_elem(&entry, &Value::Number(0.0))?;
        let v = vm.get_elem(&entry, &Value::Number(1.0))?;
        let key = vm.to_property_key(&k)?;
        vm.define(o, key, v);
    }
    Ok(Value::Object(o))
}

fn has_own(vm: &mut Vm, o: ObjRef, key: &Value) -> Result<bool, Value> {
    if let Value::Symbol(sym) = key {
        return Ok(vm.heap.get(o).get_sym(*sym).is_some());
    }
    let key = vm.to_property_key(key)?;
    Ok(vm.get_own_property(o, &key).is_some())
}

fn object_has_own(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object(&this)?;
    Ok(Value::Bool(has_own(vm, o, &arg(args, 0))?))
}

fn object_has_own_static(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object(&arg(args, 0))?;
    Ok(Value::Bool(has_own(vm, o, &arg(args, 1))?))
}

fn object_is_prototype_of(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let Value::Object(mut v) = arg(args, 0) else { return Ok(Value::Bool(false)) };
    let o = vm.to_object(&this)?;
    while let Some(p) = vm.heap.get(v).proto {
        if p == o {
            return Ok(Value::Bool(true));
        }
        v = p;
    }
    Ok(Value::Bool(false))
}

fn object_prop_is_enumerable(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object(&this)?;
    if let Value::Symbol(sym) = arg(args, 0) {
        return Ok(Value::Bool(vm.heap.get(o).get_sym(sym).is_some_and(|p| p.enumerable)));
    }
    let key = vm.to_property_key(&arg(args, 0))?;
    Ok(Value::Bool(vm.get_own_property(o, &key).is_some_and(|p| p.enumerable)))
}

fn object_own_symbols(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object(&arg(args, 0))?;
    let syms = vm.heap.get(o).sym_keys().into_iter().map(Value::Symbol).collect();
    Ok(vm.new_array(syms))
}

fn object_to_string(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    if matches!(this, Value::Object(_)) {
        let sym = vm.realm.sym_to_string_tag;
        if let Ok(Value::String(custom)) = vm.get_sym(&this, sym) {
            return Ok(Value::String(Rc::from(format!("[object {custom}]"))));
        }
    }
    let tag = match &this {
        Value::Undefined => "Undefined",
        Value::Null => "Null",
        Value::String(_) => "String",
        Value::Number(_) => "Number",
        Value::BigInt(_) => "BigInt",
        Value::Bool(_) => "Boolean",
        Value::Symbol(_) => "Symbol",
        Value::Object(o) => match &vm.heap.get(*o).kind {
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
        Value::Empty => "Undefined",
    };
    Ok(Value::String(Rc::from(format!("[object {tag}]"))))
}

fn object_value_of(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    Ok(Value::Object(vm.to_object(&this)?))
}

// ---------------------------------------------------------------------------
// Function

fn install_function(vm: &mut Vm, realm: crate::vm::Realm) {
    let p = realm.function_proto;
    let c = make_native(vm, "Function", 1, function_ctor, true);
    vm.heap.insert_prop(c, Rc::from("prototype"), Property::frozen(Value::Object(p)));
    vm.define_hidden(p, "constructor", Value::Object(c));
    let g = vm.global;
    vm.define_hidden(g, "Function", Value::Object(c));
    method(vm, p, "call", 1, function_call);
    method(vm, p, "apply", 2, function_apply);
    method(vm, p, "bind", 1, function_bind);
    method(vm, p, "toString", 0, function_to_string);
}

fn function_ctor(vm: &mut Vm, _this: Value, args: &[Value], nt: Option<ObjRef>) -> R {
    let mut params = String::new();
    let body = if args.is_empty() {
        String::new()
    } else {
        for (i, a) in args[..args.len() - 1].iter().enumerate() {
            if i > 0 {
                params.push(',');
            }
            params.push_str(&vm.to_string(a)?);
        }
        vm.to_string(&args[args.len() - 1])?.to_string()
    };
    // Validate parameter list independently so body syntax cannot leak out of parens.
    let param_check = format!("(function({params}\n){{}})");
    if let Err(e) = crate::parser::parse_script(&param_check) {
        return Err(vm.syntax_error(&e.to_string()));
    }
    let src = format!("(function anonymous({params}\n) {{\n{body}\n}})");
    let val = vm.eval_script(&src)?;
    if let (Some(n), Value::Object(f)) = (nt, &val) {
        let proto = proto_from(vm, Some(n), vm.realm.function_proto)?;
        vm.heap.set_proto(*f, Some(proto));
    }
    Ok(val)
}

fn function_call(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let rest = if args.is_empty() { &[][..] } else { &args[1..] };
    vm.call(&this, arg(args, 0), rest)
}

/// The elements of an array or array-like (`apply`, `Array.from`).
fn list_from_array_like(vm: &mut Vm, v: &Value) -> Result<Vec<Value>, Value> {
    match v {
        Value::Undefined | Value::Null => Ok(Vec::new()),
        Value::Object(o) => {
            if matches!(vm.heap.get(*o).kind, ObjectKind::Array(_)) {
                return Ok(vm.array_values(v));
            }
            let n = length_of(vm, *o)?;
            let mut out = Vec::with_capacity(n);
            for i in 0..n {
                out.push(vm.get(v, &i.to_string())?);
            }
            Ok(out)
        }
        _ => Err(vm.type_error("CreateListFromArrayLike called on non-object")),
    }
}

fn function_apply(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let list = list_from_array_like(vm, &arg(args, 1))?;
    vm.call(&this, arg(args, 0), &list)
}

fn function_bind(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let Some(target) = this.as_object().filter(|_| vm.is_callable(&this)) else {
        return Err(vm.type_error("Bind must be called on a function"));
    };
    let bound_args: Vec<Value> = args.iter().skip(1).cloned().collect();
    let target_len = match vm.get(&this, "length")? {
        Value::Number(n) => n,
        _ => 0.0,
    };
    let name = match vm.get(&this, "name")? {
        Value::String(s) => s,
        _ => Rc::from(""),
    };
    let len = (target_len - bound_args.len() as f64).max(0.0);
    let kind = ObjectKind::Bound { target, this: arg(args, 0), args: bound_args };
    let f = vm.heap.alloc(Object::new(Some(vm.realm.function_proto), kind));
    let ro = |v| Property { slot: Slot::Data(v), enumerable: false, writable: false, configurable: true };
    vm.heap.insert_prop(f, Rc::from("length"), ro(Value::Number(len)));
    vm.heap.insert_prop(f, Rc::from("name"), ro(Value::String(Rc::from(format!("bound {name}")))));
    Ok(Value::Object(f))
}

fn function_to_string(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    if !vm.is_callable(&this) {
        return Err(vm.type_error("Function.prototype.toString requires that 'this' be a Function"));
    }
    let name = match vm.get(&this, "name")? {
        Value::String(s) => s,
        _ => Rc::from(""),
    };
    Ok(Value::String(Rc::from(format!("function {name}() {{ [native code] }}"))))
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
        ("keys", 0, array_keys),
        ("values", 0, array_values_iter),
        ("entries", 0, array_entries),
    ];
    for (name, len, f) in methods {
        method(vm, p, name, *len, *f);
    }
}

fn length_of(vm: &mut Vm, o: ObjRef) -> Result<usize, Value> {
    if let ObjectKind::Array(el) = &vm.heap.get(o).kind {
        return Ok(el.len());
    }
    let l = vm.get(&Value::Object(o), "length")?;
    let n = to_integer_or_infinity(vm.to_number(&l)?);
    Ok(n.clamp(0.0, 9007199254740991.0) as usize)
}

/// Element `i` of an array or array-like, or None for a hole.
fn elem(vm: &mut Vm, o: ObjRef, i: usize) -> Result<Option<Value>, Value> {
    if let ObjectKind::Array(el) = &vm.heap.get(o).kind {
        return Ok(el.get(i).filter(|v| !matches!(v, Value::Empty)).cloned());
    }
    let k = i.to_string();
    if vm.has_property(o, &k)? { Ok(Some(vm.get(&Value::Object(o), &k)?)) } else { Ok(None) }
}

fn is_real_array(vm: &Vm, this: &Value) -> bool {
    matches!(this, Value::Object(o) if matches!(vm.heap.get(*o).kind, ObjectKind::Array(_)))
}

/// Runs an array mutator on an array-like object (`{length, 0: ..}`, `arguments`, jQuery
/// collections): copies its elements into a real array, applies `f`, and writes the
/// elements and `length` back, as the generic algorithms in the spec do.
fn generic_mutator(vm: &mut Vm, this: &Value, args: &[Value], f: fn(&mut Vm, Value, &[Value], Option<ObjRef>) -> R) -> R {
    let o = vm.to_object(this)?;
    let old_len = length_of(vm, o)?;
    if old_len > 10_000_000 {
        return Err(vm.range_error("Invalid array length"));
    }
    let mut items = Vec::with_capacity(old_len);
    for i in 0..old_len {
        items.push(elem(vm, o, i)?.unwrap_or(Value::Empty));
    }
    let tmp = vm.new_array(items);
    let result = f(vm, tmp.clone(), args, None)?;
    let Value::Object(t) = tmp else { unreachable!("new_array returns an object") };
    let new_items = match &vm.heap.get(t).kind {
        ObjectKind::Array(el) => el.clone(),
        _ => Vec::new(),
    };
    let target = Value::Object(o);
    for (i, v) in new_items.iter().enumerate() {
        let key: Rc<str> = Rc::from(i.to_string());
        if matches!(v, Value::Empty) {
            vm.delete_property(o, &key);
        } else {
            vm.set(&target, key, v.clone(), true)?;
        }
    }
    for i in new_items.len()..old_len {
        vm.delete_property(o, &i.to_string());
    }
    vm.set(&target, Rc::from("length"), Value::Number(new_items.len() as f64), true)?;
    Ok(if result.as_object() == Some(t) { target } else { result })
}

/// `Array.prototype.push` on an array-like, per spec: O(arguments), no copy.
fn generic_push(vm: &mut Vm, this: &Value, args: &[Value]) -> R {
    let o = vm.to_object(this)?;
    let len = length_of(vm, o)?;
    if len + args.len() > 9_007_199_254_740_991 {
        return Err(vm.type_error("Pushing too many elements onto an array-like"));
    }
    let target = Value::Object(o);
    for (i, v) in args.iter().enumerate() {
        vm.set(&target, Rc::from((len + i).to_string()), v.clone(), true)?;
    }
    let n = Value::Number((len + args.len()) as f64);
    vm.set(&target, Rc::from("length"), n.clone(), true)?;
    Ok(n)
}

/// `Array.prototype.pop` on an array-like, per spec.
fn generic_pop(vm: &mut Vm, this: &Value) -> R {
    let o = vm.to_object(this)?;
    let len = length_of(vm, o)?;
    let target = Value::Object(o);
    if len == 0 {
        vm.set(&target, Rc::from("length"), Value::Number(0.0), true)?;
        return Ok(Value::Undefined);
    }
    let key = (len - 1).to_string();
    let v = vm.get(&target, &key)?;
    vm.delete_property(o, &key);
    vm.set(&target, Rc::from("length"), Value::Number((len - 1) as f64), true)?;
    Ok(v)
}

fn array_mut(vm: &mut Vm, this: &Value) -> Result<ObjRef, Value> {
    match this {
        Value::Object(o) if matches!(vm.heap.get(*o).kind, ObjectKind::Array(_)) => Ok(*o),
        _ => Err(vm.type_error("Array.prototype method called on a non-array object")),
    }
}

fn elements(vm: &mut Vm, o: ObjRef) -> &mut Vec<Value> {
    match &mut vm.heap.get_mut(o).kind {
        ObjectKind::Array(el) => el,
        _ => unreachable!("checked by array_mut"),
    }
}

/// Resolves a relative index argument (negative counts from the end) into 0..=len.
fn rel_index(vm: &mut Vm, v: &Value, len: usize, default: usize) -> Result<usize, Value> {
    if v.is_undefined() {
        return Ok(default);
    }
    let n = to_integer_or_infinity(vm.to_number(v)?);
    let len_f = len as f64;
    Ok(if n < 0.0 { (len_f + n).max(0.0) as usize } else { n.min(len_f) as usize })
}

fn callback(vm: &mut Vm, args: &[Value]) -> Result<Value, Value> {
    let f = arg(args, 0);
    if !vm.is_callable(&f) {
        let s = vm.display(&f);
        return Err(vm.type_error(&format!("{s} is not a function")));
    }
    Ok(f)
}

fn array_ctor(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    if let [Value::Number(n)] = args {
        if *n < 0.0 || n.fract() != 0.0 || *n > 4294967295.0 {
            return Err(vm.range_error("Invalid array length"));
        }
        return Ok(vm.new_array(vec![Value::Empty; *n as usize]));
    }
    Ok(vm.new_array(args.to_vec()))
}

fn array_is_array(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    Ok(Value::Bool(matches!(arg(args, 0), Value::Object(o) if matches!(vm.heap.get(o).kind, ObjectKind::Array(_)))))
}

fn array_of(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    Ok(vm.new_array(args.to_vec()))
}

fn array_from(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let src = arg(args, 0);
    let items = match &src {
        Value::Undefined | Value::Null => return Err(vm.type_error("Array.from requires an array-like or iterable object")),
        Value::Object(o) if !matches!(vm.heap.get(*o).kind, ObjectKind::Array(_) | ObjectKind::Iterator(_)) => {
            let next = vm.get(&src, "next")?;
            if vm.is_callable(&next) { vm.iterate_to_vec(&src)? } else { list_from_array_like(vm, &src)? }
        }
        Value::Number(_) | Value::Bool(_) => Vec::new(),
        _ => vm.iterate_to_vec(&src)?,
    };
    let map = arg(args, 1);
    if map.is_undefined() {
        return Ok(vm.new_array(items));
    }
    if !vm.is_callable(&map) {
        return Err(vm.type_error("Array.from: when provided, the second argument must be a function"));
    }
    let this_arg = arg(args, 2);
    let mut out = Vec::with_capacity(items.len());
    for (i, v) in items.into_iter().enumerate() {
        out.push(vm.call(&map, this_arg.clone(), &[v, Value::Number(i as f64)])?);
    }
    Ok(vm.new_array(out))
}

fn array_push(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    if !is_real_array(vm, &this) {
        return generic_push(vm, &this, args);
    }
    let o = array_mut(vm, &this)?;
    let el = elements(vm, o);
    el.extend_from_slice(args);
    Ok(Value::Number(el.len() as f64))
}

fn array_pop(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    if !is_real_array(vm, &this) {
        return generic_pop(vm, &this);
    }
    let o = array_mut(vm, &this)?;
    let v = elements(vm, o).pop().unwrap_or(Value::Undefined);
    Ok(if matches!(v, Value::Empty) { Value::Undefined } else { v })
}

fn array_shift(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    if !is_real_array(vm, &this) {
        return generic_mutator(vm, &this, _args, array_shift);
    }
    let o = array_mut(vm, &this)?;
    let el = elements(vm, o);
    if el.is_empty() {
        return Ok(Value::Undefined);
    }
    let v = el.remove(0);
    Ok(if matches!(v, Value::Empty) { Value::Undefined } else { v })
}

fn array_unshift(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    if !is_real_array(vm, &this) {
        return generic_mutator(vm, &this, args, array_unshift);
    }
    let o = array_mut(vm, &this)?;
    let el = elements(vm, o);
    el.splice(0..0, args.iter().cloned());
    Ok(Value::Number(el.len() as f64))
}

fn join(vm: &mut Vm, this: &Value, sep: &str) -> Result<String, Value> {
    let o = vm.to_object(this)?;
    let n = length_of(vm, o)?;
    let mut out = String::new();
    for i in 0..n {
        if i > 0 {
            out.push_str(sep);
        }
        if let Some(v) = elem(vm, o, i)?
            && !v.is_nullish()
        {
            if v.as_object() == Some(o) {
                continue;
            }
            out.push_str(&vm.to_string(&v)?);
        }
    }
    Ok(out)
}

fn array_join(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let sep = match arg(args, 0) {
        Value::Undefined => Rc::from(","),
        v => vm.to_string(&v)?,
    };
    Ok(Value::String(Rc::from(join(vm, &this, &sep)?)))
}

fn array_to_string(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    Ok(Value::String(Rc::from(join(vm, &this, ",")?)))
}

fn array_index_of(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object(&this)?;
    let n = length_of(vm, o)?;
    let start = rel_index(vm, &arg(args, 1), n, 0)?;
    let target = arg(args, 0);
    for i in start..n {
        if let Some(v) = elem(vm, o, i)?
            && strict_equals(&v, &target)
        {
            return Ok(Value::Number(i as f64));
        }
    }
    Ok(Value::Number(-1.0))
}

fn array_last_index_of(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object(&this)?;
    let n = length_of(vm, o)?;
    if n == 0 {
        return Ok(Value::Number(-1.0));
    }
    let from = if args.len() > 1 {
        let k = to_integer_or_infinity(vm.to_number(&args[1])?);
        if k < 0.0 { n as f64 + k } else { k.min(n as f64 - 1.0) }
    } else {
        n as f64 - 1.0
    };
    let target = arg(args, 0);
    let mut i = from;
    while i >= 0.0 {
        if let Some(v) = elem(vm, o, i as usize)?
            && strict_equals(&v, &target)
        {
            return Ok(Value::Number(i));
        }
        i -= 1.0;
    }
    Ok(Value::Number(-1.0))
}

fn array_includes(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object(&this)?;
    let n = length_of(vm, o)?;
    let start = rel_index(vm, &arg(args, 1), n, 0)?;
    let target = arg(args, 0);
    for i in start..n {
        let v = elem(vm, o, i)?.unwrap_or(Value::Undefined);
        if same_value_zero(&v, &target) {
            return Ok(Value::Bool(true));
        }
    }
    Ok(Value::Bool(false))
}

/// Runs `f(element, index, array)` over the present elements in order.
fn each(vm: &mut Vm, this: &Value, args: &[Value], mut visit: impl FnMut(&mut Vm, usize, Value, Value) -> Result<bool, Value>) -> Result<(), Value> {
    let o = vm.to_object(this)?;
    let f = callback(vm, args)?;
    let this_arg = arg(args, 1);
    let n = length_of(vm, o)?;
    for i in 0..n {
        if let Some(v) = elem(vm, o, i)? {
            let r = vm.call(&f, this_arg.clone(), &[v.clone(), Value::Number(i as f64), Value::Object(o)])?;
            if !visit(vm, i, v, r)? {
                break;
            }
        }
    }
    Ok(())
}

fn array_map(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object(&this)?;
    let n = length_of(vm, o)?;
    let mut out = vec![Value::Empty; n];
    each(vm, &this, args, |_, i, _, r| {
        out[i] = r;
        Ok(true)
    })?;
    Ok(vm.new_array(out))
}

fn array_for_each(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    each(vm, &this, args, |_, _, _, _| Ok(true))?;
    Ok(Value::Undefined)
}

fn array_filter(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let mut out = Vec::new();
    each(vm, &this, args, |_, _, v, r| {
        if r.truthy() {
            out.push(v);
        }
        Ok(true)
    })?;
    Ok(vm.new_array(out))
}

fn array_some(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let mut found = false;
    each(vm, &this, args, |_, _, _, r| {
        found = r.truthy();
        Ok(!found)
    })?;
    Ok(Value::Bool(found))
}

fn array_every(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let mut all = true;
    each(vm, &this, args, |_, _, _, r| {
        all = r.truthy();
        Ok(all)
    })?;
    Ok(Value::Bool(all))
}

/// `find` family: visits holes too, front to back or back to front.
fn find(vm: &mut Vm, this: &Value, args: &[Value], reverse: bool) -> Result<Option<(usize, Value)>, Value> {
    let o = vm.to_object(this)?;
    let f = callback(vm, args)?;
    let this_arg = arg(args, 1);
    let n = length_of(vm, o)?;
    for k in 0..n {
        let i = if reverse { n - 1 - k } else { k };
        let v = elem(vm, o, i)?.unwrap_or(Value::Undefined);
        let r = vm.call(&f, this_arg.clone(), &[v.clone(), Value::Number(i as f64), Value::Object(o)])?;
        if r.truthy() {
            return Ok(Some((i, v)));
        }
    }
    Ok(None)
}

fn array_find(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    Ok(find(vm, &this, args, false)?.map(|(_, v)| v).unwrap_or(Value::Undefined))
}

fn array_find_index(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    Ok(Value::Number(find(vm, &this, args, false)?.map(|(i, _)| i as f64).unwrap_or(-1.0)))
}

fn array_find_last(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    Ok(find(vm, &this, args, true)?.map(|(_, v)| v).unwrap_or(Value::Undefined))
}

fn array_find_last_index(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    Ok(Value::Number(find(vm, &this, args, true)?.map(|(i, _)| i as f64).unwrap_or(-1.0)))
}

fn reduce(vm: &mut Vm, this: &Value, args: &[Value], reverse: bool) -> R {
    let o = vm.to_object(this)?;
    let f = callback(vm, args)?;
    let n = length_of(vm, o)?;
    let order: Vec<usize> = if reverse { (0..n).rev().collect() } else { (0..n).collect() };
    let mut it = order.into_iter();
    let mut acc = if args.len() >= 2 {
        args[1].clone()
    } else {
        loop {
            match it.next() {
                Some(i) => {
                    if let Some(v) = elem(vm, o, i)? {
                        break v;
                    }
                }
                None => return Err(vm.type_error("Reduce of empty array with no initial value")),
            }
        }
    };
    for i in it {
        if let Some(v) = elem(vm, o, i)? {
            acc = vm.call(&f, Value::Undefined, &[acc, v, Value::Number(i as f64), Value::Object(o)])?;
        }
    }
    Ok(acc)
}

fn array_reduce(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    reduce(vm, &this, args, false)
}

fn array_reduce_right(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    reduce(vm, &this, args, true)
}

fn array_slice(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object(&this)?;
    let n = length_of(vm, o)?;
    let start = rel_index(vm, &arg(args, 0), n, 0)?;
    let end = rel_index(vm, &arg(args, 1), n, n)?;
    let mut out = Vec::new();
    for i in start..end.max(start) {
        out.push(elem(vm, o, i)?.unwrap_or(Value::Empty));
    }
    Ok(vm.new_array(out))
}

fn array_splice(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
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
            let c = to_integer_or_infinity(vm.to_number(&args[1])?);
            c.clamp(0.0, (n - start) as f64) as usize
        }
    };
    let items: Vec<Value> = args.iter().skip(2).cloned().collect();
    let removed: Vec<Value> = elements(vm, o).splice(start..start + count, items).collect();
    Ok(vm.new_array(removed))
}

fn array_concat(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let mut out = Vec::new();
    let first = Value::Object(vm.to_object(&this)?);
    for v in std::iter::once(&first).chain(args.iter()) {
        match v {
            Value::Object(o) if matches!(vm.heap.get(*o).kind, ObjectKind::Array(_)) => {
                if let ObjectKind::Array(el) = &vm.heap.get(*o).kind {
                    out.extend(el.iter().cloned());
                }
            }
            other => out.push(other.clone()),
        }
    }
    Ok(vm.new_array(out))
}

fn array_reverse(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    if !is_real_array(vm, &this) {
        return generic_mutator(vm, &this, _args, array_reverse);
    }
    let o = array_mut(vm, &this)?;
    elements(vm, o).reverse();
    Ok(this)
}

fn sort_compare(vm: &mut Vm, cmp: &Value, a: &Value, b: &Value) -> Result<Ordering, Value> {
    match (a.is_undefined(), b.is_undefined()) {
        (true, true) => return Ok(Ordering::Equal),
        (true, false) => return Ok(Ordering::Greater),
        (false, true) => return Ok(Ordering::Less),
        _ => {}
    }
    if cmp.is_undefined() {
        let x = vm.to_string(a)?;
        let y = vm.to_string(b)?;
        return Ok(x.encode_utf16().cmp(y.encode_utf16()));
    }
    let r = vm.call(cmp, Value::Undefined, &[a.clone(), b.clone()])?;
    let n = vm.to_number(&r)?;
    Ok(if n > 0.0 {
        Ordering::Greater
    } else if n < 0.0 {
        Ordering::Less
    } else {
        Ordering::Equal
    })
}

/// A stable merge sort that can call back into script.
fn merge_sort(vm: &mut Vm, v: Vec<Value>, cmp: &Value) -> Result<Vec<Value>, Value> {
    if v.len() <= 1 {
        return Ok(v);
    }
    let mut left = v;
    let right = left.split_off(left.len() / 2);
    let left = merge_sort(vm, left, cmp)?;
    let right = merge_sort(vm, right, cmp)?;
    let mut out = Vec::with_capacity(left.len() + right.len());
    let (mut i, mut j) = (0, 0);
    while i < left.len() && j < right.len() {
        if sort_compare(vm, cmp, &left[i], &right[j])? == Ordering::Greater {
            out.push(right[j].clone());
            j += 1;
        } else {
            out.push(left[i].clone());
            i += 1;
        }
    }
    out.extend_from_slice(&left[i..]);
    out.extend_from_slice(&right[j..]);
    Ok(out)
}

fn array_sort(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    if !is_real_array(vm, &this) {
        return generic_mutator(vm, &this, args, array_sort);
    }
    let cmp = arg(args, 0);
    if !cmp.is_undefined() && !vm.is_callable(&cmp) {
        return Err(vm.type_error("The comparison function must be either a function or undefined"));
    }
    let o = array_mut(vm, &this)?;
    let all = elements(vm, o).clone();
    let holes = all.iter().filter(|v| matches!(v, Value::Empty)).count();
    let values: Vec<Value> = all.into_iter().filter(|v| !matches!(v, Value::Empty)).collect();
    let mut sorted = merge_sort(vm, values, &cmp)?;
    sorted.extend(std::iter::repeat_n(Value::Empty, holes));
    *elements(vm, o) = sorted;
    Ok(this)
}

fn array_fill(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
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

fn flatten_into(vm: &mut Vm, out: &mut Vec<Value>, items: Vec<Value>, depth: f64) {
    for v in items {
        if depth >= 1.0
            && let Value::Object(o) = &v
            && matches!(vm.heap.get(*o).kind, ObjectKind::Array(_))
        {
            let inner: Vec<Value> = match &vm.heap.get(*o).kind {
                ObjectKind::Array(el) => el.iter().filter(|x| !matches!(x, Value::Empty)).cloned().collect(),
                _ => Vec::new(),
            };
            flatten_into(vm, out, inner, depth - 1.0);
        } else if !matches!(v, Value::Empty) {
            out.push(v);
        }
    }
}

fn array_flat(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let depth = match arg(args, 0) {
        Value::Undefined => 1.0,
        v => to_integer_or_infinity(vm.to_number(&v)?),
    };
    let o = vm.to_object(&this)?;
    let items = list_from_array_like(vm, &Value::Object(o))?;
    let mut out = Vec::new();
    flatten_into(vm, &mut out, items, depth);
    Ok(vm.new_array(out))
}

fn array_flat_map(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let mapped = array_map(vm, this, args, None)?;
    let items = vm.array_values(&mapped);
    let mut out = Vec::new();
    flatten_into(vm, &mut out, items, 1.0);
    Ok(vm.new_array(out))
}

fn array_at(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object(&this)?;
    let n = length_of(vm, o)? as f64;
    let k = to_integer_or_infinity(vm.to_number(&arg(args, 0))?);
    let i = if k < 0.0 { n + k } else { k };
    if i < 0.0 || i >= n {
        return Ok(Value::Undefined);
    }
    Ok(elem(vm, o, i as usize)?.unwrap_or(Value::Undefined))
}

fn array_keys(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object(&this)?;
    let n = length_of(vm, o)?;
    let keys = (0..n).map(|i| Value::Number(i as f64)).collect();
    let a = vm.new_array(keys);
    let target = a.as_object().expect("array");
    Ok(vm.new_iterator(IterState::Array { target, index: 0 }))
}

fn array_values_iter(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    let target = vm.to_object(&this)?;
    if !matches!(vm.heap.get(target).kind, ObjectKind::Array(_)) {
        let items = list_from_array_like(vm, &this)?;
        let a = vm.new_array(items);
        let target = a.as_object().expect("array");
        return Ok(vm.new_iterator(IterState::Array { target, index: 0 }));
    }
    Ok(vm.new_iterator(IterState::Array { target, index: 0 }))
}

fn array_entries(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object(&this)?;
    let items = list_from_array_like(vm, &Value::Object(o))?;
    let mut pairs = Vec::with_capacity(items.len());
    for (i, v) in items.into_iter().enumerate() {
        pairs.push(vm.new_array(vec![Value::Number(i as f64), v]));
    }
    let a = vm.new_array(pairs);
    let target = a.as_object().expect("array");
    Ok(vm.new_iterator(IterState::Array { target, index: 0 }))
}

fn iterator_next(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    let next = vm.iter_next(&this)?;
    let r = new_plain(vm);
    let done = next.is_none();
    vm.define(r, Rc::from("value"), next.unwrap_or(Value::Undefined));
    vm.define(r, Rc::from("done"), Value::Bool(done));
    Ok(Value::Object(r))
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

fn this_str(vm: &mut Vm, this: &Value) -> Result<Rc<str>, Value> {
    match this {
        Value::String(s) => Ok(s.clone()),
        Value::Undefined | Value::Null => Err(vm.type_error("String.prototype method called on null or undefined")),
        Value::Object(o) => {
            if let ObjectKind::StringBox(s) = &vm.heap.get(*o).kind {
                return Ok(s.clone());
            }
            vm.to_string(this)
        }
        _ => vm.to_string(this),
    }
}

fn units(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn from_units(u: &[u16]) -> Value {
    Value::String(Rc::from(String::from_utf16_lossy(u)))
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

fn string_ctor(vm: &mut Vm, _this: Value, args: &[Value], nt: Option<ObjRef>) -> R {
    let s = if args.is_empty() {
        Rc::from("")
    } else if nt.is_none()
        && let Value::Symbol(id) = args[0]
    {
        Rc::from(vm.symbol_to_string(id))
    } else {
        vm.to_string(&args[0])?
    };
    match nt {
        None => Ok(Value::String(s)),
        Some(_) => {
            let proto = proto_from(vm, nt, vm.realm.string_proto)?;
            Ok(Value::Object(vm.heap.alloc(Object::new(Some(proto), ObjectKind::StringBox(s)))))
        }
    }
}

fn string_from_char_code(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let mut u = Vec::with_capacity(args.len());
    for a in args {
        u.push(to_uint32(vm.to_number(a)?) as u16);
    }
    Ok(from_units(&u))
}

fn string_from_code_point(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let mut s = String::new();
    for a in args {
        let n = vm.to_number(a)?;
        match (n.fract() == 0.0 && (0.0..=1114111.0).contains(&n)).then(|| char::from_u32(n as u32)) {
            Some(Some(c)) => s.push(c),
            Some(None) => s.push('\u{FFFD}'),
            None => return Err(vm.range_error(&format!("Invalid code point {}", number_to_string(n)))),
        }
    }
    Ok(Value::String(Rc::from(s)))
}

fn pos_arg(vm: &mut Vm, args: &[Value], i: usize) -> Result<f64, Value> {
    Ok(to_integer_or_infinity(vm.to_number(&arg(args, i))?))
}

fn string_char_at(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let s = this_str(vm, &this)?;
    let i = pos_arg(vm, args, 0)?;
    if i < 0.0 {
        return Ok(Value::str(""));
    }
    Ok(utf16_at(&s, i as usize).map(|u| from_units(&[u])).unwrap_or(Value::str("")))
}

fn string_char_code_at(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let s = this_str(vm, &this)?;
    let i = pos_arg(vm, args, 0)?;
    if i < 0.0 {
        return Ok(Value::Number(f64::NAN));
    }
    Ok(Value::Number(utf16_at(&s, i as usize).map(|u| u as f64).unwrap_or(f64::NAN)))
}

fn string_code_point_at(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let s = this_str(vm, &this)?;
    let i = pos_arg(vm, args, 0)?;
    let u = units(&s);
    if i < 0.0 || i as usize >= u.len() {
        return Ok(Value::Undefined);
    }
    let i = i as usize;
    let first = u[i];
    if (0xD800..0xDC00).contains(&first)
        && let Some(&second) = u.get(i + 1)
        && (0xDC00..0xE000).contains(&second)
    {
        let cp = 0x10000 + ((first as u32 - 0xD800) << 10) + (second as u32 - 0xDC00);
        return Ok(Value::Number(cp as f64));
    }
    Ok(Value::Number(first as f64))
}

fn string_index_of(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let s = units(&this_str(vm, &this)?);
    let needle = units(&vm.to_string(&arg(args, 0))?);
    let from = pos_arg(vm, args, 1)?.clamp(0.0, s.len() as f64) as usize;
    Ok(Value::Number(find_units(&s, &needle, from).map(|i| i as f64).unwrap_or(-1.0)))
}

fn string_last_index_of(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let s = units(&this_str(vm, &this)?);
    let needle = units(&vm.to_string(&arg(args, 0))?);
    let n = vm.to_number(&arg(args, 1))?;
    let from = if n.is_nan() { f64::INFINITY } else { to_integer_or_infinity(n) };
    if needle.len() > s.len() {
        return Ok(Value::Number(-1.0));
    }
    let max = from.clamp(0.0, (s.len() - needle.len()) as f64) as usize;
    let found = (0..=max).rev().find(|&i| s[i..i + needle.len()] == needle[..]);
    Ok(Value::Number(found.map(|i| i as f64).unwrap_or(-1.0)))
}

fn string_includes(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let r = string_index_of(vm, this, args, None)?;
    Ok(Value::Bool(!matches!(r, Value::Number(n) if n < 0.0)))
}

fn string_starts_with(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let s = units(&this_str(vm, &this)?);
    let needle = units(&vm.to_string(&arg(args, 0))?);
    let from = pos_arg(vm, args, 1)?.clamp(0.0, s.len() as f64) as usize;
    Ok(Value::Bool(s[from..].starts_with(&needle)))
}

fn string_ends_with(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let s = units(&this_str(vm, &this)?);
    let needle = units(&vm.to_string(&arg(args, 0))?);
    let end = match arg(args, 1) {
        Value::Undefined => s.len(),
        v => to_integer_or_infinity(vm.to_number(&v)?).clamp(0.0, s.len() as f64) as usize,
    };
    Ok(Value::Bool(s[..end].ends_with(&needle)))
}

fn string_slice(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let s = this_str(vm, &this)?;
    let n = utf16_len(&s);
    let start = rel_index(vm, &arg(args, 0), n, 0)?;
    let end = rel_index(vm, &arg(args, 1), n, n)?;
    Ok(Value::String(Rc::from(utf16_slice(&s, start, end.max(start)))))
}

fn string_substring(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let s = this_str(vm, &this)?;
    let n = utf16_len(&s) as f64;
    let a = pos_arg(vm, args, 0)?.clamp(0.0, n) as usize;
    let b = match arg(args, 1) {
        Value::Undefined => n as usize,
        v => to_integer_or_infinity(vm.to_number(&v)?).clamp(0.0, n) as usize,
    };
    Ok(Value::String(Rc::from(utf16_slice(&s, a.min(b), a.max(b)))))
}

fn string_substr(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let s = this_str(vm, &this)?;
    let n = utf16_len(&s);
    let start = rel_index(vm, &arg(args, 0), n, 0)?;
    let len = match arg(args, 1) {
        Value::Undefined => n - start,
        v => to_integer_or_infinity(vm.to_number(&v)?).clamp(0.0, (n - start) as f64) as usize,
    };
    Ok(Value::String(Rc::from(utf16_slice(&s, start, start + len))))
}

fn string_to_upper(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    Ok(Value::String(Rc::from(this_str(vm, &this)?.to_uppercase())))
}

fn string_to_lower(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    Ok(Value::String(Rc::from(this_str(vm, &this)?.to_lowercase())))
}

fn string_trim(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    Ok(Value::str(this_str(vm, &this)?.trim_matches(is_js_whitespace)))
}

fn string_trim_start(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    Ok(Value::str(this_str(vm, &this)?.trim_start_matches(is_js_whitespace)))
}

fn string_trim_end(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    Ok(Value::str(this_str(vm, &this)?.trim_end_matches(is_js_whitespace)))
}

fn string_split(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let s = this_str(vm, &this)?;
    let limit = match arg(args, 1) {
        Value::Undefined => u32::MAX as usize,
        v => to_uint32(vm.to_number(&v)?) as usize,
    };
    let sep = arg(args, 0);
    let mut out = Vec::new();
    if limit == 0 {
        return Ok(vm.new_array(out));
    }
    if sep.is_undefined() {
        return Ok(vm.new_array(vec![Value::String(s)]));
    }
    if let Value::Object(ro) = sep
        && let ObjectKind::RegExp(re) = &vm.heap.get(ro).kind
    {
        let re = Rc::clone(re);
        return string_split_regexp(vm, &s, &re, limit);
    }
    let sep = units(&vm.to_string(&sep)?);
    let u = units(&s);
    if sep.is_empty() {
        out.extend(u.iter().take(limit).map(|c| from_units(&[*c])));
        return Ok(vm.new_array(out));
    }
    let mut start = 0;
    while let Some(i) = find_units(&u, &sep, start) {
        out.push(from_units(&u[start..i]));
        if out.len() >= limit {
            return Ok(vm.new_array(out));
        }
        start = i + sep.len();
    }
    out.push(from_units(&u[start..]));
    Ok(vm.new_array(out))
}

fn string_repeat(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let s = this_str(vm, &this)?;
    let n = pos_arg(vm, args, 0)?;
    if n < 0.0 || n.is_infinite() || n * s.len() as f64 > (1u64 << 29) as f64 {
        return Err(vm.range_error(&format!("Invalid count value: {}", number_to_string(n))));
    }
    Ok(Value::String(Rc::from(s.repeat(n as usize))))
}

fn pad(vm: &mut Vm, this: Value, args: &[Value], at_start: bool) -> R {
    let s = this_str(vm, &this)?;
    let target = to_integer_or_infinity(vm.to_number(&arg(args, 0))?);
    let len = utf16_len(&s);
    let filler = match arg(args, 1) {
        Value::Undefined => units(" "),
        v => units(&vm.to_string(&v)?),
    };
    if target <= len as f64 || filler.is_empty() {
        return Ok(Value::String(s));
    }
    if target > (1u64 << 29) as f64 {
        return Err(vm.range_error("Invalid string length"));
    }
    let need = target as usize - len;
    let fill: Vec<u16> = filler.iter().cycle().take(need).copied().collect();
    let fill = String::from_utf16_lossy(&fill);
    Ok(Value::String(Rc::from(if at_start { format!("{fill}{s}") } else { format!("{s}{fill}") })))
}

fn string_pad_start(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    pad(vm, this, args, true)
}

fn string_pad_end(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    pad(vm, this, args, false)
}

fn string_concat(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let mut s = this_str(vm, &this)?.to_string();
    for a in args {
        s.push_str(&vm.to_string(a)?);
    }
    Ok(Value::String(Rc::from(s)))
}

fn string_at(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let s = this_str(vm, &this)?;
    let n = utf16_len(&s) as f64;
    let k = pos_arg(vm, args, 0)?;
    let i = if k < 0.0 { n + k } else { k };
    if i < 0.0 || i >= n {
        return Ok(Value::Undefined);
    }
    Ok(utf16_at(&s, i as usize).map(|u| from_units(&[u])).unwrap_or(Value::Undefined))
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

fn replace(vm: &mut Vm, this: Value, args: &[Value], all: bool) -> R {
    let s = this_str(vm, &this)?;
    let search = arg(args, 0);
    let replacement = arg(args, 1);
    if let Value::Object(ro) = search
        && let ObjectKind::RegExp(re) = &vm.heap.get(ro).kind
    {
        let re = Rc::clone(re);
        if all && !re.flags.global {
            return Err(vm.type_error("String.prototype.replaceAll called with a non-global RegExp argument"));
        }
        return string_replace_regexp(vm, &s, ro, &re, &replacement);
    }
    let pattern = vm.to_string(&search)?;
    let func = vm.is_callable(&replacement);
    let template = if func { Rc::from("") } else { vm.to_string(&replacement)? };
    let mut out = String::new();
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
            let r = vm.call(&replacement, Value::Undefined, &[Value::String(pattern.clone()), Value::Number(pos), Value::String(s.clone())])?;
            out.push_str(&vm.to_string(&r)?);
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
    Ok(Value::String(Rc::from(out)))
}

fn string_replace(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    replace(vm, this, args, false)
}

fn string_replace_all(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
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
    replacement: &Value,
) -> R {
    let func = vm.is_callable(replacement);
    let template = if func { Rc::from("") } else { vm.to_string(replacement)? };
    let u = units_cached(vm, s);
    let global = re.flags.global;
    let mut matches = Vec::new();
    if global {
        vm.set(&Value::Object(ro), Rc::from("lastIndex"), Value::Number(0.0), false)?;
        let mut pos = 0usize;
        while pos <= u.len() {
            let Some(m) = rx(vm, re, s, pos)? else { break };
            let next_pos = if m.end == m.start { re.advance_index(s, m.end) } else { m.end };
            matches.push(m);
            pos = next_pos;
        }
        vm.set(&Value::Object(ro), Rc::from("lastIndex"), Value::Number(0.0), false)?;
    } else if let Some(m) = regexp_exec_raw(vm, ro, re, s)? {
        matches.push(m);
    }

    let mut out = String::new();
    let mut cursor = 0usize;
    for m in &matches {
        if m.start >= cursor {
            out.push_str(&String::from_utf16_lossy(&u[cursor..m.start]));
            if func {
                let mut cb_args = Vec::with_capacity(m.captures.len() + 4);
                cb_args.push(from_units(&u[m.start..m.end]));
                for cap in &m.captures {
                    cb_args.push(match cap {
                        Some((a, b)) => from_units(&u[*a..*b]),
                        None => Value::Undefined,
                    });
                }
                cb_args.push(Value::Number(m.start as f64));
                cb_args.push(Value::String(Rc::clone(s)));
                if !re.named_groups.is_empty() {
                    cb_args.push(build_groups_obj(vm, &u, m, &re.named_groups));
                }
                let r = vm.call(replacement, Value::Undefined, &cb_args)?;
                out.push_str(&vm.to_string(&r)?);
            } else {
                out.push_str(&expand_regexp_replacement(&template, &u, m, &re.named_groups));
            }
            cursor = m.end;
        }
    }
    if cursor <= u.len() {
        out.push_str(&String::from_utf16_lossy(&u[cursor..]));
    }
    Ok(Value::String(Rc::from(out)))
}

fn string_split_regexp(vm: &mut Vm, s: &Rc<str>, re: &crate::regexp::CompiledRegExp, limit: usize) -> R {
    let u = units_cached(vm, s);
    if u.is_empty() {
        if rx(vm, re, s, 0)?.is_some() {
            return Ok(vm.new_array(Vec::new()));
        }
        return Ok(vm.new_array(vec![Value::String(Rc::clone(s))]));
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
            return Ok(vm.new_array(out));
        }
        for cap in &m.captures {
            out.push(match cap {
                Some((a, b)) => from_units(&u[*a..*b]),
                None => Value::Undefined,
            });
            if out.len() >= limit {
                return Ok(vm.new_array(out));
            }
        }
        p = m.end;
        q = if m.end == m.start { re.advance_index(s, m.end) } else { m.end };
    }
    out.push(from_units(&u[p..]));
    Ok(vm.new_array(out))
}

fn to_regexp_obj(vm: &mut Vm, v: &Value, default_flags: &str) -> Result<(ObjRef, Rc<crate::regexp::CompiledRegExp>), Value> {
    if let Value::Object(o) = v
        && let ObjectKind::RegExp(re) = &vm.heap.get(*o).kind
    {
        return Ok((*o, Rc::clone(re)));
    }
    let pat = if v.is_undefined() { Rc::from("") } else { vm.to_string(v)? };
    let o = vm.new_regexp(&pat, default_flags, None)?;
    let ObjectKind::RegExp(re) = &vm.heap.get(o).kind else { unreachable!() };
    Ok((o, Rc::clone(re)))
}

fn string_match(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let s = this_str(vm, &this)?;
    let (ro, re) = to_regexp_obj(vm, &arg(args, 0), "")?;
    if !re.flags.global {
        return regexp_exec_on(vm, ro, &re, &s);
    }
    vm.set(&Value::Object(ro), Rc::from("lastIndex"), Value::Number(0.0), false)?;
    let u = units_cached(vm, &s);
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos <= u.len() {
        let Some(m) = rx(vm, &re, &s, pos)? else { break };
        out.push(from_units(&u[m.start..m.end]));
        pos = if m.end == m.start { re.advance_index(&s, m.end) } else { m.end };
    }
    vm.set(&Value::Object(ro), Rc::from("lastIndex"), Value::Number(0.0), false)?;
    if out.is_empty() {
        Ok(Value::Null)
    } else {
        Ok(vm.new_array(out))
    }
}

fn string_match_all(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let s = this_str(vm, &this)?;
    let a0 = arg(args, 0);
    let (_, re) = if let Value::Object(o) = a0
        && let ObjectKind::RegExp(re) = &vm.heap.get(o).kind
    {
        if !re.flags.global {
            return Err(vm.type_error("String.prototype.matchAll called with a non-global RegExp argument"));
        }
        (o, Rc::clone(re))
    } else {
        to_regexp_obj(vm, &a0, "g")?
    };
    let u = units_cached(vm, &s);
    let mut results = Vec::new();
    let mut pos = 0usize;
    while pos <= u.len() {
        let Some(m) = rx(vm, &re, &s, pos)? else { break };
        let next_pos = if m.end == m.start { re.advance_index(&s, m.end) } else { m.end };
        results.push(build_match_array(vm, &s, &u, &m, &re.named_groups));
        pos = next_pos;
    }
    let Value::Object(arr) = vm.new_array(results) else { unreachable!() };
    let it = vm.heap.alloc(Object::new(
        Some(vm.realm.iterator_proto),
        ObjectKind::Iterator(IterState::Array { target: arr, index: 0 }),
    ));
    Ok(Value::Object(it))
}

fn string_search(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let s = this_str(vm, &this)?;
    let (_, re) = to_regexp_obj(vm, &arg(args, 0), "")?;
    let idx = rx(vm, &re, &s, 0)?.map(|m| m.start as f64).unwrap_or(-1.0);
    Ok(Value::Number(idx))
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
    constructor(vm, "RegExp", 2, regexp_ctor, p);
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
}

fn regexp_ctor(vm: &mut Vm, _this: Value, args: &[Value], nt: Option<ObjRef>) -> R {
    let pat_arg = arg(args, 0);
    let flags_arg = arg(args, 1);
    if nt.is_none()
        && flags_arg.is_undefined()
        && let Value::Object(o) = pat_arg
        && matches!(vm.heap.get(o).kind, ObjectKind::RegExp(_))
    {
        return Ok(Value::Object(o));
    }
    let (pattern, flags) = if let Value::Object(o) = pat_arg
        && let ObjectKind::RegExp(re) = &vm.heap.get(o).kind
    {
        let src = re.source.to_string();
        let fl = if flags_arg.is_undefined() {
            re.flags.to_canonical_string()
        } else {
            vm.to_string(&flags_arg)?.to_string()
        };
        (src, fl)
    } else {
        let src = if pat_arg.is_undefined() { String::new() } else { vm.to_string(&pat_arg)?.to_string() };
        let fl = if flags_arg.is_undefined() { String::new() } else { vm.to_string(&flags_arg)?.to_string() };
        (src, fl)
    };
    let proto = proto_from(vm, nt, vm.realm.regexp_proto)?;
    let obj = vm.new_regexp(&pattern, &flags, Some(proto))?;
    Ok(Value::Object(obj))
}

fn this_regexp(vm: &mut Vm, this: &Value) -> Result<(ObjRef, Rc<crate::regexp::CompiledRegExp>), Value> {
    if let Value::Object(o) = this
        && let ObjectKind::RegExp(re) = &vm.heap.get(*o).kind
    {
        return Ok((*o, Rc::clone(re)));
    }
    Err(vm.type_error("Method RegExp.prototype called on incompatible receiver"))
}

fn regexp_exec_raw(
    vm: &mut Vm,
    ro: ObjRef,
    re: &crate::regexp::CompiledRegExp,
    s: &Rc<str>,
) -> Result<Option<crate::regexp::MatchResult>, Value> {
    let stateful = re.flags.global || re.flags.sticky;
    let last_index = if stateful {
        let li_val = vm.get(&Value::Object(ro), "lastIndex")?;
        let n = to_integer_or_infinity(vm.to_number(&li_val)?);
        if n < 0.0 { 0usize } else { n.min(u32::MAX as f64) as usize }
    } else {
        0
    };
    let len16 = utf16_len(s);
    if stateful && last_index > len16 {
        vm.set(&Value::Object(ro), Rc::from("lastIndex"), Value::Number(0.0), false)?;
        return Ok(None);
    }
    match rx(vm, re, s, last_index)? {
        Some(m) => {
            if stateful {
                vm.set(&Value::Object(ro), Rc::from("lastIndex"), Value::Number(m.end as f64), false)?;
            }
            Ok(Some(m))
        }
        None => {
            if stateful {
                vm.set(&Value::Object(ro), Rc::from("lastIndex"), Value::Number(0.0), false)?;
            }
            Ok(None)
        }
    }
}

fn build_groups_obj(vm: &mut Vm, u: &[u16], m: &crate::regexp::MatchResult, named: &[(Rc<str>, usize)]) -> Value {
    let g = vm.heap.alloc(Object::new(None, ObjectKind::Ordinary));
    for (name, idx) in named {
        let val = match m.captures.get(*idx).copied().flatten() {
            Some((a, b)) => from_units(&u[a..b]),
            None => Value::Undefined,
        };
        vm.define(g, Rc::clone(name), val);
    }
    Value::Object(g)
}

fn build_match_array(
    vm: &mut Vm,
    s: &Rc<str>,
    u: &[u16],
    m: &crate::regexp::MatchResult,
    named: &[(Rc<str>, usize)],
) -> Value {
    let mut items = Vec::with_capacity(1 + m.captures.len());
    items.push(from_units(&u[m.start..m.end]));
    for cap in &m.captures {
        items.push(match cap {
            Some((a, b)) => from_units(&u[*a..*b]),
            None => Value::Undefined,
        });
    }
    let arr = vm.new_array(items);
    if let Value::Object(ao) = arr {
        vm.define(ao, Rc::from("index"), Value::Number(m.start as f64));
        vm.define(ao, Rc::from("input"), Value::String(Rc::clone(s)));
        let groups = if named.is_empty() {
            Value::Undefined
        } else {
            build_groups_obj(vm, u, m, named)
        };
        vm.define(ao, Rc::from("groups"), groups);
    }
    arr
}

fn regexp_exec_on(vm: &mut Vm, ro: ObjRef, re: &crate::regexp::CompiledRegExp, s: &Rc<str>) -> R {
    let Some(m) = regexp_exec_raw(vm, ro, re, s)? else {
        return Ok(Value::Null);
    };
    let u = units_cached(vm, s);
    Ok(build_match_array(vm, s, &u, &m, &re.named_groups))
}

fn regexp_exec(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let (ro, re) = this_regexp(vm, &this)?;
    let s = vm.to_string(&arg(args, 0))?;
    regexp_exec_on(vm, ro, &re, &s)
}

fn regexp_test(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let (ro, re) = this_regexp(vm, &this)?;
    let s = vm.to_string(&arg(args, 0))?;
    Ok(Value::Bool(regexp_exec_raw(vm, ro, &re, &s)?.is_some()))
}

fn regexp_to_string(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    let src = vm.get(&this, "source")?;
    let fl = vm.get(&this, "flags")?;
    let s = vm.to_string(&src)?;
    let f = vm.to_string(&fl)?;
    Ok(Value::String(Rc::from(format!("/{s}/{f}"))))
}

fn regexp_get_source(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    if let Value::Object(o) = this
        && let ObjectKind::RegExp(re) = &vm.heap.get(o).kind
    {
        return Ok(Value::String(Rc::clone(&re.source)));
    }
    Ok(Value::str("(?:)"))
}

fn regexp_get_flags(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    let (_, re) = this_regexp(vm, &this)?;
    Ok(Value::String(Rc::from(re.flags.to_canonical_string())))
}

fn regexp_get_global(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    Ok(Value::Bool(this_regexp(vm, &this)?.1.flags.global))
}
fn regexp_get_ignore_case(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    Ok(Value::Bool(this_regexp(vm, &this)?.1.flags.ignore_case))
}
fn regexp_get_multiline(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    Ok(Value::Bool(this_regexp(vm, &this)?.1.flags.multiline))
}
fn regexp_get_dot_all(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    Ok(Value::Bool(this_regexp(vm, &this)?.1.flags.dot_all))
}
fn regexp_get_unicode(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    Ok(Value::Bool(this_regexp(vm, &this)?.1.flags.unicode))
}
fn regexp_get_sticky(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    Ok(Value::Bool(this_regexp(vm, &this)?.1.flags.sticky))
}
fn regexp_get_has_indices(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    Ok(Value::Bool(this_regexp(vm, &this)?.1.flags.has_indices))
}
fn regexp_get_unicode_sets(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    Ok(Value::Bool(this_regexp(vm, &this)?.1.flags.unicode_sets))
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
    let g = vm.global;
    method(vm, g, "queueMicrotask", 1, global_queue_microtask);
}

fn global_queue_microtask(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let f = arg(args, 0);
    if !vm.is_callable(&f) {
        return Err(vm.type_error("queueMicrotask argument is not a function"));
    }
    vm.jobs.push_back(crate::vm::Job::Callback { func: f, this: Value::Undefined, args: Vec::new() });
    Ok(Value::Undefined)
}

fn promise_ctor(vm: &mut Vm, _this: Value, args: &[Value], nt: Option<ObjRef>) -> R {
    if nt.is_none() {
        return Err(vm.type_error("Promise constructor cannot be invoked without 'new'"));
    }
    let executor = arg(args, 0);
    if !vm.is_callable(&executor) {
        return Err(vm.type_error("Promise resolver is not a function"));
    }
    let proto = proto_from(vm, nt, vm.realm.promise_proto)?;
    let p = vm.new_promise(Some(proto));
    let (res, rej) = vm.make_promise_resolvers(p);
    if let Err(e) = vm.call(&executor, Value::Undefined, &[res, rej]) {
        vm.reject_promise(p, e);
    }
    Ok(Value::Object(p))
}

fn this_promise(vm: &mut Vm, this: &Value) -> Result<ObjRef, Value> {
    if let Value::Object(o) = this
        && matches!(vm.heap.get(*o).kind, ObjectKind::Promise(_))
    {
        return Ok(*o);
    }
    Err(vm.type_error("Method Promise.prototype called on incompatible receiver"))
}

fn promise_proto_then(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let p = this_promise(vm, &this)?;
    let f1 = arg(args, 0);
    let f2 = arg(args, 1);
    let on_ful = vm.is_callable(&f1).then_some(f1);
    let on_rej = vm.is_callable(&f2).then_some(f2);
    let next = vm.promise_then(p, on_ful, on_rej);
    Ok(Value::Object(next))
}

fn promise_proto_catch(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let then = vm.get(&this, "then")?;
    vm.call(&then, this, &[Value::Undefined, arg(args, 0)])
}

fn promise_proto_finally(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let p = this_promise(vm, &this)?;
    let cb = arg(args, 0);
    if !vm.is_callable(&cb) {
        let next = vm.promise_then(p, None, None);
        return Ok(Value::Object(next));
    }
    let f_ful = vm.heap.alloc(Object::new(
        Some(vm.realm.function_proto),
        ObjectKind::PromiseHelper(PromiseHelperKind::Finally { on_finally: cb.clone(), is_reject: false }),
    ));
    let f_rej = vm.heap.alloc(Object::new(
        Some(vm.realm.function_proto),
        ObjectKind::PromiseHelper(PromiseHelperKind::Finally { on_finally: cb, is_reject: true }),
    ));
    let next = vm.promise_then(p, Some(Value::Object(f_ful)), Some(Value::Object(f_rej)));
    Ok(Value::Object(next))
}

fn promise_static_resolve(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let p = vm.promise_resolve_value(arg(args, 0))?;
    Ok(Value::Object(p))
}

fn promise_static_reject(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let p = vm.new_promise(None);
    vm.reject_promise(p, arg(args, 0));
    Ok(Value::Object(p))
}

fn promise_static_with_resolvers(vm: &mut Vm, _this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    let p = vm.new_promise(None);
    let (resolve, reject) = vm.make_promise_resolvers(p);
    let obj = new_plain(vm);
    vm.define(obj, Rc::from("promise"), Value::Object(p));
    vm.define(obj, Rc::from("resolve"), resolve);
    vm.define(obj, Rc::from("reject"), reject);
    Ok(Value::Object(obj))
}

fn promise_static_all(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let out_p = vm.new_promise(None);
    let items = match vm.iterate_to_vec(&arg(args, 0)) {
        Ok(v) => v,
        Err(e) => {
            vm.reject_promise(out_p, e);
            return Ok(Value::Object(out_p));
        }
    };
    if items.is_empty() {
        let arr = vm.new_array(Vec::new());
        vm.resolve_promise(out_p, arr)?;
        return Ok(Value::Object(out_p));
    }
    let Value::Object(results) = vm.new_array(vec![Value::Undefined; items.len()]) else { unreachable!() };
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
                on_fulfilled: Some(Value::Object(on_ful)),
                on_rejected: Some(Value::Object(rej_fn)),
                next: None,
                async_resume: None,
            },
        );
    }
    Ok(Value::Object(out_p))
}

fn promise_static_all_settled(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let out_p = vm.new_promise(None);
    let items = match vm.iterate_to_vec(&arg(args, 0)) {
        Ok(v) => v,
        Err(e) => {
            vm.reject_promise(out_p, e);
            return Ok(Value::Object(out_p));
        }
    };
    if items.is_empty() {
        let arr = vm.new_array(Vec::new());
        vm.resolve_promise(out_p, arr)?;
        return Ok(Value::Object(out_p));
    }
    let Value::Object(results) = vm.new_array(vec![Value::Undefined; items.len()]) else { unreachable!() };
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
                on_fulfilled: Some(Value::Object(on_ful)),
                on_rejected: Some(Value::Object(on_rej)),
                next: None,
                async_resume: None,
            },
        );
    }
    Ok(Value::Object(out_p))
}

fn promise_static_race(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let out_p = vm.new_promise(None);
    let items = match vm.iterate_to_vec(&arg(args, 0)) {
        Ok(v) => v,
        Err(e) => {
            vm.reject_promise(out_p, e);
            return Ok(Value::Object(out_p));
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
    Ok(Value::Object(out_p))
}

fn promise_static_any(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let out_p = vm.new_promise(None);
    let items = match vm.iterate_to_vec(&arg(args, 0)) {
        Ok(v) => v,
        Err(e) => {
            vm.reject_promise(out_p, e);
            return Ok(Value::Object(out_p));
        }
    };
    if items.is_empty() {
        let errs = vm.new_array(Vec::new());
        let err = vm.make_error(vm.realm.error_proto, "All promises were rejected");
        if let Value::Object(eo) = err {
            vm.define_hidden(eo, "name", Value::str("AggregateError"));
            vm.define(eo, Rc::from("errors"), errs);
        }
        vm.reject_promise(out_p, err);
        return Ok(Value::Object(out_p));
    }
    let Value::Object(errors) = vm.new_array(vec![Value::Undefined; items.len()]) else { unreachable!() };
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
                on_fulfilled: Some(Value::Object(res_fn)),
                on_rejected: Some(Value::Object(on_rej)),
                next: None,
                async_resume: None,
            },
        );
    }
    Ok(Value::Object(out_p))
}

fn generator_next(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let Some(g) = this.as_object() else {
        return Err(vm.type_error("Generator.prototype.next called on non-object"));
    };
    vm.resume_generator(g, crate::vm::GenResume::Next, arg(args, 0))
}

fn generator_return(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let Some(g) = this.as_object() else {
        return Err(vm.type_error("Generator.prototype.return called on non-object"));
    };
    vm.resume_generator(g, crate::vm::GenResume::Return, arg(args, 0))
}

fn generator_throw(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let Some(g) = this.as_object() else {
        return Err(vm.type_error("Generator.prototype.throw called on non-object"));
    };
    vm.resume_generator(g, crate::vm::GenResume::Throw, arg(args, 0))
}

fn async_generator_next(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let Some(g) = this.as_object() else {
        return Err(vm.type_error("AsyncGenerator.prototype.next called on non-object"));
    };
    Ok(Value::Object(vm.async_gen_enqueue(g, crate::vm::GenResume::Next, arg(args, 0))))
}

fn async_generator_return(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let Some(g) = this.as_object() else {
        return Err(vm.type_error("AsyncGenerator.prototype.return called on non-object"));
    };
    Ok(Value::Object(vm.async_gen_enqueue(g, crate::vm::GenResume::Return, arg(args, 0))))
}

fn async_generator_throw(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let Some(g) = this.as_object() else {
        return Err(vm.type_error("AsyncGenerator.prototype.throw called on non-object"));
    };
    Ok(Value::Object(vm.async_gen_enqueue(g, crate::vm::GenResume::Throw, arg(args, 0))))
}

fn string_locale_compare(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let a = this_str(vm, &this)?;
    let b = vm.to_string(&arg(args, 0))?;
    Ok(Value::Number(match a.cmp(&b) {
        Ordering::Less => -1.0,
        Ordering::Equal => 0.0,
        Ordering::Greater => 1.0,
    }))
}

fn string_value_of(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    match &this {
        Value::String(_) => Ok(this),
        Value::Object(o) => match &vm.heap.get(*o).kind {
            ObjectKind::StringBox(s) => Ok(Value::String(s.clone())),
            _ => Err(vm.type_error("String.prototype.valueOf requires that 'this' be a String")),
        },
        _ => Err(vm.type_error("String.prototype.valueOf requires that 'this' be a String")),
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
        vm.heap.insert_prop(c, Rc::from(k), Property::frozen(Value::Number(v)));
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

fn this_number(vm: &mut Vm, this: &Value) -> Result<f64, Value> {
    match this {
        Value::Number(n) => Ok(*n),
        Value::Object(o) => match vm.heap.get(*o).kind {
            ObjectKind::NumberBox(n) => Ok(n),
            _ => Err(vm.type_error("Number.prototype method requires that 'this' be a Number")),
        },
        _ => Err(vm.type_error("Number.prototype method requires that 'this' be a Number")),
    }
}

fn number_ctor(vm: &mut Vm, _this: Value, args: &[Value], nt: Option<ObjRef>) -> R {
    let n = if args.is_empty() {
        0.0
    } else {
        match vm.to_numeric(&args[0])? {
            Value::Number(x) => x,
            Value::BigInt(b) => b.to_f64(),
            _ => unreachable!(),
        }
    };
    match nt {
        None => Ok(Value::Number(n)),
        Some(_) => {
            let proto = proto_from(vm, nt, vm.realm.number_proto)?;
            Ok(Value::Object(vm.heap.alloc(Object::new(Some(proto), ObjectKind::NumberBox(n)))))
        }
    }
}

// ---------------------------------------------------------------------------
// BigInt

fn install_bigint(vm: &mut Vm, realm: crate::vm::Realm) {
    let p = realm.bigint_proto;
    let c = make_native(vm, "BigInt", 1, bigint_ctor, false);
    vm.heap.insert_prop(c, Rc::from("prototype"), Property::frozen(Value::Object(p)));
    vm.define_hidden(p, "constructor", Value::Object(c));
    let g = vm.global;
    vm.define_hidden(g, "BigInt", Value::Object(c));
    method(vm, c, "asIntN", 2, bigint_as_int_n);
    method(vm, c, "asUintN", 2, bigint_as_uint_n);
    method(vm, p, "toString", 0, bigint_to_string);
    method(vm, p, "toLocaleString", 0, bigint_to_string);
    method(vm, p, "valueOf", 0, bigint_value_of);
    let tag_sym = realm.sym_to_string_tag;
    vm.heap.get_mut(p).insert_sym(
        tag_sym,
        Property { slot: Slot::Data(Value::str("BigInt")), enumerable: false, writable: false, configurable: true },
    );
}

fn bigint_ctor(vm: &mut Vm, _this: Value, args: &[Value], nt: Option<ObjRef>) -> R {
    if nt.is_some() {
        return Err(vm.type_error("BigInt is not a constructor"));
    }
    let prim = vm.to_primitive(&arg(args, 0), Hint::Number)?;
    match prim {
        Value::Number(n) => crate::bigint::BigInt::from_f64_exact(n)
            .map(|b| Value::BigInt(Rc::new(b)))
            .map_err(|m| vm.range_error(m)),
        _ => Ok(Value::BigInt(vm.to_bigint(&prim)?)),
    }
}

fn this_bigint(vm: &mut Vm, this: &Value) -> Result<Rc<crate::bigint::BigInt>, Value> {
    match this {
        Value::BigInt(b) => Ok(Rc::clone(b)),
        Value::Object(o) => match &vm.heap.get(*o).kind {
            ObjectKind::BigIntBox(b) => Ok(Rc::clone(b)),
            _ => Err(vm.type_error("BigInt.prototype method requires a BigInt")),
        },
        _ => Err(vm.type_error("BigInt.prototype method requires a BigInt")),
    }
}

fn bigint_to_string(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let b = this_bigint(vm, &this)?;
    let radix = if arg(args, 0).is_undefined() {
        10
    } else {
        let r = vm.to_number(&arg(args, 0))?.trunc();
        if !(2.0..=36.0).contains(&r) {
            return Err(vm.range_error("toString() radix must be between 2 and 36"));
        }
        r as u32
    };
    Ok(Value::String(Rc::from(b.to_radix_string(radix))))
}

fn bigint_value_of(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    Ok(Value::BigInt(this_bigint(vm, &this)?))
}

fn bigint_bit_index(vm: &mut Vm, v: &Value) -> Result<usize, Value> {
    let n = vm.to_number(v)?;
    if n.is_nan() || n == 0.0 {
        return Ok(0);
    }
    if n < 0.0 || !n.is_finite() || n > (crate::bigint::MAX_BIGINT_BITS as f64) {
        return Err(vm.range_error("Invalid bit width for BigInt.asIntN / asUintN"));
    }
    Ok(n.trunc() as usize)
}

fn bigint_as_int_n(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let bits = bigint_bit_index(vm, &arg(args, 0))?;
    let b = vm.to_bigint(&arg(args, 1))?;
    Ok(Value::BigInt(Rc::new(b.as_int_n(bits))))
}

fn bigint_as_uint_n(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let bits = bigint_bit_index(vm, &arg(args, 0))?;
    let b = vm.to_bigint(&arg(args, 1))?;
    Ok(Value::BigInt(Rc::new(b.as_uint_n(bits))))
}

fn number_is_integer(_vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    Ok(Value::Bool(matches!(arg(args, 0), Value::Number(n) if n.is_finite() && n.fract() == 0.0)))
}

fn number_is_safe_integer(_vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    Ok(Value::Bool(matches!(arg(args, 0), Value::Number(n) if n.is_finite() && n.fract() == 0.0 && n.abs() <= 9007199254740991.0)))
}

fn number_is_finite(_vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    Ok(Value::Bool(matches!(arg(args, 0), Value::Number(n) if n.is_finite())))
}

fn number_is_nan(_vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    Ok(Value::Bool(matches!(arg(args, 0), Value::Number(n) if n.is_nan())))
}

fn number_to_string_m(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let x = this_number(vm, &this)?;
    let radix = match arg(args, 0) {
        Value::Undefined => 10.0,
        v => to_integer_or_infinity(vm.to_number(&v)?),
    };
    if !(2.0..=36.0).contains(&radix) {
        return Err(vm.range_error("toString() radix must be between 2 and 36"));
    }
    let s = if radix == 10.0 { number_to_string(x) } else { number_to_string_radix(x, radix as u32) };
    Ok(Value::String(Rc::from(s)))
}

fn number_to_fixed(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let x = this_number(vm, &this)?;
    let d = pos_arg(vm, args, 0)?;
    if !(0.0..=100.0).contains(&d) {
        return Err(vm.range_error("toFixed() digits argument must be between 0 and 100"));
    }
    if !x.is_finite() || x.abs() >= 1e21 {
        return Ok(Value::String(Rc::from(number_to_string(x))));
    }
    let x = if x == 0.0 { 0.0 } else { x };
    Ok(Value::String(Rc::from(format!("{:.*}", d as usize, x))))
}

/// Rust's `{:e}` output (`1.5e3`, `2e-7`) in JavaScript's form (`1.5e+3`, `2e-7`).
fn js_exponent(s: String) -> String {
    match s.split_once('e') {
        Some((m, e)) if !e.starts_with('-') => format!("{m}e+{e}"),
        _ => s,
    }
}

fn number_to_exponential(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let x = this_number(vm, &this)?;
    let fd = arg(args, 0);
    let digits = if fd.is_undefined() { None } else { Some(to_integer_or_infinity(vm.to_number(&fd)?)) };
    if !x.is_finite() {
        return Ok(Value::String(Rc::from(number_to_string(x))));
    }
    if let Some(d) = digits
        && !(0.0..=100.0).contains(&d)
    {
        return Err(vm.range_error("toExponential() argument must be between 0 and 100"));
    }
    let x = if x == 0.0 { 0.0 } else { x };
    let s = match digits {
        Some(d) => format!("{:.*e}", d as usize, x),
        None => format!("{x:e}"),
    };
    Ok(Value::String(Rc::from(js_exponent(s))))
}

fn number_to_precision(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let x = this_number(vm, &this)?;
    let pv = arg(args, 0);
    if pv.is_undefined() {
        return Ok(Value::String(Rc::from(number_to_string(x))));
    }
    let p = to_integer_or_infinity(vm.to_number(&pv)?);
    if !x.is_finite() {
        return Ok(Value::String(Rc::from(number_to_string(x))));
    }
    if !(1.0..=100.0).contains(&p) {
        return Err(vm.range_error("toPrecision() argument must be between 1 and 100"));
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
    Ok(Value::String(Rc::from(out)))
}

fn number_value_of(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    Ok(Value::Number(this_number(vm, &this)?))
}

fn install_boolean(vm: &mut Vm, realm: crate::vm::Realm) {
    let p = realm.boolean_proto;
    constructor(vm, "Boolean", 1, boolean_ctor, p);
    method(vm, p, "toString", 0, boolean_to_string);
    method(vm, p, "valueOf", 0, boolean_value_of);
}

fn this_bool(vm: &mut Vm, this: &Value) -> Result<bool, Value> {
    match this {
        Value::Bool(b) => Ok(*b),
        Value::Object(o) => match vm.heap.get(*o).kind {
            ObjectKind::BooleanBox(b) => Ok(b),
            _ => Err(vm.type_error("Boolean.prototype method requires that 'this' be a Boolean")),
        },
        _ => Err(vm.type_error("Boolean.prototype method requires that 'this' be a Boolean")),
    }
}

fn boolean_ctor(vm: &mut Vm, _this: Value, args: &[Value], nt: Option<ObjRef>) -> R {
    let b = arg(args, 0).truthy();
    match nt {
        None => Ok(Value::Bool(b)),
        Some(_) => {
            let proto = proto_from(vm, nt, vm.realm.boolean_proto)?;
            Ok(Value::Object(vm.heap.alloc(Object::new(Some(proto), ObjectKind::BooleanBox(b)))))
        }
    }
}

fn boolean_to_string(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    Ok(Value::str(if this_bool(vm, &this)? { "true" } else { "false" }))
}

fn boolean_value_of(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    Ok(Value::Bool(this_bool(vm, &this)?))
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
        vm.define_hidden(proto, "name", Value::str(name));
        vm.define_hidden(proto, "message", Value::str(""));
        match base {
            None => base = Some(c),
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

fn error_stack_get(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    let Value::Object(o) = this else { return Ok(Value::Undefined) };
    Ok(vm.materialize_stack(o).unwrap_or(Value::Undefined))
}

fn error_stack_set(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    if let Value::Object(o) = this {
        vm.define_hidden(o, "stack", arg(args, 0));
    }
    Ok(Value::Undefined)
}

fn construct_error(vm: &mut Vm, args: &[Value], nt: Option<ObjRef>, default: ObjRef) -> R {
    let proto = proto_from(vm, nt, default)?;
    let o = vm.heap.alloc(Object::new(Some(proto), ObjectKind::Error));
    let msg = arg(args, 0);
    if !msg.is_undefined() {
        let m = vm.to_string(&msg)?;
        vm.define_hidden(o, "message", Value::String(m));
    }
    if let Value::Object(opts) = arg(args, 1)
        && vm.has_property(opts, "cause")?
    {
        let cause = vm.get(&Value::Object(opts), "cause")?;
        vm.define_hidden(o, "cause", cause);
    }
    vm.attach_stack(o);
    Ok(Value::Object(o))
}

fn error_ctor(vm: &mut Vm, _this: Value, args: &[Value], nt: Option<ObjRef>) -> R {
    let p = vm.realm.error_proto;
    construct_error(vm, args, nt, p)
}

fn type_error_ctor(vm: &mut Vm, _this: Value, args: &[Value], nt: Option<ObjRef>) -> R {
    let p = vm.realm.type_error_proto;
    construct_error(vm, args, nt, p)
}

fn range_error_ctor(vm: &mut Vm, _this: Value, args: &[Value], nt: Option<ObjRef>) -> R {
    let p = vm.realm.range_error_proto;
    construct_error(vm, args, nt, p)
}

fn reference_error_ctor(vm: &mut Vm, _this: Value, args: &[Value], nt: Option<ObjRef>) -> R {
    let p = vm.realm.reference_error_proto;
    construct_error(vm, args, nt, p)
}

fn syntax_error_ctor(vm: &mut Vm, _this: Value, args: &[Value], nt: Option<ObjRef>) -> R {
    let p = vm.realm.syntax_error_proto;
    construct_error(vm, args, nt, p)
}

fn uri_error_ctor(vm: &mut Vm, _this: Value, args: &[Value], nt: Option<ObjRef>) -> R {
    let p = vm.realm.uri_error_proto;
    construct_error(vm, args, nt, p)
}

fn error_to_string(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    if !matches!(this, Value::Object(_)) {
        return Err(vm.type_error("Error.prototype.toString called on non-object"));
    }
    let name = match vm.get(&this, "name")? {
        Value::Undefined => Rc::from("Error"),
        v => vm.to_string(&v)?,
    };
    let msg = match vm.get(&this, "message")? {
        Value::Undefined => Rc::from(""),
        v => vm.to_string(&v)?,
    };
    Ok(Value::String(Rc::from(match (name.is_empty(), msg.is_empty()) {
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
    vm.define_hidden(g, "Math", Value::Object(m));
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
        vm.heap.insert_prop(m, Rc::from(k), Property::frozen(Value::Number(v)));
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

fn unary(vm: &mut Vm, args: &[Value], f: fn(f64) -> f64) -> R {
    let x = vm.to_number(&arg(args, 0))?;
    Ok(Value::Number(f(x)))
}

fn binary(vm: &mut Vm, args: &[Value], f: fn(f64, f64) -> f64) -> R {
    let x = vm.to_number(&arg(args, 0))?;
    let y = vm.to_number(&arg(args, 1))?;
    Ok(Value::Number(f(x, y)))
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

fn math_max(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let mut r = f64::NEG_INFINITY;
    let mut nan = false;
    for a in args {
        let x = vm.to_number(a)?;
        if x.is_nan() {
            nan = true;
        } else if x > r || (x == 0.0 && r == 0.0 && r.is_sign_negative()) {
            r = x;
        }
    }
    Ok(Value::Number(if nan { f64::NAN } else { r }))
}

fn math_min(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let mut r = f64::INFINITY;
    let mut nan = false;
    for a in args {
        let x = vm.to_number(a)?;
        if x.is_nan() {
            nan = true;
        } else if x < r || (x == 0.0 && r == 0.0 && x.is_sign_negative()) {
            r = x;
        }
    }
    Ok(Value::Number(if nan { f64::NAN } else { r }))
}

fn math_hypot(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let mut nums = Vec::with_capacity(args.len());
    for a in args {
        nums.push(vm.to_number(a)?);
    }
    if nums.iter().any(|x| x.is_infinite()) {
        return Ok(Value::Number(f64::INFINITY));
    }
    Ok(Value::Number(nums.iter().map(|x| x * x).sum::<f64>().sqrt()))
}

thread_local! {
    static RNG: Cell<u64> = Cell::new({
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0);
        t | 1
    });
}

/// xorshift64*: fast and good enough for `Math.random` (not for cryptography).
fn math_random(_vm: &mut Vm, _this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    let r = RNG.with(|s| {
        let mut x = s.get();
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        s.set(x);
        x.wrapping_mul(0x2545F4914F6CDD1D)
    });
    Ok(Value::Number((r >> 11) as f64 / (1u64 << 53) as f64))
}

// ---------------------------------------------------------------------------
// JSON

fn install_json(vm: &mut Vm) {
    let j = new_plain(vm);
    let g = vm.global;
    vm.define_hidden(g, "JSON", Value::Object(j));
    method(vm, j, "stringify", 3, json_stringify);
    method(vm, j, "parse", 2, json_parse);
}

fn json_quote(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

struct JsonWriter {
    gap: String,
    stack: Vec<ObjRef>,
}

impl JsonWriter {
    fn write(&mut self, vm: &mut Vm, key: &str, mut v: Value, indent: &str, out: &mut String) -> Result<bool, Value> {
        if let Value::Object(_) = v {
            let to_json = vm.get(&v, "toJSON")?;
            if vm.is_callable(&to_json) {
                v = vm.call(&to_json, v, &[Value::str(key)])?;
            }
        }
        if let Value::Object(o) = v {
            match vm.heap.get(o).kind.clone() {
                ObjectKind::NumberBox(_) => v = Value::Number(vm.to_number(&v)?),
                ObjectKind::BigIntBox(b) => v = Value::BigInt(b),
                ObjectKind::StringBox(_) => v = Value::String(vm.to_string(&v)?),
                ObjectKind::BooleanBox(b) => v = Value::Bool(b),
                _ => {}
            }
        }
        match &v {
            Value::Null => out.push_str("null"),
            Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Value::Number(n) if n.is_finite() => out.push_str(&number_to_string(*n)),
            Value::Number(_) => out.push_str("null"),
            Value::BigInt(_) => return Err(vm.type_error("Do not know how to serialize a BigInt")),
            Value::String(s) => json_quote(s, out),
            Value::Object(o) if !vm.is_callable(&v) => {
                let o = *o;
                if self.stack.contains(&o) {
                    return Err(vm.type_error("Converting circular structure to JSON"));
                }
                self.stack.push(o);
                let inner = format!("{indent}{}", self.gap);
                let is_array = matches!(vm.heap.get(o).kind, ObjectKind::Array(_));
                let mut parts: Vec<String> = Vec::new();
                if is_array {
                    let n = length_of(vm, o)?;
                    for i in 0..n {
                        let item = vm.get(&v, &i.to_string())?;
                        let mut s = String::new();
                        if !self.write(vm, &i.to_string(), item, &inner, &mut s)? {
                            s = "null".into();
                        }
                        parts.push(s);
                    }
                } else {
                    for k in vm.own_keys(o, true) {
                        let item = vm.get(&v, &k)?;
                        let mut s = String::new();
                        json_quote(&k, &mut s);
                        s.push(':');
                        if !self.gap.is_empty() {
                            s.push(' ');
                        }
                        if self.write(vm, &k, item, &inner, &mut s)? {
                            parts.push(s);
                        }
                    }
                }
                self.stack.pop();
                let (open, close) = if is_array { ('[', ']') } else { ('{', '}') };
                out.push(open);
                if !parts.is_empty() {
                    if self.gap.is_empty() {
                        out.push_str(&parts.join(","));
                    } else {
                        let sep = format!(",\n{inner}");
                        out.push('\n');
                        out.push_str(&inner);
                        out.push_str(&parts.join(&sep));
                        out.push('\n');
                        out.push_str(indent);
                    }
                }
                out.push(close);
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
}

fn json_stringify(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let gap = match arg(args, 2) {
        Value::Number(n) => " ".repeat(n.clamp(0.0, 10.0) as usize),
        Value::String(s) => s.chars().take(10).collect(),
        _ => String::new(),
    };
    let mut w = JsonWriter { gap, stack: Vec::new() };
    let mut out = String::new();
    if w.write(vm, "", arg(args, 0), "", &mut out)? {
        Ok(Value::String(Rc::from(out)))
    } else {
        Ok(Value::Undefined)
    }
}

struct JsonParser<'a> {
    s: &'a [u8],
    src: &'a str,
    i: usize,
}

impl JsonParser<'_> {
    fn ws(&mut self) {
        while self.i < self.s.len() && matches!(self.s[self.i], b' ' | b'\t' | b'\n' | b'\r') {
            self.i += 1;
        }
    }

    fn fail(&self, vm: &mut Vm) -> Value {
        match self.src[self.i.min(self.src.len())..].chars().next() {
            Some(c) => vm.syntax_error(&format!("Unexpected token '{c}' in JSON at position {}", self.i)),
            None => vm.syntax_error("Unexpected end of JSON input"),
        }
    }

    fn value(&mut self, vm: &mut Vm) -> R {
        self.ws();
        let Some(&c) = self.s.get(self.i) else { return Err(self.fail(vm)) };
        match c {
            b'{' => {
                self.i += 1;
                let o = new_plain(vm);
                self.ws();
                if self.s.get(self.i) == Some(&b'}') {
                    self.i += 1;
                    return Ok(Value::Object(o));
                }
                loop {
                    self.ws();
                    if self.s.get(self.i) != Some(&b'"') {
                        return Err(self.fail(vm));
                    }
                    let k = self.string(vm)?;
                    self.ws();
                    if self.s.get(self.i) != Some(&b':') {
                        return Err(self.fail(vm));
                    }
                    self.i += 1;
                    let v = self.value(vm)?;
                    if &*k == "__proto__" {
                        vm.heap.insert_prop(o, k, Property::data(v));
                    } else {
                        vm.define(o, k, v);
                    }
                    self.ws();
                    match self.s.get(self.i) {
                        Some(b',') => self.i += 1,
                        Some(b'}') => {
                            self.i += 1;
                            return Ok(Value::Object(o));
                        }
                        _ => return Err(self.fail(vm)),
                    }
                }
            }
            b'[' => {
                self.i += 1;
                let mut items = Vec::new();
                self.ws();
                if self.s.get(self.i) == Some(&b']') {
                    self.i += 1;
                    return Ok(vm.new_array(items));
                }
                loop {
                    items.push(self.value(vm)?);
                    self.ws();
                    match self.s.get(self.i) {
                        Some(b',') => self.i += 1,
                        Some(b']') => {
                            self.i += 1;
                            return Ok(vm.new_array(items));
                        }
                        _ => return Err(self.fail(vm)),
                    }
                }
            }
            b'"' => Ok(Value::String(self.string(vm)?)),
            b't' if self.s[self.i..].starts_with(b"true") => {
                self.i += 4;
                Ok(Value::Bool(true))
            }
            b'f' if self.s[self.i..].starts_with(b"false") => {
                self.i += 5;
                Ok(Value::Bool(false))
            }
            b'n' if self.s[self.i..].starts_with(b"null") => {
                self.i += 4;
                Ok(Value::Null)
            }
            b'-' | b'0'..=b'9' => self.number(vm),
            _ => Err(self.fail(vm)),
        }
    }

    fn number(&mut self, vm: &mut Vm) -> R {
        let start = self.i;
        if self.s[self.i] == b'-' {
            self.i += 1;
        }
        let digits = |p: &mut Self| {
            let st = p.i;
            while p.i < p.s.len() && p.s[p.i].is_ascii_digit() {
                p.i += 1;
            }
            p.i - st
        };
        match self.s.get(self.i) {
            Some(b'0') => self.i += 1,
            Some(b'1'..=b'9') => {
                digits(self);
            }
            _ => return Err(self.fail(vm)),
        }
        if self.s.get(self.i) == Some(&b'.') {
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
        Ok(Value::Number(self.src[start..self.i].parse().unwrap_or(f64::NAN)))
    }

    fn string(&mut self, vm: &mut Vm) -> Result<Rc<str>, Value> {
        self.i += 1;
        let mut u: Vec<u16> = Vec::new();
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

fn json_parse(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let text = vm.to_string(&arg(args, 0))?;
    let mut p = JsonParser { s: text.as_bytes(), src: &text, i: 0 };
    let v = p.value(vm)?;
    p.ws();
    if p.i < p.s.len() {
        return Err(p.fail(vm));
    }
    Ok(v)
}

// ---------------------------------------------------------------------------
// console and globals

fn install_console(vm: &mut Vm) {
    let c = new_plain(vm);
    let g = vm.global;
    vm.define_hidden(g, "console", Value::Object(c));
    for name in ["log", "info", "warn", "error", "debug"] {
        method(vm, c, name, 0, console_log);
    }
}

fn console_log(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let parts: Vec<String> = args.iter().map(|a| vm.display(a)).collect();
    vm.console.push(parts.join(" "));
    Ok(Value::Undefined)
}

fn install_globals(vm: &mut Vm) {
    let g = vm.global;
    method(vm, g, "eval", 1, global_eval);
    method(vm, g, "parseInt", 2, global_parse_int);
    method(vm, g, "parseFloat", 1, global_parse_float);
    method(vm, g, "isNaN", 1, global_is_nan);
    method(vm, g, "isFinite", 1, global_is_finite);
    method(vm, g, "encodeURI", 1, global_encode_uri);
    method(vm, g, "decodeURI", 1, global_decode_uri);
    method(vm, g, "encodeURIComponent", 1, global_encode_uri_component);
    method(vm, g, "decodeURIComponent", 1, global_decode_uri_component);
}

fn global_eval(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let v = arg(args, 0);
    let Value::String(s) = v else {
        return Ok(v);
    };
    vm.eval_script(&s)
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

fn uri_decode(vm: &mut Vm, s: &str, reserve_uri: bool) -> Result<String, Value> {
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
            return Err(vm.uri_error("URI malformed"));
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
                return Err(vm.uri_error("URI malformed"));
            };
            let mut utf8 = [0u8; 4];
            utf8[0] = first;
            for j in 1..seq_len {
                let Some(b) = read_pct(i + j * 3) else {
                    return Err(vm.uri_error("URI malformed"));
                };
                if b & 0xC0 != 0x80 {
                    return Err(vm.uri_error("URI malformed"));
                }
                utf8[j] = b;
            }
            let Ok(piece) = std::str::from_utf8(&utf8[..seq_len]) else {
                return Err(vm.uri_error("URI malformed"));
            };
            out.push_str(piece);
            i += seq_len * 3;
        }
    }
    Ok(out)
}

fn global_encode_uri(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let s = vm.to_string(&arg(args, 0))?;
    Ok(Value::String(Rc::from(uri_encode(&s, true))))
}

fn global_decode_uri(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let s = vm.to_string(&arg(args, 0))?;
    Ok(Value::String(Rc::from(uri_decode(vm, &s, true)?)))
}

fn global_encode_uri_component(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let s = vm.to_string(&arg(args, 0))?;
    Ok(Value::String(Rc::from(uri_encode(&s, false))))
}

fn global_decode_uri_component(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let s = vm.to_string(&arg(args, 0))?;
    Ok(Value::String(Rc::from(uri_decode(vm, &s, false)?)))
}

fn global_parse_int(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let s = vm.to_string(&arg(args, 0))?;
    let radix = to_int32(vm.to_number(&arg(args, 1))?);
    Ok(Value::Number(parse_int(&s, radix)))
}

fn global_parse_float(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let s = vm.to_string(&arg(args, 0))?;
    Ok(Value::Number(parse_float(&s)))
}

fn global_is_nan(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    Ok(Value::Bool(vm.to_number(&arg(args, 0))?.is_nan()))
}

fn global_is_finite(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    Ok(Value::Bool(vm.to_number(&arg(args, 0))?.is_finite()))
}

/// Runs a regex search, turning a blown backtracking budget into a catchable error.
fn rx(
    vm: &mut Vm,
    re: &crate::regexp::CompiledRegExp,
    s: &Rc<str>,
    pos: usize,
) -> Result<Option<crate::regexp::MatchResult>, Value> {
    let unicode = re.is_unicode();
    // Reuse the encoding of the last searched string (a `g` loop searches it many times).
    // The cache holds the `Rc`, so pointer equality means the very same string.
    let enc = match &vm.regex_input {
        Some((k, e)) if Rc::ptr_eq(k, s) && e.unicode == unicode => e.clone(),
        _ => {
            let e = Rc::new(crate::regexp::Encoded::new(s, unicode));
            vm.regex_input = Some((s.clone(), e.clone()));
            e
        }
    };
    re.exec_encoded(&enc, pos).map_err(|_| vm.range_error("Maximum regular expression backtracking exceeded"))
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
