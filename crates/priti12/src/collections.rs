//! Built-in `Symbol`, `Map`, `Set`, `WeakMap`, `WeakSet`, and `Date`.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::heap::*;
use crate::numconv::to_integer_or_infinity;
use crate::value::*;
use crate::vm::Vm;

type R = Result<Value, Value>;

fn arg(args: &[Value], i: usize) -> Value {
    args.get(i).cloned().unwrap_or(Value::Undefined)
}

fn make_native(vm: &mut Vm, name: &str, len: u32, f: NativeFn, ctor: bool) -> ObjRef {
    let o = vm.heap.alloc(Object::new(Some(vm.realm.function_proto), ObjectKind::Native { f, ctor }));
    let props = &mut vm.heap.get_mut(o).props;
    let ro = |v| Property { slot: Slot::Data(v), enumerable: false, writable: false, configurable: true };
    props.insert(Rc::from("length"), ro(Value::Number(len as f64)));
    props.insert(Rc::from("name"), ro(Value::str(name)));
    o
}

fn method(vm: &mut Vm, target: ObjRef, name: &str, len: u32, f: NativeFn) {
    let m = make_native(vm, name, len, f, false);
    vm.define_hidden(target, name, Value::Object(m));
}

fn getter(vm: &mut Vm, target: ObjRef, name: &str, f: NativeFn) {
    let g = make_native(vm, &format!("get {name}"), 0, f, false);
    vm.heap.get_mut(target).props.insert(
        Rc::from(name),
        Property { slot: Slot::Accessor { get: Some(g), set: None }, enumerable: false, writable: true, configurable: true },
    );
}

fn ctor(vm: &mut Vm, name: &str, len: u32, f: NativeFn, proto: ObjRef) -> ObjRef {
    let c = make_native(vm, name, len, f, true);
    vm.heap.get_mut(c).props.insert(Rc::from("prototype"), Property::frozen(Value::Object(proto)));
    vm.define_hidden(proto, "constructor", Value::Object(c));
    let g = vm.global;
    vm.define_hidden(g, name, Value::Object(c));
    c
}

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
    install_symbol(vm, realm);
    install_map(vm, realm);
    install_set(vm, realm);
    install_weak_map(vm, realm);
    install_weak_set(vm, realm);
    install_date(vm, realm);
    install_builtin_iterators(vm, realm);
}

// ---------------------------------------------------------------------------
// Symbol & built-in [Symbol.iterator]

fn install_symbol(vm: &mut Vm, realm: crate::vm::Realm) {
    let p = realm.symbol_proto;
    let c = ctor(vm, "Symbol", 0, symbol_ctor, p);
    method(vm, c, "for", 1, symbol_for);
    method(vm, c, "keyFor", 1, symbol_key_for);
    let frozen = |v| Property::frozen(v);
    let cp = &mut vm.heap.get_mut(c).props;
    cp.insert(Rc::from("iterator"), frozen(Value::Symbol(realm.sym_iterator)));
    cp.insert(Rc::from("asyncIterator"), frozen(Value::Symbol(realm.sym_async_iterator)));
    cp.insert(Rc::from("toPrimitive"), frozen(Value::Symbol(realm.sym_to_primitive)));
    cp.insert(Rc::from("hasInstance"), frozen(Value::Symbol(realm.sym_has_instance)));
    cp.insert(Rc::from("toStringTag"), frozen(Value::Symbol(realm.sym_to_string_tag)));
    cp.insert(Rc::from("species"), frozen(Value::Symbol(realm.sym_species)));
    method(vm, p, "toString", 0, symbol_to_string);
    method(vm, p, "valueOf", 0, symbol_value_of);
    getter(vm, p, "description", symbol_description);
    vm.define_sym_hidden(p, realm.sym_to_string_tag, Value::str("Symbol"));
}

fn install_builtin_iterators(vm: &mut Vm, realm: crate::vm::Realm) {
    let sym_it = realm.sym_iterator;
    let arr_it = make_native(vm, "values", 0, array_sym_iterator, false);
    vm.define_sym_hidden(realm.array_proto, sym_it, Value::Object(arr_it));
    let str_it = make_native(vm, "[Symbol.iterator]", 0, string_sym_iterator, false);
    vm.define_sym_hidden(realm.string_proto, sym_it, Value::Object(str_it));
    let self_it = make_native(vm, "[Symbol.iterator]", 0, iter_return_this, false);
    vm.define_sym_hidden(realm.iterator_proto, sym_it, Value::Object(self_it));
}

fn array_sym_iterator(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object(&this)?;
    Ok(vm.new_iterator(IterState::Array { target: o, index: 0 }))
}

fn string_sym_iterator(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    let s = vm.to_string(&this)?;
    Ok(vm.new_iterator(IterState::String { s, pos: 0 }))
}

fn iter_return_this(_vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    Ok(this)
}

fn symbol_ctor(vm: &mut Vm, _this: Value, args: &[Value], nt: Option<ObjRef>) -> R {
    if nt.is_some() {
        return Err(vm.type_error("Symbol is not a constructor"));
    }
    let desc = match arg(args, 0) {
        Value::Undefined => None,
        v => Some(vm.to_string(&v)?),
    };
    Ok(Value::Symbol(vm.new_symbol(desc)))
}

fn symbol_for(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let key = vm.to_string(&arg(args, 0))?;
    Ok(Value::Symbol(vm.symbol_for(key)))
}

fn symbol_key_for(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let Value::Symbol(id) = arg(args, 0) else {
        return Err(vm.type_error("Symbol.keyFor requires a symbol"));
    };
    Ok(match vm.symbol_key_for(id) {
        Some(k) => Value::String(k),
        None => Value::Undefined,
    })
}

