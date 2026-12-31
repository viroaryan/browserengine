//! WebAssembly runtime Store: linear memories, tables, globals, functions, instances,
//! and host import resolution.

use std::collections::HashMap;
use std::rc::Rc;

use crate::compile::{CompiledFunc, compile_module_funcs};
use crate::error::{LinkError, Trap, WasmError};
use crate::types::{
    ConstExpr, DataMode, ElemMode, ExportDesc, FuncType, GlobalType, ImportDesc, Instruction,
    Limits, MAX_MEMORY_PAGES, MemType, PAGE_SIZE, RawModule, RefType, TableType, Val,
};

/// Default browser tab memory ceiling (256 MiB = 4096 × 64 KiB pages).
pub const DEFAULT_MAX_MEMORY_PAGES: u32 = 4096;
/// Default call stack depth limit.
pub const DEFAULT_MAX_CALL_DEPTH: usize = 1024;
/// Native stack bytes one outermost call may use before it traps with
/// [`Trap::CallStackExhausted`]. Calls recurse on the host stack, and how much each
/// level takes depends on the build and the target, so the depth limit alone can still
/// overflow a small thread stack and abort the whole browser. Fits a 2 MiB thread.
pub const DEFAULT_MAX_STACK_BYTES: usize = 1024 * 1024;

/// Typed store handles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FuncAddr(pub u32);
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MemAddr(pub u32);
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TableAddr(pub u32);
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GlobalAddr(pub u32);
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct InstanceAddr(pub u32);

/// An external value exported by an instance or supplied as an import.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExternVal {
    Func(FuncAddr),
    Table(TableAddr),
    Memory(MemAddr),
    Global(GlobalAddr),
}

/// Host function callback invoked when Wasm calls an imported host function.
pub type HostFunc = Rc<dyn Fn(&mut Store, &[Val]) -> Result<Vec<Val>, Trap>>;

/// A validated, compiled WebAssembly module ready for instantiation.
#[derive(Debug, Clone)]
pub struct Module {
    pub(crate) raw: Rc<RawModule>,
    pub(crate) compiled_funcs: Rc<Vec<CompiledFunc>>,
}

impl Module {
    /// Decodes and validates WebAssembly binary bytes into a compiled [`Module`].
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, WasmError> {
        let raw = crate::binary::decode_module(bytes)?;
        crate::validate::validate_module(&raw)?;
        let compiled_funcs = compile_module_funcs(&raw);
        Ok(Self { raw: Rc::new(raw), compiled_funcs: Rc::new(compiled_funcs) })
    }

    pub fn raw(&self) -> &RawModule {
        &self.raw
    }

    pub fn exports(&self) -> &[crate::types::Export] {
        &self.raw.exports
    }

    pub fn imports(&self) -> &[crate::types::Import] {
        &self.raw.imports
    }

    pub fn custom_sections(&self, name: &str) -> Vec<&[u8]> {
        self.raw
            .custom_sections
            .iter()
            .filter(|s| s.name == name)
            .map(|s| s.data.as_slice())
            .collect()
    }
}

/// Linear memory instance backed by a contiguous byte vector of 64 KiB pages.
#[derive(Debug, Clone)]
pub struct LinearMemory {
    pub data: Vec<u8>,
    pub limits: Limits,
    pub host_max_pages: u32,
}

impl LinearMemory {
    pub fn new(ty: MemType, host_max_pages: u32) -> Result<Self, LinkError> {
        let cap = ty.limits.max.unwrap_or(MAX_MEMORY_PAGES).min(host_max_pages);
        if ty.limits.min > cap {
            return Err(LinkError::new(format!(
                "initial memory pages {} exceed host limit {cap}",
                ty.limits.min
            )));
        }
        let byte_len = (ty.limits.min as usize)
            .checked_mul(PAGE_SIZE)
            .ok_or_else(|| LinkError::new("memory size overflow"))?;
        Ok(Self { data: vec![0u8; byte_len], limits: ty.limits, host_max_pages })
    }

    #[inline]
    pub fn page_count(&self) -> u32 {
        (self.data.len() / PAGE_SIZE) as u32
    }

