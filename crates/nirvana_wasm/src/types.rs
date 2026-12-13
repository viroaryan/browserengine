//! Core WebAssembly 1.0 (+ sign-extension, saturating float-to-int, multi-value,
//! bulk-memory, and reference-types) AST, types, and instruction definitions.

/// 64 KiB WebAssembly linear memory page size (Core Spec §2.5.5).
pub const PAGE_SIZE: usize = 65_536;
/// Maximum number of 64 KiB pages addressable in wasm32 (4 GiB).
pub const MAX_MEMORY_PAGES: u32 = 65_536;

/// WebAssembly value types (Core Spec §2.3.1 + Reference Types).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ValType {
    I32,
    I64,
    F32,
    F64,
    FuncRef,
    ExternRef,
}

impl ValType {
    pub fn is_num(self) -> bool {
        matches!(self, Self::I32 | Self::I64 | Self::F32 | Self::F64)
    }

    pub fn is_ref(self) -> bool {
        matches!(self, Self::FuncRef | Self::ExternRef)
    }

    pub fn from_byte(b: u8) -> Option<Self> {
        match b {
            0x7F => Some(Self::I32),
            0x7E => Some(Self::I64),
            0x7D => Some(Self::F32),
            0x7C => Some(Self::F64),
            0x70 => Some(Self::FuncRef),
            0x6F => Some(Self::ExternRef),
            _ => None,
        }
    }

    pub fn to_byte(self) -> u8 {
        match self {
            Self::I32 => 0x7F,
            Self::I64 => 0x7E,
            Self::F32 => 0x7D,
            Self::F64 => 0x7C,
            Self::FuncRef => 0x70,
            Self::ExternRef => 0x6F,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::I32 => "i32",
            Self::I64 => "i64",
            Self::F32 => "f32",
            Self::F64 => "f64",
            Self::FuncRef => "funcref",
            Self::ExternRef => "externref",
        }
    }
}

/// Reference types permitted in tables and `ref.*` instructions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RefType {
    FuncRef,
    ExternRef,
}

impl RefType {
    pub fn from_byte(b: u8) -> Option<Self> {
        match b {
            0x70 => Some(Self::FuncRef),
            0x6F => Some(Self::ExternRef),
            _ => None,
        }
    }

    pub fn to_val_type(self) -> ValType {
        match self {
            Self::FuncRef => ValType::FuncRef,
            Self::ExternRef => ValType::ExternRef,
        }
    }

    pub fn to_byte(self) -> u8 {
        self.to_val_type().to_byte()
    }
}

/// Function type signature `[params] -> [results]`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct FuncType {
    pub params: Vec<ValType>,
    pub results: Vec<ValType>,
}

impl FuncType {
    pub fn new(params: Vec<ValType>, results: Vec<ValType>) -> Self {
        Self { params, results }
    }
}

/// Structured block type (`empty`, single inline `ValType`, or `type_idx`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockType {
    Empty,
    Value(ValType),
    TypeIndex(u32),
}

/// Size limits for linear memories and tables.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub min: u32,
    pub max: Option<u32>,
}

/// Linear memory descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemType {
    pub limits: Limits,
}

/// Table descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TableType {
    pub elem_type: RefType,
    pub limits: Limits,
}

/// Global variable mutability and type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GlobalType {
    pub val_type: ValType,
    pub mutable: bool,
}

/// Runtime WebAssembly value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Val {
    I32(i32),
    I64(i64),
    F32(f32),
    F64(f64),
    FuncRef(Option<u32>),
    ExternRef(Option<u32>),
}

impl Val {
    pub fn val_type(&self) -> ValType {
        match self {
            Self::I32(_) => ValType::I32,
            Self::I64(_) => ValType::I64,
            Self::F32(_) => ValType::F32,
            Self::F64(_) => ValType::F64,
            Self::FuncRef(_) => ValType::FuncRef,
            Self::ExternRef(_) => ValType::ExternRef,
        }
    }

    pub fn default_for(ty: ValType) -> Self {
        match ty {
            ValType::I32 => Self::I32(0),
            ValType::I64 => Self::I64(0),
            ValType::F32 => Self::F32(0.0),
            ValType::F64 => Self::F64(0.0),
            ValType::FuncRef => Self::FuncRef(None),
            ValType::ExternRef => Self::ExternRef(None),
        }
    }

    pub fn as_i32(self) -> Option<i32> {
        match self {
            Self::I32(v) => Some(v),
            _ => None,
        }
    }

    pub fn as_i64(self) -> Option<i64> {
        match self {
            Self::I64(v) => Some(v),
            _ => None,
        }
    }

