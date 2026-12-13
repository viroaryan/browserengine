//! WebAssembly binary format decoder (Core Spec §5 + bulk-memory, reference-types,
//! sign-extension, saturating-trunc, and multi-value).

use crate::error::DecodeError;
use crate::leb128::BinaryReader;
use crate::types::{
    BlockType, ConstExpr, CustomSection, DataMode, DataSegment, ElemMode, ElemSegment, Export,
    ExportDesc, FuncBody, FuncType, GlobalDef, GlobalType, Import, ImportDesc, Instruction,
    Limits, MemArg, MemType, NameSection, RawModule, RefType, TableType, ValType,
};

const WASM_MAGIC: [u8; 4] = [0x00, 0x61, 0x73, 0x6D];
const WASM_VERSION: [u8; 4] = [0x01, 0x00, 0x00, 0x00];

/// Hard safety cap on decoded vector/instruction counts so malformed inputs fail cleanly
/// instead of exhausting memory.
const MAX_SECTION_ITEMS: u32 = 1_000_000;
const MAX_FUNC_LOCALS: u32 = 50_000;

/// Decodes a complete WebAssembly binary module into [`RawModule`].
pub fn decode_module(bytes: &[u8]) -> Result<RawModule, DecodeError> {
    let mut r = BinaryReader::new(bytes);
    if r.remaining() < 8 {
        return Err(r.err("unexpected end of module header"));
    }
    let magic = r.read_bytes(4)?;
    if magic != WASM_MAGIC {
        return Err(DecodeError::new(0, "magic header not detected"));
    }
    let version = r.read_bytes(4)?;
    if version != WASM_VERSION {
        return Err(DecodeError::new(4, "unknown binary version"));
    }

    let mut module = RawModule::default();
    let mut last_order: u8 = 0;

    while !r.is_eof() {
        let sec_offset = r.offset();
        let sec_id = r.read_byte()?;
        let sec_len = r.read_u32()? as usize;
        let mut sr = r.sub_reader(sec_len)?;

        if sec_id == 0 {
            let name = sr.read_name()?;
            let payload = sr.read_bytes(sr.remaining())?.to_vec();
            if name == "name" {
                // Best-effort name section parsing; per spec malformed custom sections never fail module decoding.
                if let Ok(parsed) = parse_name_section(&payload) {
                    module.names = parsed;
                }
            }
            module.custom_sections.push(CustomSection { name, data: payload });
            continue;
        }

        // Canonical section ordering: 1, 2, 3, 4, 5, 6, 7, 8, 9, 12 (DataCount), 10 (Code), 11 (Data).
        let order = section_order(sec_id)
            .ok_or_else(|| DecodeError::new(sec_offset, format!("malformed section id {sec_id}")))?;
        if order <= last_order {
            return Err(DecodeError::new(
                sec_offset,
                format!("junk after last section or out-of-order section id {sec_id}"),
            ));
        }
        last_order = order;

        match sec_id {
            1 => decode_type_section(&mut sr, &mut module)?,
            2 => decode_import_section(&mut sr, &mut module)?,
            3 => decode_function_section(&mut sr, &mut module)?,
            4 => decode_table_section(&mut sr, &mut module)?,
            5 => decode_memory_section(&mut sr, &mut module)?,
            6 => decode_global_section(&mut sr, &mut module)?,
            7 => decode_export_section(&mut sr, &mut module)?,
            8 => decode_start_section(&mut sr, &mut module)?,
            9 => decode_element_section(&mut sr, &mut module)?,
            10 => decode_code_section(&mut sr, &mut module)?,
            11 => decode_data_section(&mut sr, &mut module)?,
            12 => decode_data_count_section(&mut sr, &mut module)?,
            _ => unreachable!(),
        }

        if !sr.is_eof() {
            return Err(sr.err(format!("section {sec_id} size mismatch ({} trailing bytes)", sr.remaining())));
        }
    }

    if module.func_types.len() != module.codes.len() {
        return Err(DecodeError::new(
            bytes.len(),
            format!(
                "function and code section have inconsistent lengths ({} vs {})",
                module.func_types.len(),
                module.codes.len()
            ),
        ));
    }
    if let Some(dc) = module.data_count
        && dc as usize != module.data.len()
    {
        return Err(DecodeError::new(
            bytes.len(),
            format!("data count ({dc}) and data section length ({}) do not match", module.data.len()),
        ));
    }

    Ok(module)
}