    /// Grows memory by `delta` pages; returns previous page count or `-1` on failure.
    pub fn grow(&mut self, delta: u32) -> i32 {
        let old_pages = self.page_count();
        let Some(new_pages) = old_pages.checked_add(delta) else {
            return -1;
        };
        let hard_max = self.limits.max.unwrap_or(MAX_MEMORY_PAGES).min(self.host_max_pages);
        if new_pages > hard_max {
            return -1;
        }
        let Some(new_bytes) = (new_pages as usize).checked_mul(PAGE_SIZE) else {
            return -1;
        };
        if self.data.try_reserve(new_bytes - self.data.len()).is_err() {
            return -1;
        }
        self.data.resize(new_bytes, 0);
        old_pages as i32
    }

    #[inline]
    pub fn check_range(&self, addr: u64, size: u32) -> Result<usize, Trap> {
        let end = addr.checked_add(size as u64).ok_or(Trap::MemoryOutOfBounds {
            addr,
            size,
            len: self.data.len(),
        })?;
        if end > self.data.len() as u64 {
            return Err(Trap::MemoryOutOfBounds { addr, size, len: self.data.len() });
        }
        Ok(addr as usize)
    }

    #[inline]
    pub fn read_u8(&self, addr: u64) -> Result<u8, Trap> {
        let i = self.check_range(addr, 1)?;
        Ok(self.data[i])
    }

    #[inline]
    pub fn read_u16(&self, addr: u64) -> Result<u16, Trap> {
        let i = self.check_range(addr, 2)?;
        Ok(u16::from_le_bytes([self.data[i], self.data[i + 1]]))
    }

    #[inline]
    pub fn read_u32(&self, addr: u64) -> Result<u32, Trap> {
        let i = self.check_range(addr, 4)?;
        Ok(u32::from_le_bytes([
            self.data[i],
            self.data[i + 1],
            self.data[i + 2],
            self.data[i + 3],
        ]))
    }

    #[inline]
    pub fn read_u64(&self, addr: u64) -> Result<u64, Trap> {
        let i = self.check_range(addr, 8)?;
        Ok(u64::from_le_bytes([
            self.data[i],
            self.data[i + 1],
            self.data[i + 2],
            self.data[i + 3],
            self.data[i + 4],
            self.data[i + 5],
            self.data[i + 6],
            self.data[i + 7],
        ]))
    }

    #[inline]
    pub fn write_u8(&mut self, addr: u64, v: u8) -> Result<(), Trap> {
        let i = self.check_range(addr, 1)?;
        self.data[i] = v;
        Ok(())
    }

    #[inline]
    pub fn write_u16(&mut self, addr: u64, v: u16) -> Result<(), Trap> {
        let i = self.check_range(addr, 2)?;
        self.data[i..i + 2].copy_from_slice(&v.to_le_bytes());
        Ok(())
    }

    #[inline]
    pub fn write_u32(&mut self, addr: u64, v: u32) -> Result<(), Trap> {
        let i = self.check_range(addr, 4)?;
        self.data[i..i + 4].copy_from_slice(&v.to_le_bytes());
        Ok(())
    }

    #[inline]
    pub fn write_u64(&mut self, addr: u64, v: u64) -> Result<(), Trap> {
        let i = self.check_range(addr, 8)?;
        self.data[i..i + 8].copy_from_slice(&v.to_le_bytes());
        Ok(())
    }

    pub fn fill(&mut self, dst: u32, byte: u8, len: u32) -> Result<(), Trap> {
        let start = self.check_range(dst as u64, len)?;
        self.data[start..start + len as usize].fill(byte);
        Ok(())
    }

    pub fn copy_within_mem(&mut self, dst: u32, src: u32, len: u32) -> Result<(), Trap> {
        let s = self.check_range(src as u64, len)?;
        let d = self.check_range(dst as u64, len)?;
        self.data.copy_within(s..s + len as usize, d);
        Ok(())
    }
}

/// WebAssembly table instance holding `FuncRef` or `ExternRef` slots.
#[derive(Debug, Clone)]
pub struct TableInstance {
    pub ty: TableType,
    pub elems: Vec<Val>,
}

impl TableInstance {
    pub fn new(ty: TableType) -> Result<Self, LinkError> {
        if ty.limits.min > 10_000_000 {
            return Err(LinkError::new(format!("table initial size {} exceeds limit", ty.limits.min)));
        }
        let init = Val::default_for(ty.elem_type.to_val_type());
        Ok(Self { ty, elems: vec![init; ty.limits.min as usize] })
    }

