//! WebAssembly Text Format (WAT) parser & assembler (`&str -> RawModule / Vec<u8>`).
//!
//! Supports standard S-expression syntax: `;;` line comments, `(; ... ;)` nested block
//! comments, `(type)`, `(import)`, `(func)` with inline `(export "...")`, named `$ids`
//! for types/funcs/globals/locals/labels, `(memory)`, `(table)`, `(global)`, `(elem)`,
//! `(data)`, `(start)`, both flat and folded instructions, and `offset=`/`align=` memargs.

use std::collections::HashMap;

use crate::error::WasmError;
use crate::types::{
    BlockType, ConstExpr, DataMode, DataSegment, ElemMode, ElemSegment, Export, ExportDesc,
    FuncBody, FuncType, GlobalDef, GlobalType, Import, ImportDesc, Instruction, Limits, MemArg,
    MemType, RawModule, RefType, TableType, ValType,
};

#[derive(Debug, Clone)]
enum SExpr {
    Atom(String),
    Str(Vec<u8>),
    List(Vec<SExpr>),
}

/// Parses WebAssembly Text Format (`wat`) into a [`RawModule`].
pub fn parse_wat(src: &str) -> Result<RawModule, WasmError> {
    let tokens = tokenize(src)?;
    let mut pos = 0usize;
    let root = parse_sexpr(&tokens, &mut pos)?;
    if pos != tokens.len() {
        return Err(WasmError::Wat("unexpected trailing tokens after module".into()));
    }
    compile_module_sexpr(&root)
}

/// Parses WAT and encodes it directly to standard WebAssembly binary bytes.
pub fn wat2wasm(src: &str) -> Result<Vec<u8>, WasmError> {
    let raw = parse_wat(src)?;
    Ok(crate::encode::encode_module(&raw))
}

#[derive(Debug, Clone)]
enum Tok {
    LParen,
    RParen,
    Atom(String),
    Str(Vec<u8>),
}