fn section_order(id: u8) -> Option<u8> {
    match id {
        1..=9 => Some(id),
        12 => Some(10), // DataCount precedes Code (10)
        10 => Some(11), // Code
        11 => Some(12), // Data
        _ => None,
    }
}

fn read_count(r: &mut BinaryReader<'_>, what: &str) -> Result<u32, DecodeError> {
    let n = r.read_u32()?;
    if n > MAX_SECTION_ITEMS {
        return Err(r.err(format!("{what} count {n} exceeds limit")));
    }
    Ok(n)
}

fn read_val_type(r: &mut BinaryReader<'_>) -> Result<ValType, DecodeError> {
    let off = r.offset();
    let b = r.read_byte()?;
    ValType::from_byte(b)
        .ok_or_else(|| DecodeError::new(off, format!("invalid value type 0x{b:02x}")))
}

fn read_ref_type(r: &mut BinaryReader<'_>) -> Result<RefType, DecodeError> {
    let off = r.offset();
    let b = r.read_byte()?;
    RefType::from_byte(b)
        .ok_or_else(|| DecodeError::new(off, format!("invalid reference type 0x{b:02x}")))
}

fn read_limits(r: &mut BinaryReader<'_>) -> Result<Limits, DecodeError> {
    let off = r.offset();
    let flags = r.read_byte()?;
    match flags {
        0x00 => {
            let min = r.read_u32()?;
            Ok(Limits { min, max: None })
        }
        0x01 => {
            let min = r.read_u32()?;
            let max = r.read_u32()?;
            Ok(Limits { min, max: Some(max) })
        }
        _ => Err(DecodeError::new(off, format!("malformed limits flag 0x{flags:02x}"))),
    }
}

fn read_table_type(r: &mut BinaryReader<'_>) -> Result<TableType, DecodeError> {
    let elem_type = read_ref_type(r)?;
    let limits = read_limits(r)?;
    Ok(TableType { elem_type, limits })
}

fn read_mem_type(r: &mut BinaryReader<'_>) -> Result<MemType, DecodeError> {
    let limits = read_limits(r)?;
    Ok(MemType { limits })
}

fn read_global_type(r: &mut BinaryReader<'_>) -> Result<GlobalType, DecodeError> {
    let val_type = read_val_type(r)?;
    let off = r.offset();
    let mut_byte = r.read_byte()?;
    let mutable = match mut_byte {
        0x00 => false,
        0x01 => true,
        _ => return Err(DecodeError::new(off, format!("malformed mutability 0x{mut_byte:02x}"))),
    };
    Ok(GlobalType { val_type, mutable })
}

fn decode_type_section(r: &mut BinaryReader<'_>, module: &mut RawModule) -> Result<(), DecodeError> {
    let count = read_count(r, "type")?;
    module.types.reserve(count as usize);
    for _ in 0..count {
        let off = r.offset();
        let form = r.read_byte()?;
        if form != 0x60 {
            return Err(DecodeError::new(off, format!("expected functype 0x60, found 0x{form:02x}")));
        }
        let param_count = read_count(r, "param")?;
        let mut params = Vec::with_capacity(param_count as usize);
        for _ in 0..param_count {
            params.push(read_val_type(r)?);
        }
        let result_count = read_count(r, "result")?;
        let mut results = Vec::with_capacity(result_count as usize);
        for _ in 0..result_count {
            results.push(read_val_type(r)?);
        }
        module.types.push(FuncType { params, results });
    }
    Ok(())
}