    pub fn size(&self) -> u32 {
        self.elems.len() as u32
    }

    pub fn get(&self, idx: u32) -> Result<Val, Trap> {
        self.elems
            .get(idx as usize)
            .copied()
            .ok_or(Trap::TableOutOfBounds { index: idx, len: self.size() })
    }

    pub fn set(&mut self, idx: u32, v: Val) -> Result<(), Trap> {
        let len = self.size();
        let slot = self
            .elems
            .get_mut(idx as usize)
            .ok_or(Trap::TableOutOfBounds { index: idx, len })?;
        *slot = v;
        Ok(())
    }

    pub fn grow(&mut self, delta: u32, init: Val) -> i32 {
        let old = self.size();
        let Some(new_len) = old.checked_add(delta) else {
            return -1;
        };
        let hard_max = self.ty.limits.max.unwrap_or(10_000_000).min(10_000_000);
        if new_len > hard_max {
            return -1;
        }
        self.elems.resize(new_len as usize, init);
        old as i32
    }

    pub fn fill(&mut self, dst: u32, val: Val, len: u32) -> Result<(), Trap> {
        let end = (dst as u64).saturating_add(len as u64);
        if end > self.elems.len() as u64 {
            return Err(Trap::TableOutOfBounds { index: dst, len: self.size() });
        }
        self.elems[dst as usize..(dst + len) as usize].fill(val);
        Ok(())
    }
}

/// WebAssembly global variable instance.
#[derive(Debug, Clone)]
pub struct GlobalInstance {
    pub ty: GlobalType,
    pub value: Val,
}

impl GlobalInstance {
    pub fn new(ty: GlobalType, value: Val) -> Result<Self, LinkError> {
        if value.val_type() != ty.val_type {
            return Err(LinkError::new(format!(
                "global type mismatch: expected {}, got {}",
                ty.val_type.name(),
                value.val_type().name()
            )));
        }
        Ok(Self { ty, value })
    }
}

/// Runtime function entry in [`Store`].
#[derive(Clone)]
pub enum FuncInstance {
    Wasm {
        ty: FuncType,
        instance: InstanceAddr,
        compiled: Rc<CompiledFunc>,
    },
    Host {
        ty: FuncType,
        callback: HostFunc,
    },
    /// Host function dispatched dynamically through [`Store::call_with_host`] (enables
    /// 100% safe mutable embedding into a JS VM without `unsafe`).
    HostSlot {
        ty: FuncType,
        host_id: u32,
    },
}

impl FuncInstance {
    pub fn ty(&self) -> &FuncType {
        match self {
            Self::Wasm { ty, .. } | Self::Host { ty, .. } | Self::HostSlot { ty, .. } => ty,
        }
    }
}

/// Runtime module instance mapping module-local indices to [`Store`] addresses.
#[derive(Debug, Clone)]
pub struct ModuleInstance {
    pub types: Vec<FuncType>,
    pub func_addrs: Vec<FuncAddr>,
    pub table_addrs: Vec<TableAddr>,
    pub mem_addrs: Vec<MemAddr>,
    pub global_addrs: Vec<GlobalAddr>,
    pub data_segments: Vec<Option<Vec<u8>>>,
    pub elem_segments: Vec<Option<Vec<Val>>>,
    pub exports: HashMap<String, ExternVal>,
}

/// Import map passed to [`Store::instantiate`]: `(module_name, field_name) -> ExternVal`.
#[derive(Default, Clone)]
pub struct Imports {
    entries: HashMap<(String, String), ExternVal>,
}

impl Imports {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, module: impl Into<String>, name: impl Into<String>, val: ExternVal) {
        self.entries.insert((module.into(), name.into()), val);
    }

    pub fn get(&self, module: &str, name: &str) -> Option<ExternVal> {
        self.entries.get(&(module.to_string(), name.to_string())).copied()
    }
}