fn tokenize(src: &str) -> Result<Vec<Tok>, WasmError> {
    let b = src.as_bytes();
    let mut i = 0usize;
    let mut out = Vec::new();
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Line comment `;; ...`
        if c == b';' && i + 1 < b.len() && b[i + 1] == b';' {
            i += 2;
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Nested block comment `(; ... ;)`
        if c == b'(' && i + 1 < b.len() && b[i + 1] == b';' {
            i += 2;
            let mut depth = 1u32;
            while i < b.len() && depth > 0 {
                if b[i] == b'(' && i + 1 < b.len() && b[i + 1] == b';' {
                    depth += 1;
                    i += 2;
                } else if b[i] == b';' && i + 1 < b.len() && b[i + 1] == b')' {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            if depth != 0 {
                return Err(WasmError::Wat("unterminated block comment".into()));
            }
            continue;
        }
        if c == b'(' {
            out.push(Tok::LParen);
            i += 1;
            continue;
        }
        if c == b')' {
            out.push(Tok::RParen);
            i += 1;
            continue;
        }
        if c == b'"' {
            i += 1;
            let mut s = Vec::new();
            while i < b.len() && b[i] != b'"' {
                if b[i] == b'\\' {
                    i += 1;
                    if i >= b.len() {
                        return Err(WasmError::Wat("unterminated string escape".into()));
                    }
                    match b[i] {
                        b't' => { s.push(b'\t'); i += 1; }
                        b'n' => { s.push(b'\n'); i += 1; }
                        b'r' => { s.push(b'\r'); i += 1; }
                        b'"' => { s.push(b'"'); i += 1; }
                        b'\'' => { s.push(b'\''); i += 1; }
                        b'\\' => { s.push(b'\\'); i += 1; }
                        h1 if h1.is_ascii_hexdigit() && i + 1 < b.len() && b[i + 1].is_ascii_hexdigit() => {
                            let hex = std::str::from_utf8(&b[i..i + 2]).unwrap_or("00");
                            let val = u8::from_str_radix(hex, 16)
                                .map_err(|_| WasmError::Wat("invalid hex escape".into()))?;
                            s.push(val);
                            i += 2;
                        }
                        other => {
                            return Err(WasmError::Wat(format!("unknown string escape \\{}", other as char)));
                        }
                    }
                } else {
                    s.push(b[i]);
                    i += 1;
                }
            }
            if i >= b.len() {
                return Err(WasmError::Wat("unterminated string literal".into()));
            }
            i += 1;
            out.push(Tok::Str(s));
            continue;
        }
        let start = i;
        while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'(' && b[i] != b')' && b[i] != b'"' && b[i] != b';' {
            i += 1;
        }
        if i == start {
            // A lone `;` (not `;;` or `;)`) starts nothing: stop instead of looping on it.
            return Err(WasmError::Wat(format!("unexpected character `{}`", c as char)));
        }
        let atom = std::str::from_utf8(&b[start..i])
            .map_err(|_| WasmError::Wat("invalid utf-8 in atom".into()))?;
        out.push(Tok::Atom(atom.to_string()));
    }
    Ok(out)
}

fn parse_sexpr(tokens: &[Tok], pos: &mut usize) -> Result<SExpr, WasmError> {
    let tok = tokens
        .get(*pos)
        .ok_or_else(|| WasmError::Wat("unexpected end of input".into()))?;
    match tok {
        Tok::LParen => {
            *pos += 1;
            let mut items = Vec::new();
            while *pos < tokens.len() {
                if matches!(tokens[*pos], Tok::RParen) {
                    *pos += 1;
                    return Ok(SExpr::List(items));
                }
                items.push(parse_sexpr(tokens, pos)?);
            }
            Err(WasmError::Wat("unclosed '('".into()))
        }
        Tok::RParen => Err(WasmError::Wat("unexpected ')'".into())),
        Tok::Atom(s) => {
            *pos += 1;
            Ok(SExpr::Atom(s.clone()))
        }
        Tok::Str(bytes) => {
            *pos += 1;
            Ok(SExpr::Str(bytes.clone()))
        }
    }
}

fn as_atom(e: &SExpr) -> Option<&str> {
    match e {
        SExpr::Atom(s) => Some(s.as_str()),
        _ => None,
    }
}

fn as_str(e: &SExpr) -> Result<String, WasmError> {
    match e {
        SExpr::Str(b) => String::from_utf8(b.clone())
            .map_err(|_| WasmError::Wat("string is not valid UTF-8".into())),
        _ => Err(WasmError::Wat("expected string literal".into())),
    }
}

fn as_bytes(e: &SExpr) -> Result<&[u8], WasmError> {
    match e {
        SExpr::Str(b) => Ok(b.as_slice()),
        _ => Err(WasmError::Wat("expected byte string literal".into())),
    }
}

fn as_list(e: &SExpr) -> Option<&[SExpr]> {
    match e {
        SExpr::List(v) => Some(v.as_slice()),
        _ => None,
    }
}

fn parse_val_type(s: &str) -> Result<ValType, WasmError> {
    match s {
        "i32" => Ok(ValType::I32),
        "i64" => Ok(ValType::I64),
        "f32" => Ok(ValType::F32),
        "f64" => Ok(ValType::F64),
        "funcref" => Ok(ValType::FuncRef),
        "externref" => Ok(ValType::ExternRef),
        _ => Err(WasmError::Wat(format!("unknown valtype '{s}'"))),
    }
}

fn parse_ref_type(s: &str) -> Result<RefType, WasmError> {
    match s {
        "funcref" | "func" => Ok(RefType::FuncRef),
        "externref" | "extern" => Ok(RefType::ExternRef),
        _ => Err(WasmError::Wat(format!("unknown reftype '{s}'"))),
    }
}

fn parse_u32_lit(s: &str) -> Result<u32, WasmError> {
    let clean = s.replace('_', "");
    if let Some(hex) = clean.strip_prefix("0x").or_else(|| clean.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16).map_err(|_| WasmError::Wat(format!("invalid u32 '{s}'")))
    } else {
        clean.parse::<u32>().map_err(|_| WasmError::Wat(format!("invalid u32 '{s}'")))
    }
}

fn parse_i32_lit(s: &str) -> Result<i32, WasmError> {
    let clean = s.replace('_', "");
    if let Some(rest) = clean.strip_prefix("-0x").or_else(|| clean.strip_prefix("-0X")) {
        let mag = u32::from_str_radix(rest, 16).map_err(|_| WasmError::Wat(format!("invalid i32 '{s}'")))?;
        Ok(mag.wrapping_neg() as i32)
    } else if let Some(rest) = clean.strip_prefix("0x").or_else(|| clean.strip_prefix("0X")) {
        let mag = u32::from_str_radix(rest, 16).map_err(|_| WasmError::Wat(format!("invalid i32 '{s}'")))?;
        Ok(mag as i32)
    } else if let Ok(v) = clean.parse::<i32>() {
        Ok(v)
    } else if let Ok(u) = clean.parse::<u32>() {
        Ok(u as i32)
    } else {
        Err(WasmError::Wat(format!("invalid i32 '{s}'")))
    }
}

fn parse_i64_lit(s: &str) -> Result<i64, WasmError> {
    let clean = s.replace('_', "");
    if let Some(rest) = clean.strip_prefix("-0x").or_else(|| clean.strip_prefix("-0X")) {
        let mag = u64::from_str_radix(rest, 16).map_err(|_| WasmError::Wat(format!("invalid i64 '{s}'")))?;
        Ok(mag.wrapping_neg() as i64)
    } else if let Some(rest) = clean.strip_prefix("0x").or_else(|| clean.strip_prefix("0X")) {
        let mag = u64::from_str_radix(rest, 16).map_err(|_| WasmError::Wat(format!("invalid i64 '{s}'")))?;
        Ok(mag as i64)
    } else if let Ok(v) = clean.parse::<i64>() {
        Ok(v)
    } else if let Ok(u) = clean.parse::<u64>() {
        Ok(u as i64)
    } else {
        Err(WasmError::Wat(format!("invalid i64 '{s}'")))
    }
}

fn parse_f32_lit(s: &str) -> Result<f32, WasmError> {
    match s {
        "nan" | "+nan" => Ok(f32::NAN),
        "-nan" => Ok(-f32::NAN),
        "inf" | "+inf" => Ok(f32::INFINITY),
        "-inf" => Ok(f32::NEG_INFINITY),
        _ => s.replace('_', "").parse::<f32>().map_err(|_| WasmError::Wat(format!("invalid f32 '{s}'"))),
    }
}

fn parse_f64_lit(s: &str) -> Result<f64, WasmError> {
    match s {
        "nan" | "+nan" => Ok(f64::NAN),
        "-nan" => Ok(-f64::NAN),
        "inf" | "+inf" => Ok(f64::INFINITY),
        "-inf" => Ok(f64::NEG_INFINITY),
        _ => s.replace('_', "").parse::<f64>().map_err(|_| WasmError::Wat(format!("invalid f64 '{s}'"))),
    }
}

#[derive(Default)]
struct Env {
    raw: RawModule,
    type_names: HashMap<String, u32>,
    func_names: HashMap<String, u32>,
    global_names: HashMap<String, u32>,
    table_names: HashMap<String, u32>,
    mem_names: HashMap<String, u32>,
}

impl Env {
    fn intern_type(&mut self, ft: FuncType) -> u32 {
        if let Some(idx) = self.raw.types.iter().position(|t| *t == ft) {
            return idx as u32;
        }
        let idx = self.raw.types.len() as u32;
        self.raw.types.push(ft);
        idx
    }

    fn resolve_idx(map: &HashMap<String, u32>, tok: &str, kind: &str) -> Result<u32, WasmError> {
        if tok.starts_with('$') {
            map.get(tok)
                .copied()
                .ok_or_else(|| WasmError::Wat(format!("unknown {kind} '{tok}'")))
        } else {
            parse_u32_lit(tok)
        }
    }
}

struct PendingFunc<'a> {
    type_idx: u32,
    param_names: HashMap<String, u32>,
    param_count: u32,
    body_items: &'a [SExpr],
}