fn decode_import_section(r: &mut BinaryReader<'_>, module: &mut RawModule) -> Result<(), DecodeError> {
    let count = read_count(r, "import")?;
    module.imports.reserve(count as usize);
    for _ in 0..count {
        let mod_name = r.read_name()?;
        let field_name = r.read_name()?;
        let off = r.offset();
        let kind = r.read_byte()?;
        let desc = match kind {
            0x00 => ImportDesc::Func(r.read_u32()?),
            0x01 => ImportDesc::Table(read_table_type(r)?),
            0x02 => ImportDesc::Memory(read_mem_type(r)?),
            0x03 => ImportDesc::Global(read_global_type(r)?),
            _ => return Err(DecodeError::new(off, format!("malformed import kind 0x{kind:02x}"))),
        };
        module.imports.push(Import { module: mod_name, name: field_name, desc });
    }
    Ok(())
}

fn decode_function_section(r: &mut BinaryReader<'_>, module: &mut RawModule) -> Result<(), DecodeError> {
    let count = read_count(r, "function")?;
    module.func_types.reserve(count as usize);
    for _ in 0..count {
        module.func_types.push(r.read_u32()?);
    }
    Ok(())
}

fn decode_table_section(r: &mut BinaryReader<'_>, module: &mut RawModule) -> Result<(), DecodeError> {
    let count = read_count(r, "table")?;
    module.tables.reserve(count as usize);
    for _ in 0..count {
        module.tables.push(read_table_type(r)?);
    }
    Ok(())
}

fn decode_memory_section(r: &mut BinaryReader<'_>, module: &mut RawModule) -> Result<(), DecodeError> {
    let count = read_count(r, "memory")?;
    module.memories.reserve(count as usize);
    for _ in 0..count {
        module.memories.push(read_mem_type(r)?);
    }
    Ok(())
}

fn decode_global_section(r: &mut BinaryReader<'_>, module: &mut RawModule) -> Result<(), DecodeError> {
    let count = read_count(r, "global")?;
    module.globals.reserve(count as usize);
    for _ in 0..count {
        let ty = read_global_type(r)?;
        let init = decode_const_expr(r)?;
        module.globals.push(GlobalDef { ty, init });
    }
    Ok(())
}

fn decode_export_section(r: &mut BinaryReader<'_>, module: &mut RawModule) -> Result<(), DecodeError> {
    let count = read_count(r, "export")?;
    module.exports.reserve(count as usize);
    for _ in 0..count {
        let name = r.read_name()?;
        let off = r.offset();
        let kind = r.read_byte()?;
        let idx = r.read_u32()?;
        let desc = match kind {
            0x00 => ExportDesc::Func(idx),
            0x01 => ExportDesc::Table(idx),
            0x02 => ExportDesc::Memory(idx),
            0x03 => ExportDesc::Global(idx),
            _ => return Err(DecodeError::new(off, format!("malformed export kind 0x{kind:02x}"))),
        };
        module.exports.push(Export { name, desc });
    }
    Ok(())
}

fn decode_start_section(r: &mut BinaryReader<'_>, module: &mut RawModule) -> Result<(), DecodeError> {
    module.start = Some(r.read_u32()?);
    Ok(())
}

