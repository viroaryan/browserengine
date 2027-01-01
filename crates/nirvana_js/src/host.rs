//! Small helpers over priti12's embedding API shared by every binding module.

use std::rc::Rc;

use nirvana_dom::NodeId;
use priti12::{ObjRef, Value, Vm};

/// Result of a host function: a value, or a thrown JS exception.
pub(crate) type R = Result<Value, Value>;

/// Argument `i`, or `undefined` when the caller passed fewer.
pub(crate) fn arg(args: &[Value], i: usize) -> Value {
    args.get(i).cloned().unwrap_or(Value::Undefined)
}

/// `ToString(args[i])` as an owned Rust string.
pub(crate) fn arg_str(vm: &mut Vm, args: &[Value], i: usize) -> Result<String, Value> {
    to_str(vm, &arg(args, i))
}

/// `ToString(v)` as an owned Rust string.
pub(crate) fn to_str(vm: &mut Vm, v: &Value) -> Result<String, Value> {
    vm.to_string(v).map(|s| s.to_string())
}

/// `ToNumber(args[i])`, with `fallback` if the conversion throws.
pub(crate) fn arg_num(vm: &mut Vm, args: &[Value], i: usize, fallback: f64) -> f64 {
    vm.to_number(&arg(args, i)).unwrap_or(fallback)
}

/// A JS string value.
pub(crate) fn js_str(s: &str) -> Value {
    Value::str(s)
}

/// Reads a property of the global object (`undefined` if missing or it throws).
pub(crate) fn global_get(vm: &mut Vm, name: &str) -> Value {
    let g = Value::Object(vm.global);
    vm.get(&g, name).unwrap_or(Value::Undefined)
}

/// Defines a plain data property on the global object.
pub(crate) fn global_set(vm: &mut Vm, name: &str, v: Value) {
    let g = vm.global;
    vm.define(g, Rc::from(name), v);
}

/// Reads `obj[key]` (`undefined` if it throws).
pub(crate) fn get(vm: &mut Vm, obj: &Value, key: &str) -> Value {
    vm.get(obj, key).unwrap_or(Value::Undefined)
}

/// Assigns `obj[key] = v`, ignoring failures.
pub(crate) fn set(vm: &mut Vm, obj: &Value, key: &str, v: Value) {
    let _ = vm.set(obj, Rc::from(key), v, false);
}

/// A new host function object.
pub(crate) fn host_fn<F>(vm: &mut Vm, name: &str, len: u32, f: F) -> ObjRef
where
    F: Fn(&mut Vm, Value, &[Value], Option<ObjRef>) -> R + 'static,
{
    vm.new_host_fn(name, len, f)
}

/// A new plain object with the given enumerable data properties.
pub(crate) fn plain_object(vm: &mut Vm, props: &[(&str, Value)]) -> Value {
    let o = vm.new_object();
    if let Value::Object(r) = o {
        for (k, v) in props {
            vm.define(r, Rc::from(*k), v.clone());
        }
    }
    o
}

/// A new JS array holding `items`.
pub(crate) fn array(vm: &mut Vm, items: Vec<Value>) -> Value {
    vm.new_array(items)
}

/// The DOM node a wrapper stands for: its host id, or a `__nodeId` property on helper
/// objects (style and classList) that point back at their element.
pub(crate) fn node_id(vm: &mut Vm, v: &Value) -> Option<NodeId> {
    let Value::Object(o) = v else { return None };
    if let Some(id) = vm.host_id(*o) {
        return Some(NodeId::from_raw(id));
    }
    match vm.get(v, "__nodeId").ok()? {
        Value::Number(n) if n >= 0.0 => Some(NodeId::from_raw(n as u32)),
        _ => None,
    }
}

/// Calls a global function by name from inside a host function, if it exists.
pub(crate) fn call_global(vm: &mut Vm, name: &str, args: &[Value]) -> Option<R> {
    let f = global_get(vm, name);
    if !vm.is_callable(&f) {
        return None;
    }
    Some(vm.call(&f, Value::Undefined, args))
}

/// Evaluates a static prelude script from a thread-local compiled bytecode cache.
macro_rules! eval_cached_prelude {
    ($vm:expr, $src:expr, $name:expr) => {{
        thread_local! {
            static COMPILED: Result<std::rc::Rc<priti12::bytecode::FunctionCode>, String> =
                priti12::Vm::precompile_builtin_script($src, Some($name));
        }
        let code = COMPILED.with(|c| c.as_ref().map(|c| c.fresh_copy()).map_err(Clone::clone));
        match code {
            Ok(c) => $vm.eval_code(c).map(|_| ()),
            Err(e) => Err(e),
        }
    }};
}
pub(crate) use eval_cached_prelude;

/// A `DOMException` with the given name, built by the DOM prelude; a TypeError carrying
/// the name when the prelude is not loaded yet.
pub(crate) fn dom_exception(vm: &mut Vm, name: &str, message: &str) -> Value {
    let args = [js_str(message), js_str(name)];
    match call_global(vm, "__nirvanaDomEx", &args) {
        Some(Ok(v)) => v,
        _ => vm.type_error(&format!("{name}: {message}")),
    }
}