fn compile_module_sexpr(root: &SExpr) -> Result<RawModule, WasmError> {
    let items = as_list(root).ok_or_else(|| WasmError::Wat("expected (module ...)".into()))?;
    if items.first().and_then(as_atom) != Some("module") {
        return Err(WasmError::Wat("top-level form must be (module ...)".into()));
    }
    let mut start_idx = 1;
    if items.get(start_idx).and_then(as_atom).is_some_and(|s| s.starts_with('$')) {
        start_idx += 1;
    }

    let mut env = Env::default();
    let mut pending_funcs: Vec<PendingFunc<'_>> = Vec::new();
    let mut deferred_sections: Vec<&[SExpr]> = Vec::new();

    // Pass 1: types and imports (imports must precede defined items in index spaces)
    let mut next_func_idx = 0u32;
    let mut next_global_idx = 0u32;
    let mut next_table_idx = 0u32;
    let mut next_mem_idx = 0u32;

    for item in &items[start_idx..] {
        let list = as_list(item).ok_or_else(|| WasmError::Wat("expected module field list".into()))?;
        let head = list.first().and_then(as_atom).unwrap_or("");
        if head == "type" {
            let mut k = 1;
            let name = list.get(k).and_then(as_atom).filter(|s| s.starts_with('$')).map(|s| {
                k += 1;
                s.to_string()
            });
            let func_spec = list
                .get(k)
                .and_then(as_list)
                .filter(|l| l.first().and_then(as_atom) == Some("func"))
                .ok_or_else(|| WasmError::Wat("expected (func ...) inside (type ...)".into()))?;
            let (ft, _) = parse_func_sig(&func_spec[1..])?;
            let idx = env.raw.types.len() as u32;
            env.raw.types.push(ft);
            if let Some(n) = name {
                env.type_names.insert(n, idx);
            }
        }
    }

    for item in &items[start_idx..] {
        let list = as_list(item).ok_or_else(|| WasmError::Wat("expected module field list".into()))?;
        let head = list.first().and_then(as_atom).unwrap_or("");
        if head == "import" {
            let mod_name = as_str(list.get(1).ok_or_else(|| WasmError::Wat("missing import module".into()))?)?;
            let field_name = as_str(list.get(2).ok_or_else(|| WasmError::Wat("missing import name".into()))?)?;
            let desc_list = list
                .get(3)
                .and_then(as_list)
                .ok_or_else(|| WasmError::Wat("missing import descriptor".into()))?;
            let dhead = desc_list.first().and_then(as_atom).unwrap_or("");
            let mut k = 1;
            let id = desc_list.get(k).and_then(as_atom).filter(|s| s.starts_with('$')).map(|s| {
                k += 1;
                s.to_string()
            });
            let desc = match dhead {
                "func" => {
                    let ti = parse_type_use(&mut env, &desc_list[k..])?.0;
                    if let Some(n) = id {
                        env.func_names.insert(n, next_func_idx);
                    }
                    next_func_idx += 1;
                    ImportDesc::Func(ti)
                }
                "memory" => {
                    let limits = parse_limits_sexpr(&desc_list[k..])?;
                    if let Some(n) = id {
                        env.mem_names.insert(n, next_mem_idx);
                    }
                    next_mem_idx += 1;
                    ImportDesc::Memory(MemType { limits })
                }
                "table" => {
                    let tt = parse_table_type_sexpr(&desc_list[k..])?;
                    if let Some(n) = id {
                        env.table_names.insert(n, next_table_idx);
                    }
                    next_table_idx += 1;
                    ImportDesc::Table(tt)
                }
                "global" => {
                    let gt = parse_global_type_sexpr(
                        desc_list.get(k).ok_or_else(|| WasmError::Wat("missing global type".into()))?,
                    )?;
                    if let Some(n) = id {
                        env.global_names.insert(n, next_global_idx);
                    }
                    next_global_idx += 1;
                    ImportDesc::Global(gt)
                }
                _ => return Err(WasmError::Wat(format!("unknown import descriptor '{dhead}'"))),
            };
            env.raw.imports.push(Import { module: mod_name, name: field_name, desc });
        }
    }

    // Pass 2: register defined funcs, globals, tables, memories (so forward references work)
    for item in &items[start_idx..] {
        let list = as_list(item).ok_or_else(|| WasmError::Wat("expected module field list".into()))?;
        let head = list.first().and_then(as_atom).unwrap_or("");
        match head {
            "type" | "import" => {}
            "func" => {
                let mut k = 1;
                if let Some(id) = list.get(k).and_then(as_atom).filter(|s| s.starts_with('$')) {
                    env.func_names.insert(id.to_string(), next_func_idx);
                    k += 1;
                }
                while let Some(sub) = list.get(k).and_then(as_list) {
                    if sub.first().and_then(as_atom) == Some("export") {
                        let exp_name = as_str(sub.get(1).ok_or_else(|| WasmError::Wat("missing export name".into()))?)?;
                        env.raw.exports.push(Export { name: exp_name, desc: ExportDesc::Func(next_func_idx) });
                        k += 1;
                    } else {
                        break;
                    }
                }
                let (type_idx, param_names, consumed) = parse_type_use(&mut env, &list[k..])?;
                let param_count = env.raw.types[type_idx as usize].params.len() as u32;
                env.raw.func_types.push(type_idx);
                pending_funcs.push(PendingFunc {
                    type_idx,
                    param_names,
                    param_count,
                    body_items: &list[k + consumed..],
                });
                next_func_idx += 1;
            }
            "memory" => {
                let mut k = 1;
                if let Some(id) = list.get(k).and_then(as_atom).filter(|s| s.starts_with('$')) {
                    env.mem_names.insert(id.to_string(), next_mem_idx);
                    k += 1;
                }
                while let Some(sub) = list.get(k).and_then(as_list) {
                    if sub.first().and_then(as_atom) == Some("export") {
                        let exp_name = as_str(sub.get(1).ok_or_else(|| WasmError::Wat("missing export name".into()))?)?;
                        env.raw.exports.push(Export { name: exp_name, desc: ExportDesc::Memory(next_mem_idx) });
                        k += 1;
                    } else {
                        break;
                    }
                }
                let limits = parse_limits_sexpr(&list[k..])?;
                env.raw.memories.push(MemType { limits });
                next_mem_idx += 1;
            }
            "table" => {
                let mut k = 1;
                if let Some(id) = list.get(k).and_then(as_atom).filter(|s| s.starts_with('$')) {
                    env.table_names.insert(id.to_string(), next_table_idx);
                    k += 1;
                }
                while let Some(sub) = list.get(k).and_then(as_list) {
                    if sub.first().and_then(as_atom) == Some("export") {
                        let exp_name = as_str(sub.get(1).ok_or_else(|| WasmError::Wat("missing export name".into()))?)?;
                        env.raw.exports.push(Export { name: exp_name, desc: ExportDesc::Table(next_table_idx) });
                        k += 1;
                    } else {
                        break;
                    }
                }
                let tt = parse_table_type_sexpr(&list[k..])?;
                env.raw.tables.push(tt);
                next_table_idx += 1;
            }
            "global" => {
                let mut k = 1;
                if let Some(id) = list.get(k).and_then(as_atom).filter(|s| s.starts_with('$')) {
                    env.global_names.insert(id.to_string(), next_global_idx);
                    k += 1;
                }
                while let Some(sub) = list.get(k).and_then(as_list) {
                    if sub.first().and_then(as_atom) == Some("export") {
                        let exp_name = as_str(sub.get(1).ok_or_else(|| WasmError::Wat("missing export name".into()))?)?;
                        env.raw.exports.push(Export { name: exp_name, desc: ExportDesc::Global(next_global_idx) });
                        k += 1;
                    } else {
                        break;
                    }
                }
                deferred_sections.push(list);
                let _ = k;
                next_global_idx += 1;
            }
            "export" | "start" | "data" | "elem" => deferred_sections.push(list),
            other => return Err(WasmError::Wat(format!("unknown module field '{other}'"))),
        }
    }

    // Pass 3: deferred globals, exports, start, data, elem
    for list in deferred_sections {
        let head = list[0].as_atom_str();
        match head {
            "global" => {
                let mut k = 1;
                if list.get(k).and_then(as_atom).is_some_and(|s| s.starts_with('$')) {
                    k += 1;
                }
                while list.get(k).and_then(as_list).is_some_and(|s| s.first().and_then(as_atom) == Some("export")) {
                    k += 1;
                }
                let ty = parse_global_type_sexpr(
                    list.get(k).ok_or_else(|| WasmError::Wat("missing global type".into()))?,
                )?;
                let init = parse_const_expr_sexpr(&env, &list[k + 1..])?;
                env.raw.globals.push(GlobalDef { ty, init });
            }
            "export" => {
                let name = as_str(list.get(1).ok_or_else(|| WasmError::Wat("missing export name".into()))?)?;
                let target = list
                    .get(2)
                    .and_then(as_list)
                    .ok_or_else(|| WasmError::Wat("missing export target".into()))?;
                let kind = target.first().and_then(as_atom).unwrap_or("");
                let idx_tok = target
                    .get(1)
                    .and_then(as_atom)
                    .ok_or_else(|| WasmError::Wat("missing export index".into()))?;
                let desc = match kind {
                    "func" => ExportDesc::Func(Env::resolve_idx(&env.func_names, idx_tok, "func")?),
                    "table" => ExportDesc::Table(Env::resolve_idx(&env.table_names, idx_tok, "table")?),
                    "memory" => ExportDesc::Memory(Env::resolve_idx(&env.mem_names, idx_tok, "memory")?),
                    "global" => ExportDesc::Global(Env::resolve_idx(&env.global_names, idx_tok, "global")?),
                    _ => return Err(WasmError::Wat(format!("unknown export kind '{kind}'"))),
                };
                env.raw.exports.push(Export { name, desc });
            }
            "start" => {
                let tok = list.get(1).and_then(as_atom).ok_or_else(|| WasmError::Wat("missing start func".into()))?;
                env.raw.start = Some(Env::resolve_idx(&env.func_names, tok, "func")?);
            }
            "data" => {
                let mut k = 1;
                if list.get(k).and_then(as_atom).is_some_and(|s| s.starts_with('$')) {
                    k += 1;
                }
                let mode = if let Some(off_list) = list.get(k).and_then(as_list) {
                    let offset = if off_list.first().and_then(as_atom) == Some("offset") {
                        parse_const_expr_sexpr(&env, &off_list[1..])?
                    } else {
                        parse_const_expr_sexpr(&env, std::slice::from_ref(&list[k]))?
                    };
                    k += 1;
                    DataMode::Active { mem_idx: 0, offset }
                } else {
                    DataMode::Passive
                };
                let mut data = Vec::new();
                for s in &list[k..] {
                    data.extend_from_slice(as_bytes(s)?);
                }
                env.raw.data.push(DataSegment { data, mode });
            }
            "elem" => {
                let mut k = 1;
                if list.get(k).and_then(as_atom).is_some_and(|s| s.starts_with('$')) {
                    k += 1;
                }
                let offset = if let Some(off_list) = list.get(k).and_then(as_list) {
                    let ce = if off_list.first().and_then(as_atom) == Some("offset") {
                        parse_const_expr_sexpr(&env, &off_list[1..])?
                    } else {
                        parse_const_expr_sexpr(&env, std::slice::from_ref(&list[k]))?
                    };
                    k += 1;
                    Some(ce)
                } else {
                    None
                };
                if list.get(k).and_then(as_atom) == Some("func") {
                    k += 1;
                }
                let mut init = Vec::new();
                for item in &list[k..] {
                    let tok = as_atom(item).ok_or_else(|| WasmError::Wat("expected func index in elem".into()))?;
                    let fi = Env::resolve_idx(&env.func_names, tok, "func")?;
                    init.push(ConstExpr { ops: vec![Instruction::RefFunc(fi)] });
                }
                let mode = match offset {
                    Some(off) => ElemMode::Active { table_idx: 0, offset: off },
                    None => ElemMode::Passive,
                };
                env.raw.elements.push(ElemSegment { elem_type: RefType::FuncRef, init, mode });
            }
            _ => {}
        }
    }

    // Pass 4: assemble function bodies
    for pf in pending_funcs {
        let mut local_names = pf.param_names;
        let mut local_idx = pf.param_count;
        let mut locals: Vec<(u32, ValType)> = Vec::new();
        let mut k = 0;
        while let Some(sub) = pf.body_items.get(k).and_then(as_list) {
            if sub.first().and_then(as_atom) != Some("local") {
                break;
            }
            let mut j = 1;
            if let Some(id) = sub.get(j).and_then(as_atom).filter(|s| s.starts_with('$')) {
                let vt = parse_val_type(
                    sub.get(j + 1)
                        .and_then(as_atom)
                        .ok_or_else(|| WasmError::Wat("missing local type".into()))?,
                )?;
                local_names.insert(id.to_string(), local_idx);
                local_idx += 1;
                locals.push((1, vt));
            } else {
                while j < sub.len() {
                    let vt = parse_val_type(
                        as_atom(&sub[j]).ok_or_else(|| WasmError::Wat("expected local type".into()))?,
                    )?;
                    local_idx += 1;
                    locals.push((1, vt));
                    j += 1;
                }
            }
            k += 1;
        }
        let mut ops = Vec::new();
        let mut labels: Vec<Option<String>> = vec![None];
        emit_instructions(&mut env, &local_names, &mut labels, &pf.body_items[k..], &mut ops)?;
        ops.push(Instruction::End);
        let _ = pf.type_idx;
        env.raw.codes.push(FuncBody { locals, body: ops });
    }

    Ok(env.raw)
}

