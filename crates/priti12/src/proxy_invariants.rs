//! Property descriptors as records (§6.2.6) and the invariant checks a Proxy runs on
//! its traps' results (§10.5). A trap may lie about an object only in ways that cannot be
//! observed through the target's non-configurable properties or non-extensibility; every
//! check here throws a TypeError when a trap's answer breaks one of those rules.

use std::rc::Rc;

use crate::heap::*;
use crate::value::{Val, val_same_value};
use crate::vm::Vm;

/// A Property Descriptor record: each field is present or absent.
#[derive(Clone, Debug, Default)]
pub(crate) struct PDesc {
    pub value: Option<Val>,
    pub writable: Option<bool>,
    pub get: Option<Val>,
    pub set: Option<Val>,
    pub enumerable: Option<bool>,
    pub configurable: Option<bool>,
}

impl PDesc {
    pub fn is_accessor(&self) -> bool {
        self.get.is_some() || self.set.is_some()
    }

    pub fn is_data(&self) -> bool {
        self.value.is_some() || self.writable.is_some()
    }

    pub fn is_generic(&self) -> bool {
        !self.is_accessor() && !self.is_data()
    }

    fn is_empty(&self) -> bool {
        self.is_generic() && self.enumerable.is_none() && self.configurable.is_none()
    }

    fn configurable(&self) -> bool {
        self.configurable.unwrap_or(false)
    }

    /// The descriptor of an existing (complete) property.
    pub fn from_property(p: &Property) -> PDesc {
        let mut d = PDesc { enumerable: Some(p.enumerable), configurable: Some(p.configurable), ..PDesc::default() };
        match &p.slot {
            Slot::Data(v) => {
                d.value = Some(v.clone());
                d.writable = Some(p.writable);
            }
            Slot::Accessor { get, set } => {
                d.get = Some(get.map(Val::Object).unwrap_or(Val::Undefined));
                d.set = Some(set.map(Val::Object).unwrap_or(Val::Undefined));
            }
        }
        d
    }

    /// CompletePropertyDescriptor (§6.2.6.6).
    pub fn complete(&mut self) {
        if self.is_generic() || self.is_data() {
            self.value.get_or_insert(Val::Undefined);
            self.writable.get_or_insert(false);
        } else {
            self.get.get_or_insert(Val::Undefined);
            self.set.get_or_insert(Val::Undefined);
        }
        self.enumerable.get_or_insert(false);
        self.configurable.get_or_insert(false);
    }
}

/// ToPropertyDescriptor (§6.2.6.5): reads the fields in spec order through [[HasProperty]]
/// and [[Get]], so getters and proxies on the descriptor object are observed.
pub(crate) fn to_prop_desc(vm: &mut Vm, desc: &Val) -> Result<PDesc, Val> {
    let Val::Object(o) = *desc else {
        return Err(vm.type_error_v("Property description must be an object"));
    };
    let mut d = PDesc::default();
    let field = |vm: &mut Vm, name: &str| -> Result<Option<Val>, Val> {
        if vm.has_property_v(o, name)? { vm.get_v(desc, name).map(Some) } else { Ok(None) }
    };
    d.enumerable = field(vm, "enumerable")?.map(|v| v.truthy());
    d.configurable = field(vm, "configurable")?.map(|v| v.truthy());
    d.value = field(vm, "value")?;
    d.writable = field(vm, "writable")?.map(|v| v.truthy());
    if let Some(g) = field(vm, "get")? {
        if !g.is_undefined() && !vm.is_callable_v(&g) {
            return Err(vm.type_error_v("Getter must be a function"));
        }
        d.get = Some(g);
    }
    if let Some(s) = field(vm, "set")? {
        if !s.is_undefined() && !vm.is_callable_v(&s) {
            return Err(vm.type_error_v("Setter must be a function"));
        }
        d.set = Some(s);
    }
    if d.is_accessor() && d.is_data() {
        return Err(vm.type_error_v("Invalid property descriptor. Cannot both specify accessors and a value or writable attribute"));
    }
    Ok(d)
}

