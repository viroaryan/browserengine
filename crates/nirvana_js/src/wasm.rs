//! WebAssembly JavaScript API (`globalThis.WebAssembly`) backed by `nirvana_wasm`.
//!
//! Pure safe Rust (`#![forbid(unsafe_code)]`) implementing the WebAssembly JS Interface:
//! - `WebAssembly.validate(bytes)`
//! - `WebAssembly.Module` (+ `.exports`, `.imports`, `.customSections`)
//! - `WebAssembly.Instance` (+ `.exports` for functions, memories, tables, globals)
//! - `WebAssembly.Memory` (live `ArrayBuffer` sync + spec detach-on-grow)
//! - `WebAssembly.Table` (`.length`, `.get`, `.set`, `.grow`)
//! - `WebAssembly.Global` (`.value` getter/setter, `.valueOf()`)
//! - `WebAssembly.compile`, `instantiate`, `compileStreaming`, `instantiateStreaming`
//! - `WebAssembly.CompileError`, `WebAssembly.LinkError`, `WebAssembly.RuntimeError`
//! - Bidirectional JS <-> Wasm calls (with GC-rooted JS host callbacks & BigInt `i64`).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use nirvana_wasm::{
    ExportDesc, ExternVal, FuncAddr, GlobalAddr, GlobalType, ImportDesc, Imports, InstanceAddr,
    Limits, MemAddr, MemType, Module, RefType, Store, TableAddr, TableType, Trap, Val, ValType,
    WasmError, validate_bytes,
};
use priti12::bigint::BigInt;
use priti12::numconv::to_int32;
use priti12::typed_array::{
    buffer_byte_length, bytes_of, copy_buffer_into, detach_array_buffer, new_array_buffer,
    new_shared_array_buffer, sync_array_buffer_in_place,
};
use priti12::{ObjRef, Value, Vm};

use crate::host::{
    R, arg, arg_num, arg_str, array, eval_cached_prelude, get, global_get, global_set, host_fn,
    js_str, plain_object, set,
};

/// Default per-call fuel budget so untrusted Wasm loops cannot freeze the UI thread.
const DEFAULT_WASM_CALL_FUEL: u64 = 200_000_000;

/// Metadata kept separate from `Store` so JS callbacks invoked inside `call_with_host`
/// can safely read `mem_buffers` / `host_funcs` without `RefCell` borrow conflicts.
#[derive(Default)]
struct WasmMeta {
    modules: Vec<Module>,
    instances: Vec<InstanceAddr>,
    /// GC-rooted JS callback functions bridged into Wasm via `FuncInstance::HostSlot`.
    host_funcs: Vec<ObjRef>,
    /// GC-rooted JS `ArrayBuffer`s backing each `WebAssembly.Memory`.
    mem_buffers: HashMap<MemAddr, ObjRef>,
    /// Memories made with `shared: true`: their `buffer` is a frozen `SharedArrayBuffer`
    /// that is never detached.
    shared_mems: HashSet<MemAddr>,
    /// GC-rooted JS objects passed as `externref` values (`0` is reserved for null).
    extern_refs: Vec<ObjRef>,
}

/// Realm-scoped WebAssembly host state, shared between `JsRuntime` (for GC rooting)
/// and the `WebAssembly.*` native bindings.
#[derive(Clone)]
pub struct WasmHostState {
    store: Rc<RefCell<Option<Store>>>,
    meta: Rc<RefCell<WasmMeta>>,
}

impl Default for WasmHostState {
    fn default() -> Self {
        Self::new()
    }
}

impl WasmHostState {
    pub fn new() -> Self {
        Self {
            store: Rc::new(RefCell::new(Some(Store::new()))),
            meta: Rc::new(RefCell::new(WasmMeta::default())),
        }
    }

    /// Traces every JS object kept alive by WebAssembly instances, host imports, and memories.
    pub fn roots(&self, out: &mut Vec<ObjRef>) {
        let meta = self.meta.borrow();
        out.extend(meta.host_funcs.iter().copied());
        out.extend(meta.mem_buffers.values().copied());
        out.extend(meta.extern_refs.iter().copied());
    }

    fn take_store(&self, vm: &mut Vm) -> Result<Store, Value> {
        self.store
            .borrow_mut()
            .take()
            .ok_or_else(|| wasm_error(vm, "RuntimeError", "re-entrant WebAssembly store access"))
    }

    fn put_store(&self, store: Store) {
        *self.store.borrow_mut() = Some(store);
    }
}

// ---------------------------------------------------------------------------
// Error & value conversion helpers

fn wasm_error(vm: &mut Vm, kind: &str, msg: &str) -> Value {
    let wa = global_get(vm, "WebAssembly");
    let ctor = get(vm, &wa, kind);
    if vm.is_callable(&ctor)
        && let Ok(err) = vm.construct(&ctor, &[js_str(msg)])
    {
        return err;
    }
    vm.type_error(&format!("WebAssembly.{kind}: {msg}"))
}

fn map_wasm_err(vm: &mut Vm, err: WasmError) -> Value {
    match err {
        WasmError::Decode(e) => wasm_error(vm, "CompileError", &e.to_string()),
        WasmError::Validate(e) => wasm_error(vm, "CompileError", &e.to_string()),
        WasmError::Link(e) => wasm_error(vm, "LinkError", &e.to_string()),
        WasmError::Trap(e) => wasm_error(vm, "RuntimeError", &e.to_string()),
        WasmError::Wat(e) => wasm_error(vm, "CompileError", &e),
    }
}

fn export_kind_name(desc: &ExportDesc) -> &'static str {
    match desc {
        ExportDesc::Func(_) => "function",
        ExportDesc::Table(_) => "table",
        ExportDesc::Memory(_) => "memory",
        ExportDesc::Global(_) => "global",
    }
}

fn import_kind_name(desc: &ImportDesc) -> &'static str {
    match desc {
        ImportDesc::Func(_) => "function",
        ImportDesc::Table(_) => "table",
        ImportDesc::Memory(_) => "memory",
        ImportDesc::Global(_) => "global",
    }
}

fn parse_val_type(name: &str) -> Option<ValType> {
    match name {
        "i32" => Some(ValType::I32),
        "i64" => Some(ValType::I64),
        "f32" => Some(ValType::F32),
        "f64" => Some(ValType::F64),
        "funcref" | "anyfunc" => Some(ValType::FuncRef),
        "externref" => Some(ValType::ExternRef),
        _ => None,
    }
}

