//! Full WebAssembly 1.0 (+ bulk-memory, sign-ext, trunc-sat, multi-value, ref-types)
//! static module and polymorphic stack validator (Core Spec §3 & Appendix A).

use std::collections::HashSet;

use crate::error::ValidationError;
use crate::types::{
    BlockType, ConstExpr, DataMode, ElemMode, ExportDesc, FuncBody, ImportDesc, Instruction,
    Limits, MAX_MEMORY_PAGES, MemArg, RawModule, RefType, ValType,
};

fn err(msg: impl Into<String>) -> ValidationError {
    ValidationError::new(msg)
}

/// Validates a decoded [`RawModule`] according to the WebAssembly Core Specification.
pub fn validate_module(m: &RawModule) -> Result<(), ValidationError> {
    let mut num_funcs = 0u32;
    let mut num_tables = 0u32;
    let mut num_mems = 0u32;
    let mut num_imported_globals = 0u32;

    // 1. Validate imports
    for imp in &m.imports {
        match imp.desc {
            ImportDesc::Func(ti) => {
                if ti as usize >= m.types.len() {
                    return Err(err(format!("import function type index {ti} out of bounds")));
                }
                num_funcs += 1;
            }
            ImportDesc::Table(tt) => {
                validate_limits(tt.limits, u32::MAX, "table")?;
                num_tables += 1;
            }
            ImportDesc::Memory(mt) => {
                validate_limits(mt.limits, MAX_MEMORY_PAGES, "memory")?;
                num_mems += 1;
            }
            ImportDesc::Global(_) => {
                num_imported_globals += 1;
            }
        }
    }

    // 2. Validate local function type indices
    for &ti in &m.func_types {
        if ti as usize >= m.types.len() {
            return Err(err(format!("function type index {ti} out of bounds")));
        }
    }
    num_funcs += m.func_types.len() as u32;

    // 3. Validate local tables & memories (Wasm 1.0 allows at most 1 memory)
    for tt in &m.tables {
        validate_limits(tt.limits, u32::MAX, "table")?;
    }
    num_tables += m.tables.len() as u32;

    for mt in &m.memories {
        validate_limits(mt.limits, MAX_MEMORY_PAGES, "memory")?;
    }
    num_mems += m.memories.len() as u32;
    if num_mems > 1 {
        return Err(err(format!("multiple memories ({num_mems}) are not allowed in wasm 1.0")));
    }

    // Collect declared function references (functions referenced in globals, exports, or elements).
    let mut declared_funcs: HashSet<u32> = HashSet::new();
    for exp in &m.exports {
        if let ExportDesc::Func(fi) = exp.desc {
            declared_funcs.insert(fi);
        }
    }
    for g in &m.globals {
        for op in &g.init.ops {
            if let Instruction::RefFunc(fi) = *op {
                declared_funcs.insert(fi);
            }
        }
    }
    for el in &m.elements {
        for expr in &el.init {
            for op in &expr.ops {
                if let Instruction::RefFunc(fi) = *op {
                    declared_funcs.insert(fi);
                }
            }
        }
    }

    // 4. Validate globals (constant expressions can only reference imported immutable globals)
    for (gi, g) in m.globals.iter().enumerate() {
        validate_const_expr(m, &g.init, g.ty.val_type, num_imported_globals, num_funcs)
            .map_err(|e| err(format!("global {gi}: {e}")))?;
    }
    let num_globals = num_imported_globals + m.globals.len() as u32;

    // 5. Validate exports (unique names + valid indices)
    let mut seen_exports = HashSet::with_capacity(m.exports.len());
    for exp in &m.exports {
        if !seen_exports.insert(exp.name.as_str()) {
            return Err(err(format!("duplicate export name '{}'", exp.name)));
        }
        match exp.desc {
            ExportDesc::Func(i) if i >= num_funcs => {
                return Err(err(format!("export '{}' references unknown function {i}", exp.name)));
            }
            ExportDesc::Table(i) if i >= num_tables => {
                return Err(err(format!("export '{}' references unknown table {i}", exp.name)));
            }
            ExportDesc::Memory(i) if i >= num_mems => {
                return Err(err(format!("export '{}' references unknown memory {i}", exp.name)));
            }
            ExportDesc::Global(i) if i >= num_globals => {
                return Err(err(format!("export '{}' references unknown global {i}", exp.name)));
            }
            _ => {}
        }
    }

    // 6. Validate start function
    if let Some(start_idx) = m.start {
        let ft = m
            .func_type(start_idx)
            .ok_or_else(|| err(format!("start function index {start_idx} out of bounds")))?;
        if !ft.params.is_empty() || !ft.results.is_empty() {
            return Err(err("start function must have type [] -> []"));
        }
    }

    // 7. Validate element segments
    for (ei, el) in m.elements.iter().enumerate() {
        if let ElemMode::Active { table_idx, offset } = &el.mode {
            let tt = m
                .table_type(*table_idx)
                .ok_or_else(|| err(format!("element {ei}: unknown table {table_idx}")))?;
            if tt.elem_type != el.elem_type {
                return Err(err(format!("element {ei}: type mismatch with table {table_idx}")));
            }
            validate_const_expr(m, offset, ValType::I32, num_imported_globals, num_funcs)
                .map_err(|e| err(format!("element {ei} offset: {e}")))?;
        }
        for (ii, expr) in el.init.iter().enumerate() {
            validate_const_expr(m, expr, el.elem_type.to_val_type(), num_imported_globals, num_funcs)
                .map_err(|e| err(format!("element {ei} item {ii}: {e}")))?;
        }
    }

    // 8. Validate data segments
    for (di, seg) in m.data.iter().enumerate() {
        if let DataMode::Active { mem_idx, offset } = &seg.mode {
            if *mem_idx >= num_mems {
                return Err(err(format!("data {di}: unknown memory {mem_idx}")));
            }
            validate_const_expr(m, offset, ValType::I32, num_imported_globals, num_funcs)
                .map_err(|e| err(format!("data {di} offset: {e}")))?;
        }
    }

    // 9. Validate every function body
    let ctx = ModuleCtx {
        module: m,
        num_funcs,
        num_tables,
        num_mems,
        declared_funcs: &declared_funcs,
    };
    for (local_fi, (ti, body)) in m.func_types.iter().zip(&m.codes).enumerate() {
        let ft = &m.types[*ti as usize];
        validate_func_body(&ctx, ft.params.as_slice(), ft.results.as_slice(), body)
            .map_err(|e| err(format!("function {local_fi}: {e}")))?;
    }

    Ok(())
}

