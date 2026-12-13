//! WebAssembly module disassembler (`RawModule -> readable WAT text`).

use std::fmt::Write as _;

use crate::types::{
    BlockType, ConstExpr, DataMode, ElemMode, ExportDesc, ImportDesc, Instruction, Limits, MemArg,
    RawModule, RefType,
};

/// Disassembles a decoded [`RawModule`] into human-readable WebAssembly Text (WAT).
pub fn disassemble(m: &RawModule) -> String {
    let mut out = String::from("(module\n");

    for (i, ft) in m.types.iter().enumerate() {
        let _ = write!(out, "  (type (;{i};) (func");
        if !ft.params.is_empty() {
            out.push_str(" (param");
            for p in &ft.params {
                let _ = write!(out, " {}", p.name());
            }
            out.push(')');
        }
        if !ft.results.is_empty() {
            out.push_str(" (result");
            for r in &ft.results {
                let _ = write!(out, " {}", r.name());
            }
            out.push(')');
        }
        out.push_str("))\n");
    }

    for imp in &m.imports {
        let _ = write!(out, "  (import {:?} {:?} ", imp.module, imp.name);
        match imp.desc {
            ImportDesc::Func(ti) => {
                let _ = write!(out, "(func (type {ti}))");
            }
            ImportDesc::Table(tt) => {
                let _ = write!(out, "(table {} {})", fmt_limits(tt.limits), fmt_reftype(tt.elem_type));
            }
            ImportDesc::Memory(mt) => {
                let _ = write!(out, "(memory {})", fmt_limits(mt.limits));
            }
            ImportDesc::Global(gt) => {
                if gt.mutable {
                    let _ = write!(out, "(global (mut {}))", gt.val_type.name());
                } else {
                    let _ = write!(out, "(global {})", gt.val_type.name());
                }
            }
        }
        out.push_str(")\n");
    }

    let imp_funcs = m.num_imported_funcs();
    for (i, (&ti, body)) in m.func_types.iter().zip(&m.codes).enumerate() {
        let fi = imp_funcs + i as u32;
        let _ = write!(out, "  (func (;{fi};) (type {ti})");
        if let Some(ft) = m.types.get(ti as usize) {
            if !ft.params.is_empty() {
                out.push_str(" (param");
                for p in &ft.params {
                    let _ = write!(out, " {}", p.name());
                }
                out.push(')');
            }
            if !ft.results.is_empty() {
                out.push_str(" (result");
                for r in &ft.results {
                    let _ = write!(out, " {}", r.name());
                }
                out.push(')');
            }
        }
        out.push('\n');
        for &(n, vt) in &body.locals {
            for _ in 0..n {
                let _ = writeln!(out, "    (local {})", vt.name());
            }
        }
        let mut indent = 2usize;
        for (idx, inst) in body.body.iter().enumerate() {
            let is_final_end = idx + 1 == body.body.len() && *inst == Instruction::End;
            if is_final_end {
                break;
            }
            if matches!(inst, Instruction::End | Instruction::Else) {
                indent = indent.saturating_sub(1);
            }
            for _ in 0..indent {
                out.push_str("  ");
            }
            fmt_inst(&mut out, inst);
            out.push('\n');
            if matches!(
                inst,
                Instruction::Block(_) | Instruction::Loop(_) | Instruction::If(_) | Instruction::Else
            ) {
                indent += 1;
            }
        }
        out.push_str("  )\n");
    }

    for (i, tt) in m.tables.iter().enumerate() {
        let _ = writeln!(out, "  (table (;{i};) {} {})", fmt_limits(tt.limits), fmt_reftype(tt.elem_type));
    }
    for (i, mt) in m.memories.iter().enumerate() {
        let _ = writeln!(out, "  (memory (;{i};) {})", fmt_limits(mt.limits));
    }
    for (i, g) in m.globals.iter().enumerate() {
        let ty_s = if g.ty.mutable {
            format!("(mut {})", g.ty.val_type.name())
        } else {
            g.ty.val_type.name().to_string()
        };
        let _ = writeln!(out, "  (global (;{i};) {ty_s} ({}))", fmt_const(&g.init));
    }
    for exp in &m.exports {
        let kind = match exp.desc {
            ExportDesc::Func(i) => format!("(func {i})"),
            ExportDesc::Table(i) => format!("(table {i})"),
            ExportDesc::Memory(i) => format!("(memory {i})"),
            ExportDesc::Global(i) => format!("(global {i})"),
        };
        let _ = writeln!(out, "  (export {:?} {kind})", exp.name);
    }
    if let Some(s) = m.start {
        let _ = writeln!(out, "  (start {s})");
    }
    for (i, el) in m.elements.iter().enumerate() {
        match &el.mode {
            ElemMode::Active { table_idx, offset } => {
                let _ = writeln!(
                    out,
                    "  (elem (;{i};) (table {table_idx}) ({}) {} items)",
                    fmt_const(offset),
                    el.init.len()
                );
            }
            ElemMode::Passive => {
                let _ = writeln!(out, "  (elem (;{i};) passive {} items)", el.init.len());
            }
            ElemMode::Declarative => {
                let _ = writeln!(out, "  (elem (;{i};) declare {} items)", el.init.len());
            }
        }
    }
    for (i, d) in m.data.iter().enumerate() {
        match &d.mode {
            DataMode::Active { mem_idx, offset } => {
                let _ = writeln!(
                    out,
                    "  (data (;{i};) (memory {mem_idx}) ({}) \"{} bytes\")",
                    fmt_const(offset),
                    d.data.len()
                );
            }
            DataMode::Passive => {
                let _ = writeln!(out, "  (data (;{i};) passive \"{} bytes\")", d.data.len());
            }
        }
    }

    out.push(')');
    out
}