impl SExpr {
    fn as_atom_str(&self) -> &str {
        as_atom(self).unwrap_or("")
    }
}

fn parse_func_sig(items: &[SExpr]) -> Result<(FuncType, HashMap<String, u32>), WasmError> {
    let mut params = Vec::new();
    let mut results = Vec::new();
    let mut param_names = HashMap::new();
    for item in items {
        let Some(sub) = as_list(item) else { break };
        match sub.first().and_then(as_atom) {
            Some("param") => {
                if let Some(id) = sub.get(1).and_then(as_atom).filter(|s| s.starts_with('$')) {
                    let vt = parse_val_type(
                        sub.get(2)
                            .and_then(as_atom)
                            .ok_or_else(|| WasmError::Wat("missing param type".into()))?,
                    )?;
                    param_names.insert(id.to_string(), params.len() as u32);
                    params.push(vt);
                } else {
                    for t in &sub[1..] {
                        params.push(parse_val_type(t.as_atom_str())?);
                    }
                }
            }
            Some("result") => {
                for t in &sub[1..] {
                    results.push(parse_val_type(t.as_atom_str())?);
                }
            }
            _ => break,
        }
    }
    Ok((FuncType { params, results }, param_names))
}

fn parse_type_use(env: &mut Env, items: &[SExpr]) -> Result<(u32, HashMap<String, u32>, usize), WasmError> {
    let mut k = 0;
    let mut explicit_ti = None;
    if let Some(sub) = items.get(k).and_then(as_list)
        && sub.first().and_then(as_atom) == Some("type")
    {
        let tok = sub.get(1).and_then(as_atom).ok_or_else(|| WasmError::Wat("missing type index".into()))?;
        let ti = Env::resolve_idx(&env.type_names, tok, "type")?;
        if ti as usize >= env.raw.types.len() {
            return Err(WasmError::Wat(format!("unknown type {tok}")));
        }
        explicit_ti = Some(ti);
        k += 1;
    }
    let sig_start = k;
    while let Some(sub) = items.get(k).and_then(as_list) {
        if matches!(sub.first().and_then(as_atom), Some("param" | "result")) {
            k += 1;
        } else {
            break;
        }
    }
    let (ft, param_names) = parse_func_sig(&items[sig_start..k])?;
    let ti = match explicit_ti {
        Some(idx) => idx,
        None => env.intern_type(ft),
    };
    Ok((ti, param_names, k))
}