fn validate_limits(limits: Limits, upper_bound: u32, kind: &str) -> Result<(), ValidationError> {
    if limits.min > upper_bound {
        return Err(err(format!("{kind} minimum {} exceeds maximum allowed {upper_bound}", limits.min)));
    }
    if let Some(max) = limits.max {
        if max > upper_bound {
            return Err(err(format!("{kind} maximum {max} exceeds maximum allowed {upper_bound}")));
        }
        if limits.min > max {
            return Err(err(format!("{kind} minimum {} exceeds maximum {max}", limits.min)));
        }
    }
    Ok(())
}

fn validate_const_expr(
    m: &RawModule,
    expr: &ConstExpr,
    expected: ValType,
    num_imported_globals: u32,
    num_funcs: u32,
) -> Result<(), ValidationError> {
    if expr.ops.len() != 1 {
        return Err(err(format!(
            "constant expression must contain exactly 1 instruction, found {}",
            expr.ops.len()
        )));
    }
    let got = match &expr.ops[0] {
        Instruction::I32Const(_) => ValType::I32,
        Instruction::I64Const(_) => ValType::I64,
        Instruction::F32Const(_) => ValType::F32,
        Instruction::F64Const(_) => ValType::F64,
        Instruction::RefNull(rt) => rt.to_val_type(),
        Instruction::RefFunc(fi) => {
            if *fi >= num_funcs {
                return Err(err(format!("unknown function {fi} in const expr")));
            }
            ValType::FuncRef
        }
        Instruction::GlobalGet(gi) => {
            if *gi >= num_imported_globals {
                return Err(err(format!(
                    "global.get {gi} in constant expression must reference an imported global"
                )));
            }
            let gt = m
                .global_type(*gi)
                .ok_or_else(|| err(format!("unknown global {gi} in const expr")))?;
            if gt.mutable {
                return Err(err("constant expression required (cannot reference mutable global)"));
            }
            gt.val_type
        }
        other => return Err(err(format!("constant expression required, found {other:?}"))),
    };
    if got != expected {
        return Err(err(format!(
            "constant expression type mismatch: expected {}, got {}",
            expected.name(),
            got.name()
        )));
    }
    Ok(())
}