fn parse_ref_type(name: &str) -> Option<RefType> {
    match name {
        "funcref" | "anyfunc" => Some(RefType::FuncRef),
        "externref" => Some(RefType::ExternRef),
        _ => None,
    }
}

fn js_to_wasm(vm: &mut Vm, meta: &Rc<RefCell<WasmMeta>>, val: &Value, ty: ValType) -> Result<Val, Value> {
    match ty {
        ValType::I32 => {
            if matches!(val, Value::BigInt(_)) {
                return Err(vm.type_error("Cannot convert a BigInt value to a number"));
            }
            let n = vm.to_number(val)?;
            Ok(Val::I32(to_int32(n)))
        }
        ValType::I64 => match val {
            Value::BigInt(b) => Ok(Val::I64(b.to_i64_wrapping())),
            Value::String(s) => match BigInt::parse_js_string(s) {
                Ok(b) => Ok(Val::I64(b.to_i64_wrapping())),
                Err(_) => Err(vm.type_error("Cannot convert string to i64 BigInt")),
            },
            Value::Bool(b) => Ok(Val::I64(i64::from(*b))),
            _ => Err(vm.type_error("WebAssembly i64 value must be a BigInt")),
        },
        ValType::F32 => {
            if matches!(val, Value::BigInt(_)) {
                return Err(vm.type_error("Cannot convert a BigInt value to a number"));
            }
            let n = vm.to_number(val)?;
            Ok(Val::F32(n as f32))
        }
        ValType::F64 => {
            if matches!(val, Value::BigInt(_)) {
                return Err(vm.type_error("Cannot convert a BigInt value to a number"));
            }
            let n = vm.to_number(val)?;
            Ok(Val::F64(n))
        }
        ValType::FuncRef => {
            if val.is_nullish() {
                return Ok(Val::FuncRef(None));
            }
            if let Value::Number(id) = get(vm, val, "__wasmFuncId")
                && id >= 0.0
                && id.is_finite()
            {
                return Ok(Val::FuncRef(Some(id as u32)));
            }
            Err(vm.type_error("funcref value must be null or a WebAssembly exported function"))
        }
        ValType::ExternRef => {
            if val.is_nullish() {
                return Ok(Val::ExternRef(None));
            }
            if let Some(obj) = val.as_object() {
                let mut m = meta.borrow_mut();
                if let Some(pos) = m.extern_refs.iter().position(|&o| o == obj) {
                    return Ok(Val::ExternRef(Some((pos + 1) as u32)));
                }
                m.extern_refs.push(obj);
                Ok(Val::ExternRef(Some(m.extern_refs.len() as u32)))
            } else {
                Err(vm.type_error("externref value must be null or an object"))
            }
        }
    }
}

fn wasm_to_js(vm: &mut Vm, meta: &Rc<RefCell<WasmMeta>>, val: Val) -> Value {
    match val {
        Val::I32(n) => Value::Number(n as f64),
        Val::I64(n) => Value::BigInt(Rc::new(BigInt::from_i64(n))),
        Val::F32(x) => Value::Number(x as f64),
        Val::F64(x) => Value::Number(x),
        Val::FuncRef(None) => Value::Null,
        Val::FuncRef(Some(fid)) => {
            let wrap = global_get(vm, "__nirvanaWasmWrapFunc");
            if vm.is_callable(&wrap)
                && let Ok(f) = vm.call(&wrap, Value::Undefined, &[Value::Number(fid as f64), Value::Number(0.0)])
            {
                return f;
            }
            Value::Null
        }
        Val::ExternRef(None) => Value::Null,
        Val::ExternRef(Some(idx)) => {
            let m = meta.borrow();
            if idx > 0
                && let Some(&obj) = m.extern_refs.get((idx - 1) as usize)
            {
                Value::Object(obj)
            } else {
                Value::Null
            }
        }
    }
}

// ---------------------------------------------------------------------------
// LinearMemory <-> JS ArrayBuffer synchronization

fn sync_all_js_to_store(vm: &Vm, store: &mut Store, meta: &Rc<RefCell<WasmMeta>>) {
    let entries: Vec<(MemAddr, ObjRef)> = meta.borrow().mem_buffers.iter().map(|(&k, &v)| (k, v)).collect();
    for (mem_id, buf_ref) in entries {
        if let Some(mem) = store.try_memory_mut(mem_id) {
            copy_buffer_into(vm, buf_ref, &mut mem.data);
        }
    }
}

/// A fresh JS buffer for a memory's bytes: a frozen `SharedArrayBuffer` for a shared
/// memory, an `ArrayBuffer` otherwise. Records it as the memory's current buffer.
fn fresh_mem_buffer(vm: &mut Vm, meta: &Rc<RefCell<WasmMeta>>, mem_id: MemAddr, data: Vec<u8>) -> Value {
    let shared = meta.borrow().shared_mems.contains(&mem_id);
    let fresh = if shared { new_shared_array_buffer(vm, data) } else { new_array_buffer(vm, data) };
    if let Some(fresh_ref) = fresh.as_object() {
        if shared {
            vm.heap.freeze_props(fresh_ref);
        }
        meta.borrow_mut().mem_buffers.insert(mem_id, fresh_ref);
    }
    fresh
}

/// Retires a memory's old buffer when the memory changes size: an `ArrayBuffer` is
/// detached, a `SharedArrayBuffer` keeps its (old) length.
fn retire_mem_buffer(vm: &mut Vm, meta: &Rc<RefCell<WasmMeta>>, mem_id: MemAddr, buf_ref: ObjRef) {
    if !meta.borrow().shared_mems.contains(&mem_id) {
        detach_array_buffer(vm, buf_ref);
    }
}

fn sync_all_store_to_js(vm: &mut Vm, store: &Store, meta: &Rc<RefCell<WasmMeta>>) {
    let entries: Vec<(MemAddr, ObjRef)> = meta.borrow().mem_buffers.iter().map(|(&k, &v)| (k, v)).collect();
    for (mem_id, buf_ref) in entries {
        let Some(mem) = store.try_memory(mem_id) else {
            continue;
        };
        if !sync_array_buffer_in_place(vm, buf_ref, &mem.data) {
            // Length changed (memory.grow inside Wasm): the old buffer is retired.
            retire_mem_buffer(vm, meta, mem_id, buf_ref);
            fresh_mem_buffer(vm, meta, mem_id, mem.data.clone());
        }
    }
}