fn decode_element_section(r: &mut BinaryReader<'_>, module: &mut RawModule) -> Result<(), DecodeError> {
    let count = read_count(r, "element")?;
    module.elements.reserve(count as usize);
    for _ in 0..count {
        let off = r.offset();
        let flags = r.read_u32()?;
        let seg = match flags {
            0 => {
                let offset = decode_const_expr(r)?;
                let func_count = read_count(r, "elem func")?;
                let mut init = Vec::with_capacity(func_count as usize);
                for _ in 0..func_count {
                    let fidx = r.read_u32()?;
                    init.push(ConstExpr { ops: vec![Instruction::RefFunc(fidx)] });
                }
                ElemSegment {
                    elem_type: RefType::FuncRef,
                    init,
                    mode: ElemMode::Active { table_idx: 0, offset },
                }
            }
            1 | 3 => {
                let ek = r.read_byte()?;
                if ek != 0x00 {
                    return Err(r.err(format!("invalid elemkind 0x{ek:02x}")));
                }
                let func_count = read_count(r, "elem func")?;
                let mut init = Vec::with_capacity(func_count as usize);
                for _ in 0..func_count {
                    let fidx = r.read_u32()?;
                    init.push(ConstExpr { ops: vec![Instruction::RefFunc(fidx)] });
                }
                ElemSegment {
                    elem_type: RefType::FuncRef,
                    init,
                    mode: if flags == 1 { ElemMode::Passive } else { ElemMode::Declarative },
                }
            }
            2 => {
                let table_idx = r.read_u32()?;
                let offset = decode_const_expr(r)?;
                let ek = r.read_byte()?;
                if ek != 0x00 {
                    return Err(r.err(format!("invalid elemkind 0x{ek:02x}")));
                }
                let func_count = read_count(r, "elem func")?;
                let mut init = Vec::with_capacity(func_count as usize);
                for _ in 0..func_count {
                    let fidx = r.read_u32()?;
                    init.push(ConstExpr { ops: vec![Instruction::RefFunc(fidx)] });
                }
                ElemSegment {
                    elem_type: RefType::FuncRef,
                    init,
                    mode: ElemMode::Active { table_idx, offset },
                }
            }
            4 => {
                let offset = decode_const_expr(r)?;
                let expr_count = read_count(r, "elem expr")?;
                let mut init = Vec::with_capacity(expr_count as usize);
                for _ in 0..expr_count {
                    init.push(decode_const_expr(r)?);
                }
                ElemSegment {
                    elem_type: RefType::FuncRef,
                    init,
                    mode: ElemMode::Active { table_idx: 0, offset },
                }
            }
            5 | 7 => {
                let elem_type = read_ref_type(r)?;
                let expr_count = read_count(r, "elem expr")?;
                let mut init = Vec::with_capacity(expr_count as usize);
                for _ in 0..expr_count {
                    init.push(decode_const_expr(r)?);
                }
                ElemSegment {
                    elem_type,
                    init,
                    mode: if flags == 5 { ElemMode::Passive } else { ElemMode::Declarative },
                }
            }
            6 => {
                let table_idx = r.read_u32()?;
                let offset = decode_const_expr(r)?;
                let elem_type = read_ref_type(r)?;
                let expr_count = read_count(r, "elem expr")?;
                let mut init = Vec::with_capacity(expr_count as usize);
                for _ in 0..expr_count {
                    init.push(decode_const_expr(r)?);
                }
                ElemSegment { elem_type, init, mode: ElemMode::Active { table_idx, offset } }
            }
            _ => return Err(DecodeError::new(off, format!("invalid element segment flags {flags}"))),
        };
        module.elements.push(seg);
    }
    Ok(())
}

fn decode_data_count_section(r: &mut BinaryReader<'_>, module: &mut RawModule) -> Result<(), DecodeError> {
    module.data_count = Some(r.read_u32()?);
    Ok(())
}

fn decode_code_section(r: &mut BinaryReader<'_>, module: &mut RawModule) -> Result<(), DecodeError> {
    let count = read_count(r, "code")?;
    module.codes.reserve(count as usize);
    for _ in 0..count {
        let body_size = r.read_u32()? as usize;
        let mut br = r.sub_reader(body_size)?;
        let local_decl_count = read_count(&mut br, "local decl")?;
        let mut locals = Vec::with_capacity(local_decl_count as usize);
        let mut total_locals = 0u32;
        for _ in 0..local_decl_count {
            let n = br.read_u32()?;
            total_locals = total_locals
                .checked_add(n)
                .ok_or_else(|| br.err("too many locals"))?;
            if total_locals > MAX_FUNC_LOCALS {
                return Err(br.err(format!("local count {total_locals} exceeds limit")));
            }
            let vt = read_val_type(&mut br)?;
            locals.push((n, vt));
        }
        let body = decode_expr(&mut br)?;
        if !br.is_eof() {
            return Err(br.err(format!("unexpected trailing bytes in function body ({})", br.remaining())));
        }
        module.codes.push(FuncBody { locals, body });
    }
    Ok(())
}