struct ModuleCtx<'a> {
    module: &'a RawModule,
    num_funcs: u32,
    num_tables: u32,
    num_mems: u32,
    declared_funcs: &'a HashSet<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StackTy {
    Known(ValType),
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CtrlKind {
    Func,
    Block,
    Loop,
    If,
    Else,
}

#[derive(Debug, Clone)]
struct CtrlFrame {
    kind: CtrlKind,
    start_types: Vec<ValType>,
    end_types: Vec<ValType>,
    height: usize,
    unreachable: bool,
}

impl CtrlFrame {
    fn label_types(&self) -> &[ValType] {
        if self.kind == CtrlKind::Loop {
            &self.start_types
        } else {
            &self.end_types
        }
    }
}

struct Validator<'a> {
    ctx: &'a ModuleCtx<'a>,
    locals: Vec<ValType>,
    vals: Vec<StackTy>,
    ctrls: Vec<CtrlFrame>,
}

impl<'a> Validator<'a> {
    fn new(ctx: &'a ModuleCtx<'a>, params: &[ValType], results: &[ValType], body: &FuncBody) -> Self {
        let mut locals = Vec::with_capacity(params.len());
        locals.extend_from_slice(params);
        for &(n, vt) in &body.locals {
            locals.resize(locals.len() + n as usize, vt);
        }
        let mut v = Self { ctx, locals, vals: Vec::with_capacity(32), ctrls: Vec::with_capacity(16) };
        v.push_ctrl(CtrlKind::Func, params.to_vec(), results.to_vec());
        v
    }

    fn push_val(&mut self, t: StackTy) {
        self.vals.push(t);
    }

    fn push_known(&mut self, vt: ValType) {
        self.vals.push(StackTy::Known(vt));
    }

    fn push_vals(&mut self, ts: &[ValType]) {
        for &t in ts {
            self.push_known(t);
        }
    }

    fn pop_val(&mut self) -> Result<StackTy, ValidationError> {
        let frame = self.ctrls.last().ok_or_else(|| err("control stack underflow"))?;
        if self.vals.len() == frame.height {
            if frame.unreachable {
                return Ok(StackTy::Unknown);
            }
            return Err(err("type mismatch: operand stack underflow"));
        }
        Ok(self.vals.pop().unwrap_or(StackTy::Unknown))
    }

    fn pop_expect(&mut self, expect: ValType) -> Result<StackTy, ValidationError> {
        let actual = self.pop_val()?;
        match actual {
            StackTy::Unknown => Ok(StackTy::Known(expect)),
            StackTy::Known(got) if got == expect => Ok(StackTy::Known(got)),
            StackTy::Known(got) => Err(err(format!(
                "type mismatch: expected {}, got {}",
                expect.name(),
                got.name()
            ))),
        }
    }

    fn pop_vals(&mut self, expect: &[ValType]) -> Result<(), ValidationError> {
        for &t in expect.iter().rev() {
            self.pop_expect(t)?;
        }
        Ok(())
    }

    fn push_ctrl(&mut self, kind: CtrlKind, start_types: Vec<ValType>, end_types: Vec<ValType>) {
        let height = self.vals.len();
        let frame = CtrlFrame { kind, start_types: start_types.clone(), end_types, height, unreachable: false };
        self.ctrls.push(frame);
        if kind != CtrlKind::Func {
            self.push_vals(&start_types);
        }
    }

    fn pop_ctrl(&mut self) -> Result<CtrlFrame, ValidationError> {
        let frame = self.ctrls.last().ok_or_else(|| err("control stack underflow"))?.clone();
        self.pop_vals(&frame.end_types)?;
        if self.vals.len() != frame.height {
            return Err(err(format!(
                "type mismatch: {} leftover values on stack at block end",
                self.vals.len() - frame.height
            )));
        }
        self.ctrls.pop();
        Ok(frame)
    }