fn parse_limits_sexpr(items: &[SExpr]) -> Result<Limits, WasmError> {
    let min = parse_u32_lit(
        items.first().and_then(as_atom).ok_or_else(|| WasmError::Wat("missing limits min".into()))?,
    )?;
    let max = match items.get(1).and_then(as_atom) {
        Some(s) if s.chars().next().is_some_and(|c| c.is_ascii_digit()) => Some(parse_u32_lit(s)?),
        _ => None,
    };
    Ok(Limits { min, max })
}

fn parse_table_type_sexpr(items: &[SExpr]) -> Result<TableType, WasmError> {
    let min = parse_u32_lit(
        items.first().and_then(as_atom).ok_or_else(|| WasmError::Wat("missing table min".into()))?,
    )?;
    if let Some(s2) = items.get(1).and_then(as_atom) {
        if s2.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            let max = parse_u32_lit(s2)?;
            let et = parse_ref_type(
                items.get(2).and_then(as_atom).ok_or_else(|| WasmError::Wat("missing table elemtype".into()))?,
            )?;
            return Ok(TableType { elem_type: et, limits: Limits { min, max: Some(max) } });
        }
        let et = parse_ref_type(s2)?;
        return Ok(TableType { elem_type: et, limits: Limits { min, max: None } });
    }
    Err(WasmError::Wat("malformed table type".into()))
}

fn parse_global_type_sexpr(e: &SExpr) -> Result<GlobalType, WasmError> {
    if let Some(list) = as_list(e)
        && list.first().and_then(as_atom) == Some("mut")
    {
        let vt = parse_val_type(
            list.get(1).and_then(as_atom).ok_or_else(|| WasmError::Wat("missing mut type".into()))?,
        )?;
        return Ok(GlobalType { val_type: vt, mutable: true });
    }
    let vt = parse_val_type(e.as_atom_str())?;
    Ok(GlobalType { val_type: vt, mutable: false })
}

fn parse_const_expr_sexpr(env: &Env, items: &[SExpr]) -> Result<ConstExpr, WasmError> {
    let mut ops = Vec::new();
    let mut env_clone_types = env.raw.types.clone();
    let _ = &mut env_clone_types;
    // Handle both folded `(i32.const 42)` and flat `i32.const 42`.
    let flat: Vec<&SExpr> = if items.len() == 1
        && let Some(inner) = as_list(&items[0])
    {
        inner.iter().collect()
    } else {
        items.iter().collect()
    };
    let op = flat.first().and_then(|e| as_atom(e)).ok_or_else(|| WasmError::Wat("empty const expr".into()))?;
    let arg = flat.get(1).and_then(|e| as_atom(e)).ok_or_else(|| WasmError::Wat("missing const operand".into()))?;
    let inst = match op {
        "i32.const" => Instruction::I32Const(parse_i32_lit(arg)?),
        "i64.const" => Instruction::I64Const(parse_i64_lit(arg)?),
        "f32.const" => Instruction::F32Const(parse_f32_lit(arg)?),
        "f64.const" => Instruction::F64Const(parse_f64_lit(arg)?),
        "global.get" => Instruction::GlobalGet(Env::resolve_idx(&env.global_names, arg, "global")?),
        "ref.null" => Instruction::RefNull(parse_ref_type(arg)?),
        "ref.func" => Instruction::RefFunc(Env::resolve_idx(&env.func_names, arg, "func")?),
        _ => return Err(WasmError::Wat(format!("unsupported const expr op '{op}'"))),
    };
    ops.push(inst);
    Ok(ConstExpr { ops })
}

fn resolve_label(labels: &[Option<String>], tok: &str) -> Result<u32, WasmError> {
    if tok.starts_with('$') {
        for (depth, lbl) in labels.iter().rev().enumerate() {
            if lbl.as_deref() == Some(tok) {
                return Ok(depth as u32);
            }
        }
        Err(WasmError::Wat(format!("unknown label '{tok}'")))
    } else {
        parse_u32_lit(tok)
    }
}

fn parse_block_type_wat(env: &mut Env, items: &[SExpr]) -> Result<(BlockType, usize), WasmError> {
    let mut k = 0;
    if let Some(sub) = items.get(k).and_then(as_list)
        && sub.first().and_then(as_atom) == Some("type")
    {
        let tok = sub.get(1).and_then(as_atom).ok_or_else(|| WasmError::Wat("missing block type".into()))?;
        let ti = Env::resolve_idx(&env.type_names, tok, "type")?;
        return Ok((BlockType::TypeIndex(ti), 1));
    }
    let start = k;
    while let Some(sub) = items.get(k).and_then(as_list) {
        if matches!(sub.first().and_then(as_atom), Some("param" | "result")) {
            k += 1;
        } else {
            break;
        }
    }
    if k == start {
        return Ok((BlockType::Empty, 0));
    }
    let (ft, _) = parse_func_sig(&items[start..k])?;
    if ft.params.is_empty() && ft.results.is_empty() {
        Ok((BlockType::Empty, k))
    } else if ft.params.is_empty() && ft.results.len() == 1 {
        Ok((BlockType::Value(ft.results[0]), k))
    } else {
        let ti = env.intern_type(ft);
        Ok((BlockType::TypeIndex(ti), k))
    }
}