    pub fn as_f32(self) -> Option<f32> {
        match self {
            Self::F32(v) => Some(v),
            _ => None,
        }
    }

    pub fn as_f64(self) -> Option<f64> {
        match self {
            Self::F64(v) => Some(v),
            _ => None,
        }
    }

    /// Bitwise equality (useful for exact NaN / `-0.0` verification in tests).
    pub fn bit_eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::I32(a), Self::I32(b)) => a == b,
            (Self::I64(a), Self::I64(b)) => a == b,
            (Self::F32(a), Self::F32(b)) => a.to_bits() == b.to_bits(),
            (Self::F64(a), Self::F64(b)) => a.to_bits() == b.to_bits(),
            (Self::FuncRef(a), Self::FuncRef(b)) => a == b,
            (Self::ExternRef(a), Self::ExternRef(b)) => a == b,
            _ => false,
        }
    }
}

/// Kind of imported entity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportDesc {
    Func(u32),
    Table(TableType),
    Memory(MemType),
    Global(GlobalType),
}

/// One entry in the Import section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Import {
    pub module: String,
    pub name: String,
    pub desc: ImportDesc,
}

/// Kind of exported entity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportDesc {
    Func(u32),
    Table(u32),
    Memory(u32),
    Global(u32),
}

/// One entry in the Export section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Export {
    pub name: String,
    pub desc: ExportDesc,
}

/// Constant expression used for global initializers and active element/data offsets.
#[derive(Debug, Clone, PartialEq)]
pub struct ConstExpr {
    pub ops: Vec<Instruction>,
}

/// A defined global in the Global section.
#[derive(Debug, Clone, PartialEq)]
pub struct GlobalDef {
    pub ty: GlobalType,
    pub init: ConstExpr,
}

/// Mode of an Element segment (active, passive, or declarative).
#[derive(Debug, Clone, PartialEq)]
pub enum ElemMode {
    Passive,
    Active { table_idx: u32, offset: ConstExpr },
    Declarative,
}

/// One entry in the Element section.
#[derive(Debug, Clone, PartialEq)]
pub struct ElemSegment {
    pub elem_type: RefType,
    pub init: Vec<ConstExpr>,
    pub mode: ElemMode,
}

/// Mode of a Data segment (active or passive).
#[derive(Debug, Clone, PartialEq)]
pub enum DataMode {
    Passive,
    Active { mem_idx: u32, offset: ConstExpr },
}

/// One entry in the Data section.
#[derive(Debug, Clone, PartialEq)]
pub struct DataSegment {
    pub data: Vec<u8>,
    pub mode: DataMode,
}

/// Decoded function body in the Code section.
#[derive(Debug, Clone, PartialEq)]
pub struct FuncBody {
    /// Compressed local runs `(count, type)`.
    pub locals: Vec<(u32, ValType)>,
    /// Flat instruction stream ending with the function's closing `Instruction::End`.
    pub body: Vec<Instruction>,
}

/// A preserved custom section (`name` + raw payload bytes) for `WebAssembly.Module.customSections`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomSection {
    pub name: String,
    pub data: Vec<u8>,
}

/// Decoded name-section metadata (optional debug symbols).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NameSection {
    pub module_name: Option<String>,
    pub func_names: Vec<(u32, String)>,
}

/// Complete decoded WebAssembly module.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RawModule {
    pub types: Vec<FuncType>,
    pub imports: Vec<Import>,
    /// Type index for each locally defined function (index `i` corresponds to `codes[i]`).
    pub func_types: Vec<u32>,
    pub tables: Vec<TableType>,
    pub memories: Vec<MemType>,
    pub globals: Vec<GlobalDef>,
    pub exports: Vec<Export>,
    pub start: Option<u32>,
    pub elements: Vec<ElemSegment>,
    pub data_count: Option<u32>,
    pub codes: Vec<FuncBody>,
    pub data: Vec<DataSegment>,
    pub custom_sections: Vec<CustomSection>,
    pub names: NameSection,
}

impl RawModule {
    pub fn num_imported_funcs(&self) -> u32 {
        self.imports.iter().filter(|i| matches!(i.desc, ImportDesc::Func(_))).count() as u32
    }

    pub fn num_imported_tables(&self) -> u32 {
        self.imports.iter().filter(|i| matches!(i.desc, ImportDesc::Table(_))).count() as u32
    }

    pub fn num_imported_memories(&self) -> u32 {
        self.imports.iter().filter(|i| matches!(i.desc, ImportDesc::Memory(_))).count() as u32
    }

    pub fn num_imported_globals(&self) -> u32 {
        self.imports.iter().filter(|i| matches!(i.desc, ImportDesc::Global(_))).count() as u32
    }