fn this_symbol(vm: &mut Vm, this: &Value) -> Result<SymId, Value> {
    match this {
        Value::Symbol(id) => Ok(*id),
        Value::Object(o) => match vm.heap.get(*o).kind {
            ObjectKind::SymbolBox(id) => Ok(id),
            _ => Err(vm.type_error("Symbol.prototype method requires a Symbol")),
        },
        _ => Err(vm.type_error("Symbol.prototype method requires a Symbol")),
    }
}

fn symbol_to_string(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    let id = this_symbol(vm, &this)?;
    Ok(Value::String(Rc::from(vm.symbol_to_string(id))))
}

fn symbol_value_of(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    Ok(Value::Symbol(this_symbol(vm, &this)?))
}

fn symbol_description(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    let id = this_symbol(vm, &this)?;
    Ok(match vm.symbol_description(id) {
        Some(d) => Value::String(d),
        None => Value::Undefined,
    })
}

// ---------------------------------------------------------------------------
// Map

fn install_map(vm: &mut Vm, realm: crate::vm::Realm) {
    let p = realm.map_proto;
    let c = ctor(vm, "Map", 0, map_ctor, p);
    method(vm, c, "groupBy", 2, map_group_by);
    method(vm, p, "get", 1, map_get);
    method(vm, p, "set", 2, map_set);
    method(vm, p, "has", 1, map_has);
    method(vm, p, "delete", 1, map_delete);
    method(vm, p, "clear", 0, map_clear);
    method(vm, p, "forEach", 1, map_for_each);
    method(vm, p, "keys", 0, map_keys);
    method(vm, p, "values", 0, map_values);
    let entries_fn = make_native(vm, "entries", 0, map_entries, false);
    vm.define_hidden(p, "entries", Value::Object(entries_fn));
    vm.define_sym_hidden(p, realm.sym_iterator, Value::Object(entries_fn));
    vm.define_sym_hidden(p, realm.sym_to_string_tag, Value::str("Map"));
    getter(vm, p, "size", map_size);
}

fn normalize_zero(v: Value) -> Value {
    match v {
        Value::Number(n) if n == 0.0 => Value::Number(0.0),
        other => other,
    }
}

fn this_map(vm: &mut Vm, this: &Value) -> Result<ObjRef, Value> {
    if let Value::Object(o) = this
        && matches!(vm.heap.get(*o).kind, ObjectKind::Map(_))
    {
        return Ok(*o);
    }
    Err(vm.type_error("Method Map.prototype called on incompatible receiver"))
}

fn map_ctor(vm: &mut Vm, _this: Value, args: &[Value], nt: Option<ObjRef>) -> R {
    if nt.is_none() {
        return Err(vm.type_error("Constructor Map requires 'new'"));
    }
    let proto = proto_from(vm, nt, vm.realm.map_proto)?;
    let o = vm.heap.alloc(Object::new(Some(proto), ObjectKind::Map(Vec::new())));
    let init = arg(args, 0);
    if !init.is_nullish() {
        let items = vm.iterate_to_vec(&init)?;
        for entry in items {
            if !matches!(entry, Value::Object(_)) {
                return Err(vm.type_error("Iterator value is not an entry object"));
            }
            let k = normalize_zero(vm.get(&entry, "0")?);
            let v = vm.get(&entry, "1")?;
            map_insert(vm, o, k, v);
        }
    }
    Ok(Value::Object(o))
}

fn map_insert(vm: &mut Vm, o: ObjRef, k: Value, v: Value) {
    let k = normalize_zero(k);
    if let ObjectKind::Map(entries) = &mut vm.heap.get_mut(o).kind {
        for (ek, ev) in entries.iter_mut() {
            if same_value_zero(ek, &k) {
                *ev = v;
                return;
            }
        }
        entries.push((k, v));
    }
}

fn map_get(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let o = this_map(vm, &this)?;
    let k = arg(args, 0);
    if let ObjectKind::Map(entries) = &vm.heap.get(o).kind {
        for (ek, ev) in entries {
            if same_value_zero(ek, &k) {
                return Ok(ev.clone());
            }
        }
    }
    Ok(Value::Undefined)
}

fn map_set(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let o = this_map(vm, &this)?;
    map_insert(vm, o, arg(args, 0), arg(args, 1));
    Ok(this)
}

fn map_has(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let o = this_map(vm, &this)?;
    let k = arg(args, 0);
    let found = match &vm.heap.get(o).kind {
        ObjectKind::Map(entries) => entries.iter().any(|(ek, _)| same_value_zero(ek, &k)),
        _ => false,
    };
    Ok(Value::Bool(found))
}

fn map_delete(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let o = this_map(vm, &this)?;
    let k = arg(args, 0);
    if let ObjectKind::Map(entries) = &mut vm.heap.get_mut(o).kind
        && let Some(pos) = entries.iter().position(|(ek, _)| same_value_zero(ek, &k))
    {
        entries.remove(pos);
        return Ok(Value::Bool(true));
    }
    Ok(Value::Bool(false))
}

fn map_clear(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    let o = this_map(vm, &this)?;
    if let ObjectKind::Map(entries) = &mut vm.heap.get_mut(o).kind {
        entries.clear();
    }
    Ok(Value::Undefined)
}

fn map_size(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    let o = this_map(vm, &this)?;
    let n = match &vm.heap.get(o).kind {
        ObjectKind::Map(entries) => entries.len(),
        _ => 0,
    };
    Ok(Value::Number(n as f64))
}