/// FromPropertyDescriptor (§6.2.6.4).
pub(crate) fn from_prop_desc(vm: &mut Vm, d: &PDesc) -> Val {
    let o = vm.heap.alloc(Object::new(Some(vm.realm.object_proto), ObjectKind::Ordinary));
    let fields: [(&str, Option<Val>); 6] = [
        ("value", d.value.clone()),
        ("writable", d.writable.map(Val::Bool)),
        ("get", d.get.clone()),
        ("set", d.set.clone()),
        ("enumerable", d.enumerable.map(Val::Bool)),
        ("configurable", d.configurable.map(Val::Bool)),
    ];
    for (name, v) in fields {
        if let Some(v) = v {
            vm.define_v(o, Rc::from(name), v);
        }
    }
    Val::Object(o)
}

fn is_proxy(vm: &Vm, o: ObjRef) -> bool {
    matches!(vm.heap.get(o).kind, ObjectKind::Proxy(_))
}

/// target.[[GetOwnProperty]](key) as a complete descriptor record. Ordinary targets are
/// read directly; proxy targets go through their own trap.
pub(crate) fn target_own(vm: &mut Vm, target: ObjRef, key: &Val) -> Result<Option<PDesc>, Val> {
    if !is_proxy(vm, target) {
        let prop = match key {
            Val::Symbol(s) => vm.heap.get(target).get_sym(*s).cloned(),
            _ => {
                let k = vm.to_property_key_v(key)?;
                vm.get_own_property(target, &k)
            }
        };
        return Ok(prop.as_ref().map(PDesc::from_property));
    }
    let d = vm.get_own_property_descriptor_v(target, key)?;
    if d.is_undefined() {
        return Ok(None);
    }
    let mut pd = to_prop_desc(vm, &d)?;
    pd.complete();
    Ok(Some(pd))
}

/// The same for a string key, without allocating it for ordinary targets.
pub(crate) fn target_own_str(vm: &mut Vm, target: ObjRef, key: &str) -> Result<Option<PDesc>, Val> {
    if !is_proxy(vm, target) {
        return Ok(vm.get_own_property(target, key).as_ref().map(PDesc::from_property));
    }
    target_own(vm, target, &Val::str(key))
}

/// IsCompatiblePropertyDescriptor (§10.1.6.2): ValidateAndApplyPropertyDescriptor with
/// no object to change.
pub(crate) fn is_compatible(extensible: bool, desc: &PDesc, current: Option<&PDesc>) -> bool {
    let Some(cur) = current else { return extensible };
    if desc.is_empty() {
        return true;
    }
    if cur.configurable() {
        return true;
    }
    if desc.configurable == Some(true) {
        return false;
    }
    if desc.enumerable.is_some_and(|e| Some(e) != cur.enumerable) {
        return false;
    }
    if !desc.is_generic() && desc.is_accessor() != cur.is_accessor() {
        return false;
    }
    let same = |a: &Option<Val>, b: &Option<Val>| match (a, b) {
        (Some(x), Some(y)) => val_same_value(x, y),
        (Some(_), None) => false,
        _ => true,
    };
    if cur.is_accessor() {
        if !same(&desc.get, &cur.get) || !same(&desc.set, &cur.set) {
            return false;
        }
    } else if cur.writable == Some(false) && (desc.writable == Some(true) || !same(&desc.value, &cur.value)) {
        return false;
    }
    true
}

fn fail(vm: &mut Vm, trap: &str, why: &str) -> Val {
    vm.type_error_v(&format!("'{trap}' on proxy: {why}"))
}