/// Central WebAssembly runtime store owning all allocated instances, memories, tables,
/// globals, and functions.
pub struct Store {
    pub(crate) funcs: Vec<FuncInstance>,
    pub(crate) tables: Vec<TableInstance>,
    pub(crate) memories: Vec<LinearMemory>,
    pub(crate) globals: Vec<GlobalInstance>,
    pub(crate) instances: Vec<ModuleInstance>,
    pub max_memory_pages: u32,
    pub max_call_depth: usize,
    /// Native stack budget for one outermost call (see [`DEFAULT_MAX_STACK_BYTES`]).
    pub max_stack_bytes: usize,
    /// Stack address where the outermost active call started, while one runs.
    pub(crate) stack_base: Option<usize>,
    /// Optional execution fuel budget (decremented on loops & calls; `None` = unlimited).
    pub fuel: Option<u64>,
}

impl Default for Store {
    fn default() -> Self {
        Self::new()
    }
}

impl Store {
    pub fn new() -> Self {
        Self {
            funcs: Vec::new(),
            tables: Vec::new(),
            memories: Vec::new(),
            globals: Vec::new(),
            instances: Vec::new(),
            max_memory_pages: DEFAULT_MAX_MEMORY_PAGES,
            max_call_depth: DEFAULT_MAX_CALL_DEPTH,
            max_stack_bytes: DEFAULT_MAX_STACK_BYTES,
            stack_base: None,
            fuel: None,
        }
    }

    pub fn set_fuel(&mut self, fuel: Option<u64>) {
        self.fuel = fuel;
    }

    pub fn remaining_fuel(&self) -> Option<u64> {
        self.fuel
    }

    pub fn alloc_host_func(&mut self, ty: FuncType, callback: HostFunc) -> FuncAddr {
        let addr = FuncAddr(self.funcs.len() as u32);
        self.funcs.push(FuncInstance::Host { ty, callback });
        addr
    }

    pub fn alloc_host_slot(&mut self, ty: FuncType, host_id: u32) -> FuncAddr {
        let addr = FuncAddr(self.funcs.len() as u32);
        self.funcs.push(FuncInstance::HostSlot { ty, host_id });
        addr
    }

    pub fn alloc_memory(&mut self, ty: MemType) -> Result<MemAddr, LinkError> {
        let mem = LinearMemory::new(ty, self.max_memory_pages)?;
        let addr = MemAddr(self.memories.len() as u32);
        self.memories.push(mem);
        Ok(addr)
    }

    pub fn alloc_table(&mut self, ty: TableType) -> Result<TableAddr, LinkError> {
        let tbl = TableInstance::new(ty)?;
        let addr = TableAddr(self.tables.len() as u32);
        self.tables.push(tbl);
        Ok(addr)
    }

    pub fn alloc_global(&mut self, ty: GlobalType, value: Val) -> Result<GlobalAddr, LinkError> {
        let g = GlobalInstance::new(ty, value)?;
        let addr = GlobalAddr(self.globals.len() as u32);
        self.globals.push(g);
        Ok(addr)
    }

    pub fn memory(&self, addr: MemAddr) -> &LinearMemory {
        &self.memories[addr.0 as usize]
    }

    pub fn memory_mut(&mut self, addr: MemAddr) -> &mut LinearMemory {
        &mut self.memories[addr.0 as usize]
    }

    pub fn table(&self, addr: TableAddr) -> &TableInstance {
        &self.tables[addr.0 as usize]
    }

    pub fn table_mut(&mut self, addr: TableAddr) -> &mut TableInstance {
        &mut self.tables[addr.0 as usize]
    }

    pub fn global(&self, addr: GlobalAddr) -> &GlobalInstance {
        &self.globals[addr.0 as usize]
    }

    pub fn global_mut(&mut self, addr: GlobalAddr) -> &mut GlobalInstance {
        &mut self.globals[addr.0 as usize]
    }

    pub fn func_type(&self, addr: FuncAddr) -> &FuncType {
        self.funcs[addr.0 as usize].ty()
    }

    pub fn instance(&self, addr: InstanceAddr) -> &ModuleInstance {
        &self.instances[addr.0 as usize]
    }

    pub fn try_memory(&self, addr: MemAddr) -> Option<&LinearMemory> {
        self.memories.get(addr.0 as usize)
    }

    pub fn try_memory_mut(&mut self, addr: MemAddr) -> Option<&mut LinearMemory> {
        self.memories.get_mut(addr.0 as usize)
    }