fn map_for_each(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let o = this_map(vm, &this)?;
    let cb = arg(args, 0);
    if !vm.is_callable(&cb) {
        return Err(vm.type_error("Map.prototype.forEach callback is not a function"));
    }
    let this_arg = arg(args, 1);
    let snap = match &vm.heap.get(o).kind {
        ObjectKind::Map(entries) => entries.clone(),
        _ => Vec::new(),
    };
    for (k, v) in snap {
        vm.call(&cb, this_arg.clone(), &[v, k, this.clone()])?;
    }
    Ok(Value::Undefined)
}

fn map_keys(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    let o = this_map(vm, &this)?;
    let items: Vec<Value> = match &vm.heap.get(o).kind {
        ObjectKind::Map(e) => e.iter().map(|(k, _)| k.clone()).collect(),
        _ => Vec::new(),
    };
    let Value::Object(arr) = vm.new_array(items) else { unreachable!() };
    Ok(vm.new_iterator(IterState::Array { target: arr, index: 0 }))
}

fn map_values(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    let o = this_map(vm, &this)?;
    let items: Vec<Value> = match &vm.heap.get(o).kind {
        ObjectKind::Map(e) => e.iter().map(|(_, v)| v.clone()).collect(),
        _ => Vec::new(),
    };
    let Value::Object(arr) = vm.new_array(items) else { unreachable!() };
    Ok(vm.new_iterator(IterState::Array { target: arr, index: 0 }))
}

fn map_entries(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    let o = this_map(vm, &this)?;
    let pairs: Vec<(Value, Value)> = match &vm.heap.get(o).kind {
        ObjectKind::Map(e) => e.clone(),
        _ => Vec::new(),
    };
    let items: Vec<Value> = pairs.into_iter().map(|(k, v)| vm.new_array(vec![k, v])).collect();
    let Value::Object(arr) = vm.new_array(items) else { unreachable!() };
    Ok(vm.new_iterator(IterState::Array { target: arr, index: 0 }))
}

fn map_group_by(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let items = vm.iterate_to_vec(&arg(args, 0))?;
    let cb = arg(args, 1);
    if !vm.is_callable(&cb) {
        return Err(vm.type_error("Map.groupBy callback is not a function"));
    }
    let m = vm.heap.alloc(Object::new(Some(vm.realm.map_proto), ObjectKind::Map(Vec::new())));
    for (i, item) in items.into_iter().enumerate() {
        let key = normalize_zero(vm.call(&cb, Value::Undefined, &[item.clone(), Value::Number(i as f64)])?);
        let existing = match &vm.heap.get(m).kind {
            ObjectKind::Map(e) => e.iter().find(|(k, _)| same_value_zero(k, &key)).and_then(|(_, v)| v.as_object()),
            _ => None,
        };
        if let Some(arr) = existing {
            if let ObjectKind::Array(el) = &mut vm.heap.get_mut(arr).kind {
                el.push(item);
            }
        } else {
            let arr = vm.new_array(vec![item]);
            map_insert(vm, m, key, arr);
        }
    }
    Ok(Value::Object(m))
}

// ---------------------------------------------------------------------------
// Set

fn install_set(vm: &mut Vm, realm: crate::vm::Realm) {
    let p = realm.set_proto;
    ctor(vm, "Set", 0, set_ctor, p);
    method(vm, p, "add", 1, set_add);
    method(vm, p, "has", 1, set_has);
    method(vm, p, "delete", 1, set_delete);
    method(vm, p, "clear", 0, set_clear);
    method(vm, p, "forEach", 1, set_for_each);
    method(vm, p, "entries", 0, set_entries);
    let values_fn = make_native(vm, "values", 0, set_values, false);
    vm.define_hidden(p, "values", Value::Object(values_fn));
    vm.define_hidden(p, "keys", Value::Object(values_fn));
    vm.define_sym_hidden(p, realm.sym_iterator, Value::Object(values_fn));
    vm.define_sym_hidden(p, realm.sym_to_string_tag, Value::str("Set"));
    getter(vm, p, "size", set_size);
}

fn this_set(vm: &mut Vm, this: &Value) -> Result<ObjRef, Value> {
    if let Value::Object(o) = this
        && matches!(vm.heap.get(*o).kind, ObjectKind::Set(_))
    {
        return Ok(*o);
    }
    Err(vm.type_error("Method Set.prototype called on incompatible receiver"))
}

fn set_insert(vm: &mut Vm, o: ObjRef, v: Value) {
    let v = normalize_zero(v);
    if let ObjectKind::Set(items) = &mut vm.heap.get_mut(o).kind {
        if !items.iter().any(|x| same_value_zero(x, &v)) {
            items.push(v);
        }
    }
}

fn set_ctor(vm: &mut Vm, _this: Value, args: &[Value], nt: Option<ObjRef>) -> R {
    if nt.is_none() {
        return Err(vm.type_error("Constructor Set requires 'new'"));
    }
    let proto = proto_from(vm, nt, vm.realm.set_proto)?;
    let o = vm.heap.alloc(Object::new(Some(proto), ObjectKind::Set(Vec::new())));
    let init = arg(args, 0);
    if !init.is_nullish() {
        let items = vm.iterate_to_vec(&init)?;
        for item in items {
            set_insert(vm, o, item);
        }
    }
    Ok(Value::Object(o))
}

fn set_add(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let o = this_set(vm, &this)?;
    set_insert(vm, o, arg(args, 0));
    Ok(this)
}

fn set_has(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let o = this_set(vm, &this)?;
    let v = arg(args, 0);
    let found = match &vm.heap.get(o).kind {
        ObjectKind::Set(items) => items.iter().any(|x| same_value_zero(x, &v)),
        _ => false,
    };
    Ok(Value::Bool(found))
}

