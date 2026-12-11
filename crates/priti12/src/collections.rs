//! Built-in `Symbol`, `Map`, `Set`, `WeakMap`, `WeakSet`, and `Date`.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::heap::*;
use crate::numconv::to_integer_or_infinity;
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

pub(crate) fn method(vm: &mut Vm, target: ObjRef, name: &str, len: u32, f: NativeFn) {
    let m = make_native(vm, name, len, f, false);
    vm.define_hidden_v(target, name, Val::Object(m));
}

fn getter(vm: &mut Vm, target: ObjRef, name: &str, f: NativeFn) {
    let g = make_native(vm, &format!("get {name}"), 0, f, false);
    vm.heap.insert_prop(
        target,
        Rc::from(name),
        Property { slot: Slot::Accessor { get: Some(g), set: None }, enumerable: false, writable: true, configurable: true },
    );
}

pub(crate) fn ctor(vm: &mut Vm, name: &str, len: u32, f: NativeFn, proto: ObjRef) -> ObjRef {
    let c = make_native(vm, name, len, f, true);
    vm.heap.insert_prop(c, Rc::from("prototype"), Property::frozen(Val::Object(proto)));
    vm.define_hidden_v(proto, "constructor", Val::Object(c));
    let g = vm.global;
    vm.define_hidden_v(g, name, Val::Object(c));
    c
}

pub(crate) fn proto_from(vm: &mut Vm, nt: Option<ObjRef>, default: ObjRef) -> Result<ObjRef, Val> {
    let Some(n) = nt else { return Ok(default) };
    match vm.get_v(&Val::Object(n), "prototype")? {
        Val::Object(p) => Ok(p),
        _ => vm.intrinsic_in_realm_of(n, default),
    }
}

pub fn install(vm: &mut Vm) {
    let realm = vm.realm;
    install_symbol(vm, realm);
    install_map(vm, realm);
    install_set(vm, realm);
    install_weak_map(vm, realm);
    install_weak_set(vm, realm);
    crate::weak_refs::install(vm, realm);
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
    let frozen = Property::frozen;
    vm.heap.insert_prop(c, Rc::from("iterator"), frozen(Val::Symbol(realm.sym_iterator)));
    vm.heap.insert_prop(c, Rc::from("asyncIterator"), frozen(Val::Symbol(realm.sym_async_iterator)));
    vm.heap.insert_prop(c, Rc::from("toPrimitive"), frozen(Val::Symbol(realm.sym_to_primitive)));
    vm.heap.insert_prop(c, Rc::from("hasInstance"), frozen(Val::Symbol(realm.sym_has_instance)));
    vm.heap.insert_prop(c, Rc::from("toStringTag"), frozen(Val::Symbol(realm.sym_to_string_tag)));
    vm.heap.insert_prop(c, Rc::from("species"), frozen(Val::Symbol(realm.sym_species)));
    vm.heap.insert_prop(c, Rc::from("unscopables"), frozen(Val::Symbol(realm.sym_unscopables)));
    vm.heap.insert_prop(c, Rc::from("match"), frozen(Val::Symbol(realm.sym_match)));
    vm.heap.insert_prop(c, Rc::from("matchAll"), frozen(Val::Symbol(realm.sym_match_all)));
    vm.heap.insert_prop(c, Rc::from("replace"), frozen(Val::Symbol(realm.sym_replace)));
    vm.heap.insert_prop(c, Rc::from("search"), frozen(Val::Symbol(realm.sym_search)));
    vm.heap.insert_prop(c, Rc::from("split"), frozen(Val::Symbol(realm.sym_split)));
    vm.heap.insert_prop(c, Rc::from("isConcatSpreadable"), frozen(Val::Symbol(realm.sym_is_concat_spreadable)));
    vm.heap.insert_prop(c, Rc::from("dispose"), frozen(Val::Symbol(realm.sym_dispose)));
    vm.heap.insert_prop(c, Rc::from("asyncDispose"), frozen(Val::Symbol(realm.sym_async_dispose)));
    method(vm, p, "toString", 0, symbol_to_string);
    method(vm, p, "valueOf", 0, symbol_value_of);
    getter(vm, p, "description", symbol_description);
    vm.heap.get_mut(p).insert_sym(realm.sym_to_string_tag, Property { slot: Slot::Data(Val::str("Symbol")), enumerable: false, writable: false, configurable: true });
}

fn install_builtin_iterators(vm: &mut Vm, realm: crate::vm::Realm) {
    let sym_it = realm.sym_iterator;
    // `Array.prototype[Symbol.iterator]` is the same function object as `values`.
    let arr_it = match vm.heap.get_prop(realm.array_proto, "values") {
        Some(Property { slot: Slot::Data(Val::Object(f)), .. }) => f,
        _ => make_native(vm, "values", 0, array_sym_iterator, false),
    };
    vm.realm.array_values = arr_it;
    vm.define_sym_hidden_v(realm.array_proto, sym_it, Val::Object(arr_it));
    // %ThrowTypeError%: a frozen, anonymous function with length 0.
    let thrower = make_native(vm, "", 0, throw_type_error, false);
    vm.heap.freeze_props(thrower);
    vm.heap.get_mut(thrower).extensible = false;
    vm.realm.throw_type_error = thrower;
    let str_it = make_native(vm, "[Symbol.iterator]", 0, string_sym_iterator, false);
    vm.define_sym_hidden_v(realm.string_proto, sym_it, Val::Object(str_it));
    let self_it = make_native(vm, "[Symbol.iterator]", 0, iter_return_this, false);
    vm.define_sym_hidden_v(realm.iterator_proto, sym_it, Val::Object(self_it));
}