fn decode_data_section(r: &mut BinaryReader<'_>, module: &mut RawModule) -> Result<(), DecodeError> {
    let count = read_count(r, "data")?;
    module.data.reserve(count as usize);
    for _ in 0..count {
        let off = r.offset();
        let flags = r.read_u32()?;
        let mode = match flags {
            0 => {
                let offset = decode_const_expr(r)?;
                DataMode::Active { mem_idx: 0, offset }
            }
            1 => DataMode::Passive,
            2 => {
                let mem_idx = r.read_u32()?;
                let offset = decode_const_expr(r)?;
                DataMode::Active { mem_idx, offset }
            }
            _ => return Err(DecodeError::new(off, format!("invalid data segment flags {flags}"))),
        };
        let len = r.read_u32()? as usize;
        let data = r.read_bytes(len)?.to_vec();
        module.data.push(DataSegment { data, mode });
    }
    Ok(())
}

fn decode_const_expr(r: &mut BinaryReader<'_>) -> Result<ConstExpr, DecodeError> {
    let mut ops = Vec::new();
    loop {
        let inst = decode_instruction(r)?;
        if inst == Instruction::End {
            break;
        }
        ops.push(inst);
    }
    Ok(ConstExpr { ops })
}

/// Decodes an expression up to its balancing top-level `End` instruction (included).
fn decode_expr(r: &mut BinaryReader<'_>) -> Result<Vec<Instruction>, DecodeError> {
    let mut ops = Vec::new();
    let mut depth: u32 = 1;
    while depth > 0 {
        let inst = decode_instruction(r)?;
        match &inst {
            Instruction::Block(_) | Instruction::Loop(_) | Instruction::If(_) => {
                depth = depth.checked_add(1).ok_or_else(|| r.err("block nesting overflow"))?;
            }
            Instruction::End => {
                depth -= 1;
            }
            _ => {}
        }
        ops.push(inst);
    }
    Ok(ops)
}

fn read_block_type(r: &mut BinaryReader<'_>) -> Result<BlockType, DecodeError> {
    let b = r.peek_byte()?;
    if b == 0x40 {
        r.read_byte()?;
        return Ok(BlockType::Empty);
    }
    if let Some(vt) = ValType::from_byte(b) {
        r.read_byte()?;
        return Ok(BlockType::Value(vt));
    }
    let off = r.offset();
    let idx = r.read_i33()?;
    if idx < 0 {
        return Err(DecodeError::new(off, format!("invalid block type {idx}")));
    }
    Ok(BlockType::TypeIndex(idx as u32))
}

fn read_memarg(r: &mut BinaryReader<'_>) -> Result<MemArg, DecodeError> {
    let align = r.read_u32()?;
    let offset = r.read_u32()?;
    Ok(MemArg { align, offset })
}