fn parse_memarg_wat(items: &[SExpr], i: &mut usize, default_align: u32) -> Result<MemArg, WasmError> {
    let mut offset = 0u32;
    let mut align = default_align;
    while let Some(tok) = items.get(*i).and_then(as_atom) {
        if let Some(v) = tok.strip_prefix("offset=") {
            offset = parse_u32_lit(v)?;
            *i += 1;
        } else if let Some(v) = tok.strip_prefix("align=") {
            let bytes = parse_u32_lit(v)?;
            if !bytes.is_power_of_two() {
                return Err(WasmError::Wat(format!("alignment {bytes} must be power of two")));
            }
            align = bytes.trailing_zeros();
            *i += 1;
        } else {
            break;
        }
    }
    Ok(MemArg { align, offset })
}

fn emit_instructions(
    env: &mut Env,
    locals: &HashMap<String, u32>,
    labels: &mut Vec<Option<String>>,
    items: &[SExpr],
    out: &mut Vec<Instruction>,
) -> Result<(), WasmError> {
    let mut i = 0usize;
    while i < items.len() {
        if let Some(folded) = as_list(&items[i]) {
            emit_folded(env, locals, labels, folded, out)?;
            i += 1;
            continue;
        }
        let op = items[i].as_atom_str();
        i += 1;
        match op {
            "block" | "loop" | "if" => {
                let lbl = items.get(i).and_then(as_atom).filter(|s| s.starts_with('$')).map(|s| {
                    i += 1;
                    s.to_string()
                });
                let (bt, consumed) = parse_block_type_wat(env, &items[i..])?;
                i += consumed;
                labels.push(lbl);
                out.push(match op {
                    "block" => Instruction::Block(bt),
                    "loop" => Instruction::Loop(bt),
                    _ => Instruction::If(bt),
                });
            }
            "else" => {
                if items.get(i).and_then(as_atom).is_some_and(|s| s.starts_with('$')) {
                    i += 1;
                }
                out.push(Instruction::Else);
            }
            "end" => {
                if items.get(i).and_then(as_atom).is_some_and(|s| s.starts_with('$')) {
                    i += 1;
                }
                labels.pop();
                out.push(Instruction::End);
            }
            _ => {
                let inst = parse_plain_op(env, locals, labels, op, items, &mut i)?;
                out.push(inst);
            }
        }
    }
    Ok(())
}

fn emit_folded(
    env: &mut Env,
    locals: &HashMap<String, u32>,
    labels: &mut Vec<Option<String>>,
    list: &[SExpr],
    out: &mut Vec<Instruction>,
) -> Result<(), WasmError> {
    let op = list.first().and_then(as_atom).ok_or_else(|| WasmError::Wat("empty folded instruction".into()))?;
    match op {
        "block" | "loop" => {
            let mut k = 1;
            let lbl = list.get(k).and_then(as_atom).filter(|s| s.starts_with('$')).map(|s| {
                k += 1;
                s.to_string()
            });
            let (bt, consumed) = parse_block_type_wat(env, &list[k..])?;
            k += consumed;
            labels.push(lbl);
            out.push(if op == "block" { Instruction::Block(bt) } else { Instruction::Loop(bt) });
            emit_instructions(env, locals, labels, &list[k..], out)?;
            labels.pop();
            out.push(Instruction::End);
            Ok(())
        }
        "if" => {
            let mut k = 1;
            let lbl = list.get(k).and_then(as_atom).filter(|s| s.starts_with('$')).map(|s| {
                k += 1;
                s.to_string()
            });
            let (bt, consumed) = parse_block_type_wat(env, &list[k..])?;
            k += consumed;
            // Condition expressions precede `(then ...)`
            let mut then_idx = None;
            for (j, item) in list.iter().enumerate().skip(k) {
                if as_list(item).is_some_and(|l| l.first().and_then(as_atom) == Some("then")) {
                    then_idx = Some(j);
                    break;
                }
            }
            let ti = then_idx.ok_or_else(|| WasmError::Wat("folded (if ...) requires (then ...)".into()))?;
            emit_instructions(env, locals, labels, &list[k..ti], out)?;
            labels.push(lbl);
            out.push(Instruction::If(bt));
            let then_list = as_list(&list[ti]).expect("then");
            emit_instructions(env, locals, labels, &then_list[1..], out)?;
            if let Some(else_list) = list.get(ti + 1).and_then(as_list)
                && else_list.first().and_then(as_atom) == Some("else")
            {
                out.push(Instruction::Else);
                emit_instructions(env, locals, labels, &else_list[1..], out)?;
            }
            labels.pop();
            out.push(Instruction::End);
            Ok(())
        }
        _ => {
            // Plain folded instruction: parse immediate arguments first, emit child operands, then emit op.
            let mut k = 1;
            let inst = parse_plain_op(env, locals, labels, op, list, &mut k)?;
            emit_instructions(env, locals, labels, &list[k..], out)?;
            out.push(inst);
            Ok(())
        }
    }
}

fn next_atom<'a>(op: &str, items: &'a [SExpr], i: &mut usize) -> Result<&'a str, WasmError> {
    let s = items
        .get(*i)
        .and_then(as_atom)
        .ok_or_else(|| WasmError::Wat(format!("missing operand for '{op}'")))?;
    *i += 1;
    Ok(s)
}

fn parse_opt_table_idx(env: &Env, items: &[SExpr], i: &mut usize) -> Result<u32, WasmError> {
    if let Some(tok) = items.get(*i).and_then(as_atom)
        && (tok.starts_with('$') || tok.chars().next().is_some_and(|c| c.is_ascii_digit()))
    {
        *i += 1;
        return Env::resolve_idx(&env.table_names, tok, "table");
    }
    Ok(0)
}