fn fmt_limits(l: Limits) -> String {
    match l.max {
        Some(max) => format!("{} {max}", l.min),
        None => format!("{}", l.min),
    }
}

fn fmt_reftype(r: RefType) -> &'static str {
    match r {
        RefType::FuncRef => "funcref",
        RefType::ExternRef => "externref",
    }
}

fn fmt_const(c: &ConstExpr) -> String {
    let mut s = String::new();
    for (i, op) in c.ops.iter().enumerate() {
        if i > 0 {
            s.push(' ');
        }
        fmt_inst(&mut s, op);
    }
    s
}

fn fmt_bt(out: &mut String, bt: BlockType) {
    match bt {
        BlockType::Empty => {}
        BlockType::Value(vt) => {
            let _ = write!(out, " (result {})", vt.name());
        }
        BlockType::TypeIndex(ti) => {
            let _ = write!(out, " (type {ti})");
        }
    }
}

fn fmt_memarg(out: &mut String, a: MemArg) {
    if a.offset != 0 {
        let _ = write!(out, " offset={}", a.offset);
    }
    if a.align != 0 {
        let _ = write!(out, " align={}", 1u32 << a.align.min(31));
    }
}

fn fmt_inst(out: &mut String, inst: &Instruction) {
    use Instruction as I;
    match inst {
        I::Unreachable => out.push_str("unreachable"),
        I::Nop => out.push_str("nop"),
        I::Block(bt) => { out.push_str("block"); fmt_bt(out, *bt); }
        I::Loop(bt) => { out.push_str("loop"); fmt_bt(out, *bt); }
        I::If(bt) => { out.push_str("if"); fmt_bt(out, *bt); }
        I::Else => out.push_str("else"),
        I::End => out.push_str("end"),
        I::Br(d) => { let _ = write!(out, "br {d}"); }
        I::BrIf(d) => { let _ = write!(out, "br_if {d}"); }
        I::BrTable { targets, default } => {
            out.push_str("br_table");
            for t in targets {
                let _ = write!(out, " {t}");
            }
            let _ = write!(out, " {default}");
        }
        I::Return => out.push_str("return"),
        I::Call(f) => { let _ = write!(out, "call {f}"); }
        I::CallIndirect { type_idx, table_idx } => {
            let _ = write!(out, "call_indirect {table_idx} (type {type_idx})");
        }
        I::RefNull(rt) => { let _ = write!(out, "ref.null {}", fmt_reftype(*rt)); }
        I::RefIsNull => out.push_str("ref.is_null"),
        I::RefFunc(f) => { let _ = write!(out, "ref.func {f}"); }
        I::Drop => out.push_str("drop"),
        I::Select => out.push_str("select"),
        I::SelectTyped(tys) => {
            out.push_str("select");
            for t in tys {
                let _ = write!(out, " (result {})", t.name());
            }
        }
        I::LocalGet(i) => { let _ = write!(out, "local.get {i}"); }
        I::LocalSet(i) => { let _ = write!(out, "local.set {i}"); }
        I::LocalTee(i) => { let _ = write!(out, "local.tee {i}"); }
        I::GlobalGet(i) => { let _ = write!(out, "global.get {i}"); }
        I::GlobalSet(i) => { let _ = write!(out, "global.set {i}"); }
        I::TableGet(i) => { let _ = write!(out, "table.get {i}"); }
        I::TableSet(i) => { let _ = write!(out, "table.set {i}"); }
        I::TableInit { elem_idx, table_idx } => { let _ = write!(out, "table.init {table_idx} {elem_idx}"); }
        I::ElemDrop(i) => { let _ = write!(out, "elem.drop {i}"); }
        I::TableCopy { dst_table, src_table } => { let _ = write!(out, "table.copy {dst_table} {src_table}"); }
        I::TableGrow(i) => { let _ = write!(out, "table.grow {i}"); }
        I::TableSize(i) => { let _ = write!(out, "table.size {i}"); }
        I::TableFill(i) => { let _ = write!(out, "table.fill {i}"); }
        I::I32Load(a) => { out.push_str("i32.load"); fmt_memarg(out, *a); }
        I::I64Load(a) => { out.push_str("i64.load"); fmt_memarg(out, *a); }
        I::F32Load(a) => { out.push_str("f32.load"); fmt_memarg(out, *a); }
        I::F64Load(a) => { out.push_str("f64.load"); fmt_memarg(out, *a); }
        I::I32Load8S(a) => { out.push_str("i32.load8_s"); fmt_memarg(out, *a); }
        I::I32Load8U(a) => { out.push_str("i32.load8_u"); fmt_memarg(out, *a); }
        I::I32Load16S(a) => { out.push_str("i32.load16_s"); fmt_memarg(out, *a); }
        I::I32Load16U(a) => { out.push_str("i32.load16_u"); fmt_memarg(out, *a); }
        I::I64Load8S(a) => { out.push_str("i64.load8_s"); fmt_memarg(out, *a); }
        I::I64Load8U(a) => { out.push_str("i64.load8_u"); fmt_memarg(out, *a); }
        I::I64Load16S(a) => { out.push_str("i64.load16_s"); fmt_memarg(out, *a); }
        I::I64Load16U(a) => { out.push_str("i64.load16_u"); fmt_memarg(out, *a); }
        I::I64Load32S(a) => { out.push_str("i64.load32_s"); fmt_memarg(out, *a); }
        I::I64Load32U(a) => { out.push_str("i64.load32_u"); fmt_memarg(out, *a); }
        I::I32Store(a) => { out.push_str("i32.store"); fmt_memarg(out, *a); }
        I::I64Store(a) => { out.push_str("i64.store"); fmt_memarg(out, *a); }
        I::F32Store(a) => { out.push_str("f32.store"); fmt_memarg(out, *a); }
        I::F64Store(a) => { out.push_str("f64.store"); fmt_memarg(out, *a); }
        I::I32Store8(a) => { out.push_str("i32.store8"); fmt_memarg(out, *a); }
        I::I32Store16(a) => { out.push_str("i32.store16"); fmt_memarg(out, *a); }
        I::I64Store8(a) => { out.push_str("i64.store8"); fmt_memarg(out, *a); }
        I::I64Store16(a) => { out.push_str("i64.store16"); fmt_memarg(out, *a); }
        I::I64Store32(a) => { out.push_str("i64.store32"); fmt_memarg(out, *a); }
        I::MemorySize(_) => out.push_str("memory.size"),
        I::MemoryGrow(_) => out.push_str("memory.grow"),
        I::MemoryInit { data_idx, .. } => { let _ = write!(out, "memory.init {data_idx}"); }
        I::DataDrop(i) => { let _ = write!(out, "data.drop {i}"); }
        I::MemoryCopy { .. } => out.push_str("memory.copy"),
        I::MemoryFill(_) => out.push_str("memory.fill"),
        I::I32Const(v) => { let _ = write!(out, "i32.const {v}"); }
        I::I64Const(v) => { let _ = write!(out, "i64.const {v}"); }
        I::F32Const(v) => { let _ = write!(out, "f32.const {v:?}"); }
        I::F64Const(v) => { let _ = write!(out, "f64.const {v:?}"); }
        other => {
            let name = format!("{other:?}");
            out.push_str(&name.to_ascii_lowercase());
        }
    }
}
