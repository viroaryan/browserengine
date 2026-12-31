//! `nirvana_wasm` — Sovereign WebAssembly 1.0 (+ sign-extension, saturating float-to-int,
//! multi-value, bulk-memory, and reference-types) engine written from scratch in 100% safe Rust.

pub mod binary;
pub mod compile;
pub mod disasm;
pub mod encode;
pub mod error;
pub mod exec;
pub mod leb128;
pub mod store;
pub mod types;
pub mod validate;
pub mod wasm_simd_gc;
pub mod wat;

pub use disasm::disassemble;
pub use encode::encode_module;
pub use error::{DecodeError, LinkError, Trap, ValidationError, WasmError};
pub use store::{
    DEFAULT_MAX_CALL_DEPTH, DEFAULT_MAX_MEMORY_PAGES, DEFAULT_MAX_STACK_BYTES, ExternVal, FuncAddr, GlobalAddr, HostFunc,
    Imports, InstanceAddr, LinearMemory, MemAddr, Module, ModuleInstance, Store, TableAddr,
    TableInstance,
};
pub use types::{
    BlockType, ConstExpr, CustomSection, DataMode, DataSegment, ElemMode, ElemSegment, Export,
    ExportDesc, FuncBody, FuncType, GlobalDef, GlobalType, Import, ImportDesc, Instruction,
    Limits, MAX_MEMORY_PAGES, MemArg, MemType, PAGE_SIZE, RawModule, RefType, TableType, Val,
    ValType,
};
pub use wasm_simd_gc::{
    ArrayType, CanonAbiEngine, CanonAbiError, CanonType, CanonVal, CompositeType, CopyTransfer,
    CoreVal, CoreValType, FieldType, FuncSigType, GcCollectionStats, GcError, GcExecutor, GcHeap,
    GcHeapId, GcObject, GcOp, GcRef, GcTypeId, GcTypeRegistry, GcVal, GcValType, HeapType, I31Ref,
    IndexedMemory, LaneShape, LinearMemoryView, MemoryCopyCross, MemoryId, MultiMemError,
    MultiMemorySpace, RecGroup, RecGroupId, ResourceHandle, ResourceTable, ResourceTypeId,
    SimdError, SimdExecutor, SimdMemOp, SimdOp, SimdSignature, SimdStackVal, SimdStats,
    SimdValType, StorageType, StringEncoding, StructType, SubType, TailCallDispatcher,
    TailCallError, TailCallFrame, TailCallStats, TailCallTable, TailFunc, TailOp, V128,
};
pub use wat::{parse_wat, wat2wasm};

/// Returns `true` iff `bytes` is a valid WebAssembly binary module (maps to `WebAssembly.validate`).
pub fn validate_bytes(bytes: &[u8]) -> bool {
    Module::from_bytes(bytes).is_ok()
}

impl Module {
    /// Parses WebAssembly Text Format (`wat`), encodes to binary, validates, and compiles.
    pub fn from_wat(src: &str) -> Result<Self, WasmError> {
        let bytes = wat2wasm(src)?;
        Self::from_bytes(&bytes)
    }
}