fn set_delete(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let o = this_set(vm, &this)?;
    let v = arg(args, 0);
    if let ObjectKind::Set(items) = &mut vm.heap.get_mut(o).kind
        && let Some(pos) = items.iter().position(|x| same_value_zero(x, &v))
    {
        items.remove(pos);
        return Ok(Value::Bool(true));
    }
    Ok(Value::Bool(false))
}

fn set_clear(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    let o = this_set(vm, &this)?;
    if let ObjectKind::Set(items) = &mut vm.heap.get_mut(o).kind {
        items.clear();
    }
    Ok(Value::Undefined)
}

fn set_size(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    let o = this_set(vm, &this)?;
    let n = match &vm.heap.get(o).kind {
        ObjectKind::Set(items) => items.len(),
        _ => 0,
    };
    Ok(Value::Number(n as f64))
}

fn set_for_each(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let o = this_set(vm, &this)?;
    let cb = arg(args, 0);
    if !vm.is_callable(&cb) {
        return Err(vm.type_error("Set.prototype.forEach callback is not a function"));
    }
    let this_arg = arg(args, 1);
    let snap = match &vm.heap.get(o).kind {
        ObjectKind::Set(items) => items.clone(),
        _ => Vec::new(),
    };
    for v in snap {
        vm.call(&cb, this_arg.clone(), &[v.clone(), v, this.clone()])?;
    }
    Ok(Value::Undefined)
}

fn set_values(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    let o = this_set(vm, &this)?;
    let items = match &vm.heap.get(o).kind {
        ObjectKind::Set(items) => items.clone(),
        _ => Vec::new(),
    };
    let Value::Object(arr) = vm.new_array(items) else { unreachable!() };
    Ok(vm.new_iterator(IterState::Array { target: arr, index: 0 }))
}

fn set_entries(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    let o = this_set(vm, &this)?;
    let items = match &vm.heap.get(o).kind {
        ObjectKind::Set(items) => items.clone(),
        _ => Vec::new(),
    };
    let pairs: Vec<Value> = items.into_iter().map(|v| vm.new_array(vec![v.clone(), v])).collect();
    let Value::Object(arr) = vm.new_array(pairs) else { unreachable!() };
    Ok(vm.new_iterator(IterState::Array { target: arr, index: 0 }))
}

// ---------------------------------------------------------------------------
// WeakMap & WeakSet

fn install_weak_map(vm: &mut Vm, realm: crate::vm::Realm) {
    let p = realm.weak_map_proto;
    ctor(vm, "WeakMap", 0, weak_map_ctor, p);
    method(vm, p, "get", 1, weak_map_get);
    method(vm, p, "set", 2, weak_map_set);
    method(vm, p, "has", 1, weak_map_has);
    method(vm, p, "delete", 1, weak_map_delete);
    vm.define_sym_hidden(p, realm.sym_to_string_tag, Value::str("WeakMap"));
}

fn this_weak_map(vm: &mut Vm, this: &Value) -> Result<ObjRef, Value> {
    if let Value::Object(o) = this
        && matches!(vm.heap.get(*o).kind, ObjectKind::WeakMap(_))
    {
        return Ok(*o);
    }
    Err(vm.type_error("Method WeakMap.prototype called on incompatible receiver"))
}

fn weak_map_ctor(vm: &mut Vm, _this: Value, args: &[Value], nt: Option<ObjRef>) -> R {
    if nt.is_none() {
        return Err(vm.type_error("Constructor WeakMap requires 'new'"));
    }
    let proto = proto_from(vm, nt, vm.realm.weak_map_proto)?;
    let o = vm.heap.alloc(Object::new(Some(proto), ObjectKind::WeakMap(HashMap::new())));
    let init = arg(args, 0);
    if !init.is_nullish() {
        let items = vm.iterate_to_vec(&init)?;
        for entry in items {
            let k = vm.get(&entry, "0")?;
            let Some(ko) = k.as_object() else {
                return Err(vm.type_error("Invalid value used as weak map key"));
            };
            let v = vm.get(&entry, "1")?;
            if let ObjectKind::WeakMap(m) = &mut vm.heap.get_mut(o).kind {
                m.insert(ko, v);
            }
        }
    }
    Ok(Value::Object(o))
}

fn weak_map_get(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let o = this_weak_map(vm, &this)?;
    let Some(k) = arg(args, 0).as_object() else { return Ok(Value::Undefined) };
    Ok(match &vm.heap.get(o).kind {
        ObjectKind::WeakMap(m) => m.get(&k).cloned().unwrap_or(Value::Undefined),
        _ => Value::Undefined,
    })
}

fn weak_map_set(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let o = this_weak_map(vm, &this)?;
    let Some(k) = arg(args, 0).as_object() else {
        return Err(vm.type_error("Invalid value used as weak map key"));
    };
    let v = arg(args, 1);
    if let ObjectKind::WeakMap(m) = &mut vm.heap.get_mut(o).kind {
        m.insert(k, v);
    }
    Ok(this)
}

fn weak_map_has(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let o = this_weak_map(vm, &this)?;
    let Some(k) = arg(args, 0).as_object() else { return Ok(Value::Bool(false)) };
    Ok(Value::Bool(matches!(&vm.heap.get(o).kind, ObjectKind::WeakMap(m) if m.contains_key(&k))))
}

fn weak_map_delete(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let o = this_weak_map(vm, &this)?;
    let Some(k) = arg(args, 0).as_object() else { return Ok(Value::Bool(false)) };
    let removed = match &mut vm.heap.get_mut(o).kind {
        ObjectKind::WeakMap(m) => m.remove(&k).is_some(),
        _ => false,
    };
    Ok(Value::Bool(removed))
}