    pub fn try_table(&self, addr: TableAddr) -> Option<&TableInstance> {
        self.tables.get(addr.0 as usize)
    }

    pub fn try_table_mut(&mut self, addr: TableAddr) -> Option<&mut TableInstance> {
        self.tables.get_mut(addr.0 as usize)
    }

    pub fn try_global(&self, addr: GlobalAddr) -> Option<&GlobalInstance> {
        self.globals.get(addr.0 as usize)
    }

    pub fn try_global_mut(&mut self, addr: GlobalAddr) -> Option<&mut GlobalInstance> {
        self.globals.get_mut(addr.0 as usize)
    }

    pub fn try_func_type(&self, addr: FuncAddr) -> Option<&FuncType> {
        self.funcs.get(addr.0 as usize).map(FuncInstance::ty)
    }

    pub fn host_slot_type(&self, host_id: u32) -> Option<&FuncType> {
        self.funcs.iter().find_map(|f| match f {
            FuncInstance::HostSlot { ty, host_id: hid } if *hid == host_id => Some(ty),
            _ => None,
        })
    }

    /// Instantiates a validated [`Module`] with the given [`Imports`], initializing
    /// active element/data segments and invoking the `start` function if declared.
    pub fn instantiate(&mut self, module: &Module, imports: &Imports) -> Result<InstanceAddr, WasmError> {
        self.instantiate_with_host(module, imports, &mut |_id, _store, _args| {
            Err(Trap::HostError("no host dispatcher attached".into()))
        })
    }