    fn set_unreachable(&mut self) -> Result<(), ValidationError> {
        let frame = self.ctrls.last_mut().ok_or_else(|| err("control stack underflow"))?;
        self.vals.truncate(frame.height);
        frame.unreachable = true;
        Ok(())
    }

    fn label_types_at(&self, depth: u32) -> Result<Vec<ValType>, ValidationError> {
        let idx = self
            .ctrls
            .len()
            .checked_sub(1 + depth as usize)
            .ok_or_else(|| err(format!("unknown label depth {depth}")))?;
        Ok(self.ctrls[idx].label_types().to_vec())
    }

    fn block_sig(&self, bt: BlockType) -> Result<(Vec<ValType>, Vec<ValType>), ValidationError> {
        self.ctx
            .module
            .block_sig(bt)
            .ok_or_else(|| err(format!("invalid block type {bt:?}")))
    }

    fn check_mem(&self, mem_idx: u32, arg: MemArg, natural_align_log2: u32) -> Result<(), ValidationError> {
        if mem_idx >= self.ctx.num_mems {
            return Err(err(format!("unknown memory {mem_idx}")));
        }
        if arg.align > natural_align_log2 {
            return Err(err(format!(
                "alignment 2^{} must not be larger than natural alignment 2^{natural_align_log2}",
                arg.align
            )));
        }
        Ok(())
    }

    fn check_unop(&mut self, ty: ValType) -> Result<(), ValidationError> {
        self.pop_expect(ty)?;
        self.push_known(ty);
        Ok(())
    }

    fn check_binop(&mut self, ty: ValType) -> Result<(), ValidationError> {
        self.pop_expect(ty)?;
        self.pop_expect(ty)?;
        self.push_known(ty);
        Ok(())
    }

    fn check_relop(&mut self, ty: ValType) -> Result<(), ValidationError> {
        self.pop_expect(ty)?;
        self.pop_expect(ty)?;
        self.push_known(ValType::I32);
        Ok(())
    }

    fn check_cvtop(&mut self, from: ValType, to: ValType) -> Result<(), ValidationError> {
        self.pop_expect(from)?;
        self.push_known(to);
        Ok(())
    }

    fn check_load(&mut self, arg: MemArg, align: u32, res: ValType) -> Result<(), ValidationError> {
        self.check_mem(0, arg, align)?;
        self.pop_expect(ValType::I32)?;
        self.push_known(res);
        Ok(())
    }

    fn check_store(&mut self, arg: MemArg, align: u32, val: ValType) -> Result<(), ValidationError> {
        self.check_mem(0, arg, align)?;
        self.pop_expect(val)?;
        self.pop_expect(ValType::I32)?;
        Ok(())
    }