fn install_weak_set(vm: &mut Vm, realm: crate::vm::Realm) {
    let p = realm.weak_set_proto;
    ctor(vm, "WeakSet", 0, weak_set_ctor, p);
    method(vm, p, "add", 1, weak_set_add);
    method(vm, p, "has", 1, weak_set_has);
    method(vm, p, "delete", 1, weak_set_delete);
    vm.define_sym_hidden(p, realm.sym_to_string_tag, Value::str("WeakSet"));
}

fn this_weak_set(vm: &mut Vm, this: &Value) -> Result<ObjRef, Value> {
    if let Value::Object(o) = this
        && matches!(vm.heap.get(*o).kind, ObjectKind::WeakSet(_))
    {
        return Ok(*o);
    }
    Err(vm.type_error("Method WeakSet.prototype called on incompatible receiver"))
}

fn weak_set_ctor(vm: &mut Vm, _this: Value, args: &[Value], nt: Option<ObjRef>) -> R {
    if nt.is_none() {
        return Err(vm.type_error("Constructor WeakSet requires 'new'"));
    }
    let proto = proto_from(vm, nt, vm.realm.weak_set_proto)?;
    let o = vm.heap.alloc(Object::new(Some(proto), ObjectKind::WeakSet(HashSet::new())));
    let init = arg(args, 0);
    if !init.is_nullish() {
        let items = vm.iterate_to_vec(&init)?;
        for item in items {
            let Some(io) = item.as_object() else {
                return Err(vm.type_error("Invalid value used in weak set"));
            };
            if let ObjectKind::WeakSet(s) = &mut vm.heap.get_mut(o).kind {
                s.insert(io);
            }
        }
    }
    Ok(Value::Object(o))
}

fn weak_set_add(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let o = this_weak_set(vm, &this)?;
    let Some(v) = arg(args, 0).as_object() else {
        return Err(vm.type_error("Invalid value used in weak set"));
    };
    if let ObjectKind::WeakSet(s) = &mut vm.heap.get_mut(o).kind {
        s.insert(v);
    }
    Ok(this)
}

fn weak_set_has(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let o = this_weak_set(vm, &this)?;
    let Some(v) = arg(args, 0).as_object() else { return Ok(Value::Bool(false)) };
    Ok(Value::Bool(matches!(&vm.heap.get(o).kind, ObjectKind::WeakSet(s) if s.contains(&v))))
}

fn weak_set_delete(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let o = this_weak_set(vm, &this)?;
    let Some(v) = arg(args, 0).as_object() else { return Ok(Value::Bool(false)) };
    let removed = match &mut vm.heap.get_mut(o).kind {
        ObjectKind::WeakSet(s) => s.remove(&v),
        _ => false,
    };
    Ok(Value::Bool(removed))
}

// ---------------------------------------------------------------------------
// Date (UTC epoch milliseconds, pure-Rust civil calendar math)

const MS_PER_DAY: f64 = 86_400_000.0;
const MAX_DATE_MS: f64 = 8.64e15;

fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0)
}

fn time_clip(t: f64) -> f64 {
    if !t.is_finite() || t.abs() > MAX_DATE_MS {
        f64::NAN
    } else {
        let tr = t.trunc();
        if tr == 0.0 { 0.0 } else { tr }
    }
}

/// Howard Hinnant's exact days-from-civil (1970-01-01 = 0). `month` is 1..=12, `day` is 1..=31.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = month;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Howard Hinnant's exact civil-from-days. Returns `(year, month 1..=12, day 1..=31)`.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m as u32, d as u32)
}

fn make_utc_ms(y: f64, m: f64, d: f64, h: f64, min: f64, s: f64, ms: f64) -> f64 {
    if ![y, m, d, h, min, s, ms].iter().all(|v| v.is_finite()) {
        return f64::NAN;
    }
    let yi = y.trunc() as i64;
    let mi = m.trunc() as i64;
    let year = yi + mi.div_euclid(12);
    let month0 = mi.rem_euclid(12); // 0..11
    let day = days_from_civil(year, month0 + 1, 1) + (d.trunc() as i64 - 1);
    let time_ms = h.trunc() * 3_600_000.0 + min.trunc() * 60_000.0 + s.trunc() * 1_000.0 + ms.trunc();
    time_clip(day as f64 * MS_PER_DAY + time_ms)
}

fn decompose_utc(t: f64) -> Option<(i64, u32, u32, u32, u32, u32, u32, u32)> {
    if !t.is_finite() {
        return None;
    }
    let days = (t / MS_PER_DAY).floor() as i64;
    let mut rem = (t - (days as f64) * MS_PER_DAY).round() as i64;
    if rem < 0 {
        rem += 86_400_000;
    }
    let (y, m, d) = civil_from_days(days);
    let weekday = (days + 4).rem_euclid(7) as u32; // 1970-01-01 was Thursday (4)
    let ms = (rem % 1000) as u32;
    let secs_total = rem / 1000;
    let sec = (secs_total % 60) as u32;
    let min = ((secs_total / 60) % 60) as u32;
    let hour = ((secs_total / 3600) % 24) as u32;
    Some((y, m, d, weekday, hour, min, sec, ms))
}

fn format_iso(t: f64) -> Option<String> {
    let (y, m, d, _, h, min, s, ms) = decompose_utc(t)?;
    let y_str = if (0..=9999).contains(&y) {
        format!("{y:04}")
    } else if y < 0 {
        format!("-{:06}", -y)
    } else {
        format!("+{y:06}")
    };
    Some(format!("{y_str}-{m:02}-{d:02}T{h:02}:{min:02}:{s:02}.{ms:03}Z"))
}