/// [[Get]] steps 9-10 (§10.5.8).
pub(crate) fn check_get(vm: &mut Vm, target_desc: Option<PDesc>, result: &Val) -> Result<(), Val> {
    let Some(td) = target_desc else { return Ok(()) };
    if td.configurable() {
        return Ok(());
    }
    if td.is_data() && td.writable == Some(false) && !val_same_value(result, td.value.as_ref().unwrap_or(&Val::Undefined)) {
        return Err(fail(vm, "get", "property is a read-only and non-configurable data property on the target, but the trap did not return its actual value"));
    }
    if td.is_accessor() && td.get.as_ref().is_none_or(Val::is_undefined) && !result.is_undefined() {
        return Err(fail(vm, "get", "property is a non-configurable accessor without a getter on the target, but the trap did not return undefined"));
    }
    Ok(())
}

/// [[Set]] steps 9-11 (§10.5.9), run after the trap returned true.
pub(crate) fn check_set(vm: &mut Vm, target_desc: Option<PDesc>, v: &Val) -> Result<(), Val> {
    let Some(td) = target_desc else { return Ok(()) };
    if td.configurable() {
        return Ok(());
    }
    if td.is_data() && td.writable == Some(false) && !val_same_value(v, td.value.as_ref().unwrap_or(&Val::Undefined)) {
        return Err(fail(vm, "set", "trap returned truish for a read-only and non-configurable data property with a different value"));
    }
    if td.is_accessor() && td.set.as_ref().is_none_or(Val::is_undefined) {
        return Err(fail(vm, "set", "trap returned truish for a non-configurable accessor property without a setter"));
    }
    Ok(())
}

/// [[HasProperty]] step 9 (§10.5.7), run after the trap returned false.
pub(crate) fn check_has_false(vm: &mut Vm, target: ObjRef, target_desc: Option<PDesc>) -> Result<(), Val> {
    let Some(td) = target_desc else { return Ok(()) };
    if !td.configurable() {
        return Err(fail(vm, "has", "trap returned falsish for a property which exists as non-configurable on the target"));
    }
    if !vm.is_extensible_obj_v(target)? {
        return Err(fail(vm, "has", "trap returned falsish for a property of a non-extensible target"));
    }
    Ok(())
}

/// [[Delete]] steps 10-14 (§10.5.10), run after the trap returned true.
pub(crate) fn check_delete_true(vm: &mut Vm, target: ObjRef, target_desc: Option<PDesc>) -> Result<(), Val> {
    let Some(td) = target_desc else { return Ok(()) };
    if !td.configurable() {
        return Err(fail(vm, "deleteProperty", "trap returned truish for a property which is non-configurable on the target"));
    }
    if !vm.is_extensible_obj_v(target)? {
        return Err(fail(vm, "deleteProperty", "trap returned truish for a property of a non-extensible target"));
    }
    Ok(())
}

/// [[GetOwnProperty]] steps 8-17 (§10.5.5): validates the trap's result and returns it as
/// a fresh, complete descriptor object (or undefined).
pub(crate) fn get_own_property_result(vm: &mut Vm, target: ObjRef, key: &Val, result: Val) -> Result<Val, Val> {
    if !result.is_undefined() && !matches!(result, Val::Object(_)) {
        return Err(fail(vm, "getOwnPropertyDescriptor", "trap returned neither object nor undefined"));
    }
    let target_desc = target_own(vm, target, key)?;
    if result.is_undefined() {
        let Some(td) = target_desc else { return Ok(Val::Undefined) };
        if !td.configurable() {
            return Err(fail(vm, "getOwnPropertyDescriptor", "trap returned undefined for a property which is non-configurable on the target"));
        }
        if !vm.is_extensible_obj_v(target)? {
            return Err(fail(vm, "getOwnPropertyDescriptor", "trap returned undefined for a property of a non-extensible target"));
        }
        return Ok(Val::Undefined);
    }
    let extensible = vm.is_extensible_obj_v(target)?;
    let mut rd = to_prop_desc(vm, &result)?;
    rd.complete();
    if !is_compatible(extensible, &rd, target_desc.as_ref()) {
        return Err(fail(vm, "getOwnPropertyDescriptor", "trap returned a descriptor incompatible with the target's property"));
    }
    if rd.configurable == Some(false) {
        match &target_desc {
            Some(td) if !td.configurable() => {
                if rd.writable == Some(false) && td.writable == Some(true) {
                    return Err(fail(vm, "getOwnPropertyDescriptor", "trap reported a non-writable property that is writable on the target"));
                }
            }
            _ => {
                return Err(fail(vm, "getOwnPropertyDescriptor", "trap reported non-configurability for a property that is configurable or missing on the target"));
            }
        }
    }
    Ok(from_prop_desc(vm, &rd))
}