fn get_or_create_mem_buffer(vm: &mut Vm, store: &Store, meta: &Rc<RefCell<WasmMeta>>, mem_id: MemAddr) -> Result<Value, Value> {
    let existing = meta.borrow().mem_buffers.get(&mem_id).copied();
    let Some(mem) = store.try_memory(mem_id) else {
        return Err(wasm_error(vm, "RuntimeError", "invalid WebAssembly.Memory handle"));
    };
    if let Some(buf_ref) = existing {
        if buffer_byte_length(vm, buf_ref) == Some(mem.data.len()) {
            return Ok(Value::Object(buf_ref));
        }
        retire_mem_buffer(vm, meta, mem_id, buf_ref);
    }
    Ok(fresh_mem_buffer(vm, meta, mem_id, mem.data.clone()))
}

fn parse_u32_limit(vm: &mut Vm, obj: &Value, field: &str, required: bool) -> Result<Option<u32>, Value> {
    let v = get(vm, obj, field);
    if v.is_undefined() {
        if required {
            return Err(vm.type_error(&format!("missing required property '{field}'")));
        }
        return Ok(None);
    }
    let n = vm.to_number(&v)?;
    if !n.is_finite() || n < 0.0 || n > u32::MAX as f64 {
        return Err(vm.range_error(&format!("invalid {field} limit: {n}")));
    }
    Ok(Some(n as u32))
}

fn invoke_host_slot(
    vm: &mut Vm,
    meta: &Rc<RefCell<WasmMeta>>,
    host_id: u32,
    store: &mut Store,
    args: &[Val],
) -> Result<Vec<Val>, Trap> {
    // 1. Expose any Wasm memory writes to JS before invoking the callback.
    sync_all_store_to_js(vm, store, meta);

    let js_fn = {
        let m = meta.borrow();
        m.host_funcs
            .get(host_id as usize)
            .copied()
            .ok_or_else(|| Trap::HostError("missing JS import function".to_string()))?
    };

    let expected_results: Vec<ValType> = store
        .host_slot_type(host_id)
        .map(|ty| ty.results.clone())
        .unwrap_or_default();

    let mut js_args = Vec::with_capacity(args.len());
    for &a in args {
        js_args.push(wasm_to_js(vm, meta, a));
    }

    // 2. Call JS function with NO RefCell borrow held on `meta`.
    let call_res = vm.call(&Value::Object(js_fn), Value::Undefined, &js_args);

    // 3. Copy any JS writes to ArrayBuffers back into Wasm linear memory.
    sync_all_js_to_store(vm, store, meta);

    let ret = call_res.map_err(|e| {
        let msg = vm.to_string(&e).map(|s| s.to_string()).unwrap_or_else(|_| "JS exception".into());
        Trap::HostError(msg)
    })?;

    // 4. Convert JS return value(s) back to Wasm `Val`s.
    match expected_results.len() {
        0 => Ok(Vec::new()),
        1 => {
            let v = js_to_wasm(vm, meta, &ret, expected_results[0]).map_err(|e| {
                let msg = vm.to_string(&e).map(|s| s.to_string()).unwrap_or_else(|_| "type error".into());
                Trap::HostError(msg)
            })?;
            Ok(vec![v])
        }
        n => {
            let mut out = Vec::with_capacity(n);
            for (i, &ty) in expected_results.iter().enumerate() {
                let item = get(vm, &ret, &i.to_string());
                let v = js_to_wasm(vm, meta, &item, ty).map_err(|e| {
                    let msg = vm.to_string(&e).map(|s| s.to_string()).unwrap_or_else(|_| "type error".into());
                    Trap::HostError(msg)
                })?;
                out.push(v);
            }
            Ok(out)
        }
    }
}

