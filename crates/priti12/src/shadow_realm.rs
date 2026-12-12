//! `ShadowRealm` (TC39 proposal, stage 2.7): run code in a fresh realm with its own
//! global object and intrinsics. Only primitives and callables cross the boundary;
//! callables cross as wrapped function exotic objects, and any error that escapes the
//! other realm turns into a `TypeError` of the caller's realm.

use std::rc::Rc;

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

pub(crate) fn install(vm: &mut Vm) {
    let proto = vm.realm.shadow_realm_proto;
    let c = make_native(vm, "ShadowRealm", 0, shadow_realm_ctor, true);
    vm.heap.insert_prop(c, Rc::from("prototype"), Property::frozen(Val::Object(proto)));
    vm.define_hidden_v(proto, "constructor", Val::Object(c));
    let g = vm.global;
    vm.define_hidden_v(g, "ShadowRealm", Val::Object(c));
    let m = make_native(vm, "evaluate", 1, shadow_realm_evaluate, false);
    vm.define_hidden_v(proto, "evaluate", Val::Object(m));
    let m = make_native(vm, "importValue", 2, shadow_realm_import_value, false);
    vm.define_hidden_v(proto, "importValue", Val::Object(m));
    let tag = vm.realm.sym_to_string_tag;
    vm.heap.get_mut(proto).insert_sym(
        tag,
        Property { slot: Slot::Data(Val::str("ShadowRealm")), enumerable: false, writable: false, configurable: true },
    );
}

/// `new ShadowRealm()` (§3.1.1).
fn shadow_realm_ctor(vm: &mut Vm, _this: Val, _args: &[Val], nt: Option<ObjRef>) -> R {
    let Some(nt) = nt else {
        return Err(vm.type_error_v("Constructor ShadowRealm requires 'new'"));
    };
    let default = vm.realm.shadow_realm_proto;
    let proto = crate::builtins::proto_from(vm, Some(nt), default)?;
    let id = vm.create_realm().map_err(|e| vm.range_error_v(&e))?;
    Ok(Val::Object(vm.heap.alloc(Object::new(Some(proto), ObjectKind::ShadowRealm(id)))))
}

/// ValidateShadowRealmObject: the realm id behind `this`.
fn this_realm(vm: &mut Vm, this: &Val, method: &str) -> Result<u16, Val> {
    if let Val::Object(o) = this
        && let ObjectKind::ShadowRealm(id) = vm.heap.get(*o).kind
    {
        return Ok(id);
    }
    Err(vm.type_error_v(&format!("ShadowRealm.prototype.{method} called on an object that is not a ShadowRealm")))
}

/// `ShadowRealm.prototype.evaluate(sourceText)` (§3.4.1): PerformShadowRealmEval.
fn shadow_realm_evaluate(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let eval_realm = this_realm(vm, &this, "evaluate")?;
    let src = arg(args, 0);
    let Some(src) = src.flatten_str() else {
        return Err(vm.type_error_v("ShadowRealm.prototype.evaluate expects a string"));
    };
    // Parsing happens before entering the other realm, so a syntax error is a
    // SyntaxError of the caller's realm.
    let program = crate::parser::parse_script(&src).map_err(|e| vm.syntax_error_v(&e.to_string()))?;
    let code = crate::compiler::compile_script_with_source(&program, None, std::rc::Rc::from(&*src)).map_err(|e| vm.syntax_error_v(&e.to_string()))?;
    let caller = vm.current_realm();
    let result = vm.with_realm(eval_realm, |vm| vm.run_global_code_v(code));
    match result {
        Ok(v) => get_wrapped_value(vm, caller, v),
        Err(e) => Err(boundary_error(vm, &e)),
    }
}

/// `ShadowRealm.prototype.importValue(specifier, exportName)` (§3.4.2).
fn shadow_realm_import_value(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let eval_realm = this_realm(vm, &this, "importValue")?;
    let specifier = vm.to_string_v(&arg(args, 0))?;
    let Some(export_name) = arg(args, 1).flatten_str() else {
        return Err(vm.type_error_v("ShadowRealm.prototype.importValue: exportName must be a string"));
    };
    let caller = vm.current_realm();
    let p = vm.new_promise(None);
    let loaded = vm.with_realm(eval_realm, |vm| -> Result<Val, Val> {
        let ns = vm.load_module_v(None, &specifier)?;
        let key = Val::String(Rc::clone(&export_name));
        let own = vm.get_own_property_descriptor_v(ns, &key)?;
        if own.is_undefined() {
            return Err(vm.type_error_v(&format!("The module does not export '{export_name}'")));
        }
        vm.get_v(&Val::Object(ns), &export_name)
    });
    let settled = match loaded {
        Ok(v) => get_wrapped_value(vm, caller, v),
        Err(e) => Err(boundary_error(vm, &e)),
    };
    match settled {
        Ok(v) => vm.resolve_promise_v(p, v)?,
        Err(e) => vm.reject_promise_v(p, e),
    }
    Ok(Val::Object(p))
}