fn format_utc_string(t: f64) -> String {
    let Some((y, m, d, w, h, min, s, _)) = decompose_utc(t) else {
        return "Invalid Date".to_string();
    };
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    format!("{}, {d:02} {} {y:04} {h:02}:{min:02}:{s:02} GMT", DAYS[w as usize], MONTHS[(m - 1) as usize])
}

/// Parses ISO 8601 date strings (`YYYY`, `YYYY-MM`, `YYYY-MM-DD`, `YYYY-MM-DDTHH:mm:ss.sssZ`, `±HH:MM`).
fn parse_date_string(s: &str) -> f64 {
    let s = s.trim();
    if s.is_empty() {
        return f64::NAN;
    }
    let bytes = s.as_bytes();
    let mut pos = 0usize;
    let sign = if bytes.first() == Some(&b'-') {
        pos = 1;
        -1i64
    } else if bytes.first() == Some(&b'+') {
        pos = 1;
        1i64
    } else {
        1i64
    };
    let read_digits = |p: &mut usize, max_len: usize| -> Option<i64> {
        let start = *p;
        let mut v = 0i64;
        while *p < bytes.len() && (*p - start) < max_len && bytes[*p].is_ascii_digit() {
            v = v * 10 + (bytes[*p] - b'0') as i64;
            *p += 1;
        }
        (*p > start).then_some(v)
    };
    let Some(yr) = read_digits(&mut pos, 6) else { return f64::NAN };
    let year = sign * yr;
    let mut month = 1i64;
    let mut day = 1i64;
    let mut hour = 0i64;
    let mut min = 0i64;
    let mut sec = 0i64;
    let mut ms = 0i64;
    let mut tz_offset_min = 0i64;

    if pos < bytes.len() && bytes[pos] == b'-' {
        pos += 1;
        let Some(m) = read_digits(&mut pos, 2) else { return f64::NAN };
        if !(1..=12).contains(&m) {
            return f64::NAN;
        }
        month = m;
        if pos < bytes.len() && bytes[pos] == b'-' {
            pos += 1;
            let Some(d) = read_digits(&mut pos, 2) else { return f64::NAN };
            if !(1..=31).contains(&d) {
                return f64::NAN;
            }
            day = d;
        }
    }
    if pos < bytes.len() && matches!(bytes[pos], b'T' | b't' | b' ') {
        pos += 1;
        let Some(h) = read_digits(&mut pos, 2) else { return f64::NAN };
        if pos >= bytes.len() || bytes[pos] != b':' {
            return f64::NAN;
        }
        pos += 1;
        let Some(mi) = read_digits(&mut pos, 2) else { return f64::NAN };
        hour = h;
        min = mi;
        if pos < bytes.len() && bytes[pos] == b':' {
            pos += 1;
            let Some(sc) = read_digits(&mut pos, 2) else { return f64::NAN };
            sec = sc;
            if pos < bytes.len() && bytes[pos] == b'.' {
                pos += 1;
                let frac_start = pos;
                let mut frac = 0i64;
                let mut digits = 0;
                while pos < bytes.len() && bytes[pos].is_ascii_digit() {
                    if digits < 3 {
                        frac = frac * 10 + (bytes[pos] - b'0') as i64;
                        digits += 1;
                    }
                    pos += 1;
                }
                if pos == frac_start {
                    return f64::NAN;
                }
                while digits < 3 {
                    frac *= 10;
                    digits += 1;
                }
                ms = frac;
            }
        }
        if pos < bytes.len() {
            match bytes[pos] {
                b'Z' | b'z' => pos += 1,
                b'+' | b'-' => {
                    let tz_sign = if bytes[pos] == b'+' { 1i64 } else { -1i64 };
                    pos += 1;
                    let Some(th) = read_digits(&mut pos, 2) else { return f64::NAN };
                    if pos < bytes.len() && bytes[pos] == b':' {
                        pos += 1;
                    }
                    let tm = read_digits(&mut pos, 2).unwrap_or(0);
                    tz_offset_min = tz_sign * (th * 60 + tm);
                }
                _ => return f64::NAN,
            }
        }
    }
    if pos != bytes.len() {
        return f64::NAN;
    }
    let utc = make_utc_ms(year as f64, (month - 1) as f64, day as f64, hour as f64, min as f64, sec as f64, ms as f64);
    time_clip(utc - (tz_offset_min as f64) * 60_000.0)
}

fn install_date(vm: &mut Vm, realm: crate::vm::Realm) {
    let p = realm.date_proto;
    let c = ctor(vm, "Date", 7, date_ctor, p);
    method(vm, c, "now", 0, date_now);
    method(vm, c, "UTC", 7, date_utc);
    method(vm, c, "parse", 1, date_parse);
    let methods: &[(&str, u32, NativeFn)] = &[
        ("getTime", 0, date_get_time),
        ("valueOf", 0, date_get_time),
        ("setTime", 1, date_set_time),
        ("toISOString", 0, date_to_iso),
        ("toJSON", 1, date_to_json),
        ("toUTCString", 0, date_to_utc_string),
        ("toString", 0, date_to_utc_string),
        ("getTimezoneOffset", 0, date_get_tz_offset),
        ("getUTCFullYear", 0, date_get_year),
        ("getFullYear", 0, date_get_year),
        ("getUTCMonth", 0, date_get_month),
        ("getMonth", 0, date_get_month),
        ("getUTCDate", 0, date_get_date),
        ("getDate", 0, date_get_date),
        ("getUTCDay", 0, date_get_day),
        ("getDay", 0, date_get_day),
        ("getUTCHours", 0, date_get_hours),
        ("getHours", 0, date_get_hours),
        ("getUTCMinutes", 0, date_get_minutes),
        ("getMinutes", 0, date_get_minutes),
        ("getUTCSeconds", 0, date_get_seconds),
        ("getSeconds", 0, date_get_seconds),
        ("getUTCMilliseconds", 0, date_get_ms),
        ("getMilliseconds", 0, date_get_ms),
        ("setUTCFullYear", 3, date_set_year),
        ("setFullYear", 3, date_set_year),
        ("setUTCMonth", 2, date_set_month),
        ("setMonth", 2, date_set_month),
        ("setUTCDate", 1, date_set_date),
        ("setDate", 1, date_set_date),
        ("setUTCHours", 4, date_set_hours),
        ("setHours", 4, date_set_hours),
        ("setUTCMinutes", 3, date_set_minutes),
        ("setMinutes", 3, date_set_minutes),
        ("setUTCSeconds", 2, date_set_seconds),
        ("setSeconds", 2, date_set_seconds),
        ("setUTCMilliseconds", 1, date_set_ms),
        ("setMilliseconds", 1, date_set_ms),
    ];
    for (name, len, f) in methods {
        method(vm, p, name, *len, *f);
    }
}