/// Installs the global `WebAssembly` namespace and binds its native primitives to `state`.
pub fn install_wasm(vm: &mut Vm, state: WasmHostState) {
    // 1. WebAssembly.validate(bytes)
    let f_validate = host_fn(vm, "__nirvanaWasmValidate", 1, |vm, _this, args, _| -> R {
        let Some(bytes) = bytes_of(vm, &arg(args, 0)) else {
            return Err(vm.type_error("WebAssembly.validate argument 0 must be a BufferSource"));
        };
        Ok(Value::Bool(validate_bytes(&bytes)))
    });
    global_set(vm, "__nirvanaWasmValidate", Value::Object(f_validate));

    // 2. Compile module bytes -> module_id
    {
        let st = state.clone();
        let f = host_fn(vm, "__nirvanaWasmCompile", 1, move |vm, _this, args, _| -> R {
            let Some(bytes) = bytes_of(vm, &arg(args, 0)) else {
                return Err(vm.type_error("WebAssembly.Module argument 0 must be a BufferSource"));
            };
            let module = Module::from_bytes(&bytes).map_err(|e| map_wasm_err(vm, e))?;
            let mut m = st.meta.borrow_mut();
            let id = m.modules.len() as u32;
            m.modules.push(module);
            Ok(Value::Number(id as f64))
        });
        global_set(vm, "__nirvanaWasmCompile", Value::Object(f));
    }

    // 3. Module.exports(module_id)
    {
        let st = state.clone();
        let f = host_fn(vm, "__nirvanaWasmModuleExports", 1, move |vm, _this, args, _| -> R {
            let id = arg_num(vm, args, 0, -1.0) as usize;
            let list: Vec<(String, &'static str)> = {
                let m = st.meta.borrow();
                let Some(mod_ref) = m.modules.get(id) else {
                    return Err(vm.type_error("invalid WebAssembly.Module"));
                };
                mod_ref
                    .exports()
                    .iter()
                    .map(|e| (e.name.clone(), export_kind_name(&e.desc)))
                    .collect()
            };
            let items = list
                .into_iter()
                .map(|(name, kind)| {
                    plain_object(vm, &[("name", js_str(&name)), ("kind", js_str(kind))])
                })
                .collect();
            Ok(array(vm, items))
        });
        global_set(vm, "__nirvanaWasmModuleExports", Value::Object(f));
    }

    // 4. Module.imports(module_id)
    {
        let st = state.clone();
        let f = host_fn(vm, "__nirvanaWasmModuleImports", 1, move |vm, _this, args, _| -> R {
            let id = arg_num(vm, args, 0, -1.0) as usize;
            let list: Vec<(String, String, &'static str)> = {
                let m = st.meta.borrow();
                let Some(mod_ref) = m.modules.get(id) else {
                    return Err(vm.type_error("invalid WebAssembly.Module"));
                };
                mod_ref
                    .imports()
                    .iter()
                    .map(|imp| (imp.module.clone(), imp.name.clone(), import_kind_name(&imp.desc)))
                    .collect()
            };
            let items = list
                .into_iter()
                .map(|(module, name, kind)| {
                    plain_object(
                        vm,
                        &[
                            ("module", js_str(&module)),
                            ("name", js_str(&name)),
                            ("kind", js_str(kind)),
                        ],
                    )
                })
                .collect();
            Ok(array(vm, items))
        });
        global_set(vm, "__nirvanaWasmModuleImports", Value::Object(f));
    }

    // 5. Module.customSections(module_id, name)
    {
        let st = state.clone();
        let f = host_fn(vm, "__nirvanaWasmCustomSections", 2, move |vm, _this, args, _| -> R {
            let id = arg_num(vm, args, 0, -1.0) as usize;
            let name = arg_str(vm, args, 1)?;
            let sections: Vec<Vec<u8>> = {
                let m = st.meta.borrow();
                let Some(mod_ref) = m.modules.get(id) else {
                    return Err(vm.type_error("invalid WebAssembly.Module"));
                };
                mod_ref.custom_sections(&name).into_iter().map(<[u8]>::to_vec).collect()
            };
            let items = sections.into_iter().map(|b| new_array_buffer(vm, b)).collect();
            Ok(array(vm, items))
        });
        global_set(vm, "__nirvanaWasmCustomSections", Value::Object(f));
    }

    // 6. Memory.new(descriptor) -> mem_id
    {
        let st = state.clone();
        let f = host_fn(vm, "__nirvanaWasmMemoryNew", 1, move |vm, _this, args, _| -> R {
            let desc = arg(args, 0);
            if desc.as_object().is_none() {
                return Err(vm.type_error("WebAssembly.Memory descriptor must be an object"));
            }
            let min = parse_u32_limit(vm, &desc, "initial", true)?.unwrap_or(0);
            let max = parse_u32_limit(vm, &desc, "maximum", false)?;
            if let Some(mx) = max
                && mx < min
            {
                return Err(vm.range_error("WebAssembly.Memory maximum cannot be less than initial"));
            }
            if min > 65536 || max.is_some_and(|mx| mx > 65536) {
                return Err(vm.range_error("WebAssembly.Memory pages exceed 65536 limit"));
            }
            let shared = get(vm, &desc, "shared").truthy();
            if shared && max.is_none() {
                return Err(vm.type_error("a shared WebAssembly.Memory needs a maximum"));
            }
            let mut store = st.take_store(vm)?;
            let res = store.alloc_memory(MemType { limits: Limits { min, max } });
            let mem_id = match res {
                Ok(id) => id,
                Err(e) => {
                    st.put_store(store);
                    return Err(vm.range_error(&e.to_string()));
                }
            };
            if shared {
                st.meta.borrow_mut().shared_mems.insert(mem_id);
            }
            let _ = get_or_create_mem_buffer(vm, &store, &st.meta, mem_id);
            st.put_store(store);
            Ok(Value::Number(mem_id.0 as f64))
        });
        global_set(vm, "__nirvanaWasmMemoryNew", Value::Object(f));
    }

    // 7. Memory.buffer(mem_id) -> ArrayBuffer
    {
        let st = state.clone();
        let f = host_fn(vm, "__nirvanaWasmMemoryBuffer", 1, move |vm, _this, args, _| -> R {
            let mem_id = MemAddr(arg_num(vm, args, 0, -1.0) as u32);
            let store = st.take_store(vm)?;
            let res = get_or_create_mem_buffer(vm, &store, &st.meta, mem_id);
            st.put_store(store);
            res
        });
        global_set(vm, "__nirvanaWasmMemoryBuffer", Value::Object(f));
    }

    // 8. Memory.grow(mem_id, delta) -> old_pages
    {
        let st = state.clone();
        let f = host_fn(vm, "__nirvanaWasmMemoryGrow", 2, move |vm, _this, args, _| -> R {
            let mem_id = MemAddr(arg_num(vm, args, 0, -1.0) as u32);
            let d = vm.to_number(&arg(args, 1))?;
            if !d.is_finite() || d < 0.0 || d > u32::MAX as f64 {
                return Err(vm.range_error("WebAssembly.Memory.grow delta out of range"));
            }
            let delta = d as u32;
            let mut store = st.take_store(vm)?;
            sync_all_js_to_store(vm, &mut store, &st.meta);
            let old = match store.try_memory_mut(mem_id) {
                Some(m) => m.grow(delta),
                None => {
                    st.put_store(store);
                    return Err(wasm_error(vm, "RuntimeError", "invalid WebAssembly.Memory"));
                }
            };
            if old < 0 {
                st.put_store(store);
                return Err(vm.range_error("WebAssembly.Memory.grow failed to allocate pages"));
            }
            // Spec: grow always retires the previous buffer (an ArrayBuffer is detached, a
            // SharedArrayBuffer keeps its old length) and makes a fresh one.
            let old_buf = st.meta.borrow().mem_buffers.get(&mem_id).copied();
            if let Some(old_buf) = old_buf {
                retire_mem_buffer(vm, &st.meta, mem_id, old_buf);
            }
            if let Some(mem) = store.try_memory(mem_id) {
                fresh_mem_buffer(vm, &st.meta, mem_id, mem.data.clone());
            }
            st.put_store(store);
            Ok(Value::Number(old as f64))
        });
        global_set(vm, "__nirvanaWasmMemoryGrow", Value::Object(f));
    }

    // 9. Table.new(descriptor, initVal?) -> table_id
    {
        let st = state.clone();
        let f = host_fn(vm, "__nirvanaWasmTableNew", 2, move |vm, _this, args, _| -> R {
            let desc = arg(args, 0);
            if desc.as_object().is_none() {
                return Err(vm.type_error("WebAssembly.Table descriptor must be an object"));
            }
            let elem_val = get(vm, &desc, "element");
            let elem_str = vm.to_string(&elem_val)?.to_string();
            let Some(elem_type) = parse_ref_type(&elem_str) else {
                return Err(vm.type_error(&format!("invalid WebAssembly.Table element type '{elem_str}'")));
            };
            let min = parse_u32_limit(vm, &desc, "initial", true)?.unwrap_or(0);
            let max = parse_u32_limit(vm, &desc, "maximum", false)?;
            if let Some(mx) = max
                && mx < min
            {
                return Err(vm.range_error("WebAssembly.Table maximum cannot be less than initial"));
            }
            let init_arg = arg(args, 1);
            let init_val = if init_arg.is_undefined() {
                Val::default_for(elem_type.to_val_type())
            } else {
                js_to_wasm(vm, &st.meta, &init_arg, elem_type.to_val_type())?
            };
            let mut store = st.take_store(vm)?;
            let tid = match store.alloc_table(TableType { elem_type, limits: Limits { min, max } }) {
                Ok(t) => t,
                Err(e) => {
                    st.put_store(store);
                    return Err(vm.range_error(&e.to_string()));
                }
            };
            if let Some(tbl) = store.try_table_mut(tid) {
                tbl.elems.fill(init_val);
            }
            st.put_store(store);
            Ok(Value::Number(tid.0 as f64))
        });
        global_set(vm, "__nirvanaWasmTableNew", Value::Object(f));
    }

    // 10. Table.length / get / set / grow
    {
        let st = state.clone();
        let f = host_fn(vm, "__nirvanaWasmTableLength", 1, move |vm, _this, args, _| -> R {
            let tid = TableAddr(arg_num(vm, args, 0, -1.0) as u32);
            let store = st.take_store(vm)?;
            let len = store.try_table(tid).map(|t| t.size()).unwrap_or(0);
            st.put_store(store);
            Ok(Value::Number(len as f64))
        });
        global_set(vm, "__nirvanaWasmTableLength", Value::Object(f));
    }
    {
        let st = state.clone();
        let f = host_fn(vm, "__nirvanaWasmTableGet", 2, move |vm, _this, args, _| -> R {
            let tid = TableAddr(arg_num(vm, args, 0, -1.0) as u32);
            let idx = vm.to_number(&arg(args, 1))?;
            if !idx.is_finite() || idx < 0.0 || idx > u32::MAX as f64 {
                return Err(vm.range_error("WebAssembly.Table.get index out of range"));
            }
            let store = st.take_store(vm)?;
            let res = store
                .try_table(tid)
                .ok_or(Trap::TableOutOfBounds { index: idx as u32, len: 0 })
                .and_then(|t| t.get(idx as u32));
            st.put_store(store);
            match res {
                Ok(v) => Ok(wasm_to_js(vm, &st.meta, v)),
                Err(e) => Err(vm.range_error(&e.to_string())),
            }
        });
        global_set(vm, "__nirvanaWasmTableGet", Value::Object(f));
    }
    {
        let st = state.clone();
        let f = host_fn(vm, "__nirvanaWasmTableSet", 3, move |vm, _this, args, _| -> R {
            let tid = TableAddr(arg_num(vm, args, 0, -1.0) as u32);
            let idx = vm.to_number(&arg(args, 1))?;
            if !idx.is_finite() || idx < 0.0 || idx > u32::MAX as f64 {
                return Err(vm.range_error("WebAssembly.Table.set index out of range"));
            }
            let store = st.take_store(vm)?;
            let elem_ty = store.try_table(tid).map(|t| t.ty.elem_type.to_val_type());
            st.put_store(store);
            let Some(vt) = elem_ty else {
                return Err(vm.range_error("invalid WebAssembly.Table"));
            };
            let v = js_to_wasm(vm, &st.meta, &arg(args, 2), vt)?;
            let mut store = st.take_store(vm)?;
            let res = store
                .try_table_mut(tid)
                .ok_or(Trap::TableOutOfBounds { index: idx as u32, len: 0 })
                .and_then(|t| t.set(idx as u32, v));
            st.put_store(store);
            match res {
                Ok(()) => Ok(Value::Undefined),
                Err(e) => Err(vm.range_error(&e.to_string())),
            }
        });
        global_set(vm, "__nirvanaWasmTableSet", Value::Object(f));
    }
    {
        let st = state.clone();
        let f = host_fn(vm, "__nirvanaWasmTableGrow", 3, move |vm, _this, args, _| -> R {
            let tid = TableAddr(arg_num(vm, args, 0, -1.0) as u32);
            let d = vm.to_number(&arg(args, 1))?;
            if !d.is_finite() || d < 0.0 || d > u32::MAX as f64 {
                return Err(vm.range_error("WebAssembly.Table.grow delta out of range"));
            }
            let store = st.take_store(vm)?;
            let elem_ty = store.try_table(tid).map(|t| t.ty.elem_type.to_val_type());
            st.put_store(store);
            let Some(vt) = elem_ty else {
                return Err(vm.range_error("invalid WebAssembly.Table"));
            };
            let init_arg = arg(args, 2);
            let init_val = if init_arg.is_undefined() {
                Val::default_for(vt)
            } else {
                js_to_wasm(vm, &st.meta, &init_arg, vt)?
            };
            let mut store = st.take_store(vm)?;
            let old = store.try_table_mut(tid).map(|t| t.grow(d as u32, init_val)).unwrap_or(-1);
            st.put_store(store);
            if old < 0 {
                return Err(vm.range_error("WebAssembly.Table.grow failed"));
            }
            Ok(Value::Number(old as f64))
        });
        global_set(vm, "__nirvanaWasmTableGrow", Value::Object(f));
    }

    // 11. Global.new / get / set
    {
        let st = state.clone();
        let f = host_fn(vm, "__nirvanaWasmGlobalNew", 2, move |vm, _this, args, _| -> R {
            let desc = arg(args, 0);
            if desc.as_object().is_none() {
                return Err(vm.type_error("WebAssembly.Global descriptor must be an object"));
            }
            let ty_val = get(vm, &desc, "value");
            let ty_str = vm.to_string(&ty_val)?.to_string();
            let Some(val_type) = parse_val_type(&ty_str) else {
                return Err(vm.type_error(&format!("invalid WebAssembly.Global value type '{ty_str}'")));
            };
            let mutable = get(vm, &desc, "mutable").truthy();
            let init_arg = arg(args, 1);
            let init_val = if init_arg.is_undefined() {
                Val::default_for(val_type)
            } else {
                js_to_wasm(vm, &st.meta, &init_arg, val_type)?
            };
            let mut store = st.take_store(vm)?;
            let gid = match store.alloc_global(GlobalType { val_type, mutable }, init_val) {
                Ok(g) => g,
                Err(e) => {
                    st.put_store(store);
                    return Err(vm.type_error(&e.to_string()));
                }
            };
            st.put_store(store);
            Ok(Value::Number(gid.0 as f64))
        });
        global_set(vm, "__nirvanaWasmGlobalNew", Value::Object(f));
    }
    {
        let st = state.clone();
        let f = host_fn(vm, "__nirvanaWasmGlobalGet", 1, move |vm, _this, args, _| -> R {
            let gid = GlobalAddr(arg_num(vm, args, 0, -1.0) as u32);
            let store = st.take_store(vm)?;
            let v = store.try_global(gid).map(|g| g.value);
            st.put_store(store);
            match v {
                Some(val) => Ok(wasm_to_js(vm, &st.meta, val)),
                None => Err(vm.type_error("invalid WebAssembly.Global")),
            }
        });
        global_set(vm, "__nirvanaWasmGlobalGet", Value::Object(f));
    }
    {
        let st = state.clone();
        let f = host_fn(vm, "__nirvanaWasmGlobalSet", 2, move |vm, _this, args, _| -> R {
            let gid = GlobalAddr(arg_num(vm, args, 0, -1.0) as u32);
            let store = st.take_store(vm)?;
            let info = store.try_global(gid).map(|g| g.ty);
            st.put_store(store);
            let Some(ty) = info else {
                return Err(vm.type_error("invalid WebAssembly.Global"));
            };
            if !ty.mutable {
                return Err(vm.type_error("Cannot set value of immutable WebAssembly.Global"));
            }
            let val = js_to_wasm(vm, &st.meta, &arg(args, 1), ty.val_type)?;
            let mut store = st.take_store(vm)?;
            if let Some(g) = store.try_global_mut(gid) {
                g.value = val;
            }
            st.put_store(store);
            Ok(Value::Undefined)
        });
        global_set(vm, "__nirvanaWasmGlobalSet", Value::Object(f));
    }

    // 12. Instantiate(module_id, importObject) -> { id, exports: [{name, kind, id, arity}] }
    {
        let st = state.clone();
        let f = host_fn(vm, "__nirvanaWasmInstantiate", 2, move |vm, _this, args, _| -> R {
            let mod_id = arg_num(vm, args, 0, -1.0) as usize;
            let import_obj = arg(args, 1);
            let module = {
                let m = st.meta.borrow();
                m.modules.get(mod_id).cloned().ok_or_else(|| vm.type_error("invalid WebAssembly.Module"))?
            };

            if !module.imports().is_empty() && import_obj.as_object().is_none() {
                return Err(vm.type_error("WebAssembly.Instance requires an importObject"));
            }

            let mut store = st.take_store(vm)?;
            sync_all_js_to_store(vm, &mut store, &st.meta);

            let mut imports = Imports::new();
            for imp in module.imports() {
                let ns = vm.get(&import_obj, &imp.module).unwrap_or(Value::Undefined);
                if ns.as_object().is_none() {
                    st.put_store(store);
                    return Err(vm.type_error(&format!("import object missing module '{}'", imp.module)));
                }
                let val = vm.get(&ns, &imp.name).unwrap_or(Value::Undefined);
                match imp.desc {
                    ImportDesc::Func(type_idx) => {
                        if let Value::Number(fid) = get(vm, &val, "__wasmFuncId")
                            && fid >= 0.0
                            && fid.is_finite()
                        {
                            imports.insert(&imp.module, &imp.name, ExternVal::Func(FuncAddr(fid as u32)));
                        } else if vm.is_callable(&val)
                            && let Some(fn_obj) = val.as_object()
                        {
                            let Some(sig) = module.raw().types.get(type_idx as usize).cloned() else {
                                st.put_store(store);
                                return Err(wasm_error(vm, "LinkError", "invalid import function type index"));
                            };
                            let host_id = {
                                let mut m = st.meta.borrow_mut();
                                let id = m.host_funcs.len() as u32;
                                m.host_funcs.push(fn_obj);
                                id
                            };
                            let fid = store.alloc_host_slot(sig, host_id);
                            imports.insert(&imp.module, &imp.name, ExternVal::Func(fid));
                        } else {
                            st.put_store(store);
                            return Err(wasm_error(
                                vm,
                                "LinkError",
                                &format!("import '{}.{}' must be a function", imp.module, imp.name),
                            ));
                        }
                    }
                    ImportDesc::Memory(_) => {
                        if let Value::Number(mid) = get(vm, &val, "__wasmMemId")
                            && mid >= 0.0
                            && mid.is_finite()
                        {
                            imports.insert(&imp.module, &imp.name, ExternVal::Memory(MemAddr(mid as u32)));
                        } else {
                            st.put_store(store);
                            return Err(wasm_error(
                                vm,
                                "LinkError",
                                &format!("import '{}.{}' must be a WebAssembly.Memory", imp.module, imp.name),
                            ));
                        }
                    }
                    ImportDesc::Table(_) => {
                        if let Value::Number(tid) = get(vm, &val, "__wasmTableId")
                            && tid >= 0.0
                            && tid.is_finite()
                        {
                            imports.insert(&imp.module, &imp.name, ExternVal::Table(TableAddr(tid as u32)));
                        } else {
                            st.put_store(store);
                            return Err(wasm_error(
                                vm,
                                "LinkError",
                                &format!("import '{}.{}' must be a WebAssembly.Table", imp.module, imp.name),
                            ));
                        }
                    }
                    ImportDesc::Global(gty) => {
                        if let Value::Number(gid) = get(vm, &val, "__wasmGlobalId")
                            && gid >= 0.0
                            && gid.is_finite()
                        {
                            imports.insert(&imp.module, &imp.name, ExternVal::Global(GlobalAddr(gid as u32)));
                        } else if !gty.mutable {
                            // Spec: immutable global imports accept plain JS values too.
                            let wv = match js_to_wasm(vm, &st.meta, &val, gty.val_type) {
                                Ok(v) => v,
                                Err(e) => {
                                    st.put_store(store);
                                    return Err(e);
                                }
                            };
                            let gid = match store.alloc_global(gty, wv) {
                                Ok(g) => g,
                                Err(e) => {
                                    st.put_store(store);
                                    return Err(wasm_error(vm, "LinkError", &e.to_string()));
                                }
                            };
                            imports.insert(&imp.module, &imp.name, ExternVal::Global(gid));
                        } else {
                            st.put_store(store);
                            return Err(wasm_error(
                                vm,
                                "LinkError",
                                &format!("mutable global import '{}.{}' must be a WebAssembly.Global", imp.module, imp.name),
                            ));
                        }
                    }
                }
            }

            let meta_ref = st.meta.clone();
            store.set_fuel(Some(DEFAULT_WASM_CALL_FUEL));
            let inst_res = store.instantiate_with_host(&module, &imports, &mut |hid, s, a| {
                invoke_host_slot(vm, &meta_ref, hid, s, a)
            });
            sync_all_store_to_js(vm, &store, &st.meta);

            let inst_addr = match inst_res {
                Ok(addr) => addr,
                Err(e) => {
                    st.put_store(store);
                    return Err(map_wasm_err(vm, e));
                }
            };

            let raw_exports: Vec<(String, ExternVal)> = store
                .instance(inst_addr)
                .exports
                .iter()
                .map(|(k, &v)| (k.clone(), v))
                .collect();

            let mut export_descs: Vec<Value> = Vec::with_capacity(raw_exports.len());
            for (name, ev) in raw_exports {
                let (kind, id, arity) = match ev {
                    ExternVal::Func(fid) => {
                        let arity = store.try_func_type(fid).map(|t| t.params.len()).unwrap_or(0);
                        ("function", fid.0, arity)
                    }
                    ExternVal::Memory(mid) => {
                        let _ = get_or_create_mem_buffer(vm, &store, &st.meta, mid);
                        ("memory", mid.0, 0)
                    }
                    ExternVal::Table(tid) => ("table", tid.0, 0),
                    ExternVal::Global(gid) => ("global", gid.0, 0),
                };
                export_descs.push(plain_object(
                    vm,
                    &[
                        ("name", js_str(&name)),
                        ("kind", js_str(kind)),
                        ("id", Value::Number(id as f64)),
                        ("arity", Value::Number(arity as f64)),
                    ],
                ));
            }

            st.put_store(store);

            let inst_id = {
                let mut m = st.meta.borrow_mut();
                let id = m.instances.len() as u32;
                m.instances.push(inst_addr);
                id
            };

            let exports_arr = array(vm, export_descs);
            Ok(plain_object(
                vm,
                &[("id", Value::Number(inst_id as f64)), ("exports", exports_arr)],
            ))
        });
        global_set(vm, "__nirvanaWasmInstantiate", Value::Object(f));
    }

    // 13. Call exported/table function(func_id, jsArgsArray)
    {
        let st = state.clone();
        let f = host_fn(vm, "__nirvanaWasmCall", 2, move |vm, _this, args, _| -> R {
            let fid = FuncAddr(arg_num(vm, args, 0, -1.0) as u32);
            let js_args_arr = arg(args, 1);

            let mut store = st.take_store(vm)?;
            let Some(sig) = store.try_func_type(fid).cloned() else {
                st.put_store(store);
                return Err(wasm_error(vm, "RuntimeError", "invalid WebAssembly function handle"));
            };

            let mut wargs = Vec::with_capacity(sig.params.len());
            for (i, &pty) in sig.params.iter().enumerate() {
                let av = get(vm, &js_args_arr, &i.to_string());
                match js_to_wasm(vm, &st.meta, &av, pty) {
                    Ok(v) => wargs.push(v),
                    Err(e) => {
                        st.put_store(store);
                        return Err(e);
                    }
                }
            }

            sync_all_js_to_store(vm, &mut store, &st.meta);
            let meta_ref = st.meta.clone();
            store.set_fuel(Some(DEFAULT_WASM_CALL_FUEL));
            let res = store.call_with_host(fid, &wargs, &mut |hid, s, a| {
                invoke_host_slot(vm, &meta_ref, hid, s, a)
            });
            sync_all_store_to_js(vm, &store, &st.meta);
            st.put_store(store);

            match res {
                Ok(results) => match results.len() {
                    0 => Ok(Value::Undefined),
                    1 => Ok(wasm_to_js(vm, &st.meta, results[0])),
                    _ => {
                        let items = results.into_iter().map(|v| wasm_to_js(vm, &st.meta, v)).collect();
                        Ok(array(vm, items))
                    }
                },
                Err(trap) => Err(wasm_error(vm, "RuntimeError", &trap.to_string())),
            }
        });
        global_set(vm, "__nirvanaWasmCall", Value::Object(f));
    }

    // Install the pure-JS WebAssembly facade over the registered native hooks.
    let _ = eval_cached_prelude!(vm, WASM_PRELUDE, "<nirvana:wasm>");
    let g = Value::Object(vm.global);
    set(vm, &g, "__nirvanaWasmReady", Value::Bool(true));
}