    /// Instantiates a validated [`Module`] with a dynamic host callback dispatcher for `start`.
    pub fn instantiate_with_host<H>(
        &mut self,
        module: &Module,
        imports: &Imports,
        host: &mut H,
    ) -> Result<InstanceAddr, WasmError>
    where
        H: FnMut(u32, &mut Store, &[Val]) -> Result<Vec<Val>, Trap>,
    {
        let raw = &module.raw;
        let inst_addr = InstanceAddr(self.instances.len() as u32);

        let mut func_addrs = Vec::new();
        let mut table_addrs = Vec::new();
        let mut mem_addrs = Vec::new();
        let mut global_addrs = Vec::new();

        // 1. Resolve & type-check imports
        for imp in &raw.imports {
            let ext = imports.get(&imp.module, &imp.name).ok_or_else(|| {
                LinkError::new(format!("missing import '{}.{}'", imp.module, imp.name))
            })?;
            match (imp.desc, ext) {
                (ImportDesc::Func(ti), ExternVal::Func(fa)) => {
                    let expected = &raw.types[ti as usize];
                    let actual = self.func_type(fa);
                    if expected != actual {
                        return Err(LinkError::new(format!(
                            "incompatible import function type for '{}.{}'",
                            imp.module, imp.name
                        ))
                        .into());
                    }
                    func_addrs.push(fa);
                }
                (ImportDesc::Table(expected), ExternVal::Table(ta)) => {
                    let actual = self.table(ta);
                    if actual.ty.elem_type != expected.elem_type
                        || !limits_match(actual.size(), actual.ty.limits.max, expected.limits)
                    {
                        return Err(LinkError::new(format!(
                            "incompatible import table for '{}.{}'",
                            imp.module, imp.name
                        ))
                        .into());
                    }
                    table_addrs.push(ta);
                }
                (ImportDesc::Memory(expected), ExternVal::Memory(ma)) => {
                    let actual = self.memory(ma);
                    if !limits_match(actual.page_count(), actual.limits.max, expected.limits) {
                        return Err(LinkError::new(format!(
                            "incompatible import memory for '{}.{}'",
                            imp.module, imp.name
                        ))
                        .into());
                    }
                    mem_addrs.push(ma);
                }
                (ImportDesc::Global(expected), ExternVal::Global(ga)) => {
                    let actual = self.global(ga);
                    if actual.ty != expected {
                        return Err(LinkError::new(format!(
                            "incompatible import global for '{}.{}'",
                            imp.module, imp.name
                        ))
                        .into());
                    }
                    global_addrs.push(ga);
                }
                _ => {
                    return Err(LinkError::new(format!(
                        "import kind mismatch for '{}.{}'",
                        imp.module, imp.name
                    ))
                    .into());
                }
            }
        }

        // 2. Allocate module-defined functions, tables, memories
        for cf in module.compiled_funcs.iter() {
            let fa = FuncAddr(self.funcs.len() as u32);
            let ty = raw.types[cf.type_idx as usize].clone();
            self.funcs.push(FuncInstance::Wasm {
                ty,
                instance: inst_addr,
                compiled: Rc::new(cf.clone()),
            });
            func_addrs.push(fa);
        }

        for &tt in &raw.tables {
            table_addrs.push(self.alloc_table(tt)?);
        }
        for &mt in &raw.memories {
            mem_addrs.push(self.alloc_memory(mt)?);
        }

        // 3. Evaluate global initializers
        for gdef in &raw.globals {
            let val = self.eval_const_expr(&gdef.init, &global_addrs, &func_addrs)?;
            global_addrs.push(self.alloc_global(gdef.ty, val)?);
        }

        // 4. Evaluate element segments (before mutating tables)
        let mut elem_segments: Vec<Option<Vec<Val>>> = Vec::with_capacity(raw.elements.len());
        let mut active_elems: Vec<(usize, u32, usize)> = Vec::new();
        for (ei, seg) in raw.elements.iter().enumerate() {
            let mut vals = Vec::with_capacity(seg.init.len());
            for expr in &seg.init {
                vals.push(self.eval_const_expr(expr, &global_addrs, &func_addrs)?);
            }
            match &seg.mode {
                ElemMode::Passive => elem_segments.push(Some(vals)),
                ElemMode::Declarative => elem_segments.push(None),
                ElemMode::Active { table_idx, offset } => {
                    let off = self
                        .eval_const_expr(offset, &global_addrs, &func_addrs)?
                        .as_i32()
                        .unwrap_or(0) as u32;
                    let t_addr = table_addrs[*table_idx as usize];
                    let t_len = self.table(t_addr).size() as u64;
                    if (off as u64).saturating_add(vals.len() as u64) > t_len {
                        return Err(Trap::TableOutOfBounds { index: off, len: t_len as u32 }.into());
                    }
                    elem_segments.push(Some(vals));
                    active_elems.push((ei, off, *table_idx as usize));
                }
            }
        }

        // 5. Validate active data segment bounds before mutating memory
        let mut data_segments: Vec<Option<Vec<u8>>> = Vec::with_capacity(raw.data.len());
        let mut active_data: Vec<(usize, u32, usize)> = Vec::new();
        for (di, seg) in raw.data.iter().enumerate() {
            match &seg.mode {
                DataMode::Passive => data_segments.push(Some(seg.data.clone())),
                DataMode::Active { mem_idx, offset } => {
                    let off = self
                        .eval_const_expr(offset, &global_addrs, &func_addrs)?
                        .as_i32()
                        .unwrap_or(0) as u32;
                    let m_addr = mem_addrs[*mem_idx as usize];
                    let m_len = self.memory(m_addr).data.len() as u64;
                    if (off as u64).saturating_add(seg.data.len() as u64) > m_len {
                        return Err(Trap::MemoryOutOfBounds {
                            addr: off as u64,
                            size: seg.data.len() as u32,
                            len: m_len as usize,
                        }
                        .into());
                    }
                    data_segments.push(Some(seg.data.clone()));
                    active_data.push((di, off, *mem_idx as usize));
                }
            }
        }

        // 6. Apply active element & data segments (and drop active segments per bulk-memory spec)
        for (ei, off, table_idx) in active_elems {
            let vals = elem_segments[ei].take().unwrap_or_default();
            let t_addr = table_addrs[table_idx];
            let tbl = self.table_mut(t_addr);
            for (k, v) in vals.into_iter().enumerate() {
                tbl.elems[off as usize + k] = v;
            }
        }
        for (di, off, mem_idx) in active_data {
            let bytes = data_segments[di].take().unwrap_or_default();
            let m_addr = mem_addrs[mem_idx];
            let mem = self.memory_mut(m_addr);
            mem.data[off as usize..off as usize + bytes.len()].copy_from_slice(&bytes);
        }

        // 7. Build export map & register instance
        let mut exports = HashMap::with_capacity(raw.exports.len());
        for exp in &raw.exports {
            let ev = match exp.desc {
                ExportDesc::Func(i) => ExternVal::Func(func_addrs[i as usize]),
                ExportDesc::Table(i) => ExternVal::Table(table_addrs[i as usize]),
                ExportDesc::Memory(i) => ExternVal::Memory(mem_addrs[i as usize]),
                ExportDesc::Global(i) => ExternVal::Global(global_addrs[i as usize]),
            };
            exports.insert(exp.name.clone(), ev);
        }

        self.instances.push(ModuleInstance {
            types: raw.types.clone(),
            func_addrs: func_addrs.clone(),
            table_addrs,
            mem_addrs,
            global_addrs,
            data_segments,
            elem_segments,
            exports,
        });

        // 8. Run start function if present
        if let Some(start_fi) = raw.start {
            let fa = func_addrs[start_fi as usize];
            self.call_with_host(fa, &[], host)?;
        }

        Ok(inst_addr)
    }