fn parse_plain_op(
    env: &mut Env,
    locals: &HashMap<String, u32>,
    labels: &[Option<String>],
    op: &str,
    items: &[SExpr],
    i: &mut usize,
) -> Result<Instruction, WasmError> {
    use Instruction as I;
    let inst = match op {
        "unreachable" => I::Unreachable,
        "nop" => I::Nop,
        "return" => I::Return,
        "drop" => I::Drop,
        "select" => I::Select,
        "br" => I::Br(resolve_label(labels, next_atom(op, items, i)?)?),
        "br_if" => I::BrIf(resolve_label(labels, next_atom(op, items, i)?)?),
        "br_table" => {
            let mut all = Vec::new();
            while let Some(tok) = items.get(*i).and_then(as_atom) {
                if tok.starts_with('$') || tok.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                    all.push(resolve_label(labels, tok)?);
                    *i += 1;
                } else {
                    break;
                }
            }
            let default = all.pop().ok_or_else(|| WasmError::Wat("br_table needs default target".into()))?;
            I::BrTable { targets: all, default }
        }
        "call" => I::Call(Env::resolve_idx(&env.func_names, next_atom(op, items, i)?, "func")?),
        "call_indirect" => {
            let mut table_idx = 0u32;
            if let Some(tok) = items.get(*i).and_then(as_atom)
                && (tok.starts_with('$') || tok.chars().next().is_some_and(|c| c.is_ascii_digit()))
            {
                table_idx = Env::resolve_idx(&env.table_names, tok, "table")?;
                *i += 1;
            }
            let (type_idx, _, consumed) = parse_type_use(env, &items[*i..])?;
            *i += consumed;
            I::CallIndirect { type_idx, table_idx }
        }
        "local.get" | "get_local" => I::LocalGet(Env::resolve_idx(locals, next_atom(op, items, i)?, "local")?),
        "local.set" | "set_local" => I::LocalSet(Env::resolve_idx(locals, next_atom(op, items, i)?, "local")?),
        "local.tee" | "tee_local" => I::LocalTee(Env::resolve_idx(locals, next_atom(op, items, i)?, "local")?),
        "global.get" | "get_global" => {
            I::GlobalGet(Env::resolve_idx(&env.global_names, next_atom(op, items, i)?, "global")?)
        }
        "global.set" | "set_global" => {
            I::GlobalSet(Env::resolve_idx(&env.global_names, next_atom(op, items, i)?, "global")?)
        }
        "table.get" => {
            let ti = parse_opt_table_idx(env, items, i)?;
            I::TableGet(ti)
        }
        "table.set" => {
            let ti = parse_opt_table_idx(env, items, i)?;
            I::TableSet(ti)
        }
        "table.size" => {
            let ti = parse_opt_table_idx(env, items, i)?;
            I::TableSize(ti)
        }
        "table.grow" => {
            let ti = parse_opt_table_idx(env, items, i)?;
            I::TableGrow(ti)
        }
        "table.fill" => {
            let ti = parse_opt_table_idx(env, items, i)?;
            I::TableFill(ti)
        }
        "table.copy" => {
            let dst_table = parse_opt_table_idx(env, items, i)?;
            let src_table = parse_opt_table_idx(env, items, i)?;
            I::TableCopy { dst_table, src_table }
        }
        "table.init" => {
            let a = parse_opt_table_idx(env, items, i)?;
            let (table_idx, elem_idx) = if let Some(tok) = items.get(*i).and_then(as_atom)
                && tok.chars().next().is_some_and(|c| c.is_ascii_digit())
            {
                *i += 1;
                (a, parse_u32_lit(tok)?)
            } else {
                (0, a)
            };
            I::TableInit { elem_idx, table_idx }
        }
        "elem.drop" => I::ElemDrop(parse_u32_lit(next_atom(op, items, i)?)?),
        "i32.load" => I::I32Load(parse_memarg_wat(items, i, 2)?),
        "i64.load" => I::I64Load(parse_memarg_wat(items, i, 3)?),
        "f32.load" => I::F32Load(parse_memarg_wat(items, i, 2)?),
        "f64.load" => I::F64Load(parse_memarg_wat(items, i, 3)?),
        "i32.load8_s" => I::I32Load8S(parse_memarg_wat(items, i, 0)?),
        "i32.load8_u" => I::I32Load8U(parse_memarg_wat(items, i, 0)?),
        "i32.load16_s" => I::I32Load16S(parse_memarg_wat(items, i, 1)?),
        "i32.load16_u" => I::I32Load16U(parse_memarg_wat(items, i, 1)?),
        "i64.load8_s" => I::I64Load8S(parse_memarg_wat(items, i, 0)?),
        "i64.load8_u" => I::I64Load8U(parse_memarg_wat(items, i, 0)?),
        "i64.load16_s" => I::I64Load16S(parse_memarg_wat(items, i, 1)?),
        "i64.load16_u" => I::I64Load16U(parse_memarg_wat(items, i, 1)?),
        "i64.load32_s" => I::I64Load32S(parse_memarg_wat(items, i, 2)?),
        "i64.load32_u" => I::I64Load32U(parse_memarg_wat(items, i, 2)?),
        "i32.store" => I::I32Store(parse_memarg_wat(items, i, 2)?),
        "i64.store" => I::I64Store(parse_memarg_wat(items, i, 3)?),
        "f32.store" => I::F32Store(parse_memarg_wat(items, i, 2)?),
        "f64.store" => I::F64Store(parse_memarg_wat(items, i, 3)?),
        "i32.store8" => I::I32Store8(parse_memarg_wat(items, i, 0)?),
        "i32.store16" => I::I32Store16(parse_memarg_wat(items, i, 1)?),
        "i64.store8" => I::I64Store8(parse_memarg_wat(items, i, 0)?),
        "i64.store16" => I::I64Store16(parse_memarg_wat(items, i, 1)?),
        "i64.store32" => I::I64Store32(parse_memarg_wat(items, i, 2)?),
        "memory.size" => I::MemorySize(0),
        "memory.grow" => I::MemoryGrow(0),
        "memory.copy" => I::MemoryCopy { dst_mem: 0, src_mem: 0 },
        "memory.fill" => I::MemoryFill(0),
        "memory.init" => I::MemoryInit { data_idx: parse_u32_lit(next_atom(op, items, i)?)?, mem_idx: 0 },
        "data.drop" => I::DataDrop(parse_u32_lit(next_atom(op, items, i)?)?),
        "ref.null" => I::RefNull(parse_ref_type(next_atom(op, items, i)?)?),
        "ref.is_null" => I::RefIsNull,
        "ref.func" => I::RefFunc(Env::resolve_idx(&env.func_names, next_atom(op, items, i)?, "func")?),
        "i32.const" => I::I32Const(parse_i32_lit(next_atom(op, items, i)?)?),
        "i64.const" => I::I64Const(parse_i64_lit(next_atom(op, items, i)?)?),
        "f32.const" => I::F32Const(parse_f32_lit(next_atom(op, items, i)?)?),
        "f64.const" => I::F64Const(parse_f64_lit(next_atom(op, items, i)?)?),
        "i32.eqz" => I::I32Eqz,
        "i32.eq" => I::I32Eq,
        "i32.ne" => I::I32Ne,
        "i32.lt_s" => I::I32LtS,
        "i32.lt_u" => I::I32LtU,
        "i32.gt_s" => I::I32GtS,
        "i32.gt_u" => I::I32GtU,
        "i32.le_s" => I::I32LeS,
        "i32.le_u" => I::I32LeU,
        "i32.ge_s" => I::I32GeS,
        "i32.ge_u" => I::I32GeU,
        "i64.eqz" => I::I64Eqz,
        "i64.eq" => I::I64Eq,
        "i64.ne" => I::I64Ne,
        "i64.lt_s" => I::I64LtS,
        "i64.lt_u" => I::I64LtU,
        "i64.gt_s" => I::I64GtS,
        "i64.gt_u" => I::I64GtU,
        "i64.le_s" => I::I64LeS,
        "i64.le_u" => I::I64LeU,
        "i64.ge_s" => I::I64GeS,
        "i64.ge_u" => I::I64GeU,
        "f32.eq" => I::F32Eq,
        "f32.ne" => I::F32Ne,
        "f32.lt" => I::F32Lt,
        "f32.gt" => I::F32Gt,
        "f32.le" => I::F32Le,
        "f32.ge" => I::F32Ge,
        "f64.eq" => I::F64Eq,
        "f64.ne" => I::F64Ne,
        "f64.lt" => I::F64Lt,
        "f64.gt" => I::F64Gt,
        "f64.le" => I::F64Le,
        "f64.ge" => I::F64Ge,
        "i32.clz" => I::I32Clz,
        "i32.ctz" => I::I32Ctz,
        "i32.popcnt" => I::I32Popcnt,
        "i32.add" => I::I32Add,
        "i32.sub" => I::I32Sub,
        "i32.mul" => I::I32Mul,
        "i32.div_s" => I::I32DivS,
        "i32.div_u" => I::I32DivU,
        "i32.rem_s" => I::I32RemS,
        "i32.rem_u" => I::I32RemU,
        "i32.and" => I::I32And,
        "i32.or" => I::I32Or,
        "i32.xor" => I::I32Xor,
        "i32.shl" => I::I32Shl,
        "i32.shr_s" => I::I32ShrS,
        "i32.shr_u" => I::I32ShrU,
        "i32.rotl" => I::I32Rotl,
        "i32.rotr" => I::I32Rotr,
        "i64.clz" => I::I64Clz,
        "i64.ctz" => I::I64Ctz,
        "i64.popcnt" => I::I64Popcnt,
        "i64.add" => I::I64Add,
        "i64.sub" => I::I64Sub,
        "i64.mul" => I::I64Mul,
        "i64.div_s" => I::I64DivS,
        "i64.div_u" => I::I64DivU,
        "i64.rem_s" => I::I64RemS,
        "i64.rem_u" => I::I64RemU,
        "i64.and" => I::I64And,
        "i64.or" => I::I64Or,
        "i64.xor" => I::I64Xor,
        "i64.shl" => I::I64Shl,
        "i64.shr_s" => I::I64ShrS,
        "i64.shr_u" => I::I64ShrU,
        "i64.rotl" => I::I64Rotl,
        "i64.rotr" => I::I64Rotr,
        "f32.abs" => I::F32Abs,
        "f32.neg" => I::F32Neg,
        "f32.ceil" => I::F32Ceil,
        "f32.floor" => I::F32Floor,
        "f32.trunc" => I::F32Trunc,
        "f32.nearest" => I::F32Nearest,
        "f32.sqrt" => I::F32Sqrt,
        "f32.add" => I::F32Add,
        "f32.sub" => I::F32Sub,
        "f32.mul" => I::F32Mul,
        "f32.div" => I::F32Div,
        "f32.min" => I::F32Min,
        "f32.max" => I::F32Max,
        "f32.copysign" => I::F32Copysign,
        "f64.abs" => I::F64Abs,
        "f64.neg" => I::F64Neg,
        "f64.ceil" => I::F64Ceil,
        "f64.floor" => I::F64Floor,
        "f64.trunc" => I::F64Trunc,
        "f64.nearest" => I::F64Nearest,
        "f64.sqrt" => I::F64Sqrt,
        "f64.add" => I::F64Add,
        "f64.sub" => I::F64Sub,
        "f64.mul" => I::F64Mul,
        "f64.div" => I::F64Div,
        "f64.min" => I::F64Min,
        "f64.max" => I::F64Max,
        "f64.copysign" => I::F64Copysign,
        "i32.wrap_i64" => I::I32WrapI64,
        "i32.trunc_f32_s" => I::I32TruncF32S,
        "i32.trunc_f32_u" => I::I32TruncF32U,
        "i32.trunc_f64_s" => I::I32TruncF64S,
        "i32.trunc_f64_u" => I::I32TruncF64U,
        "i64.extend_i32_s" => I::I64ExtendI32S,
        "i64.extend_i32_u" => I::I64ExtendI32U,
        "i64.trunc_f32_s" => I::I64TruncF32S,
        "i64.trunc_f32_u" => I::I64TruncF32U,
        "i64.trunc_f64_s" => I::I64TruncF64S,
        "i64.trunc_f64_u" => I::I64TruncF64U,
        "f32.convert_i32_s" => I::F32ConvertI32S,
        "f32.convert_i32_u" => I::F32ConvertI32U,
        "f32.convert_i64_s" => I::F32ConvertI64S,
        "f32.convert_i64_u" => I::F32ConvertI64U,
        "f32.demote_f64" => I::F32DemoteF64,
        "f64.convert_i32_s" => I::F64ConvertI32S,
        "f64.convert_i32_u" => I::F64ConvertI32U,
        "f64.convert_i64_s" => I::F64ConvertI64S,
        "f64.convert_i64_u" => I::F64ConvertI64U,
        "f64.promote_f32" => I::F64PromoteF32,
        "i32.reinterpret_f32" => I::I32ReinterpretF32,
        "i64.reinterpret_f64" => I::I64ReinterpretF64,
        "f32.reinterpret_i32" => I::F32ReinterpretI32,
        "f64.reinterpret_i64" => I::F64ReinterpretI64,
        "i32.extend8_s" => I::I32Extend8S,
        "i32.extend16_s" => I::I32Extend16S,
        "i64.extend8_s" => I::I64Extend8S,
        "i64.extend16_s" => I::I64Extend16S,
        "i64.extend32_s" => I::I64Extend32S,
        "i32.trunc_sat_f32_s" => I::I32TruncSatF32S,
        "i32.trunc_sat_f32_u" => I::I32TruncSatF32U,
        "i32.trunc_sat_f64_s" => I::I32TruncSatF64S,
        "i32.trunc_sat_f64_u" => I::I32TruncSatF64U,
        "i64.trunc_sat_f32_s" => I::I64TruncSatF32S,
        "i64.trunc_sat_f32_u" => I::I64TruncSatF32U,
        "i64.trunc_sat_f64_s" => I::I64TruncSatF64S,
        "i64.trunc_sat_f64_u" => I::I64TruncSatF64U,
        other => return Err(WasmError::Wat(format!("unknown opcode '{other}'"))),
    };
    Ok(inst)
}