fn array_sym_iterator(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = vm.to_object_v(&this)?;
    Ok(vm.new_iterator_v(IterState::Array { target: o, index: 0 }))
}

fn throw_type_error(vm: &mut Vm, _this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    Err(vm.type_error_v("'caller', 'callee', and 'arguments' properties may not be accessed on strict mode functions or the arguments objects for calls to them"))
}

fn string_sym_iterator(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    if this.is_nullish() {
        return Err(vm.type_error_v("String.prototype[Symbol.iterator] called on null or undefined"));
    }
    let s = vm.to_string_v(&this)?;
    Ok(vm.new_iterator_v(IterState::String { s, pos: 0 }))
}

fn iter_return_this(_vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    Ok(this)
}

fn symbol_ctor(vm: &mut Vm, _this: Val, args: &[Val], nt: Option<ObjRef>) -> R {
    if nt.is_some() {
        return Err(vm.type_error_v("Symbol is not a constructor"));
    }
    let desc = match arg(args, 0) {
        Val::Undefined => None,
        v => Some(vm.to_string_v(&v)?),
    };
    Ok(Val::Symbol(vm.new_symbol(desc)))
}

fn symbol_for(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let key = vm.to_string_v(&arg(args, 0))?;
    Ok(Val::Symbol(vm.symbol_for(key)))
}

fn symbol_key_for(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let Val::Symbol(id) = arg(args, 0) else {
        return Err(vm.type_error_v("Symbol.keyFor requires a symbol"));
    };
    Ok(match vm.symbol_key_for(id) {
        Some(k) => Val::String(k),
        None => Val::Undefined,
    })
}

fn this_symbol(vm: &mut Vm, this: &Val) -> Result<SymId, Val> {
    match this {
        Val::Symbol(id) => Ok(*id),
        Val::Object(o) => match vm.heap.get(*o).kind {
            ObjectKind::SymbolBox(id) => Ok(id),
            _ => Err(vm.type_error_v("Symbol.prototype method requires a Symbol")),
        },
        _ => Err(vm.type_error_v("Symbol.prototype method requires a Symbol")),
    }
}

fn symbol_to_string(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let id = this_symbol(vm, &this)?;
    Ok(Val::String(Rc::from(vm.symbol_to_string(id))))
}

fn symbol_value_of(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    Ok(Val::Symbol(this_symbol(vm, &this)?))
}