/// [[DefineOwnProperty]] steps 10-16 (§10.5.6), run after the trap returned true.
pub(crate) fn check_define_true(vm: &mut Vm, target: ObjRef, key: &Val, desc: &PDesc) -> Result<(), Val> {
    let target_desc = target_own(vm, target, key)?;
    let extensible = vm.is_extensible_obj_v(target)?;
    let setting_config_false = desc.configurable == Some(false);
    match target_desc {
        None => {
            if !extensible {
                return Err(fail(vm, "defineProperty", "trap returned truish for adding a property to a non-extensible target"));
            }
            if setting_config_false {
                return Err(fail(vm, "defineProperty", "trap returned truish for defining a non-configurable property which does not exist on the target"));
            }
        }
        Some(td) => {
            if !is_compatible(extensible, desc, Some(&td)) {
                return Err(fail(vm, "defineProperty", "trap returned truish for a descriptor incompatible with the target's property"));
            }
            if setting_config_false && td.configurable() {
                return Err(fail(vm, "defineProperty", "trap returned truish for defining a non-configurable property which is configurable on the target"));
            }
            if td.is_data() && !td.configurable() && td.writable == Some(true) && desc.writable == Some(false) {
                return Err(fail(vm, "defineProperty", "trap returned truish for making a non-configurable writable property read-only"));
            }
        }
    }
    Ok(())
}

fn same_key(a: &Val, b: &Val) -> bool {
    match (a, b) {
        (Val::Symbol(x), Val::Symbol(y)) => x == y,
        (Val::String(x), Val::String(y)) => x == y,
        _ => false,
    }
}

/// [[OwnPropertyKeys]] steps 9-23 (§10.5.11).
pub(crate) fn check_own_keys(vm: &mut Vm, target: ObjRef, keys: &[Val]) -> Result<(), Val> {
    for (i, k) in keys.iter().enumerate() {
        if keys[..i].iter().any(|p| same_key(p, k)) {
            return Err(fail(vm, "ownKeys", "trap returned duplicate entries"));
        }
    }
    let extensible = vm.is_extensible_obj_v(target)?;
    let target_keys = vm.own_all_keys_v(target)?;
    let mut configurable = Vec::new();
    let mut nonconfigurable = Vec::new();
    for k in target_keys {
        match target_own(vm, target, &k)? {
            Some(d) if !d.configurable() => nonconfigurable.push(k),
            _ => configurable.push(k),
        }
    }
    if extensible && nonconfigurable.is_empty() {
        return Ok(());
    }
    let mut unchecked: Vec<&Val> = keys.iter().collect();
    for k in &nonconfigurable {
        let Some(pos) = unchecked.iter().position(|u| same_key(u, k)) else {
            return Err(fail(vm, "ownKeys", "trap result did not include a non-configurable key of the target"));
        };
        unchecked.remove(pos);
    }
    if extensible {
        return Ok(());
    }
    for k in &configurable {
        let Some(pos) = unchecked.iter().position(|u| same_key(u, k)) else {
            return Err(fail(vm, "ownKeys", "trap result did not include every key of a non-extensible target"));
        };
        unchecked.remove(pos);
    }
    if !unchecked.is_empty() {
        return Err(fail(vm, "ownKeys", "trap returned extra keys for a non-extensible target"));
    }
    Ok(())
}