fn date_ctor(vm: &mut Vm, _this: Value, args: &[Value], nt: Option<ObjRef>) -> R {
    if nt.is_none() {
        return Ok(Value::String(Rc::from(format_utc_string(now_ms()))));
    }
    let ms = if args.is_empty() {
        now_ms()
    } else if args.len() == 1 {
        let a0 = &args[0];
        if let Value::Object(o) = a0
            && let ObjectKind::Date(t) = vm.heap.get(*o).kind
        {
            t
        } else {
            let p = vm.to_primitive(a0, crate::vm::Hint::Default)?;
            match p {
                Value::String(s) => parse_date_string(&s),
                other => time_clip(vm.to_number(&other)?),
            }
        }
    } else {
        date_args_to_ms(vm, args)?
    };
    let proto = proto_from(vm, nt, vm.realm.date_proto)?;
    let o = vm.heap.alloc(Object::new(Some(proto), ObjectKind::Date(ms)));
    Ok(Value::Object(o))
}

fn date_args_to_ms(vm: &mut Vm, args: &[Value]) -> Result<f64, Value> {
    let mut y = vm.to_number(&arg(args, 0))?;
    let m = if args.len() >= 2 { vm.to_number(&arg(args, 1))? } else { 0.0 };
    let d = if args.len() >= 3 { vm.to_number(&arg(args, 2))? } else { 1.0 };
    let h = if args.len() >= 4 { vm.to_number(&arg(args, 3))? } else { 0.0 };
    let min = if args.len() >= 5 { vm.to_number(&arg(args, 4))? } else { 0.0 };
    let s = if args.len() >= 6 { vm.to_number(&arg(args, 5))? } else { 0.0 };
    let ms = if args.len() >= 7 { vm.to_number(&arg(args, 6))? } else { 0.0 };
    if y.is_finite() {
        let yi = to_integer_or_infinity(y);
        if (0.0..=99.0).contains(&yi) {
            y = 1900.0 + yi;
        }
    }
    Ok(make_utc_ms(y, m, d, h, min, s, ms))
}

fn date_now(_vm: &mut Vm, _this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    Ok(Value::Number(now_ms()))
}

fn date_utc(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    if args.is_empty() {
        return Ok(Value::Number(f64::NAN));
    }
    Ok(Value::Number(date_args_to_ms(vm, args)?))
}

fn date_parse(vm: &mut Vm, _this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let s = vm.to_string(&arg(args, 0))?;
    Ok(Value::Number(parse_date_string(&s)))
}

fn this_date(vm: &mut Vm, this: &Value) -> Result<(ObjRef, f64), Value> {
    if let Value::Object(o) = this
        && let ObjectKind::Date(t) = vm.heap.get(*o).kind
    {
        return Ok((*o, t));
    }
    Err(vm.type_error("Method Date.prototype called on incompatible receiver"))
}

fn date_get_time(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    Ok(Value::Number(this_date(vm, &this)?.1))
}

fn date_set_time(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let (o, _) = this_date(vm, &this)?;
    let t = time_clip(vm.to_number(&arg(args, 0))?);
    vm.heap.get_mut(o).kind = ObjectKind::Date(t);
    Ok(Value::Number(t))
}

fn date_to_iso(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    let (_, t) = this_date(vm, &this)?;
    match format_iso(t) {
        Some(s) => Ok(Value::String(Rc::from(s))),
        None => Err(vm.range_error("Invalid time value")),
    }
}

fn date_to_json(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    let (_, t) = this_date(vm, &this)?;
    match format_iso(t) {
        Some(s) => Ok(Value::String(Rc::from(s))),
        None => Ok(Value::Null),
    }
}

fn date_to_utc_string(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    let (_, t) = this_date(vm, &this)?;
    Ok(Value::String(Rc::from(format_utc_string(t))))
}

fn date_get_tz_offset(vm: &mut Vm, this: Value, _args: &[Value], _nt: Option<ObjRef>) -> R {
    let (_, t) = this_date(vm, &this)?;
    Ok(Value::Number(if t.is_finite() { 0.0 } else { f64::NAN }))
}

fn date_part(vm: &mut Vm, this: &Value, pick: fn((i64, u32, u32, u32, u32, u32, u32, u32)) -> f64) -> R {
    let (_, t) = this_date(vm, this)?;
    Ok(Value::Number(match decompose_utc(t) {
        Some(parts) => pick(parts),
        None => f64::NAN,
    }))
}