    /// Resolves the `FuncType` of function index `func_idx` (imported or defined).
    pub fn func_type_idx(&self, func_idx: u32) -> Option<u32> {
        let mut cur = 0u32;
        for imp in &self.imports {
            if let ImportDesc::Func(ti) = imp.desc {
                if cur == func_idx {
                    return Some(ti);
                }
                cur += 1;
            }
        }
        let local_idx = func_idx.checked_sub(cur)? as usize;
        self.func_types.get(local_idx).copied()
    }

    pub fn func_type(&self, func_idx: u32) -> Option<&FuncType> {
        let ti = self.func_type_idx(func_idx)? as usize;
        self.types.get(ti)
    }

    pub fn global_type(&self, global_idx: u32) -> Option<GlobalType> {
        let mut cur = 0u32;
        for imp in &self.imports {
            if let ImportDesc::Global(gt) = imp.desc {
                if cur == global_idx {
                    return Some(gt);
                }
                cur += 1;
            }
        }
        let local_idx = global_idx.checked_sub(cur)? as usize;
        self.globals.get(local_idx).map(|g| g.ty)
    }

    pub fn table_type(&self, table_idx: u32) -> Option<TableType> {
        let mut cur = 0u32;
        for imp in &self.imports {
            if let ImportDesc::Table(tt) = imp.desc {
                if cur == table_idx {
                    return Some(tt);
                }
                cur += 1;
            }
        }
        let local_idx = table_idx.checked_sub(cur)? as usize;
        self.tables.get(local_idx).copied()
    }

    pub fn mem_type(&self, mem_idx: u32) -> Option<MemType> {
        let mut cur = 0u32;
        for imp in &self.imports {
            if let ImportDesc::Memory(mt) = imp.desc {
                if cur == mem_idx {
                    return Some(mt);
                }
                cur += 1;
            }
        }
        let local_idx = mem_idx.checked_sub(cur)? as usize;
        self.memories.get(local_idx).copied()
    }

    /// Resolves a block's `(params, results)` signature.
    pub fn block_sig(&self, bt: BlockType) -> Option<(Vec<ValType>, Vec<ValType>)> {
        match bt {
            BlockType::Empty => Some((Vec::new(), Vec::new())),
            BlockType::Value(vt) => Some((Vec::new(), vec![vt])),
            BlockType::TypeIndex(idx) => {
                let ft = self.types.get(idx as usize)?;
                Some((ft.params.clone(), ft.results.clone()))
            }
        }
    }
}

/// Immediate operand of all linear memory load/store instructions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemArg {
    /// Log2 alignment hint (`2^align` bytes; must not exceed natural alignment).
    pub align: u32,
    pub offset: u32,
}

/// Complete WebAssembly 1.0 + sign-extension + saturating-trunc + bulk-memory + ref-types instruction set.
#[derive(Debug, Clone, PartialEq)]
pub enum Instruction {
    // ---- Control instructions (0x00..=0x11) ----
    Unreachable,
    Nop,
    Block(BlockType),
    Loop(BlockType),
    If(BlockType),
    Else,
    End,
    Br(u32),
    BrIf(u32),
    BrTable { targets: Vec<u32>, default: u32 },
    Return,
    Call(u32),
    CallIndirect { type_idx: u32, table_idx: u32 },

    // ---- Reference instructions (0xD0..=0xD2) ----
    RefNull(RefType),
    RefIsNull,
    RefFunc(u32),

    // ---- Parametric instructions (0x1A..=0x1C) ----
    Drop,
    Select,
    SelectTyped(Vec<ValType>),

    // ---- Variable instructions (0x20..=0x26) ----
    LocalGet(u32),
    LocalSet(u32),
    LocalTee(u32),
    GlobalGet(u32),
    GlobalSet(u32),

    // ---- Table instructions (0x25..=0x26, 0xFC 12..=17) ----
    TableGet(u32),
    TableSet(u32),
    TableInit { elem_idx: u32, table_idx: u32 },
    ElemDrop(u32),
    TableCopy { dst_table: u32, src_table: u32 },
    TableGrow(u32),
    TableSize(u32),
    TableFill(u32),

    // ---- Memory load/store instructions (0x28..=0x40) ----
    I32Load(MemArg),
    I64Load(MemArg),
    F32Load(MemArg),
    F64Load(MemArg),
    I32Load8S(MemArg),
    I32Load8U(MemArg),
    I32Load16S(MemArg),
    I32Load16U(MemArg),
    I64Load8S(MemArg),
    I64Load8U(MemArg),
    I64Load16S(MemArg),
    I64Load16U(MemArg),
    I64Load32S(MemArg),
    I64Load32U(MemArg),
    I32Store(MemArg),
    I64Store(MemArg),
    F32Store(MemArg),
    F64Store(MemArg),
    I32Store8(MemArg),
    I32Store16(MemArg),
    I64Store8(MemArg),
    I64Store16(MemArg),
    I64Store32(MemArg),
    MemorySize(u32),
    MemoryGrow(u32),