fn symbol_description(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let id = this_symbol(vm, &this)?;
    Ok(match vm.symbol_description(id) {
        Some(d) => Val::String(d),
        None => Val::Undefined,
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
    method(vm, p, "getOrInsert", 2, map_get_or_insert);
    method(vm, p, "getOrInsertComputed", 2, map_get_or_insert_computed);
    method(vm, p, "has", 1, map_has);
    method(vm, p, "delete", 1, map_delete);
    method(vm, p, "clear", 0, map_clear);
    method(vm, p, "forEach", 1, map_for_each);
    method(vm, p, "keys", 0, map_keys);
    method(vm, p, "values", 0, map_values);
    let entries_fn = make_native(vm, "entries", 0, map_entries, false);
    vm.define_hidden_v(p, "entries", Val::Object(entries_fn));
    vm.define_sym_hidden_v(p, realm.sym_iterator, Val::Object(entries_fn));
    vm.heap.get_mut(p).insert_sym(realm.sym_to_string_tag, Property { slot: Slot::Data(Val::str("Map")), enumerable: false, writable: false, configurable: true });
    getter(vm, p, "size", map_size);
    species_getter(vm, c);
    let ip = realm.map_iterator_proto;
    method(vm, ip, "next", 0, map_iterator_next);
    vm.heap.get_mut(ip).insert_sym(realm.sym_to_string_tag, Property { slot: Slot::Data(Val::str("Map Iterator")), enumerable: false, writable: false, configurable: true });
}

/// `get [Symbol.species]() { return this; }` on a constructor.
fn species_getter(vm: &mut Vm, c: ObjRef) {
    let species = vm.realm.sym_species;
    let sp = make_native(vm, "get [Symbol.species]", 0, |_, this, _, _| Ok(this), false);
    vm.define_sym_accessor(c, species, Some(sp), None, false);
}

pub(crate) fn normalize_zero(v: Val) -> Val {
    if let Val::Number(n) = v && n == 0.0 {
        Val::Number(0.0)
    } else {
        v
    }
}

fn this_map(vm: &mut Vm, this: &Val) -> Result<ObjRef, Val> {
    if let Val::Object(o) = this
        && matches!(vm.heap.get(*o).kind, ObjectKind::Map(_))
    {
        return Ok(*o);
    }
    Err(vm.type_error_v("Method Map.prototype called on incompatible receiver"))
}

fn map_ctor(vm: &mut Vm, _this: Val, args: &[Val], nt: Option<ObjRef>) -> R {
    if nt.is_none() {
        return Err(vm.type_error_v("Constructor Map requires 'new'"));
    }
    let proto = proto_from(vm, nt, vm.realm.map_proto)?;
    let o = vm.heap.alloc(Object::new(Some(proto), ObjectKind::Map(OrderedMap::default())));
    let init = arg(args, 0);
    if !init.is_nullish() {
        add_entries_from_iterable(vm, o, &init)?;
    }
    Ok(Val::Object(o))
}

/// AddEntriesFromIterable (§24.1.1.2) with the map's own `set` as the adder. Calls to
/// the original `Map.prototype.set` are made directly.
fn add_entries_from_iterable(vm: &mut Vm, o: ObjRef, iterable: &Val) -> Result<(), Val> {
    let adder = vm.get_v(&Val::Object(o), "set")?;
    if !vm.is_callable_v(&adder) {
        return Err(vm.type_error_v("Map.prototype.set is not a function"));
    }
    let direct = is_native(vm, &adder, map_set);
    let iter = vm.get_iterator_v(iterable)?;
    while let Some(entry) = vm.iter_next_v(&iter)? {
        if !matches!(entry, Val::Object(_)) {
            let err = vm.type_error_v("Iterator value is not an entry object");
            vm.iter_close_on_throw_v(&iter);
            return Err(err);
        }
        let step = (|| -> Result<(), Val> {
            let k = vm.get_v(&entry, "0")?;
            let v = vm.get_v(&entry, "1")?;
            if direct {
                map_insert(vm, o, k, v);
            } else {
                vm.call_v(&adder, Val::Object(o), &[k, v])?;
            }
            Ok(())
        })();
        if let Err(e) = step {
            vm.iter_close_on_throw_v(&iter);
            return Err(e);
        }
    }
    Ok(())
}

/// Whether `f` is the built-in native function `native`.
fn is_native(vm: &Vm, f: &Val, native: NativeFn) -> bool {
    matches!(f, Val::Object(o) if matches!(vm.heap.get(*o).kind, ObjectKind::Native { f, .. } if std::ptr::fn_addr_eq(f, native)))
}

fn map_insert(vm: &mut Vm, o: ObjRef, k: Val, v: Val) {
    let k = normalize_zero(k);
    if let ObjectKind::Map(entries) = &mut vm.heap.get_mut(o).kind {
        entries.insert(k, v);
    }
}

fn map_get(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_map(vm, &this)?;
    let k = arg(args, 0);
    if let ObjectKind::Map(entries) = &vm.heap.get(o).kind
        && let Some(v) = entries.get(&k)
    {
        return Ok(v.clone());
    }
    Ok(Val::Undefined)
}

/// `Map.prototype.getOrInsert(key, value)` (upsert proposal).
fn map_get_or_insert(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_map(vm, &this)?;
    let k = normalize_zero(arg(args, 0));
    if let ObjectKind::Map(entries) = &vm.heap.get(o).kind
        && let Some(v) = entries.get(&k)
    {
        return Ok(v.clone());
    }
    let v = arg(args, 1);
    map_insert(vm, o, k, v.clone());
    Ok(v)
}

/// `Map.prototype.getOrInsertComputed(key, callbackfn)` (upsert proposal).
fn map_get_or_insert_computed(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_map(vm, &this)?;
    let cb = arg(args, 1);
    if !vm.is_callable_v(&cb) {
        return Err(vm.type_error_v("Map.prototype.getOrInsertComputed callback is not a function"));
    }
    let k = normalize_zero(arg(args, 0));
    if let ObjectKind::Map(entries) = &vm.heap.get(o).kind
        && let Some(v) = entries.get(&k)
    {
        return Ok(v.clone());
    }
    let v = vm.call_v(&cb, Val::Undefined, std::slice::from_ref(&k))?;
    // If the callback inserted the key, its entry keeps its place and takes the new value.
    map_insert(vm, o, k, v.clone());
    Ok(v)
}

fn map_set(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_map(vm, &this)?;
    map_insert(vm, o, arg(args, 0), arg(args, 1));
    Ok(this)
}

fn map_has(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_map(vm, &this)?;
    let k = arg(args, 0);
    let found = match &vm.heap.get(o).kind {
        ObjectKind::Map(entries) => entries.contains(&k),
        _ => false,
    };
    Ok(Val::Bool(found))
}

fn map_delete(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_map(vm, &this)?;
    let k = arg(args, 0);
    if let ObjectKind::Map(entries) = &mut vm.heap.get_mut(o).kind {
        return Ok(Val::Bool(entries.remove(&k)));
    }
    Ok(Val::Bool(false))
}

fn map_clear(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_map(vm, &this)?;
    if let ObjectKind::Map(entries) = &mut vm.heap.get_mut(o).kind {
        entries.clear();
    }
    Ok(Val::Undefined)
}

fn map_size(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_map(vm, &this)?;
    let n = match &vm.heap.get(o).kind {
        ObjectKind::Map(entries) => entries.len(),
        _ => 0,
    };
    Ok(Val::Number(n as f64))
}

fn map_for_each(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_map(vm, &this)?;
    let cb = arg(args, 0);
    if !vm.is_callable_v(&cb) {
        return Err(vm.type_error_v("Map.prototype.forEach callback is not a function"));
    }
    let this_arg = arg(args, 1);
    // Live: entries added during the loop are visited, deleted ones are skipped.
    let (mut seq, mut hint) = (0u64, 0usize);
    while let Some((i, s, (k, v))) = cursor_entry(vm, o, seq, hint) {
        seq = s + 1;
        hint = i + 1;
        vm.call_v(&cb, this_arg.clone(), &[v, k, this.clone()])?;
    }
    Ok(Val::Undefined)
}

/// The next live entry of Map or Set `o` at or after sequence number `seq`; a Set's
/// element is returned as both key and value.
pub(crate) fn cursor_entry(vm: &Vm, o: ObjRef, seq: u64, hint: usize) -> Option<(usize, u64, (Val, Val))> {
    match &vm.heap.get(o).kind {
        ObjectKind::Map(m) => {
            let (i, s) = m.cursor(seq, hint)?;
            m.entry_at(i).map(|e| (i, s, e.clone()))
        }
        ObjectKind::Set(st) => {
            let (i, s) = st.cursor(seq, hint)?;
            st.value_at(i).map(|v| (i, s, (v.clone(), v.clone())))
        }
        _ => None,
    }
}

/// One step of a Map or Set iterator (`%MapIteratorPrototype%.next` and friends).
pub(crate) fn collection_iter_step(vm: &mut Vm, io: ObjRef, target: ObjRef, seq: u64, hint: usize, mode: IndexedMode) -> Option<Val> {
    if mode == IndexedMode::Done {
        return None;
    }
    let found = cursor_entry(vm, target, seq, hint);
    let ObjectKind::Iterator(IterState::Collection { seq: sq, hint: h, mode: md, .. }) = &mut vm.heap.get_mut(io).kind else {
        return None;
    };
    let Some((i, s, (k, v))) = found else {
        // Once done, always done (even if the collection grows).
        *md = IndexedMode::Done;
        return None;
    };
    *sq = s + 1;
    *h = i + 1;
    Some(match mode {
        IndexedMode::Keys => k,
        IndexedMode::Values => v,
        _ => vm.new_array_v(vec![k, v]),
    })
}

fn collection_iter(vm: &mut Vm, target: ObjRef, mode: IndexedMode) -> Val {
    vm.new_iterator_v(IterState::Collection { target, seq: 0, hint: 0, mode })
}

fn map_keys(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_map(vm, &this)?;
    Ok(collection_iter(vm, o, IndexedMode::Keys))
}

fn map_values(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_map(vm, &this)?;
    Ok(collection_iter(vm, o, IndexedMode::Values))
}

fn map_entries(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_map(vm, &this)?;
    Ok(collection_iter(vm, o, IndexedMode::Entries))
}

fn iterator_of_kind(vm: &Vm, this: &Val, map: bool) -> bool {
    let Val::Object(o) = this else { return false };
    let ObjectKind::Iterator(IterState::Collection { target, .. }) = vm.heap.get(*o).kind else { return false };
    matches!(vm.heap.get(target).kind, ObjectKind::Map(_)) == map
}

fn map_iterator_next(vm: &mut Vm, this: Val, args: &[Val], nt: Option<ObjRef>) -> R {
    if !iterator_of_kind(vm, &this, true) {
        return Err(vm.type_error_v("%MapIteratorPrototype%.next called on an object that is not a Map Iterator"));
    }
    crate::builtins::iterator_next(vm, this, args, nt)
}

fn set_iterator_next(vm: &mut Vm, this: Val, args: &[Val], nt: Option<ObjRef>) -> R {
    if !iterator_of_kind(vm, &this, false) {
        return Err(vm.type_error_v("%SetIteratorPrototype%.next called on an object that is not a Set Iterator"));
    }
    crate::builtins::iterator_next(vm, this, args, nt)
}

fn map_group_by(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let items = vm.iterate_to_vec_v(&arg(args, 0))?;
    let cb = arg(args, 1);
    if !vm.is_callable_v(&cb) {
        return Err(vm.type_error_v("Map.groupBy callback is not a function"));
    }
    let m = vm.heap.alloc(Object::new(Some(vm.realm.map_proto), ObjectKind::Map(OrderedMap::default())));
    for (i, item) in items.into_iter().enumerate() {
        let key = normalize_zero(vm.call_v(&cb, Val::Undefined, &[item.clone(), Val::Number(i as f64)])?);
        let existing = match &vm.heap.get(m).kind {
            ObjectKind::Map(e) => e.get(&key).and_then(Val::as_object),
            _ => None,
        };
        if let Some(arr) = existing {
            if let ObjectKind::Array(el) = &mut vm.heap.get_mut(arr).kind {
                el.push(item);
            }
        } else {
            let arr = vm.new_array_v(vec![item]);
            map_insert(vm, m, key, arr);
        }
    }
    Ok(Val::Object(m))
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
    vm.define_hidden_v(p, "values", Val::Object(values_fn));
    vm.define_hidden_v(p, "keys", Val::Object(values_fn));
    vm.define_sym_hidden_v(p, realm.sym_iterator, Val::Object(values_fn));
    vm.heap.get_mut(p).insert_sym(realm.sym_to_string_tag, Property { slot: Slot::Data(Val::str("Set")), enumerable: false, writable: false, configurable: true });
    getter(vm, p, "size", set_size);
    let c = match vm.heap.get_prop(p, "constructor") {
        Some(Property { slot: Slot::Data(Val::Object(c)), .. }) => c,
        _ => unreachable!("Set.prototype.constructor"),
    };
    species_getter(vm, c);
    crate::set_methods::install(vm, p);
    let ip = realm.set_iterator_proto;
    method(vm, ip, "next", 0, set_iterator_next);
    vm.heap.get_mut(ip).insert_sym(realm.sym_to_string_tag, Property { slot: Slot::Data(Val::str("Set Iterator")), enumerable: false, writable: false, configurable: true });
}

pub(crate) fn this_set(vm: &mut Vm, this: &Val) -> Result<ObjRef, Val> {
    if let Val::Object(o) = this
        && matches!(vm.heap.get(*o).kind, ObjectKind::Set(_))
    {
        return Ok(*o);
    }
    Err(vm.type_error_v("Method Set.prototype called on incompatible receiver"))
}

pub(crate) fn set_insert(vm: &mut Vm, o: ObjRef, v: Val) {
    let v = normalize_zero(v);
    if let ObjectKind::Set(items) = &mut vm.heap.get_mut(o).kind {
        items.insert(v);
    }
}

fn set_ctor(vm: &mut Vm, _this: Val, args: &[Val], nt: Option<ObjRef>) -> R {
    if nt.is_none() {
        return Err(vm.type_error_v("Constructor Set requires 'new'"));
    }
    let proto = proto_from(vm, nt, vm.realm.set_proto)?;
    let o = vm.heap.alloc(Object::new(Some(proto), ObjectKind::Set(OrderedSet::default())));
    let init = arg(args, 0);
    if init.is_nullish() {
        return Ok(Val::Object(o));
    }
    // §24.2.2.1 steps 5-8: the set's own `add` is the adder.
    let adder = vm.get_v(&Val::Object(o), "add")?;
    if !vm.is_callable_v(&adder) {
        return Err(vm.type_error_v("Set.prototype.add is not a function"));
    }
    let direct = is_native(vm, &adder, set_add);
    let iter = vm.get_iterator_v(&init)?;
    while let Some(item) = vm.iter_next_v(&iter)? {
        if direct {
            set_insert(vm, o, item);
        } else if let Err(e) = vm.call_v(&adder, Val::Object(o), &[item]) {
            vm.iter_close_on_throw_v(&iter);
            return Err(e);
        }
    }
    Ok(Val::Object(o))
}

fn set_add(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_set(vm, &this)?;
    set_insert(vm, o, arg(args, 0));
    Ok(this)
}

fn set_has(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_set(vm, &this)?;
    let v = arg(args, 0);
    let found = match &vm.heap.get(o).kind {
        ObjectKind::Set(items) => items.contains(&v),
        _ => false,
    };
    Ok(Val::Bool(found))
}

fn set_delete(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_set(vm, &this)?;
    let v = arg(args, 0);
    if let ObjectKind::Set(items) = &mut vm.heap.get_mut(o).kind {
        return Ok(Val::Bool(items.remove(&v)));
    }
    Ok(Val::Bool(false))
}

fn set_clear(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_set(vm, &this)?;
    if let ObjectKind::Set(items) = &mut vm.heap.get_mut(o).kind {
        items.clear();
    }
    Ok(Val::Undefined)
}

fn set_size(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_set(vm, &this)?;
    let n = match &vm.heap.get(o).kind {
        ObjectKind::Set(items) => items.len(),
        _ => 0,
    };
    Ok(Val::Number(n as f64))
}

fn set_for_each(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_set(vm, &this)?;
    let cb = arg(args, 0);
    if !vm.is_callable_v(&cb) {
        return Err(vm.type_error_v("Set.prototype.forEach callback is not a function"));
    }
    let this_arg = arg(args, 1);
    let (mut seq, mut hint) = (0u64, 0usize);
    while let Some((i, s, (v, _))) = cursor_entry(vm, o, seq, hint) {
        seq = s + 1;
        hint = i + 1;
        vm.call_v(&cb, this_arg.clone(), &[v.clone(), v, this.clone()])?;
    }
    Ok(Val::Undefined)
}

fn set_values(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_set(vm, &this)?;
    Ok(collection_iter(vm, o, IndexedMode::Values))
}

fn set_entries(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_set(vm, &this)?;
    Ok(collection_iter(vm, o, IndexedMode::Entries))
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
    method(vm, p, "getOrInsert", 2, weak_map_get_or_insert);
    method(vm, p, "getOrInsertComputed", 2, weak_map_get_or_insert_computed);
    vm.heap.get_mut(p).insert_sym(realm.sym_to_string_tag, Property { slot: Slot::Data(Val::str("WeakMap")), enumerable: false, writable: false, configurable: true });
}

/// CanBeHeldWeakly (§9.13): objects, and symbols that are not in the global registry.
pub(crate) fn weak_key(vm: &Vm, v: &Val) -> Option<WeakKey> {
    match v {
        Val::Object(o) => Some(WeakKey::Obj(*o)),
        Val::Symbol(s) if vm.symbol_key_for(*s).is_none() => Some(WeakKey::Sym(*s)),
        _ => None,
    }
}

fn this_weak_map(vm: &mut Vm, this: &Val) -> Result<ObjRef, Val> {
    if let Val::Object(o) = this
        && matches!(vm.heap.get(*o).kind, ObjectKind::WeakMap(_))
    {
        return Ok(*o);
    }
    Err(vm.type_error_v("Method WeakMap.prototype called on incompatible receiver"))
}

fn weak_map_data(vm: &mut Vm, o: ObjRef) -> &mut HashMap<WeakKey, Val> {
    match &mut vm.heap.get_mut(o).kind {
        ObjectKind::WeakMap(m) => m,
        _ => unreachable!("receiver was checked to be a WeakMap"),
    }
}

fn weak_map_ctor(vm: &mut Vm, _this: Val, args: &[Val], nt: Option<ObjRef>) -> R {
    if nt.is_none() {
        return Err(vm.type_error_v("Constructor WeakMap requires 'new'"));
    }
    let proto = proto_from(vm, nt, vm.realm.weak_map_proto)?;
    let o = vm.heap.alloc(Object::new(Some(proto), ObjectKind::WeakMap(HashMap::new())));
    let init = arg(args, 0);
    if init.is_nullish() {
        return Ok(Val::Object(o));
    }
    let adder = vm.get_v(&Val::Object(o), "set")?;
    if !vm.is_callable_v(&adder) {
        return Err(vm.type_error_v("WeakMap.prototype.set is not a function"));
    }
    let iter = vm.get_iterator_v(&init)?;
    while let Some(entry) = vm.iter_next_v(&iter)? {
        let step = (|| -> Result<(), Val> {
            if !matches!(entry, Val::Object(_)) {
                return Err(vm.type_error_v("Iterator value is not an entry object"));
            }
            let k = vm.get_v(&entry, "0")?;
            let v = vm.get_v(&entry, "1")?;
            vm.call_v(&adder, Val::Object(o), &[k, v])?;
            Ok(())
        })();
        if let Err(e) = step {
            vm.iter_close_on_throw_v(&iter);
            return Err(e);
        }
    }
    Ok(Val::Object(o))
}

fn weak_map_get(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_weak_map(vm, &this)?;
    let Some(k) = weak_key(vm, &arg(args, 0)) else { return Ok(Val::Undefined) };
    Ok(weak_map_data(vm, o).get(&k).cloned().unwrap_or(Val::Undefined))
}

fn weak_map_set(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_weak_map(vm, &this)?;
    let Some(k) = weak_key(vm, &arg(args, 0)) else {
        return Err(vm.type_error_v("Invalid value used as weak map key"));
    };
    weak_map_data(vm, o).insert(k, arg(args, 1));
    Ok(this)
}

fn weak_map_has(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_weak_map(vm, &this)?;
    let Some(k) = weak_key(vm, &arg(args, 0)) else { return Ok(Val::Bool(false)) };
    Ok(Val::Bool(weak_map_data(vm, o).contains_key(&k)))
}

fn weak_map_delete(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_weak_map(vm, &this)?;
    let Some(k) = weak_key(vm, &arg(args, 0)) else { return Ok(Val::Bool(false)) };
    Ok(Val::Bool(weak_map_data(vm, o).remove(&k).is_some()))
}

/// `WeakMap.prototype.getOrInsert(key, value)` (upsert proposal).
fn weak_map_get_or_insert(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_weak_map(vm, &this)?;
    let Some(k) = weak_key(vm, &arg(args, 0)) else {
        return Err(vm.type_error_v("Invalid value used as weak map key"));
    };
    Ok(weak_map_data(vm, o).entry(k).or_insert_with(|| arg(args, 1)).clone())
}

/// `WeakMap.prototype.getOrInsertComputed(key, callbackfn)` (upsert proposal).
fn weak_map_get_or_insert_computed(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_weak_map(vm, &this)?;
    let Some(k) = weak_key(vm, &arg(args, 0)) else {
        return Err(vm.type_error_v("Invalid value used as weak map key"));
    };
    let cb = arg(args, 1);
    if !vm.is_callable_v(&cb) {
        return Err(vm.type_error_v("WeakMap.prototype.getOrInsertComputed callback is not a function"));
    }
    if let Some(v) = weak_map_data(vm, o).get(&k) {
        return Ok(v.clone());
    }
    let v = vm.call_v(&cb, Val::Undefined, &[k.to_val()])?;
    // The callback may have inserted the key itself; the computed value wins.
    weak_map_data(vm, o).insert(k, v.clone());
    Ok(v)
}

fn install_weak_set(vm: &mut Vm, realm: crate::vm::Realm) {
    let p = realm.weak_set_proto;
    ctor(vm, "WeakSet", 0, weak_set_ctor, p);
    method(vm, p, "add", 1, weak_set_add);
    method(vm, p, "has", 1, weak_set_has);
    method(vm, p, "delete", 1, weak_set_delete);
    vm.heap.get_mut(p).insert_sym(realm.sym_to_string_tag, Property { slot: Slot::Data(Val::str("WeakSet")), enumerable: false, writable: false, configurable: true });
}

fn this_weak_set(vm: &mut Vm, this: &Val) -> Result<ObjRef, Val> {
    if let Val::Object(o) = this
        && matches!(vm.heap.get(*o).kind, ObjectKind::WeakSet(_))
    {
        return Ok(*o);
    }
    Err(vm.type_error_v("Method WeakSet.prototype called on incompatible receiver"))
}

fn weak_set_data(vm: &mut Vm, o: ObjRef) -> &mut HashSet<WeakKey> {
    match &mut vm.heap.get_mut(o).kind {
        ObjectKind::WeakSet(s) => s,
        _ => unreachable!("receiver was checked to be a WeakSet"),
    }
}

fn weak_set_ctor(vm: &mut Vm, _this: Val, args: &[Val], nt: Option<ObjRef>) -> R {
    if nt.is_none() {
        return Err(vm.type_error_v("Constructor WeakSet requires 'new'"));
    }
    let proto = proto_from(vm, nt, vm.realm.weak_set_proto)?;
    let o = vm.heap.alloc(Object::new(Some(proto), ObjectKind::WeakSet(HashSet::new())));
    let init = arg(args, 0);
    if init.is_nullish() {
        return Ok(Val::Object(o));
    }
    let adder = vm.get_v(&Val::Object(o), "add")?;
    if !vm.is_callable_v(&adder) {
        return Err(vm.type_error_v("WeakSet.prototype.add is not a function"));
    }
    let iter = vm.get_iterator_v(&init)?;
    while let Some(item) = vm.iter_next_v(&iter)? {
        if let Err(e) = vm.call_v(&adder, Val::Object(o), &[item]) {
            vm.iter_close_on_throw_v(&iter);
            return Err(e);
        }
    }
    Ok(Val::Object(o))
}

fn weak_set_add(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_weak_set(vm, &this)?;
    let Some(v) = weak_key(vm, &arg(args, 0)) else {
        return Err(vm.type_error_v("Invalid value used in weak set"));
    };
    weak_set_data(vm, o).insert(v);
    Ok(this)
}

fn weak_set_has(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_weak_set(vm, &this)?;
    let Some(v) = weak_key(vm, &arg(args, 0)) else { return Ok(Val::Bool(false)) };
    Ok(Val::Bool(weak_set_data(vm, o).contains(&v)))
}

fn weak_set_delete(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = this_weak_set(vm, &this)?;
    let Some(v) = weak_key(vm, &arg(args, 0)) else { return Ok(Val::Bool(false)) };
    Ok(Val::Bool(weak_set_data(vm, o).remove(&v)))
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

type UtcParts = (i64, u32, u32, u32, u32, u32, u32, u32);

fn decompose_utc(t: f64) -> Option<UtcParts> {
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
        ("toTemporalInstant", 0, date_to_temporal_instant),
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

fn date_ctor(vm: &mut Vm, _this: Val, args: &[Val], nt: Option<ObjRef>) -> R {
    if nt.is_none() {
        return Ok(Val::String(Rc::from(format_utc_string(now_ms()))));
    }
    let ms = if args.is_empty() {
        now_ms()
    } else if args.len() == 1 {
        let a0 = &args[0];
        if let Val::Object(o) = a0
            && let ObjectKind::Date(t) = vm.heap.get(*o).kind
        {
            t
        } else {
            let p = vm.to_primitive_v(a0, crate::vm::Hint::Default)?;
            if let Some(s) = p.flatten_str() {
                parse_date_string(&s)
            } else {
                time_clip(vm.to_number_v(&p)?)
            }
        }
    } else {
        date_args_to_ms(vm, args)?
    };
    let proto = proto_from(vm, nt, vm.realm.date_proto)?;
    let o = vm.heap.alloc(Object::new(Some(proto), ObjectKind::Date(ms)));
    Ok(Val::Object(o))
}

fn date_args_to_ms(vm: &mut Vm, args: &[Val]) -> Result<f64, Val> {
    let mut y = vm.to_number_v(&arg(args, 0))?;
    let m = if args.len() >= 2 { vm.to_number_v(&arg(args, 1))? } else { 0.0 };
    let d = if args.len() >= 3 { vm.to_number_v(&arg(args, 2))? } else { 1.0 };
    let h = if args.len() >= 4 { vm.to_number_v(&arg(args, 3))? } else { 0.0 };
    let min = if args.len() >= 5 { vm.to_number_v(&arg(args, 4))? } else { 0.0 };
    let s = if args.len() >= 6 { vm.to_number_v(&arg(args, 5))? } else { 0.0 };
    let ms = if args.len() >= 7 { vm.to_number_v(&arg(args, 6))? } else { 0.0 };
    if y.is_finite() {
        let yi = to_integer_or_infinity(y);
        if (0.0..=99.0).contains(&yi) {
            y = 1900.0 + yi;
        }
    }
    Ok(make_utc_ms(y, m, d, h, min, s, ms))
}

fn date_now(_vm: &mut Vm, _this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    Ok(Val::Number(now_ms()))
}

fn date_utc(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    if args.is_empty() {
        return Ok(Val::Number(f64::NAN));
    }
    Ok(Val::Number(date_args_to_ms(vm, args)?))
}

fn date_parse(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let s = vm.to_string_v(&arg(args, 0))?;
    Ok(Val::Number(parse_date_string(&s)))
}

fn this_date(vm: &mut Vm, this: &Val) -> Result<(ObjRef, f64), Val> {
    if let Val::Object(o) = this
        && let ObjectKind::Date(t) = vm.heap.get(*o).kind
    {
        return Ok((*o, t));
    }
    Err(vm.type_error_v("Method Date.prototype called on incompatible receiver"))
}

fn date_get_time(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    Ok(Val::Number(this_date(vm, &this)?.1))
}

fn date_set_time(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (o, _) = this_date(vm, &this)?;
    let t = time_clip(vm.to_number_v(&arg(args, 0))?);
    vm.heap.get_mut(o).kind = ObjectKind::Date(t);
    Ok(Val::Number(t))
}

fn date_to_iso(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let (_, t) = this_date(vm, &this)?;
    match format_iso(t) {
        Some(s) => Ok(Val::String(Rc::from(s))),
        None => Err(vm.range_error_v("Invalid time value")),
    }
}

/// Date.prototype.toTemporalInstant.
fn date_to_temporal_instant(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let (_, t) = this_date(vm, &this)?;
    if !t.is_finite() {
        return Err(vm.range_error_v("Invalid time value"));
    }
    crate::temporal::instant::create_instant(vm, (t as i128) * 1_000_000, None)
}

fn date_to_json(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let (_, t) = this_date(vm, &this)?;
    match format_iso(t) {
        Some(s) => Ok(Val::String(Rc::from(s))),
        None => Ok(Val::Null),
    }
}

fn date_to_utc_string(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let (_, t) = this_date(vm, &this)?;
    Ok(Val::String(Rc::from(format_utc_string(t))))
}

fn date_get_tz_offset(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let (_, t) = this_date(vm, &this)?;
    Ok(Val::Number(if t.is_finite() { 0.0 } else { f64::NAN }))
}

fn date_part(vm: &mut Vm, this: &Val, pick: fn(UtcParts) -> f64) -> R {
    let (_, t) = this_date(vm, this)?;
    Ok(Val::Number(match decompose_utc(t) {
        Some(parts) => pick(parts),
        None => f64::NAN,
    }))
}

fn date_get_year(vm: &mut Vm, this: Val, _a: &[Val], _nt: Option<ObjRef>) -> R { date_part(vm, &this, |p| p.0 as f64) }
fn date_get_month(vm: &mut Vm, this: Val, _a: &[Val], _nt: Option<ObjRef>) -> R { date_part(vm, &this, |p| (p.1 - 1) as f64) }
fn date_get_date(vm: &mut Vm, this: Val, _a: &[Val], _nt: Option<ObjRef>) -> R { date_part(vm, &this, |p| p.2 as f64) }
fn date_get_day(vm: &mut Vm, this: Val, _a: &[Val], _nt: Option<ObjRef>) -> R { date_part(vm, &this, |p| p.3 as f64) }
fn date_get_hours(vm: &mut Vm, this: Val, _a: &[Val], _nt: Option<ObjRef>) -> R { date_part(vm, &this, |p| p.4 as f64) }
fn date_get_minutes(vm: &mut Vm, this: Val, _a: &[Val], _nt: Option<ObjRef>) -> R { date_part(vm, &this, |p| p.5 as f64) }
fn date_get_seconds(vm: &mut Vm, this: Val, _a: &[Val], _nt: Option<ObjRef>) -> R { date_part(vm, &this, |p| p.6 as f64) }
fn date_get_ms(vm: &mut Vm, this: Val, _a: &[Val], _nt: Option<ObjRef>) -> R { date_part(vm, &this, |p| p.7 as f64) }

fn update_date(vm: &mut Vm, o: ObjRef, t: f64) -> R {
    vm.heap.get_mut(o).kind = ObjectKind::Date(t);
    Ok(Val::Number(t))
}

fn date_set_year(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (o, t) = this_date(vm, &this)?;
    let (y0, m0, d0, _, h, min, s, ms) = decompose_utc(if t.is_finite() { t } else { 0.0 }).unwrap();
    let y = vm.to_number_v(&arg(args, 0))?;
    let m = if args.len() >= 2 { vm.to_number_v(&arg(args, 1))? } else { (m0 - 1) as f64 };
    let d = if args.len() >= 3 { vm.to_number_v(&arg(args, 2))? } else { d0 as f64 };
    let _ = y0;
    update_date(vm, o, make_utc_ms(y, m, d, h as f64, min as f64, s as f64, ms as f64))
}

fn date_set_month(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (o, t) = this_date(vm, &this)?;
    let Some((y, _, d0, _, h, min, s, ms)) = decompose_utc(t) else { return Ok(Val::Number(f64::NAN)) };
    let m = vm.to_number_v(&arg(args, 0))?;
    let d = if args.len() >= 2 { vm.to_number_v(&arg(args, 1))? } else { d0 as f64 };
    update_date(vm, o, make_utc_ms(y as f64, m, d, h as f64, min as f64, s as f64, ms as f64))
}

fn date_set_date(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (o, t) = this_date(vm, &this)?;
    let Some((y, m, _, _, h, min, s, ms)) = decompose_utc(t) else { return Ok(Val::Number(f64::NAN)) };
    let d = vm.to_number_v(&arg(args, 0))?;
    update_date(vm, o, make_utc_ms(y as f64, (m - 1) as f64, d, h as f64, min as f64, s as f64, ms as f64))
}

fn date_set_hours(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (o, t) = this_date(vm, &this)?;
    let Some((y, m, d, _, _, min0, s0, ms0)) = decompose_utc(t) else { return Ok(Val::Number(f64::NAN)) };
    let h = vm.to_number_v(&arg(args, 0))?;
    let min = if args.len() >= 2 { vm.to_number_v(&arg(args, 1))? } else { min0 as f64 };
    let s = if args.len() >= 3 { vm.to_number_v(&arg(args, 2))? } else { s0 as f64 };
    let ms = if args.len() >= 4 { vm.to_number_v(&arg(args, 3))? } else { ms0 as f64 };
    update_date(vm, o, make_utc_ms(y as f64, (m - 1) as f64, d as f64, h, min, s, ms))
}

fn date_set_minutes(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (o, t) = this_date(vm, &this)?;
    let Some((y, m, d, _, h, _, s0, ms0)) = decompose_utc(t) else { return Ok(Val::Number(f64::NAN)) };
    let min = vm.to_number_v(&arg(args, 0))?;
    let s = if args.len() >= 2 { vm.to_number_v(&arg(args, 1))? } else { s0 as f64 };
    let ms = if args.len() >= 3 { vm.to_number_v(&arg(args, 2))? } else { ms0 as f64 };
    update_date(vm, o, make_utc_ms(y as f64, (m - 1) as f64, d as f64, h as f64, min, s, ms))
}

fn date_set_seconds(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (o, t) = this_date(vm, &this)?;
    let Some((y, m, d, _, h, min, _, ms0)) = decompose_utc(t) else { return Ok(Val::Number(f64::NAN)) };
    let s = vm.to_number_v(&arg(args, 0))?;
    let ms = if args.len() >= 2 { vm.to_number_v(&arg(args, 1))? } else { ms0 as f64 };
    update_date(vm, o, make_utc_ms(y as f64, (m - 1) as f64, d as f64, h as f64, min as f64, s, ms))
}

fn date_set_ms(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let (o, t) = this_date(vm, &this)?;
    let Some((y, m, d, _, h, min, s, _)) = decompose_utc(t) else { return Ok(Val::Number(f64::NAN)) };
    let ms = vm.to_number_v(&arg(args, 0))?;
    update_date(vm, o, make_utc_ms(y as f64, (m - 1) as f64, d as f64, h as f64, min as f64, s as f64, ms))
}