/// A TypeError of the current realm standing for an error that crossed the boundary.
/// The original object stays in its realm; only its message is carried over.
fn boundary_error(vm: &mut Vm, e: &Val) -> Val {
    let detail = match e {
        Val::Object(o) if matches!(vm.heap.get(*o).kind, ObjectKind::Error) => {
            // Reading the message must not run code of the other realm.
            match vm.heap.get_prop_slot(*o, "message") {
                Some((_, a, Slot::Data(m))) if !a.is_accessor => m.flatten_str().map(|s| s.to_string()),
                _ => None,
            }
        }
        _ => None,
    };
    let msg = match detail {
        Some(m) if !m.is_empty() => format!("Error crossing the ShadowRealm boundary: {m}"),
        _ => "Error crossing the ShadowRealm boundary".to_string(),
    };
    vm.type_error_v(&msg)
}

/// GetWrappedValue(callerRealm, value) (§2.3).
fn get_wrapped_value(vm: &mut Vm, caller: u16, v: Val) -> R {
    let Val::Object(o) = v else { return Ok(v) };
    if !vm.heap.get(o).is_callable() {
        let msg = "ShadowRealm: only primitives and callable objects can cross the boundary";
        return Err(vm.with_realm(caller, |vm| vm.type_error_v(msg)));
    }
    vm.with_realm(caller, |vm| wrapped_function_create(vm, o))
}

/// WrappedFunctionCreate(callerRealm, target) (§2.2), with the current realm as the
/// caller realm.
fn wrapped_function_create(vm: &mut Vm, target: ObjRef) -> R {
    let fp = vm.realm.function_proto;
    let f = vm.heap.alloc(Object::new(Some(fp), ObjectKind::WrappedFunction(target)));
    // Root `f` while CopyNameAndLength runs user code (getters, proxy traps).
    vm.host_roots_push(f);
    let r = copy_name_and_length(vm, f, target);
    vm.host_roots_pop(f);
    match r {
        Ok(()) => Ok(Val::Object(f)),
        Err(e) => Err(boundary_error(vm, &e)),
    }
}

/// CopyNameAndLength(F, Target) (§2.2 step 7).
fn copy_name_and_length(vm: &mut Vm, f: ObjRef, target: ObjRef) -> Result<(), Val> {
    let mut len = 0.0;
    let has_len = vm.get_own_property_descriptor_v(target, &Val::str("length"))?;
    if !has_len.is_undefined() {
        if let Val::Number(n) = vm.get_v(&Val::Object(target), "length")? {
            len = if n == f64::INFINITY {
                f64::INFINITY
            } else if n == f64::NEG_INFINITY {
                0.0
            } else {
                to_integer_or_infinity(n).max(0.0)
            };
        }
    }
    let ro = |v| Property { slot: Slot::Data(v), enumerable: false, writable: false, configurable: true };
    vm.heap.insert_prop(f, Rc::from("length"), ro(Val::Number(len)));
    let name = vm.get_v(&Val::Object(target), "name")?;
    let name = if name.flatten_str().is_some() { name } else { Val::str("") };
    vm.heap.insert_prop(f, Rc::from("name"), ro(name));
    Ok(())
}

/// [[Call]] of a wrapped function exotic object (§2.1.1).
pub(crate) fn call_wrapped(vm: &mut Vm, f: ObjRef, this: Val, args: &[Val]) -> R {
    let ObjectKind::WrappedFunction(target) = vm.heap.get(f).kind else {
        return Err(vm.type_error_v("not a wrapped function"));
    };
    let caller = vm.heap.get(f).realm;
    let target_realm = vm.heap.function_realm(target);
    let inner = (|| -> R {
        let mut wrapped = Vec::with_capacity(args.len());
        for a in args {
            wrapped.push(get_wrapped_value(vm, target_realm, a.clone())?);
        }
        let this = get_wrapped_value(vm, target_realm, this)?;
        vm.call_v(&Val::Object(target), this, &wrapped)
    })();
    // Errors and results are expressed in the wrapped function's own realm.
    vm.with_realm(caller, |vm| match inner {
        Ok(v) => get_wrapped_value(vm, caller, v),
        Err(e) => Err(boundary_error(vm, &e)),
    })
}