    fn eval_const_expr(
        &self,
        expr: &ConstExpr,
        global_addrs: &[GlobalAddr],
        func_addrs: &[FuncAddr],
    ) -> Result<Val, WasmError> {
        match expr.ops.first() {
            Some(Instruction::I32Const(v)) => Ok(Val::I32(*v)),
            Some(Instruction::I64Const(v)) => Ok(Val::I64(*v)),
            Some(Instruction::F32Const(v)) => Ok(Val::F32(*v)),
            Some(Instruction::F64Const(v)) => Ok(Val::F64(*v)),
            Some(Instruction::RefNull(RefType::FuncRef)) => Ok(Val::FuncRef(None)),
            Some(Instruction::RefNull(RefType::ExternRef)) => Ok(Val::ExternRef(None)),
            Some(Instruction::RefFunc(fi)) => Ok(Val::FuncRef(Some(func_addrs[*fi as usize].0))),
            Some(Instruction::GlobalGet(gi)) => Ok(self.global(global_addrs[*gi as usize]).value),
            _ => Err(LinkError::new("invalid constant expression").into()),
        }
    }

    /// Invokes a function in this store by [`FuncAddr`], verifying argument count & types.
    pub fn call(&mut self, func: FuncAddr, args: &[Val]) -> Result<Vec<Val>, Trap> {
        self.call_with_host(func, args, &mut |_id, _store, _args| {
            Err(Trap::HostError("no host dispatcher attached".into()))
        })
    }

    /// Invokes a function in this store with a caller-supplied dispatcher for `HostSlot` imports.
    pub fn call_with_host<H>(
        &mut self,
        func: FuncAddr,
        args: &[Val],
        host: &mut H,
    ) -> Result<Vec<Val>, Trap>
    where
        H: FnMut(u32, &mut Store, &[Val]) -> Result<Vec<Val>, Trap>,
    {
        let ty = self.func_type(func).clone();
        if args.len() != ty.params.len()
            || args.iter().zip(&ty.params).any(|(v, &t)| v.val_type() != t)
        {
            return Err(Trap::HostError("function argument type mismatch".into()));
        }
        // A host import may call back into the store: the budget counts from the
        // outermost call, so only that call sets and clears the base.
        let outermost = self.stack_base.is_none();
        if outermost {
            self.stack_base = Some(crate::exec::stack_marker());
        }
        let result = crate::exec::invoke(self, func, args, 0, host);
        if outermost {
            self.stack_base = None;
        }
        result
    }

    /// Convenience helper to call a named exported function on an instance.
    pub fn call_export(
        &mut self,
        instance: InstanceAddr,
        name: &str,
        args: &[Val],
    ) -> Result<Vec<Val>, WasmError> {
        let ext = self
            .instance(instance)
            .exports
            .get(name)
            .copied()
            .ok_or_else(|| LinkError::new(format!("export '{name}' not found")))?;
        match ext {
            ExternVal::Func(fa) => Ok(self.call(fa, args)?),
            _ => Err(LinkError::new(format!("export '{name}' is not a function")).into()),
        }
    }
}

fn limits_match(actual_cur: u32, actual_max: Option<u32>, required: Limits) -> bool {
    if actual_cur < required.min {
        return false;
    }
    if let Some(req_max) = required.max {
        matches!(actual_max, Some(act_max) if act_max <= req_max)
    } else {
        true
    }
}