fn date_get_year(vm: &mut Vm, this: Value, _a: &[Value], _nt: Option<ObjRef>) -> R { date_part(vm, &this, |p| p.0 as f64) }
fn date_get_month(vm: &mut Vm, this: Value, _a: &[Value], _nt: Option<ObjRef>) -> R { date_part(vm, &this, |p| (p.1 - 1) as f64) }
fn date_get_date(vm: &mut Vm, this: Value, _a: &[Value], _nt: Option<ObjRef>) -> R { date_part(vm, &this, |p| p.2 as f64) }
fn date_get_day(vm: &mut Vm, this: Value, _a: &[Value], _nt: Option<ObjRef>) -> R { date_part(vm, &this, |p| p.3 as f64) }
fn date_get_hours(vm: &mut Vm, this: Value, _a: &[Value], _nt: Option<ObjRef>) -> R { date_part(vm, &this, |p| p.4 as f64) }
fn date_get_minutes(vm: &mut Vm, this: Value, _a: &[Value], _nt: Option<ObjRef>) -> R { date_part(vm, &this, |p| p.5 as f64) }
fn date_get_seconds(vm: &mut Vm, this: Value, _a: &[Value], _nt: Option<ObjRef>) -> R { date_part(vm, &this, |p| p.6 as f64) }
fn date_get_ms(vm: &mut Vm, this: Value, _a: &[Value], _nt: Option<ObjRef>) -> R { date_part(vm, &this, |p| p.7 as f64) }

fn update_date(vm: &mut Vm, o: ObjRef, t: f64) -> R {
    vm.heap.get_mut(o).kind = ObjectKind::Date(t);
    Ok(Value::Number(t))
}

fn date_set_year(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let (o, t) = this_date(vm, &this)?;
    let (y0, m0, d0, _, h, min, s, ms) = decompose_utc(if t.is_finite() { t } else { 0.0 }).unwrap();
    let y = vm.to_number(&arg(args, 0))?;
    let m = if args.len() >= 2 { vm.to_number(&arg(args, 1))? } else { (m0 - 1) as f64 };
    let d = if args.len() >= 3 { vm.to_number(&arg(args, 2))? } else { d0 as f64 };
    let _ = y0;
    update_date(vm, o, make_utc_ms(y, m, d, h as f64, min as f64, s as f64, ms as f64))
}

fn date_set_month(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let (o, t) = this_date(vm, &this)?;
    let Some((y, _, d0, _, h, min, s, ms)) = decompose_utc(t) else { return Ok(Value::Number(f64::NAN)) };
    let m = vm.to_number(&arg(args, 0))?;
    let d = if args.len() >= 2 { vm.to_number(&arg(args, 1))? } else { d0 as f64 };
    update_date(vm, o, make_utc_ms(y as f64, m, d, h as f64, min as f64, s as f64, ms as f64))
}

fn date_set_date(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let (o, t) = this_date(vm, &this)?;
    let Some((y, m, _, _, h, min, s, ms)) = decompose_utc(t) else { return Ok(Value::Number(f64::NAN)) };
    let d = vm.to_number(&arg(args, 0))?;
    update_date(vm, o, make_utc_ms(y as f64, (m - 1) as f64, d, h as f64, min as f64, s as f64, ms as f64))
}

fn date_set_hours(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let (o, t) = this_date(vm, &this)?;
    let Some((y, m, d, _, _, min0, s0, ms0)) = decompose_utc(t) else { return Ok(Value::Number(f64::NAN)) };
    let h = vm.to_number(&arg(args, 0))?;
    let min = if args.len() >= 2 { vm.to_number(&arg(args, 1))? } else { min0 as f64 };
    let s = if args.len() >= 3 { vm.to_number(&arg(args, 2))? } else { s0 as f64 };
    let ms = if args.len() >= 4 { vm.to_number(&arg(args, 3))? } else { ms0 as f64 };
    update_date(vm, o, make_utc_ms(y as f64, (m - 1) as f64, d as f64, h, min, s, ms))
}

fn date_set_minutes(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let (o, t) = this_date(vm, &this)?;
    let Some((y, m, d, _, h, _, s0, ms0)) = decompose_utc(t) else { return Ok(Value::Number(f64::NAN)) };
    let min = vm.to_number(&arg(args, 0))?;
    let s = if args.len() >= 2 { vm.to_number(&arg(args, 1))? } else { s0 as f64 };
    let ms = if args.len() >= 3 { vm.to_number(&arg(args, 2))? } else { ms0 as f64 };
    update_date(vm, o, make_utc_ms(y as f64, (m - 1) as f64, d as f64, h as f64, min, s, ms))
}

fn date_set_seconds(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let (o, t) = this_date(vm, &this)?;
    let Some((y, m, d, _, h, min, _, ms0)) = decompose_utc(t) else { return Ok(Value::Number(f64::NAN)) };
    let s = vm.to_number(&arg(args, 0))?;
    let ms = if args.len() >= 2 { vm.to_number(&arg(args, 1))? } else { ms0 as f64 };
    update_date(vm, o, make_utc_ms(y as f64, (m - 1) as f64, d as f64, h as f64, min as f64, s, ms))
}

fn date_set_ms(vm: &mut Vm, this: Value, args: &[Value], _nt: Option<ObjRef>) -> R {
    let (o, t) = this_date(vm, &this)?;
    let Some((y, m, d, _, h, min, s, _)) = decompose_utc(t) else { return Ok(Value::Number(f64::NAN)) };
    let ms = vm.to_number(&arg(args, 0))?;
    update_date(vm, o, make_utc_ms(y as f64, (m - 1) as f64, d as f64, h as f64, min as f64, s as f64, ms))
}