const WASM_PRELUDE: &str = r#"
(function(global) {
  const _validate = global.__nirvanaWasmValidate;
  const _compile = global.__nirvanaWasmCompile;
  const _modExports = global.__nirvanaWasmModuleExports;
  const _modImports = global.__nirvanaWasmModuleImports;
  const _customSections = global.__nirvanaWasmCustomSections;
  const _memNew = global.__nirvanaWasmMemoryNew;
  const _memBuffer = global.__nirvanaWasmMemoryBuffer;
  const _memGrow = global.__nirvanaWasmMemoryGrow;
  const _tblNew = global.__nirvanaWasmTableNew;
  const _tblLen = global.__nirvanaWasmTableLength;
  const _tblGet = global.__nirvanaWasmTableGet;
  const _tblSet = global.__nirvanaWasmTableSet;
  const _tblGrow = global.__nirvanaWasmTableGrow;
  const _globNew = global.__nirvanaWasmGlobalNew;
  const _globGet = global.__nirvanaWasmGlobalGet;
  const _globSet = global.__nirvanaWasmGlobalSet;
  const _instantiate = global.__nirvanaWasmInstantiate;
  const _call = global.__nirvanaWasmCall;

  class CompileError extends Error {
    constructor(message) {
      super(message);
      this.name = "CompileError";
    }
  }
  class LinkError extends Error {
    constructor(message) {
      super(message);
      this.name = "LinkError";
    }
  }
  class RuntimeError extends Error {
    constructor(message) {
      super(message);
      this.name = "RuntimeError";
    }
  }

  const _funcCache = Object.create(null);
  function wrapExportedFunc(funcId, arity) {
    if (_funcCache[funcId]) return _funcCache[funcId];
    const fn = function() {
      return _call(funcId, arguments);
    };
    Object.defineProperty(fn, "length", { value: arity || 0, configurable: true });
    Object.defineProperty(fn, "name", { value: String(funcId), configurable: true });
    Object.defineProperty(fn, "__wasmFuncId", { value: funcId, enumerable: false });
    _funcCache[funcId] = fn;
    return fn;
  }
  global.__nirvanaWasmWrapFunc = wrapExportedFunc;

  const _memCache = Object.create(null);
  class Memory {
    constructor(descriptor) {
      if (descriptor && descriptor.__fromId !== undefined) {
        Object.defineProperty(this, "__wasmMemId", { value: descriptor.__fromId, enumerable: false });
        return;
      }
      const id = _memNew(descriptor);
      Object.defineProperty(this, "__wasmMemId", { value: id, enumerable: false });
      _memCache[id] = this;
    }
    get buffer() {
      return _memBuffer(this.__wasmMemId);
    }
    grow(delta) {
      return _memGrow(this.__wasmMemId, delta);
    }
  }
  function wrapMemory(memId) {
    if (_memCache[memId]) return _memCache[memId];
    const m = new Memory({ __fromId: memId });
    _memCache[memId] = m;
    return m;
  }

  const _tblCache = Object.create(null);
  class Table {
    constructor(descriptor, value) {
      if (descriptor && descriptor.__fromId !== undefined) {
        Object.defineProperty(this, "__wasmTableId", { value: descriptor.__fromId, enumerable: false });
        return;
      }
      const id = _tblNew(descriptor, value);
      Object.defineProperty(this, "__wasmTableId", { value: id, enumerable: false });
      _tblCache[id] = this;
    }
    get length() {
      return _tblLen(this.__wasmTableId);
    }
    get(index) {
      return _tblGet(this.__wasmTableId, index);
    }
    set(index, value) {
      _tblSet(this.__wasmTableId, index, value);
    }
    grow(delta, value) {
      return _tblGrow(this.__wasmTableId, delta, value);
    }
  }
  function wrapTable(tblId) {
    if (_tblCache[tblId]) return _tblCache[tblId];
    const t = new Table({ __fromId: tblId });
    _tblCache[tblId] = t;
    return t;
  }

  const _globCache = Object.create(null);
  class Global {
    constructor(descriptor, value) {
      if (descriptor && descriptor.__fromId !== undefined) {
        Object.defineProperty(this, "__wasmGlobalId", { value: descriptor.__fromId, enumerable: false });
        return;
      }
      const id = _globNew(descriptor, value);
      Object.defineProperty(this, "__wasmGlobalId", { value: id, enumerable: false });
      _globCache[id] = this;
    }
    get value() {
      return _globGet(this.__wasmGlobalId);
    }
    set value(v) {
      _globSet(this.__wasmGlobalId, v);
    }
    valueOf() {
      return _globGet(this.__wasmGlobalId);
    }
  }
  function wrapGlobal(globId) {
    if (_globCache[globId]) return _globCache[globId];
    const g = new Global({ __fromId: globId });
    _globCache[globId] = g;
    return g;
  }

  class Module {
    constructor(bytes) {
      const id = _compile(bytes);
      Object.defineProperty(this, "__wasmModuleId", { value: id, enumerable: false });
    }
    static exports(mod) {
      if (!(mod instanceof Module)) throw new TypeError("WebAssembly.Module.exports expects a WebAssembly.Module");
      return _modExports(mod.__wasmModuleId);
    }
    static imports(mod) {
      if (!(mod instanceof Module)) throw new TypeError("WebAssembly.Module.imports expects a WebAssembly.Module");
      return _modImports(mod.__wasmModuleId);
    }
    static customSections(mod, sectionName) {
      if (!(mod instanceof Module)) throw new TypeError("WebAssembly.Module.customSections expects a WebAssembly.Module");
      return _customSections(mod.__wasmModuleId, String(sectionName));
    }
  }

  class Instance {
    constructor(mod, importObject) {
      if (!(mod instanceof Module)) {
        throw new TypeError("WebAssembly.Instance argument 0 must be a WebAssembly.Module");
      }
      const raw = _instantiate(mod.__wasmModuleId, importObject);
      const ex = Object.create(null);
      for (let i = 0; i < raw.exports.length; i++) {
        const e = raw.exports[i];
        if (e.kind === "function") {
          ex[e.name] = wrapExportedFunc(e.id, e.arity);
        } else if (e.kind === "memory") {
          ex[e.name] = wrapMemory(e.id);
        } else if (e.kind === "table") {
          ex[e.name] = wrapTable(e.id);
        } else if (e.kind === "global") {
          ex[e.name] = wrapGlobal(e.id);
        }
      }
      Object.freeze(ex);
      Object.defineProperty(this, "__wasmInstanceId", { value: raw.id, enumerable: false });
      Object.defineProperty(this, "exports", { value: ex, enumerable: true, writable: false, configurable: false });
    }
  }

  const WebAssembly = {
    CompileError,
    LinkError,
    RuntimeError,
    Module,
    Instance,
    Memory,
    Table,
    Global,
    validate(bytes) {
      return Boolean(_validate(bytes));
    },
    compile(bytes) {
      return new Promise((resolve, reject) => {
        try {
          resolve(new Module(bytes));
        } catch (err) {
          reject(err);
        }
      });
    },
    instantiate(bytesOrModule, importObject) {
      return new Promise((resolve, reject) => {
        try {
          if (bytesOrModule instanceof Module) {
            resolve(new Instance(bytesOrModule, importObject));
          } else {
            const mod = new Module(bytesOrModule);
            const instance = new Instance(mod, importObject);
            resolve({ module: mod, instance });
          }
        } catch (err) {
          reject(err);
        }
      });
    },
    compileStreaming(source) {
      return Promise.resolve(source).then((resp) => {
        if (!resp || typeof resp.arrayBuffer !== "function") {
          throw new TypeError("WebAssembly.compileStreaming expects a Response or Promise<Response>");
        }
        return resp.arrayBuffer();
      }).then((buf) => WebAssembly.compile(buf));
    },
    instantiateStreaming(source, importObject) {
      return Promise.resolve(source).then((resp) => {
        if (!resp || typeof resp.arrayBuffer !== "function") {
          throw new TypeError("WebAssembly.instantiateStreaming expects a Response or Promise<Response>");
        }
        return resp.arrayBuffer();
      }).then((buf) => WebAssembly.instantiate(buf, importObject));
    }
  };

  Object.defineProperty(WebAssembly, Symbol.toStringTag, { value: "WebAssembly", configurable: true });
  Object.defineProperty(global, "WebAssembly", { value: WebAssembly, writable: true, enumerable: false, configurable: true });
})(globalThis);
"#;