    fn step(&mut self, inst: &Instruction) -> Result<(), ValidationError> {
        use Instruction as I;
        use ValType::*;
        match inst {
            I::Unreachable => self.set_unreachable()?,
            I::Nop => {}
            I::Block(bt) => {
                let (p, r) = self.block_sig(*bt)?;
                self.pop_vals(&p)?;
                self.push_ctrl(CtrlKind::Block, p, r);
            }
            I::Loop(bt) => {
                let (p, r) = self.block_sig(*bt)?;
                self.pop_vals(&p)?;
                self.push_ctrl(CtrlKind::Loop, p, r);
            }
            I::If(bt) => {
                let (p, r) = self.block_sig(*bt)?;
                self.pop_expect(I32)?;
                self.pop_vals(&p)?;
                self.push_ctrl(CtrlKind::If, p, r);
            }
            I::Else => {
                let frame = self.pop_ctrl()?;
                if frame.kind != CtrlKind::If {
                    return Err(err("else without matching if"));
                }
                self.push_ctrl(CtrlKind::Else, frame.start_types, frame.end_types);
            }
            I::End => {
                let frame = self.pop_ctrl()?;
                // An `if` without `else` must have identical input and output types.
                if frame.kind == CtrlKind::If && frame.start_types != frame.end_types {
                    return Err(err("if without else must have matching param and result types"));
                }
                if frame.kind != CtrlKind::Func {
                    self.push_vals(&frame.end_types);
                }
            }
            I::Br(d) => {
                let lt = self.label_types_at(*d)?;
                self.pop_vals(&lt)?;
                self.set_unreachable()?;
            }
            I::BrIf(d) => {
                let lt = self.label_types_at(*d)?;
                self.pop_expect(I32)?;
                self.pop_vals(&lt)?;
                self.push_vals(&lt);
            }
            I::BrTable { targets, default } => {
                self.pop_expect(I32)?;
                let def_lt = self.label_types_at(*default)?;
                let arity = def_lt.len();
                for &t in targets {
                    let lt = self.label_types_at(t)?;
                    if lt.len() != arity {
                        return Err(err("br_table target label arity mismatch"));
                    }
                    // Verify targets agree with stack types
                    let saved = self.vals.clone();
                    self.pop_vals(&lt)?;
                    self.vals = saved;
                }
                self.pop_vals(&def_lt)?;
                self.set_unreachable()?;
            }
            I::Return => {
                let res = self.ctrls[0].end_types.clone();
                self.pop_vals(&res)?;
                self.set_unreachable()?;
            }
            I::Call(fi) => {
                let ft = self
                    .ctx
                    .module
                    .func_type(*fi)
                    .ok_or_else(|| err(format!("unknown function {fi}")))?;
                let params = ft.params.clone();
                let results = ft.results.clone();
                self.pop_vals(&params)?;
                self.push_vals(&results);
            }
            I::CallIndirect { type_idx, table_idx } => {
                let tt = self
                    .ctx
                    .module
                    .table_type(*table_idx)
                    .ok_or_else(|| err(format!("unknown table {table_idx}")))?;
                if tt.elem_type != RefType::FuncRef {
                    return Err(err("call_indirect table must have element type funcref"));
                }
                let ft = self
                    .ctx
                    .module
                    .types
                    .get(*type_idx as usize)
                    .ok_or_else(|| err(format!("unknown type {type_idx}")))?;
                let params = ft.params.clone();
                let results = ft.results.clone();
                self.pop_expect(I32)?;
                self.pop_vals(&params)?;
                self.push_vals(&results);
            }

            // References
            I::RefNull(rt) => self.push_known(rt.to_val_type()),
            I::RefIsNull => {
                match self.pop_val()? {
                    StackTy::Unknown => {}
                    StackTy::Known(vt) if vt.is_ref() => {}
                    StackTy::Known(vt) => {
                        return Err(err(format!("ref.is_null expects ref type, got {}", vt.name())));
                    }
                }
                self.push_known(I32);
            }
            I::RefFunc(fi) => {
                if *fi >= self.ctx.num_funcs {
                    return Err(err(format!("unknown function {fi}")));
                }
                if !self.ctx.declared_funcs.contains(fi) {
                    return Err(err(format!("undeclared function reference {fi}")));
                }
                self.push_known(FuncRef);
            }

            // Parametric
            I::Drop => {
                self.pop_val()?;
            }
            I::Select => {
                self.pop_expect(I32)?;
                let t1 = self.pop_val()?;
                let t2 = self.pop_val()?;
                match (t1, t2) {
                    (StackTy::Known(a), StackTy::Known(b)) => {
                        if !a.is_num() || !b.is_num() {
                            return Err(err("untyped select only permits numeric types"));
                        }
                        if a != b {
                            return Err(err(format!("select type mismatch: {} vs {}", a.name(), b.name())));
                        }
                        self.push_known(a);
                    }
                    (StackTy::Known(a), StackTy::Unknown) | (StackTy::Unknown, StackTy::Known(a)) => {
                        if !a.is_num() {
                            return Err(err("untyped select only permits numeric types"));
                        }
                        self.push_known(a);
                    }
                    (StackTy::Unknown, StackTy::Unknown) => self.push_val(StackTy::Unknown),
                }
            }
            I::SelectTyped(tys) => {
                if tys.len() != 1 {
                    return Err(err("typed select must specify exactly 1 type"));
                }
                let t = tys[0];
                self.pop_expect(I32)?;
                self.pop_expect(t)?;
                self.pop_expect(t)?;
                self.push_known(t);
            }

            // Variables
            I::LocalGet(i) => {
                let ty = *self
                    .locals
                    .get(*i as usize)
                    .ok_or_else(|| err(format!("unknown local {i}")))?;
                self.push_known(ty);
            }
            I::LocalSet(i) => {
                let ty = *self
                    .locals
                    .get(*i as usize)
                    .ok_or_else(|| err(format!("unknown local {i}")))?;
                self.pop_expect(ty)?;
            }
            I::LocalTee(i) => {
                let ty = *self
                    .locals
                    .get(*i as usize)
                    .ok_or_else(|| err(format!("unknown local {i}")))?;
                self.pop_expect(ty)?;
                self.push_known(ty);
            }
            I::GlobalGet(i) => {
                let gt = self
                    .ctx
                    .module
                    .global_type(*i)
                    .ok_or_else(|| err(format!("unknown global {i}")))?;
                self.push_known(gt.val_type);
            }
            I::GlobalSet(i) => {
                let gt = self
                    .ctx
                    .module
                    .global_type(*i)
                    .ok_or_else(|| err(format!("unknown global {i}")))?;
                if !gt.mutable {
                    return Err(err(format!("global {i} is immutable")));
                }
                self.pop_expect(gt.val_type)?;
            }

            // Tables
            I::TableGet(ti) => {
                let tt = self
                    .ctx
                    .module
                    .table_type(*ti)
                    .ok_or_else(|| err(format!("unknown table {ti}")))?;
                self.pop_expect(I32)?;
                self.push_known(tt.elem_type.to_val_type());
            }
            I::TableSet(ti) => {
                let tt = self
                    .ctx
                    .module
                    .table_type(*ti)
                    .ok_or_else(|| err(format!("unknown table {ti}")))?;
                self.pop_expect(tt.elem_type.to_val_type())?;
                self.pop_expect(I32)?;
            }
            I::TableInit { elem_idx, table_idx } => {
                let tt = self
                    .ctx
                    .module
                    .table_type(*table_idx)
                    .ok_or_else(|| err(format!("unknown table {table_idx}")))?;
                let el = self
                    .ctx
                    .module
                    .elements
                    .get(*elem_idx as usize)
                    .ok_or_else(|| err(format!("unknown elem {elem_idx}")))?;
                if tt.elem_type != el.elem_type {
                    return Err(err("table.init element type mismatch"));
                }
                self.pop_vals(&[I32, I32, I32])?;
            }
            I::ElemDrop(ei) => {
                if *ei as usize >= self.ctx.module.elements.len() {
                    return Err(err(format!("unknown elem {ei}")));
                }
            }
            I::TableCopy { dst_table, src_table } => {
                let d = self
                    .ctx
                    .module
                    .table_type(*dst_table)
                    .ok_or_else(|| err(format!("unknown table {dst_table}")))?;
                let s = self
                    .ctx
                    .module
                    .table_type(*src_table)
                    .ok_or_else(|| err(format!("unknown table {src_table}")))?;
                if d.elem_type != s.elem_type {
                    return Err(err("table.copy element type mismatch"));
                }
                self.pop_vals(&[I32, I32, I32])?;
            }
            I::TableGrow(ti) => {
                let tt = self
                    .ctx
                    .module
                    .table_type(*ti)
                    .ok_or_else(|| err(format!("unknown table {ti}")))?;
                self.pop_expect(I32)?;
                self.pop_expect(tt.elem_type.to_val_type())?;
                self.push_known(I32);
            }
            I::TableSize(ti) => {
                if *ti >= self.ctx.num_tables {
                    return Err(err(format!("unknown table {ti}")));
                }
                self.push_known(I32);
            }
            I::TableFill(ti) => {
                let tt = self
                    .ctx
                    .module
                    .table_type(*ti)
                    .ok_or_else(|| err(format!("unknown table {ti}")))?;
                self.pop_expect(I32)?;
                self.pop_expect(tt.elem_type.to_val_type())?;
                self.pop_expect(I32)?;
            }

            // Memory loads & stores
            I::I32Load(a) => self.check_load(*a, 2, I32)?,
            I::I64Load(a) => self.check_load(*a, 3, I64)?,
            I::F32Load(a) => self.check_load(*a, 2, F32)?,
            I::F64Load(a) => self.check_load(*a, 3, F64)?,
            I::I32Load8S(a) | I::I32Load8U(a) => self.check_load(*a, 0, I32)?,
            I::I32Load16S(a) | I::I32Load16U(a) => self.check_load(*a, 1, I32)?,
            I::I64Load8S(a) | I::I64Load8U(a) => self.check_load(*a, 0, I64)?,
            I::I64Load16S(a) | I::I64Load16U(a) => self.check_load(*a, 1, I64)?,
            I::I64Load32S(a) | I::I64Load32U(a) => self.check_load(*a, 2, I64)?,
            I::I32Store(a) => self.check_store(*a, 2, I32)?,
            I::I64Store(a) => self.check_store(*a, 3, I64)?,
            I::F32Store(a) => self.check_store(*a, 2, F32)?,
            I::F64Store(a) => self.check_store(*a, 3, F64)?,
            I::I32Store8(a) => self.check_store(*a, 0, I32)?,
            I::I32Store16(a) => self.check_store(*a, 1, I32)?,
            I::I64Store8(a) => self.check_store(*a, 0, I64)?,
            I::I64Store16(a) => self.check_store(*a, 1, I64)?,
            I::I64Store32(a) => self.check_store(*a, 2, I64)?,
            I::MemorySize(mi) => {
                if *mi >= self.ctx.num_mems {
                    return Err(err(format!("unknown memory {mi}")));
                }
                self.push_known(I32);
            }
            I::MemoryGrow(mi) => {
                if *mi >= self.ctx.num_mems {
                    return Err(err(format!("unknown memory {mi}")));
                }
                self.pop_expect(I32)?;
                self.push_known(I32);
            }
            I::MemoryInit { data_idx, mem_idx } => {
                if self.ctx.module.data_count.is_none() {
                    return Err(err("data count section required for memory.init"));
                }
                if *mem_idx >= self.ctx.num_mems {
                    return Err(err(format!("unknown memory {mem_idx}")));
                }
                if *data_idx as usize >= self.ctx.module.data.len() {
                    return Err(err(format!("unknown data segment {data_idx}")));
                }
                self.pop_vals(&[I32, I32, I32])?;
            }
            I::DataDrop(di) => {
                if self.ctx.module.data_count.is_none() {
                    return Err(err("data count section required for data.drop"));
                }
                if *di as usize >= self.ctx.module.data.len() {
                    return Err(err(format!("unknown data segment {di}")));
                }
            }
            I::MemoryCopy { dst_mem, src_mem } => {
                if *dst_mem >= self.ctx.num_mems || *src_mem >= self.ctx.num_mems {
                    return Err(err("unknown memory in memory.copy"));
                }
                self.pop_vals(&[I32, I32, I32])?;
            }
            I::MemoryFill(mi) => {
                if *mi >= self.ctx.num_mems {
                    return Err(err(format!("unknown memory {mi}")));
                }
                self.pop_vals(&[I32, I32, I32])?;
            }

            // Constants
            I::I32Const(_) => self.push_known(I32),
            I::I64Const(_) => self.push_known(I64),
            I::F32Const(_) => self.push_known(F32),
            I::F64Const(_) => self.push_known(F64),

            // Comparisons
            I::I32Eqz => self.check_cvtop(I32, I32)?,
            I::I32Eq | I::I32Ne | I::I32LtS | I::I32LtU | I::I32GtS | I::I32GtU
            | I::I32LeS | I::I32LeU | I::I32GeS | I::I32GeU => self.check_relop(I32)?,
            I::I64Eqz => self.check_cvtop(I64, I32)?,
            I::I64Eq | I::I64Ne | I::I64LtS | I::I64LtU | I::I64GtS | I::I64GtU
            | I::I64LeS | I::I64LeU | I::I64GeS | I::I64GeU => self.check_relop(I64)?,
            I::F32Eq | I::F32Ne | I::F32Lt | I::F32Gt | I::F32Le | I::F32Ge => self.check_relop(F32)?,
            I::F64Eq | I::F64Ne | I::F64Lt | I::F64Gt | I::F64Le | I::F64Ge => self.check_relop(F64)?,

            // Unary & binary numeric
            I::I32Clz | I::I32Ctz | I::I32Popcnt | I::I32Extend8S | I::I32Extend16S => self.check_unop(I32)?,
            I::I32Add | I::I32Sub | I::I32Mul | I::I32DivS | I::I32DivU | I::I32RemS | I::I32RemU
            | I::I32And | I::I32Or | I::I32Xor | I::I32Shl | I::I32ShrS | I::I32ShrU
            | I::I32Rotl | I::I32Rotr => self.check_binop(I32)?,
            I::I64Clz | I::I64Ctz | I::I64Popcnt | I::I64Extend8S | I::I64Extend16S | I::I64Extend32S => {
                self.check_unop(I64)?
            }
            I::I64Add | I::I64Sub | I::I64Mul | I::I64DivS | I::I64DivU | I::I64RemS | I::I64RemU
            | I::I64And | I::I64Or | I::I64Xor | I::I64Shl | I::I64ShrS | I::I64ShrU
            | I::I64Rotl | I::I64Rotr => self.check_binop(I64)?,
            I::F32Abs | I::F32Neg | I::F32Ceil | I::F32Floor | I::F32Trunc | I::F32Nearest | I::F32Sqrt => {
                self.check_unop(F32)?
            }
            I::F32Add | I::F32Sub | I::F32Mul | I::F32Div | I::F32Min | I::F32Max | I::F32Copysign => {
                self.check_binop(F32)?
            }
            I::F64Abs | I::F64Neg | I::F64Ceil | I::F64Floor | I::F64Trunc | I::F64Nearest | I::F64Sqrt => {
                self.check_unop(F64)?
            }
            I::F64Add | I::F64Sub | I::F64Mul | I::F64Div | I::F64Min | I::F64Max | I::F64Copysign => {
                self.check_binop(F64)?
            }

            // Conversions
            I::I32WrapI64 => self.check_cvtop(I64, I32)?,
            I::I32TruncF32S | I::I32TruncF32U | I::I32ReinterpretF32 | I::I32TruncSatF32S | I::I32TruncSatF32U => {
                self.check_cvtop(F32, I32)?
            }
            I::I32TruncF64S | I::I32TruncF64U | I::I32TruncSatF64S | I::I32TruncSatF64U => {
                self.check_cvtop(F64, I32)?
            }
            I::I64ExtendI32S | I::I64ExtendI32U => self.check_cvtop(I32, I64)?,
            I::I64TruncF32S | I::I64TruncF32U | I::I64TruncSatF32S | I::I64TruncSatF32U => {
                self.check_cvtop(F32, I64)?
            }
            I::I64TruncF64S | I::I64TruncF64U | I::I64ReinterpretF64 | I::I64TruncSatF64S | I::I64TruncSatF64U => {
                self.check_cvtop(F64, I64)?
            }
            I::F32ConvertI32S | I::F32ConvertI32U | I::F32ReinterpretI32 => self.check_cvtop(I32, F32)?,
            I::F32ConvertI64S | I::F32ConvertI64U => self.check_cvtop(I64, F32)?,
            I::F32DemoteF64 => self.check_cvtop(F64, F32)?,
            I::F64ConvertI32S | I::F64ConvertI32U => self.check_cvtop(I32, F64)?,
            I::F64ConvertI64S | I::F64ConvertI64U | I::F64ReinterpretI64 => self.check_cvtop(I64, F64)?,
            I::F64PromoteF32 => self.check_cvtop(F32, F64)?,
        }
        Ok(())
    }
}

fn validate_func_body(
    ctx: &ModuleCtx<'_>,
    params: &[ValType],
    results: &[ValType],
    body: &FuncBody,
) -> Result<(), ValidationError> {
    let mut v = Validator::new(ctx, params, results, body);
    for inst in &body.body {
        v.step(inst)?;
    }
    if !v.ctrls.is_empty() {
        return Err(err("unclosed control block at end of function"));
    }
    Ok(())
}
