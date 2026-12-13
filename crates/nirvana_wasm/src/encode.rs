//! Canonical WebAssembly binary encoder (`RawModule -> Vec<u8>`).

use crate::leb128::{write_i32, write_i64, write_name, write_u32};
use crate::types::{
    BlockType, ConstExpr, DataMode, ElemMode, ExportDesc, GlobalType, ImportDesc, Instruction,
    Limits, MemArg, RawModule, TableType,
};

/// Serializes a [`RawModule`] into standard WebAssembly 1.0 binary format bytes.
pub fn encode_module(m: &RawModule) -> Vec<u8> {
    let mut out = Vec::with_capacity(256);
    // Header: `\0asm` + version 1
    out.extend_from_slice(&[0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00]);

    // 1. Type section
    if !m.types.is_empty() {
        let mut sec = Vec::new();
        write_u32(&mut sec, m.types.len() as u32);
        for ft in &m.types {
            sec.push(0x60);
            write_u32(&mut sec, ft.params.len() as u32);
            for p in &ft.params {
                sec.push(p.to_byte());
            }
            write_u32(&mut sec, ft.results.len() as u32);
            for r in &ft.results {
                sec.push(r.to_byte());
            }
        }
        write_section(&mut out, 1, &sec);
    }

    // 2. Import section
    if !m.imports.is_empty() {
        let mut sec = Vec::new();
        write_u32(&mut sec, m.imports.len() as u32);
        for imp in &m.imports {
            write_name(&mut sec, &imp.module);
            write_name(&mut sec, &imp.name);
            match imp.desc {
                ImportDesc::Func(ti) => {
                    sec.push(0x00);
                    write_u32(&mut sec, ti);
                }
                ImportDesc::Table(tt) => {
                    sec.push(0x01);
                    write_table_type(&mut sec, tt);
                }
                ImportDesc::Memory(mt) => {
                    sec.push(0x02);
                    write_limits(&mut sec, mt.limits);
                }
                ImportDesc::Global(gt) => {
                    sec.push(0x03);
                    write_global_type(&mut sec, gt);
                }
            }
        }
        write_section(&mut out, 2, &sec);
    }

    // 3. Function section
    if !m.func_types.is_empty() {
        let mut sec = Vec::new();
        write_u32(&mut sec, m.func_types.len() as u32);
        for &ti in &m.func_types {
            write_u32(&mut sec, ti);
        }
        write_section(&mut out, 3, &sec);
    }

    // 4. Table section
    if !m.tables.is_empty() {
        let mut sec = Vec::new();
        write_u32(&mut sec, m.tables.len() as u32);
        for &tt in &m.tables {
            write_table_type(&mut sec, tt);
        }
        write_section(&mut out, 4, &sec);
    }

    // 5. Memory section
    if !m.memories.is_empty() {
        let mut sec = Vec::new();
        write_u32(&mut sec, m.memories.len() as u32);
        for mt in &m.memories {
            write_limits(&mut sec, mt.limits);
        }
        write_section(&mut out, 5, &sec);
    }

    // 6. Global section
    if !m.globals.is_empty() {
        let mut sec = Vec::new();
        write_u32(&mut sec, m.globals.len() as u32);
        for g in &m.globals {
            write_global_type(&mut sec, g.ty);
            write_const_expr(&mut sec, &g.init);
        }
        write_section(&mut out, 6, &sec);
    }

    // 7. Export section
    if !m.exports.is_empty() {
        let mut sec = Vec::new();
        write_u32(&mut sec, m.exports.len() as u32);
        for exp in &m.exports {
            write_name(&mut sec, &exp.name);
            match exp.desc {
                ExportDesc::Func(i) => {
                    sec.push(0x00);
                    write_u32(&mut sec, i);
                }
                ExportDesc::Table(i) => {
                    sec.push(0x01);
                    write_u32(&mut sec, i);
                }
                ExportDesc::Memory(i) => {
                    sec.push(0x02);
                    write_u32(&mut sec, i);
                }
                ExportDesc::Global(i) => {
                    sec.push(0x03);
                    write_u32(&mut sec, i);
                }
            }
        }
        write_section(&mut out, 7, &sec);
    }

    // 8. Start section
    if let Some(s) = m.start {
        let mut sec = Vec::new();
        write_u32(&mut sec, s);
        write_section(&mut out, 8, &sec);
    }

    // 9. Element section
    if !m.elements.is_empty() {
        let mut sec = Vec::new();
        write_u32(&mut sec, m.elements.len() as u32);
        for el in &m.elements {
            match &el.mode {
                ElemMode::Active { table_idx: 0, offset } => {
                    write_u32(&mut sec, 4);
                    write_const_expr(&mut sec, offset);
                    write_u32(&mut sec, el.init.len() as u32);
                    for expr in &el.init {
                        write_const_expr(&mut sec, expr);
                    }
                }
                ElemMode::Active { table_idx, offset } => {
                    write_u32(&mut sec, 6);
                    write_u32(&mut sec, *table_idx);
                    write_const_expr(&mut sec, offset);
                    sec.push(el.elem_type.to_byte());
                    write_u32(&mut sec, el.init.len() as u32);
                    for expr in &el.init {
                        write_const_expr(&mut sec, expr);
                    }
                }
                ElemMode::Passive => {
                    write_u32(&mut sec, 5);
                    sec.push(el.elem_type.to_byte());
                    write_u32(&mut sec, el.init.len() as u32);
                    for expr in &el.init {
                        write_const_expr(&mut sec, expr);
                    }
                }
                ElemMode::Declarative => {
                    write_u32(&mut sec, 7);
                    sec.push(el.elem_type.to_byte());
                    write_u32(&mut sec, el.init.len() as u32);
                    for expr in &el.init {
                        write_const_expr(&mut sec, expr);
                    }
                }
            }
        }
        write_section(&mut out, 9, &sec);
    }

    // 12. DataCount section (when present or required by bulk-memory ops)
    let needs_dc = m.data_count.is_some()
        || m.codes.iter().any(|c| {
            c.body.iter().any(|op| {
                matches!(op, Instruction::MemoryInit { .. } | Instruction::DataDrop(_))
            })
        });
    if needs_dc {
        let mut sec = Vec::new();
        write_u32(&mut sec, m.data_count.unwrap_or(m.data.len() as u32));
        write_section(&mut out, 12, &sec);
    }

    // 10. Code section
    if !m.codes.is_empty() {
        let mut sec = Vec::new();
        write_u32(&mut sec, m.codes.len() as u32);
        for fb in &m.codes {
            let mut body = Vec::new();
            write_u32(&mut body, fb.locals.len() as u32);
            for &(n, vt) in &fb.locals {
                write_u32(&mut body, n);
                body.push(vt.to_byte());
            }
            for inst in &fb.body {
                encode_instruction(&mut body, inst);
            }
            write_u32(&mut sec, body.len() as u32);
            sec.extend_from_slice(&body);
        }
        write_section(&mut out, 10, &sec);
    }

    // 11. Data section
    if !m.data.is_empty() {
        let mut sec = Vec::new();
        write_u32(&mut sec, m.data.len() as u32);
        for d in &m.data {
            match &d.mode {
                DataMode::Active { mem_idx: 0, offset } => {
                    write_u32(&mut sec, 0);
                    write_const_expr(&mut sec, offset);
                }
                DataMode::Passive => {
                    write_u32(&mut sec, 1);
                }
                DataMode::Active { mem_idx, offset } => {
                    write_u32(&mut sec, 2);
                    write_u32(&mut sec, *mem_idx);
                    write_const_expr(&mut sec, offset);
                }
            }
            write_u32(&mut sec, d.data.len() as u32);
            sec.extend_from_slice(&d.data);
        }
        write_section(&mut out, 11, &sec);
    }

    // Custom sections
    for cs in &m.custom_sections {
        let mut sec = Vec::new();
        write_name(&mut sec, &cs.name);
        sec.extend_from_slice(&cs.data);
        write_section(&mut out, 0, &sec);
    }

    out
}