    // ---- Bulk memory instructions (0xFC 8..=11) ----
    MemoryInit { data_idx: u32, mem_idx: u32 },
    DataDrop(u32),
    MemoryCopy { dst_mem: u32, src_mem: u32 },
    MemoryFill(u32),

    // ---- Constants (0x41..=0x44) ----
    I32Const(i32),
    I64Const(i64),
    F32Const(f32),
    F64Const(f64),

    // ---- i32 comparisons (0x45..=0x4F) ----
    I32Eqz,
    I32Eq,
    I32Ne,
    I32LtS,
    I32LtU,
    I32GtS,
    I32GtU,
    I32LeS,
    I32LeU,
    I32GeS,
    I32GeU,

    // ---- i64 comparisons (0x50..=0x5A) ----
    I64Eqz,
    I64Eq,
    I64Ne,
    I64LtS,
    I64LtU,
    I64GtS,
    I64GtU,
    I64LeS,
    I64LeU,
    I64GeS,
    I64GeU,

    // ---- f32 comparisons (0x5B..=0x60) ----
    F32Eq,
    F32Ne,
    F32Lt,
    F32Gt,
    F32Le,
    F32Ge,

    // ---- f64 comparisons (0x61..=0x66) ----
    F64Eq,
    F64Ne,
    F64Lt,
    F64Gt,
    F64Le,
    F64Ge,

    // ---- i32 numeric (0x67..=0x78) ----
    I32Clz,
    I32Ctz,
    I32Popcnt,
    I32Add,
    I32Sub,
    I32Mul,
    I32DivS,
    I32DivU,
    I32RemS,
    I32RemU,
    I32And,
    I32Or,
    I32Xor,
    I32Shl,
    I32ShrS,
    I32ShrU,
    I32Rotl,
    I32Rotr,

    // ---- i64 numeric (0x79..=0x8A) ----
    I64Clz,
    I64Ctz,
    I64Popcnt,
    I64Add,
    I64Sub,
    I64Mul,
    I64DivS,
    I64DivU,
    I64RemS,
    I64RemU,
    I64And,
    I64Or,
    I64Xor,
    I64Shl,
    I64ShrS,
    I64ShrU,
    I64Rotl,
    I64Rotr,

    // ---- f32 numeric (0x8B..=0x98) ----
    F32Abs,
    F32Neg,
    F32Ceil,
    F32Floor,
    F32Trunc,
    F32Nearest,
    F32Sqrt,
    F32Add,
    F32Sub,
    F32Mul,
    F32Div,
    F32Min,
    F32Max,
    F32Copysign,

    // ---- f64 numeric (0x99..=0xA6) ----
    F64Abs,
    F64Neg,
    F64Ceil,
    F64Floor,
    F64Trunc,
    F64Nearest,
    F64Sqrt,
    F64Add,
    F64Sub,
    F64Mul,
    F64Div,
    F64Min,
    F64Max,
    F64Copysign,

    // ---- Conversions (0xA7..=0xBF) ----
    I32WrapI64,
    I32TruncF32S,
    I32TruncF32U,
    I32TruncF64S,
    I32TruncF64U,
    I64ExtendI32S,
    I64ExtendI32U,
    I64TruncF32S,
    I64TruncF32U,
    I64TruncF64S,
    I64TruncF64U,
    F32ConvertI32S,
    F32ConvertI32U,
    F32ConvertI64S,
    F32ConvertI64U,
    F32DemoteF64,
    F64ConvertI32S,
    F64ConvertI32U,
    F64ConvertI64S,
    F64ConvertI64U,
    F64PromoteF32,
    I32ReinterpretF32,
    I64ReinterpretF64,
    F32ReinterpretI32,
    F64ReinterpretI64,

    // ---- Sign-extension (0xC0..=0xC4) ----
    I32Extend8S,
    I32Extend16S,
    I64Extend8S,
    I64Extend16S,
    I64Extend32S,

    // ---- Saturating float-to-int conversions (0xFC 0..=7) ----
    I32TruncSatF32S,
    I32TruncSatF32U,
    I32TruncSatF64S,
    I32TruncSatF64U,
    I64TruncSatF32S,
    I64TruncSatF32U,
    I64TruncSatF64S,
    I64TruncSatF64U,
}
