//! Built-in `Symbol`, `Map`, `Set`, `WeakMap`, `WeakSet`, and `Date`.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use crate::heap::*;
use crate::value::*;
use crate::vm::Vm;

type R = Result<Val, Val>;

fn arg(args: &[Val], i: usize) -> Val {
    args.get(i).cloned().unwrap_or(Val::Undefined)
}

pub(crate) fn make_native(vm: &mut Vm, name: &str, len: u32, f: NativeFn, ctor: bool) -> ObjRef {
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
    crate::date::install(vm, realm);
    install_builtin_iterators(vm, realm);
    install_abstract_module_source(vm, realm);
}

/// %AbstractModuleSource% (source phase imports, 28.1.1): the abstract base of module
/// source objects. Calling or constructing it throws; its prototype's `@@toStringTag`
/// getter names the [[ModuleSourceClassName]] of a module source, and this engine
/// makes none (it loads no WebAssembly), so the getter returns undefined.
fn install_abstract_module_source(vm: &mut Vm, realm: crate::vm::Realm) {
    let p = vm.heap.alloc(Object::new(Some(realm.object_proto), ObjectKind::Ordinary));
    let c = make_native(vm, "AbstractModuleSource", 0, abstract_module_source_ctor, true);
    vm.heap.insert_prop(c, Rc::from("prototype"), Property::frozen(Val::Object(p)));
    vm.define_hidden_v(p, "constructor", Val::Object(c));
    let tag = make_native(vm, "get [Symbol.toStringTag]", 0, abstract_module_source_tag, false);
    vm.heap.get_mut(p).insert_sym(
        realm.sym_to_string_tag,
        Property { slot: Slot::Accessor { get: Some(tag), set: None }, enumerable: false, writable: false, configurable: true },
    );
    vm.realm.abstract_module_source = c;
}

fn abstract_module_source_ctor(vm: &mut Vm, _this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    Err(vm.type_error_v("AbstractModuleSource is an abstract class and cannot be constructed"))
}

fn abstract_module_source_tag(_vm: &mut Vm, _this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    Ok(Val::Undefined)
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
    // §20.4.3.5 Symbol.prototype[@@toPrimitive](hint): thisSymbolValue, whatever the hint.
    let to_prim = make_native(vm, "[Symbol.toPrimitive]", 1, symbol_value_of, false);
    vm.heap.get_mut(p).insert_sym(
        realm.sym_to_primitive,
        Property { slot: Slot::Data(Val::Object(to_prim)), enumerable: false, writable: false, configurable: true },
    );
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

fn throw_type_error(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    // Web compatibility: `fn.caller` / `fn.arguments` on a sloppy-mode ordinary function
    // read as undefined (the engine does not track callers; scripts that probe
    // `arguments.callee.caller` treat undefined as "not supported") instead of throwing;
    // strict, arrow, method, class, generator and async functions still throw.
    if let Val::Object(o) = &this
        && let ObjectKind::Closure { code, home: None, .. } = &vm.heap.get(*o).kind
        && !code.strict
        && !code.is_arrow
        && !code.is_generator
        && !code.is_async
        && !code.is_class_constructor
    {
        return Ok(Val::Undefined);
    }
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
    let sp = make_native(vm, "get [Symbol.species]", 0, crate::builtins::species_identity, false);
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
    let o = vm.heap.alloc(Object::new(Some(proto), ObjectKind::Map(Box::default())));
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
    // GroupBy (§7.3.35): the callback is checked before the items are iterated.
    if arg(args, 0).is_nullish() {
        return Err(vm.type_error_v("Map.groupBy called on null or undefined"));
    }
    let cb = arg(args, 1);
    if !vm.is_callable_v(&cb) {
        return Err(vm.type_error_v("Map.groupBy callback is not a function"));
    }
    let items = vm.iterate_to_vec_v(&arg(args, 0))?;
    let m = vm.heap.alloc(Object::new(Some(vm.realm.map_proto), ObjectKind::Map(Box::default())));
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
    let o = vm.heap.alloc(Object::new(Some(proto), ObjectKind::Set(Box::default())));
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