fn decode_instruction(r: &mut BinaryReader<'_>) -> Result<Instruction, DecodeError> {
    let off = r.offset();
    let op = r.read_byte()?;
    let inst = match op {
        // Control
        0x00 => Instruction::Unreachable,
        0x01 => Instruction::Nop,
        0x02 => Instruction::Block(read_block_type(r)?),
        0x03 => Instruction::Loop(read_block_type(r)?),
        0x04 => Instruction::If(read_block_type(r)?),
        0x05 => Instruction::Else,
        0x0B => Instruction::End,
        0x0C => Instruction::Br(r.read_u32()?),
        0x0D => Instruction::BrIf(r.read_u32()?),
        0x0E => {
            let n = read_count(r, "br_table")?;
            let mut targets = Vec::with_capacity(n as usize);
            for _ in 0..n {
                targets.push(r.read_u32()?);
            }
            let default = r.read_u32()?;
            Instruction::BrTable { targets, default }
        }
        0x0F => Instruction::Return,
        0x10 => Instruction::Call(r.read_u32()?),
        0x11 => {
            let type_idx = r.read_u32()?;
            let table_idx = r.read_u32()?;
            Instruction::CallIndirect { type_idx, table_idx }
        }

        // Parametric
        0x1A => Instruction::Drop,
        0x1B => Instruction::Select,
        0x1C => {
            let n = read_count(r, "select types")?;
            let mut tys = Vec::with_capacity(n as usize);
            for _ in 0..n {
                tys.push(read_val_type(r)?);
            }
            Instruction::SelectTyped(tys)
        }

        // Variables & Tables
        0x20 => Instruction::LocalGet(r.read_u32()?),
        0x21 => Instruction::LocalSet(r.read_u32()?),
        0x22 => Instruction::LocalTee(r.read_u32()?),
        0x23 => Instruction::GlobalGet(r.read_u32()?),
        0x24 => Instruction::GlobalSet(r.read_u32()?),
        0x25 => Instruction::TableGet(r.read_u32()?),
        0x26 => Instruction::TableSet(r.read_u32()?),

        // Memory loads/stores
        0x28 => Instruction::I32Load(read_memarg(r)?),
        0x29 => Instruction::I64Load(read_memarg(r)?),
        0x2A => Instruction::F32Load(read_memarg(r)?),
        0x2B => Instruction::F64Load(read_memarg(r)?),
        0x2C => Instruction::I32Load8S(read_memarg(r)?),
        0x2D => Instruction::I32Load8U(read_memarg(r)?),
        0x2E => Instruction::I32Load16S(read_memarg(r)?),
        0x2F => Instruction::I32Load16U(read_memarg(r)?),
        0x30 => Instruction::I64Load8S(read_memarg(r)?),
        0x31 => Instruction::I64Load8U(read_memarg(r)?),
        0x32 => Instruction::I64Load16S(read_memarg(r)?),
        0x33 => Instruction::I64Load16U(read_memarg(r)?),
        0x34 => Instruction::I64Load32S(read_memarg(r)?),
        0x35 => Instruction::I64Load32U(read_memarg(r)?),
        0x36 => Instruction::I32Store(read_memarg(r)?),
        0x37 => Instruction::I64Store(read_memarg(r)?),
        0x38 => Instruction::F32Store(read_memarg(r)?),
        0x39 => Instruction::F64Store(read_memarg(r)?),
        0x3A => Instruction::I32Store8(read_memarg(r)?),
        0x3B => Instruction::I32Store16(read_memarg(r)?),
        0x3C => Instruction::I64Store8(read_memarg(r)?),
        0x3D => Instruction::I64Store16(read_memarg(r)?),
        0x3E => Instruction::I64Store32(read_memarg(r)?),
        0x3F => {
            let mem_idx = r.read_byte()?;
            if mem_idx != 0x00 {
                return Err(DecodeError::new(off, "zero byte expected after memory.size"));
            }
            Instruction::MemorySize(0)
        }
        0x40 => {
            let mem_idx = r.read_byte()?;
            if mem_idx != 0x00 {
                return Err(DecodeError::new(off, "zero byte expected after memory.grow"));
            }
            Instruction::MemoryGrow(0)
        }

        // Constants
        0x41 => Instruction::I32Const(r.read_i32()?),
        0x42 => Instruction::I64Const(r.read_i64()?),
        0x43 => Instruction::F32Const(r.read_f32()?),
        0x44 => Instruction::F64Const(r.read_f64()?),

        // Comparisons
        0x45 => Instruction::I32Eqz,
        0x46 => Instruction::I32Eq,
        0x47 => Instruction::I32Ne,
        0x48 => Instruction::I32LtS,
        0x49 => Instruction::I32LtU,
        0x4A => Instruction::I32GtS,
        0x4B => Instruction::I32GtU,
        0x4C => Instruction::I32LeS,
        0x4D => Instruction::I32LeU,
        0x4E => Instruction::I32GeS,
        0x4F => Instruction::I32GeU,
        0x50 => Instruction::I64Eqz,
        0x51 => Instruction::I64Eq,
        0x52 => Instruction::I64Ne,
        0x53 => Instruction::I64LtS,
        0x54 => Instruction::I64LtU,
        0x55 => Instruction::I64GtS,
        0x56 => Instruction::I64GtU,
        0x57 => Instruction::I64LeS,
        0x58 => Instruction::I64LeU,
        0x59 => Instruction::I64GeS,
        0x5A => Instruction::I64GeU,
        0x5B => Instruction::F32Eq,
        0x5C => Instruction::F32Ne,
        0x5D => Instruction::F32Lt,
        0x5E => Instruction::F32Gt,
        0x5F => Instruction::F32Le,
        0x60 => Instruction::F32Ge,
        0x61 => Instruction::F64Eq,
        0x62 => Instruction::F64Ne,
        0x63 => Instruction::F64Lt,
        0x64 => Instruction::F64Gt,
        0x65 => Instruction::F64Le,
        0x66 => Instruction::F64Ge,

        // i32 arithmetic
        0x67 => Instruction::I32Clz,
        0x68 => Instruction::I32Ctz,
        0x69 => Instruction::I32Popcnt,
        0x6A => Instruction::I32Add,
        0x6B => Instruction::I32Sub,
        0x6C => Instruction::I32Mul,
        0x6D => Instruction::I32DivS,
        0x6E => Instruction::I32DivU,
        0x6F => Instruction::I32RemS,
        0x70 => Instruction::I32RemU,
        0x71 => Instruction::I32And,
        0x72 => Instruction::I32Or,
        0x73 => Instruction::I32Xor,
        0x74 => Instruction::I32Shl,
        0x75 => Instruction::I32ShrS,
        0x76 => Instruction::I32ShrU,
        0x77 => Instruction::I32Rotl,
        0x78 => Instruction::I32Rotr,

        // i64 arithmetic
        0x79 => Instruction::I64Clz,
        0x7A => Instruction::I64Ctz,
        0x7B => Instruction::I64Popcnt,
        0x7C => Instruction::I64Add,
        0x7D => Instruction::I64Sub,
        0x7E => Instruction::I64Mul,
        0x7F => Instruction::I64DivS,
        0x80 => Instruction::I64DivU,
        0x81 => Instruction::I64RemS,
        0x82 => Instruction::I64RemU,
        0x83 => Instruction::I64And,
        0x84 => Instruction::I64Or,
        0x85 => Instruction::I64Xor,
        0x86 => Instruction::I64Shl,
        0x87 => Instruction::I64ShrS,
        0x88 => Instruction::I64ShrU,
        0x89 => Instruction::I64Rotl,
        0x8A => Instruction::I64Rotr,

        // f32 arithmetic
        0x8B => Instruction::F32Abs,
        0x8C => Instruction::F32Neg,
        0x8D => Instruction::F32Ceil,
        0x8E => Instruction::F32Floor,
        0x8F => Instruction::F32Trunc,
        0x90 => Instruction::F32Nearest,
        0x91 => Instruction::F32Sqrt,
        0x92 => Instruction::F32Add,
        0x93 => Instruction::F32Sub,
        0x94 => Instruction::F32Mul,
        0x95 => Instruction::F32Div,
        0x96 => Instruction::F32Min,
        0x97 => Instruction::F32Max,
        0x98 => Instruction::F32Copysign,

        // f64 arithmetic
        0x99 => Instruction::F64Abs,
        0x9A => Instruction::F64Neg,
        0x9B => Instruction::F64Ceil,
        0x9C => Instruction::F64Floor,
        0x9D => Instruction::F64Trunc,
        0x9E => Instruction::F64Nearest,
        0x9F => Instruction::F64Sqrt,
        0xA0 => Instruction::F64Add,
        0xA1 => Instruction::F64Sub,
        0xA2 => Instruction::F64Mul,
        0xA3 => Instruction::F64Div,
        0xA4 => Instruction::F64Min,
        0xA5 => Instruction::F64Max,
        0xA6 => Instruction::F64Copysign,

        // Conversions
        0xA7 => Instruction::I32WrapI64,
        0xA8 => Instruction::I32TruncF32S,
        0xA9 => Instruction::I32TruncF32U,
        0xAA => Instruction::I32TruncF64S,
        0xAB => Instruction::I32TruncF64U,
        0xAC => Instruction::I64ExtendI32S,
        0xAD => Instruction::I64ExtendI32U,
        0xAE => Instruction::I64TruncF32S,
        0xAF => Instruction::I64TruncF32U,
        0xB0 => Instruction::I64TruncF64S,
        0xB1 => Instruction::I64TruncF64U,
        0xB2 => Instruction::F32ConvertI32S,
        0xB3 => Instruction::F32ConvertI32U,
        0xB4 => Instruction::F32ConvertI64S,
        0xB5 => Instruction::F32ConvertI64U,
        0xB6 => Instruction::F32DemoteF64,
        0xB7 => Instruction::F64ConvertI32S,
        0xB8 => Instruction::F64ConvertI32U,
        0xB9 => Instruction::F64ConvertI64S,
        0xBA => Instruction::F64ConvertI64U,
        0xBB => Instruction::F64PromoteF32,
        0xBC => Instruction::I32ReinterpretF32,
        0xBD => Instruction::I64ReinterpretF64,
        0xBE => Instruction::F32ReinterpretI32,
        0xBF => Instruction::F64ReinterpretI64,

        // Sign-extension
        0xC0 => Instruction::I32Extend8S,
        0xC1 => Instruction::I32Extend16S,
        0xC2 => Instruction::I64Extend8S,
        0xC3 => Instruction::I64Extend16S,
        0xC4 => Instruction::I64Extend32S,

        // Reference instructions
        0xD0 => Instruction::RefNull(read_ref_type(r)?),
        0xD1 => Instruction::RefIsNull,
        0xD2 => Instruction::RefFunc(r.read_u32()?),

        // 0xFC prefix: saturating trunc + bulk memory + bulk table
        0xFC => {
            let sub = r.read_u32()?;
            match sub {
                0 => Instruction::I32TruncSatF32S,
                1 => Instruction::I32TruncSatF32U,
                2 => Instruction::I32TruncSatF64S,
                3 => Instruction::I32TruncSatF64U,
                4 => Instruction::I64TruncSatF32S,
                5 => Instruction::I64TruncSatF32U,
                6 => Instruction::I64TruncSatF64S,
                7 => Instruction::I64TruncSatF64U,
                8 => {
                    let data_idx = r.read_u32()?;
                    let mem_idx = r.read_byte()?;
                    if mem_idx != 0x00 {
                        return Err(DecodeError::new(off, "zero byte expected after memory.init"));
                    }
                    Instruction::MemoryInit { data_idx, mem_idx: 0 }
                }
                9 => Instruction::DataDrop(r.read_u32()?),
                10 => {
                    let dst = r.read_byte()?;
                    let src = r.read_byte()?;
                    if dst != 0x00 || src != 0x00 {
                        return Err(DecodeError::new(off, "zero bytes expected after memory.copy"));
                    }
                    Instruction::MemoryCopy { dst_mem: 0, src_mem: 0 }
                }
                11 => {
                    let mem_idx = r.read_byte()?;
                    if mem_idx != 0x00 {
                        return Err(DecodeError::new(off, "zero byte expected after memory.fill"));
                    }
                    Instruction::MemoryFill(0)
                }
                12 => {
                    let elem_idx = r.read_u32()?;
                    let table_idx = r.read_u32()?;
                    Instruction::TableInit { elem_idx, table_idx }
                }
                13 => Instruction::ElemDrop(r.read_u32()?),
                14 => {
                    let dst_table = r.read_u32()?;
                    let src_table = r.read_u32()?;
                    Instruction::TableCopy { dst_table, src_table }
                }
                15 => Instruction::TableGrow(r.read_u32()?),
                16 => Instruction::TableSize(r.read_u32()?),
                17 => Instruction::TableFill(r.read_u32()?),
                _ => {
                    return Err(DecodeError::new(
                        off,
                        format!("unknown 0xFC sub-opcode {sub}"),
                    ));
                }
            }
        }
        _ => return Err(DecodeError::new(off, format!("illegal opcode 0x{op:02x}"))),
    };
    Ok(inst)
}

fn parse_name_section(payload: &[u8]) -> Result<NameSection, DecodeError> {
    let mut r = BinaryReader::new(payload);
    let mut names = NameSection::default();
    while !r.is_eof() {
        let sub_id = r.read_byte()?;
        let sub_len = r.read_u32()? as usize;
        let mut sr = r.sub_reader(sub_len)?;
        match sub_id {
            0 => {
                names.module_name = Some(sr.read_name()?);
            }
            1 => {
                let n = read_count(&mut sr, "func name")?;
                for _ in 0..n {
                    let idx = sr.read_u32()?;
                    let nm = sr.read_name()?;
                    names.func_names.push((idx, nm));
                }
            }
            _ => {}
        }
    }
    Ok(names)
}