fn write_section(out: &mut Vec<u8>, id: u8, payload: &[u8]) {
    out.push(id);
    write_u32(out, payload.len() as u32);
    out.extend_from_slice(payload);
}

fn write_limits(out: &mut Vec<u8>, l: Limits) {
    match l.max {
        None => {
            out.push(0x00);
            write_u32(out, l.min);
        }
        Some(max) => {
            out.push(0x01);
            write_u32(out, l.min);
            write_u32(out, max);
        }
    }
}

fn write_table_type(out: &mut Vec<u8>, tt: TableType) {
    out.push(tt.elem_type.to_byte());
    write_limits(out, tt.limits);
}

fn write_global_type(out: &mut Vec<u8>, gt: GlobalType) {
    out.push(gt.val_type.to_byte());
    out.push(u8::from(gt.mutable));
}

fn write_const_expr(out: &mut Vec<u8>, expr: &ConstExpr) {
    for op in &expr.ops {
        encode_instruction(out, op);
    }
    out.push(0x0B); // end
}

fn write_block_type(out: &mut Vec<u8>, bt: BlockType) {
    match bt {
        BlockType::Empty => out.push(0x40),
        BlockType::Value(vt) => out.push(vt.to_byte()),
        BlockType::TypeIndex(ti) => write_i64(out, ti as i64),
    }
}

fn write_memarg(out: &mut Vec<u8>, a: MemArg) {
    write_u32(out, a.align);
    write_u32(out, a.offset);
}

pub fn encode_instruction(out: &mut Vec<u8>, inst: &Instruction) {
    use Instruction as I;
    match inst {
        I::Unreachable => out.push(0x00),
        I::Nop => out.push(0x01),
        I::Block(bt) => {
            out.push(0x02);
            write_block_type(out, *bt);
        }
        I::Loop(bt) => {
            out.push(0x03);
            write_block_type(out, *bt);
        }
        I::If(bt) => {
            out.push(0x04);
            write_block_type(out, *bt);
        }
        I::Else => out.push(0x05),
        I::End => out.push(0x0B),
        I::Br(d) => {
            out.push(0x0C);
            write_u32(out, *d);
        }
        I::BrIf(d) => {
            out.push(0x0D);
            write_u32(out, *d);
        }
        I::BrTable { targets, default } => {
            out.push(0x0E);
            write_u32(out, targets.len() as u32);
            for &t in targets {
                write_u32(out, t);
            }
            write_u32(out, *default);
        }
        I::Return => out.push(0x0F),
        I::Call(f) => {
            out.push(0x10);
            write_u32(out, *f);
        }
        I::CallIndirect { type_idx, table_idx } => {
            out.push(0x11);
            write_u32(out, *type_idx);
            write_u32(out, *table_idx);
        }
        I::Drop => out.push(0x1A),
        I::Select => out.push(0x1B),
        I::SelectTyped(tys) => {
            out.push(0x1C);
            write_u32(out, tys.len() as u32);
            for t in tys {
                out.push(t.to_byte());
            }
        }
        I::LocalGet(i) => {
            out.push(0x20);
            write_u32(out, *i);
        }
        I::LocalSet(i) => {
            out.push(0x21);
            write_u32(out, *i);
        }
        I::LocalTee(i) => {
            out.push(0x22);
            write_u32(out, *i);
        }
        I::GlobalGet(i) => {
            out.push(0x23);
            write_u32(out, *i);
        }
        I::GlobalSet(i) => {
            out.push(0x24);
            write_u32(out, *i);
        }
        I::TableGet(i) => {
            out.push(0x25);
            write_u32(out, *i);
        }
        I::TableSet(i) => {
            out.push(0x26);
            write_u32(out, *i);
        }
        I::I32Load(a) => { out.push(0x28); write_memarg(out, *a); }
        I::I64Load(a) => { out.push(0x29); write_memarg(out, *a); }
        I::F32Load(a) => { out.push(0x2A); write_memarg(out, *a); }
        I::F64Load(a) => { out.push(0x2B); write_memarg(out, *a); }
        I::I32Load8S(a) => { out.push(0x2C); write_memarg(out, *a); }
        I::I32Load8U(a) => { out.push(0x2D); write_memarg(out, *a); }
        I::I32Load16S(a) => { out.push(0x2E); write_memarg(out, *a); }
        I::I32Load16U(a) => { out.push(0x2F); write_memarg(out, *a); }
        I::I64Load8S(a) => { out.push(0x30); write_memarg(out, *a); }
        I::I64Load8U(a) => { out.push(0x31); write_memarg(out, *a); }
        I::I64Load16S(a) => { out.push(0x32); write_memarg(out, *a); }
        I::I64Load16U(a) => { out.push(0x33); write_memarg(out, *a); }
        I::I64Load32S(a) => { out.push(0x34); write_memarg(out, *a); }
        I::I64Load32U(a) => { out.push(0x35); write_memarg(out, *a); }
        I::I32Store(a) => { out.push(0x36); write_memarg(out, *a); }
        I::I64Store(a) => { out.push(0x37); write_memarg(out, *a); }
        I::F32Store(a) => { out.push(0x38); write_memarg(out, *a); }
        I::F64Store(a) => { out.push(0x39); write_memarg(out, *a); }
        I::I32Store8(a) => { out.push(0x3A); write_memarg(out, *a); }
        I::I32Store16(a) => { out.push(0x3B); write_memarg(out, *a); }
        I::I64Store8(a) => { out.push(0x3C); write_memarg(out, *a); }
        I::I64Store16(a) => { out.push(0x3D); write_memarg(out, *a); }
        I::I64Store32(a) => { out.push(0x3E); write_memarg(out, *a); }
        I::MemorySize(_) => { out.push(0x3F); out.push(0x00); }
        I::MemoryGrow(_) => { out.push(0x40); out.push(0x00); }
        I::I32Const(v) => { out.push(0x41); write_i32(out, *v); }
        I::I64Const(v) => { out.push(0x42); write_i64(out, *v); }
        I::F32Const(v) => { out.push(0x43); out.extend_from_slice(&v.to_le_bytes()); }
        I::F64Const(v) => { out.push(0x44); out.extend_from_slice(&v.to_le_bytes()); }
        I::I32Eqz => out.push(0x45),
        I::I32Eq => out.push(0x46),
        I::I32Ne => out.push(0x47),
        I::I32LtS => out.push(0x48),
        I::I32LtU => out.push(0x49),
        I::I32GtS => out.push(0x4A),
        I::I32GtU => out.push(0x4B),
        I::I32LeS => out.push(0x4C),
        I::I32LeU => out.push(0x4D),
        I::I32GeS => out.push(0x4E),
        I::I32GeU => out.push(0x4F),
        I::I64Eqz => out.push(0x50),
        I::I64Eq => out.push(0x51),
        I::I64Ne => out.push(0x52),
        I::I64LtS => out.push(0x53),
        I::I64LtU => out.push(0x54),
        I::I64GtS => out.push(0x55),
        I::I64GtU => out.push(0x56),
        I::I64LeS => out.push(0x57),
        I::I64LeU => out.push(0x58),
        I::I64GeS => out.push(0x59),
        I::I64GeU => out.push(0x5A),
        I::F32Eq => out.push(0x5B),
        I::F32Ne => out.push(0x5C),
        I::F32Lt => out.push(0x5D),
        I::F32Gt => out.push(0x5E),
        I::F32Le => out.push(0x5F),
        I::F32Ge => out.push(0x60),
        I::F64Eq => out.push(0x61),
        I::F64Ne => out.push(0x62),
        I::F64Lt => out.push(0x63),
        I::F64Gt => out.push(0x64),
        I::F64Le => out.push(0x65),
        I::F64Ge => out.push(0x66),
        I::I32Clz => out.push(0x67),
        I::I32Ctz => out.push(0x68),
        I::I32Popcnt => out.push(0x69),
        I::I32Add => out.push(0x6A),
        I::I32Sub => out.push(0x6B),
        I::I32Mul => out.push(0x6C),
        I::I32DivS => out.push(0x6D),
        I::I32DivU => out.push(0x6E),
        I::I32RemS => out.push(0x6F),
        I::I32RemU => out.push(0x70),
        I::I32And => out.push(0x71),
        I::I32Or => out.push(0x72),
        I::I32Xor => out.push(0x73),
        I::I32Shl => out.push(0x74),
        I::I32ShrS => out.push(0x75),
        I::I32ShrU => out.push(0x76),
        I::I32Rotl => out.push(0x77),
        I::I32Rotr => out.push(0x78),
        I::I64Clz => out.push(0x79),
        I::I64Ctz => out.push(0x7A),
        I::I64Popcnt => out.push(0x7B),
        I::I64Add => out.push(0x7C),
        I::I64Sub => out.push(0x7D),
        I::I64Mul => out.push(0x7E),
        I::I64DivS => out.push(0x7F),
        I::I64DivU => out.push(0x80),
        I::I64RemS => out.push(0x81),
        I::I64RemU => out.push(0x82),
        I::I64And => out.push(0x83),
        I::I64Or => out.push(0x84),
        I::I64Xor => out.push(0x85),
        I::I64Shl => out.push(0x86),
        I::I64ShrS => out.push(0x87),
        I::I64ShrU => out.push(0x88),
        I::I64Rotl => out.push(0x89),
        I::I64Rotr => out.push(0x8A),
        I::F32Abs => out.push(0x8B),
        I::F32Neg => out.push(0x8C),
        I::F32Ceil => out.push(0x8D),
        I::F32Floor => out.push(0x8E),
        I::F32Trunc => out.push(0x8F),
        I::F32Nearest => out.push(0x90),
        I::F32Sqrt => out.push(0x91),
        I::F32Add => out.push(0x92),
        I::F32Sub => out.push(0x93),
        I::F32Mul => out.push(0x94),
        I::F32Div => out.push(0x95),
        I::F32Min => out.push(0x96),
        I::F32Max => out.push(0x97),
        I::F32Copysign => out.push(0x98),
        I::F64Abs => out.push(0x99),
        I::F64Neg => out.push(0x9A),
        I::F64Ceil => out.push(0x9B),
        I::F64Floor => out.push(0x9C),
        I::F64Trunc => out.push(0x9D),
        I::F64Nearest => out.push(0x9E),
        I::F64Sqrt => out.push(0x9F),
        I::F64Add => out.push(0xA0),
        I::F64Sub => out.push(0xA1),
        I::F64Mul => out.push(0xA2),
        I::F64Div => out.push(0xA3),
        I::F64Min => out.push(0xA4),
        I::F64Max => out.push(0xA5),
        I::F64Copysign => out.push(0xA6),
        I::I32WrapI64 => out.push(0xA7),
        I::I32TruncF32S => out.push(0xA8),
        I::I32TruncF32U => out.push(0xA9),
        I::I32TruncF64S => out.push(0xAA),
        I::I32TruncF64U => out.push(0xAB),
        I::I64ExtendI32S => out.push(0xAC),
        I::I64ExtendI32U => out.push(0xAD),
        I::I64TruncF32S => out.push(0xAE),
        I::I64TruncF32U => out.push(0xAF),
        I::I64TruncF64S => out.push(0xB0),
        I::I64TruncF64U => out.push(0xB1),
        I::F32ConvertI32S => out.push(0xB2),
        I::F32ConvertI32U => out.push(0xB3),
        I::F32ConvertI64S => out.push(0xB4),
        I::F32ConvertI64U => out.push(0xB5),
        I::F32DemoteF64 => out.push(0xB6),
        I::F64ConvertI32S => out.push(0xB7),
        I::F64ConvertI32U => out.push(0xB8),
        I::F64ConvertI64S => out.push(0xB9),
        I::F64ConvertI64U => out.push(0xBA),
        I::F64PromoteF32 => out.push(0xBB),
        I::I32ReinterpretF32 => out.push(0xBC),
        I::I64ReinterpretF64 => out.push(0xBD),
        I::F32ReinterpretI32 => out.push(0xBE),
        I::F64ReinterpretI64 => out.push(0xBF),
        I::I32Extend8S => out.push(0xC0),
        I::I32Extend16S => out.push(0xC1),
        I::I64Extend8S => out.push(0xC2),
        I::I64Extend16S => out.push(0xC3),
        I::I64Extend32S => out.push(0xC4),
        I::RefNull(rt) => { out.push(0xD0); out.push(rt.to_byte()); }
        I::RefIsNull => out.push(0xD1),
        I::RefFunc(fi) => { out.push(0xD2); write_u32(out, *fi); }
        I::I32TruncSatF32S => { out.push(0xFC); write_u32(out, 0); }
        I::I32TruncSatF32U => { out.push(0xFC); write_u32(out, 1); }
        I::I32TruncSatF64S => { out.push(0xFC); write_u32(out, 2); }
        I::I32TruncSatF64U => { out.push(0xFC); write_u32(out, 3); }
        I::I64TruncSatF32S => { out.push(0xFC); write_u32(out, 4); }
        I::I64TruncSatF32U => { out.push(0xFC); write_u32(out, 5); }
        I::I64TruncSatF64S => { out.push(0xFC); write_u32(out, 6); }
        I::I64TruncSatF64U => { out.push(0xFC); write_u32(out, 7); }
        I::MemoryInit { data_idx, .. } => {
            out.push(0xFC);
            write_u32(out, 8);
            write_u32(out, *data_idx);
            out.push(0x00);
        }
        I::DataDrop(di) => { out.push(0xFC); write_u32(out, 9); write_u32(out, *di); }
        I::MemoryCopy { .. } => { out.push(0xFC); write_u32(out, 10); out.push(0x00); out.push(0x00); }
        I::MemoryFill(_) => { out.push(0xFC); write_u32(out, 11); out.push(0x00); }
        I::TableInit { elem_idx, table_idx } => {
            out.push(0xFC);
            write_u32(out, 12);
            write_u32(out, *elem_idx);
            write_u32(out, *table_idx);
        }
        I::ElemDrop(ei) => { out.push(0xFC); write_u32(out, 13); write_u32(out, *ei); }
        I::TableCopy { dst_table, src_table } => {
            out.push(0xFC);
            write_u32(out, 14);
            write_u32(out, *dst_table);
            write_u32(out, *src_table);
        }
        I::TableGrow(ti) => { out.push(0xFC); write_u32(out, 15); write_u32(out, *ti); }
        I::TableSize(ti) => { out.push(0xFC); write_u32(out, 16); write_u32(out, *ti); }
        I::TableFill(ti) => { out.push(0xFC); write_u32(out, 17); write_u32(out, *ti); }
    }
}
