//! Spec-exact WebAssembly 1.0 (+ sign-ext, trunc-sat, multi-value, bulk-memory,
//! reference-types) execution engine with fuel metering and call-stack protection.

use crate::compile::CompiledFunc;
use crate::error::Trap;
use crate::store::{FuncAddr, FuncInstance, InstanceAddr, Store};
use crate::types::{Instruction, MemArg, RefType, Val};

#[derive(Debug, Clone, Copy)]
struct LabelFrame {
    /// Stack height at block entry (below block parameters).
    stack_height: usize,
    /// Continuation PC when branching to this label (`start_pc + 1` for loops, `end_pc + 1` for blocks/if).
    target_pc: usize,
    /// Number of values kept when branching to this label (`param_arity` for loops, `result_arity` for blocks/if).
    arity: usize,
    /// True if this label is a `loop` (branching re-pushes this label).
    is_loop: bool,
}

#[inline]
fn consume_fuel(store: &mut Store, cost: u64) -> Result<(), Trap> {
    if let Some(ref mut f) = store.fuel {
        if *f < cost {
            *f = 0;
            return Err(Trap::FuelExhausted);
        }
        *f -= cost;
    }
    Ok(())
}

/// Address of a local on the current stack. Only compared, never dereferenced.
#[inline(never)]
pub(crate) fn stack_marker() -> usize {
    let m = 0u8;
    std::hint::black_box(&m) as *const u8 as usize
}

/// Invokes `func` at recursion `depth` inside `store`.
pub(crate) fn invoke<H>(
    store: &mut Store,
    func: FuncAddr,
    args: &[Val],
    depth: usize,
    host: &mut H,
) -> Result<Vec<Val>, Trap>
where
    H: FnMut(u32, &mut Store, &[Val]) -> Result<Vec<Val>, Trap>,
{
    if depth >= store.max_call_depth {
        return Err(Trap::CallStackExhausted);
    }
    if let Some(base) = store.stack_base {
        // Stacks grow down on every target Rust supports; abs_diff keeps it direction-safe.
        if stack_marker().abs_diff(base) > store.max_stack_bytes {
            return Err(Trap::CallStackExhausted);
        }
    }
    consume_fuel(store, 1)?;
    let entry = store.funcs[func.0 as usize].clone();
    match entry {
        FuncInstance::Host { callback, ty } => {
            let res = callback(store, args)?;
            if res.len() != ty.results.len()
                || res.iter().zip(&ty.results).any(|(v, &t)| v.val_type() != t)
            {
                return Err(Trap::HostError("host function returned wrong types".into()));
            }
            Ok(res)
        }
        FuncInstance::HostSlot { host_id, ty } => {
            let res = host(host_id, store, args)?;
            if res.len() != ty.results.len()
                || res.iter().zip(&ty.results).any(|(v, &t)| v.val_type() != t)
            {
                return Err(Trap::HostError("host slot returned wrong types".into()));
            }
            Ok(res)
        }
        FuncInstance::Wasm { instance, compiled, .. } => {
            exec_wasm_func(store, instance, &compiled, args, depth, host)
        }
    }
}

#[inline]
fn pop_i32(stack: &mut Vec<Val>) -> i32 {
    match stack.pop() {
        Some(Val::I32(v)) => v,
        _ => unreachable!("validated stack guarantees i32"),
    }
}

#[inline]
fn pop_i64(stack: &mut Vec<Val>) -> i64 {
    match stack.pop() {
        Some(Val::I64(v)) => v,
        _ => unreachable!("validated stack guarantees i64"),
    }
}

#[inline]
fn pop_f32(stack: &mut Vec<Val>) -> f32 {
    match stack.pop() {
        Some(Val::F32(v)) => v,
        _ => unreachable!("validated stack guarantees f32"),
    }
}

#[inline]
fn pop_f64(stack: &mut Vec<Val>) -> f64 {
    match stack.pop() {
        Some(Val::F64(v)) => v,
        _ => unreachable!("validated stack guarantees f64"),
    }
}

#[inline]
fn effective_addr(base: i32, arg: MemArg) -> u64 {
    (base as u32 as u64) + (arg.offset as u64)
}

/// Spec-exact WebAssembly `f32.min` (Core Spec §4.3.3): propagates NaN and preserves `-0.0`.
#[inline]
fn wasm_f32_min(a: f32, b: f32) -> f32 {
    if a.is_nan() || b.is_nan() {
        f32::NAN
    } else if a == 0.0 && b == 0.0 {
        if a.is_sign_negative() || b.is_sign_negative() { -0.0 } else { 0.0 }
    } else if a < b {
        a
    } else {
        b
    }
}

/// Spec-exact WebAssembly `f32.max`: propagates NaN and preserves `+0.0`.
#[inline]
fn wasm_f32_max(a: f32, b: f32) -> f32 {
    if a.is_nan() || b.is_nan() {
        f32::NAN
    } else if a == 0.0 && b == 0.0 {
        if a.is_sign_positive() || b.is_sign_positive() { 0.0 } else { -0.0 }
    } else if a > b {
        a
    } else {
        b
    }
}

/// Spec-exact WebAssembly `f64.min`: propagates NaN and preserves `-0.0`.
#[inline]
fn wasm_f64_min(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a == 0.0 && b == 0.0 {
        if a.is_sign_negative() || b.is_sign_negative() { -0.0 } else { 0.0 }
    } else if a < b {
        a
    } else {
        b
    }
}

/// Spec-exact WebAssembly `f64.max`: propagates NaN and preserves `+0.0`.
#[inline]
fn wasm_f64_max(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a == 0.0 && b == 0.0 {
        if a.is_sign_positive() || b.is_sign_positive() { 0.0 } else { -0.0 }
    } else if a > b {
        a
    } else {
        b
    }
}

#[inline]
fn trunc_f32_to_i32_s(x: f32) -> Result<i32, Trap> {
    if x.is_nan() {
        return Err(Trap::InvalidConversionToInteger);
    }
    let t = x.trunc();
    if !(-2147483648.0f32..2147483648.0f32).contains(&t) {
        return Err(Trap::IntegerOverflow);
    }
    Ok(t as i32)
}

#[inline]
fn trunc_f32_to_i32_u(x: f32) -> Result<i32, Trap> {
    if x.is_nan() {
        return Err(Trap::InvalidConversionToInteger);
    }
    let t = x.trunc();
    if !(0.0f32..4294967296.0f32).contains(&t) {
        return Err(Trap::IntegerOverflow);
    }
    Ok((t as u32) as i32)
}

#[inline]
fn trunc_f64_to_i32_s(x: f64) -> Result<i32, Trap> {
    if x.is_nan() {
        return Err(Trap::InvalidConversionToInteger);
    }
    let t = x.trunc();
    if !(-2147483648.0f64..2147483648.0f64).contains(&t) {
        return Err(Trap::IntegerOverflow);
    }
    Ok(t as i32)
}

#[inline]
fn trunc_f64_to_i32_u(x: f64) -> Result<i32, Trap> {
    if x.is_nan() {
        return Err(Trap::InvalidConversionToInteger);
    }
    let t = x.trunc();
    if !(0.0f64..4294967296.0f64).contains(&t) {
        return Err(Trap::IntegerOverflow);
    }
    Ok((t as u32) as i32)
}

#[inline]
fn trunc_f32_to_i64_s(x: f32) -> Result<i64, Trap> {
    if x.is_nan() {
        return Err(Trap::InvalidConversionToInteger);
    }
    let t = x.trunc();
    if !(-9223372036854775808.0f32..9223372036854775808.0f32).contains(&t) {
        return Err(Trap::IntegerOverflow);
    }
    Ok(t as i64)
}

#[inline]
fn trunc_f32_to_i64_u(x: f32) -> Result<i64, Trap> {
    if x.is_nan() {
        return Err(Trap::InvalidConversionToInteger);
    }
    let t = x.trunc();
    if !(0.0f32..18446744073709551616.0f32).contains(&t) {
        return Err(Trap::IntegerOverflow);
    }
    Ok((t as u64) as i64)
}

#[inline]
fn trunc_f64_to_i64_s(x: f64) -> Result<i64, Trap> {
    if x.is_nan() {
        return Err(Trap::InvalidConversionToInteger);
    }
    let t = x.trunc();
    if !(-9223372036854775808.0f64..9223372036854775808.0f64).contains(&t) {
        return Err(Trap::IntegerOverflow);
    }
    Ok(t as i64)
}

#[inline]
fn trunc_f64_to_i64_u(x: f64) -> Result<i64, Trap> {
    if x.is_nan() {
        return Err(Trap::InvalidConversionToInteger);
    }
    let t = x.trunc();
    if !(0.0f64..18446744073709551616.0f64).contains(&t) {
        return Err(Trap::IntegerOverflow);
    }
    Ok((t as u64) as i64)
}

fn do_branch(
    stack: &mut Vec<Val>,
    labels: &mut Vec<LabelFrame>,
    depth: u32,
    pc: &mut usize,
    store: &mut Store,
) -> Result<bool, Trap> {
    let idx = labels.len() - 1 - depth as usize;
    let lbl = labels[idx];
    // Preserve `lbl.arity` top values and unwind stack to `lbl.stack_height`.
    let keep_start = stack.len() - lbl.arity;
    if keep_start > lbl.stack_height {
        stack.copy_within(keep_start.., lbl.stack_height);
        stack.truncate(lbl.stack_height + lbl.arity);
    }
    if idx == 0 {
        // Branching to function-level label returns immediately.
        labels.clear();
        return Ok(true);
    }
    if lbl.is_loop {
        // Backward loop branch: consume fuel and keep the loop label active.
        consume_fuel(store, 1)?;
        labels.truncate(idx + 1);
    } else {
        labels.truncate(idx);
    }
    *pc = lbl.target_pc;
    Ok(false)
}

fn exec_wasm_func<H>(
    store: &mut Store,
    inst_addr: InstanceAddr,
    func: &CompiledFunc,
    args: &[Val],
    depth: usize,
    host: &mut H,
) -> Result<Vec<Val>, Trap>
where
    H: FnMut(u32, &mut Store, &[Val]) -> Result<Vec<Val>, Trap>,
{
    let mut locals = Vec::with_capacity(func.param_count + func.local_defaults.len());
    locals.extend_from_slice(args);
    locals.extend_from_slice(&func.local_defaults);

    let mut stack: Vec<Val> = Vec::with_capacity(32);
    let mut labels: Vec<LabelFrame> = Vec::with_capacity(16);
    labels.push(LabelFrame {
        stack_height: 0,
        target_pc: func.ops.len(),
        arity: func.result_count,
        is_loop: false,
    });

    let ops = &func.ops;
    let mut pc: usize = 0;

    while pc < ops.len() {
        use Instruction as I;
        match &ops[pc] {
            // ---- Control ----
            I::Unreachable => return Err(Trap::Unreachable),
            I::Nop => pc += 1,
            I::Block(_) => {
                let meta = func.blocks[&pc];
                labels.push(LabelFrame {
                    stack_height: stack.len() - meta.param_arity,
                    target_pc: meta.end_pc + 1,
                    arity: meta.result_arity,
                    is_loop: false,
                });
                pc += 1;
            }
            I::Loop(_) => {
                let meta = func.blocks[&pc];
                labels.push(LabelFrame {
                    stack_height: stack.len() - meta.param_arity,
                    target_pc: pc + 1,
                    arity: meta.param_arity,
                    is_loop: true,
                });
                pc += 1;
            }
            I::If(_) => {
                let meta = func.blocks[&pc];
                let cond = pop_i32(&mut stack);
                if cond != 0 {
                    labels.push(LabelFrame {
                        stack_height: stack.len() - meta.param_arity,
                        target_pc: meta.end_pc + 1,
                        arity: meta.result_arity,
                        is_loop: false,
                    });
                    pc += 1;
                } else if let Some(else_pc) = meta.else_pc {
                    labels.push(LabelFrame {
                        stack_height: stack.len() - meta.param_arity,
                        target_pc: meta.end_pc + 1,
                        arity: meta.result_arity,
                        is_loop: false,
                    });
                    pc = else_pc + 1;
                } else {
                    pc = meta.end_pc + 1;
                }
            }
            I::Else => {
                // Reached end of then-branch: jump past matching End and pop label.
                let end_pc = func.else_to_end[&pc];
                labels.pop();
                pc = end_pc + 1;
            }
            I::End => {
                labels.pop();
                if labels.is_empty() {
                    break;
                }
                pc += 1;
            }
            I::Br(d) => {
                if do_branch(&mut stack, &mut labels, *d, &mut pc, store)? {
                    break;
                }
            }
            I::BrIf(d) => {
                let cond = pop_i32(&mut stack);
                if cond != 0 {
                    if do_branch(&mut stack, &mut labels, *d, &mut pc, store)? {
                        break;
                    }
                } else {
                    pc += 1;
                }
            }
            I::BrTable { targets, default } => {
                let idx = pop_i32(&mut stack) as u32 as usize;
                let target = targets.get(idx).copied().unwrap_or(*default);
                if do_branch(&mut stack, &mut labels, target, &mut pc, store)? {
                    break;
                }
            }
            I::Return => {
                let keep_start = stack.len() - func.result_count;
                if keep_start > 0 {
                    stack.copy_within(keep_start.., 0);
                    stack.truncate(func.result_count);
                }
                break;
            }
            I::Call(fi) => {
                let fa = store.instances[inst_addr.0 as usize].func_addrs[*fi as usize];
                let param_len = store.funcs[fa.0 as usize].ty().params.len();
                let start = stack.len() - param_len;
                let call_args: Vec<Val> = stack.drain(start..).collect();
                let results = invoke(store, fa, &call_args, depth + 1, host)?;
                stack.extend(results);
                pc += 1;
            }
            I::CallIndirect { type_idx, table_idx } => {
                let elem_idx = pop_i32(&mut stack) as u32;
                let (ta, expected_ty) = {
                    let inst = &store.instances[inst_addr.0 as usize];
                    (inst.table_addrs[*table_idx as usize], inst.types[*type_idx as usize].clone())
                };
                let val = store.table(ta).get(elem_idx)?;
                let fa = match val {
                    Val::FuncRef(Some(id)) => FuncAddr(id),
                    Val::FuncRef(None) => return Err(Trap::UndefinedElement { index: elem_idx }),
                    _ => return Err(Trap::IndirectCallTypeMismatch),
                };
                if store.func_type(fa) != &expected_ty {
                    return Err(Trap::IndirectCallTypeMismatch);
                }
                let start = stack.len() - expected_ty.params.len();
                let call_args: Vec<Val> = stack.drain(start..).collect();
                let results = invoke(store, fa, &call_args, depth + 1, host)?;
                stack.extend(results);
                pc += 1;
            }

            // ---- References ----
            I::RefNull(RefType::FuncRef) => {
                stack.push(Val::FuncRef(None));
                pc += 1;
            }
            I::RefNull(RefType::ExternRef) => {
                stack.push(Val::ExternRef(None));
                pc += 1;
            }
            I::RefIsNull => {
                let is_null = matches!(stack.pop(), Some(Val::FuncRef(None) | Val::ExternRef(None)));
                stack.push(Val::I32(i32::from(is_null)));
                pc += 1;
            }
            I::RefFunc(fi) => {
                let fa = store.instances[inst_addr.0 as usize].func_addrs[*fi as usize];
                stack.push(Val::FuncRef(Some(fa.0)));
                pc += 1;
            }

            // ---- Parametric ----
            I::Drop => {
                stack.pop();
                pc += 1;
            }
            I::Select | I::SelectTyped(_) => {
                let c = pop_i32(&mut stack);
                let v2 = stack.pop().expect("validated");
                let v1 = stack.pop().expect("validated");
                stack.push(if c != 0 { v1 } else { v2 });
                pc += 1;
            }

            // ---- Variables ----
            I::LocalGet(i) => {
                stack.push(locals[*i as usize]);
                pc += 1;
            }
            I::LocalSet(i) => {
                locals[*i as usize] = stack.pop().expect("validated");
                pc += 1;
            }
            I::LocalTee(i) => {
                let v = *stack.last().expect("validated");
                locals[*i as usize] = v;
                pc += 1;
            }
            I::GlobalGet(i) => {
                let ga = store.instances[inst_addr.0 as usize].global_addrs[*i as usize];
                stack.push(store.global(ga).value);
                pc += 1;
            }
            I::GlobalSet(i) => {
                let ga = store.instances[inst_addr.0 as usize].global_addrs[*i as usize];
                store.global_mut(ga).value = stack.pop().expect("validated");
                pc += 1;
            }

            // ---- Table ops ----
            I::TableGet(ti) => {
                let idx = pop_i32(&mut stack) as u32;
                let ta = store.instances[inst_addr.0 as usize].table_addrs[*ti as usize];
                let v = store.table(ta).get(idx)?;
                stack.push(v);
                pc += 1;
            }
            I::TableSet(ti) => {
                let val = stack.pop().expect("validated");
                let idx = pop_i32(&mut stack) as u32;
                let ta = store.instances[inst_addr.0 as usize].table_addrs[*ti as usize];
                store.table_mut(ta).set(idx, val)?;
                pc += 1;
            }
            I::TableSize(ti) => {
                let ta = store.instances[inst_addr.0 as usize].table_addrs[*ti as usize];
                stack.push(Val::I32(store.table(ta).size() as i32));
                pc += 1;
            }
            I::TableGrow(ti) => {
                let delta = pop_i32(&mut stack) as u32;
                let init = stack.pop().expect("validated");
                let ta = store.instances[inst_addr.0 as usize].table_addrs[*ti as usize];
                let prev = store.table_mut(ta).grow(delta, init);
                stack.push(Val::I32(prev));
                pc += 1;
            }
            I::TableFill(ti) => {
                let n = pop_i32(&mut stack) as u32;
                let val = stack.pop().expect("validated");
                let dst = pop_i32(&mut stack) as u32;
                let ta = store.instances[inst_addr.0 as usize].table_addrs[*ti as usize];
                store.table_mut(ta).fill(dst, val, n)?;
                pc += 1;
            }
            I::TableCopy { dst_table, src_table } => {
                let n = pop_i32(&mut stack) as u32;
                let s = pop_i32(&mut stack) as u32;
                let d = pop_i32(&mut stack) as u32;
                let (da, sa) = {
                    let inst = &store.instances[inst_addr.0 as usize];
                    (inst.table_addrs[*dst_table as usize], inst.table_addrs[*src_table as usize])
                };
                let src_len = store.table(sa).size() as u64;
                let dst_len = store.table(da).size() as u64;
                if (s as u64 + n as u64) > src_len || (d as u64 + n as u64) > dst_len {
                    return Err(Trap::TableOutOfBounds { index: d, len: dst_len as u32 });
                }
                let copied: Vec<Val> = store.table(sa).elems[s as usize..(s + n) as usize].to_vec();
                store.table_mut(da).elems[d as usize..(d + n) as usize].copy_from_slice(&copied);
                pc += 1;
            }
            I::TableInit { elem_idx, table_idx } => {
                let n = pop_i32(&mut stack) as u32;
                let s = pop_i32(&mut stack) as u32;
                let d = pop_i32(&mut stack) as u32;
                let (ta, slice) = {
                    let inst = &store.instances[inst_addr.0 as usize];
                    let ta = inst.table_addrs[*table_idx as usize];
                    let seg_len = inst.elem_segments[*elem_idx as usize].as_ref().map_or(0, Vec::len);
                    if (s as u64 + n as u64) > seg_len as u64 {
                        return Err(Trap::TableOutOfBounds { index: s, len: seg_len as u32 });
                    }
                    let slice = inst.elem_segments[*elem_idx as usize]
                        .as_ref()
                        .map(|v| v[s as usize..(s + n) as usize].to_vec())
                        .unwrap_or_default();
                    (ta, slice)
                };
                let t_len = store.table(ta).size() as u64;
                if (d as u64 + n as u64) > t_len {
                    return Err(Trap::TableOutOfBounds { index: d, len: t_len as u32 });
                }
                store.table_mut(ta).elems[d as usize..(d + n) as usize].copy_from_slice(&slice);
                pc += 1;
            }
            I::ElemDrop(ei) => {
                store.instances[inst_addr.0 as usize].elem_segments[*ei as usize] = None;
                pc += 1;
            }

            // ---- Memory loads & stores ----
            I::I32Load(arg) => {
                let addr = effective_addr(pop_i32(&mut stack), *arg);
                let ma = store.instances[inst_addr.0 as usize].mem_addrs[0];
                stack.push(Val::I32(store.memory(ma).read_u32(addr)? as i32));
                pc += 1;
            }
            I::I64Load(arg) => {
                let addr = effective_addr(pop_i32(&mut stack), *arg);
                let ma = store.instances[inst_addr.0 as usize].mem_addrs[0];
                stack.push(Val::I64(store.memory(ma).read_u64(addr)? as i64));
                pc += 1;
            }
            I::F32Load(arg) => {
                let addr = effective_addr(pop_i32(&mut stack), *arg);
                let ma = store.instances[inst_addr.0 as usize].mem_addrs[0];
                stack.push(Val::F32(f32::from_bits(store.memory(ma).read_u32(addr)?)));
                pc += 1;
            }
            I::F64Load(arg) => {
                let addr = effective_addr(pop_i32(&mut stack), *arg);
                let ma = store.instances[inst_addr.0 as usize].mem_addrs[0];
                stack.push(Val::F64(f64::from_bits(store.memory(ma).read_u64(addr)?)));
                pc += 1;
            }
            I::I32Load8S(arg) => {
                let addr = effective_addr(pop_i32(&mut stack), *arg);
                let ma = store.instances[inst_addr.0 as usize].mem_addrs[0];
                stack.push(Val::I32(store.memory(ma).read_u8(addr)? as i8 as i32));
                pc += 1;
            }
            I::I32Load8U(arg) => {
                let addr = effective_addr(pop_i32(&mut stack), *arg);
                let ma = store.instances[inst_addr.0 as usize].mem_addrs[0];
                stack.push(Val::I32(store.memory(ma).read_u8(addr)? as i32));
                pc += 1;
            }
            I::I32Load16S(arg) => {
                let addr = effective_addr(pop_i32(&mut stack), *arg);
                let ma = store.instances[inst_addr.0 as usize].mem_addrs[0];
                stack.push(Val::I32(store.memory(ma).read_u16(addr)? as i16 as i32));
                pc += 1;
            }
            I::I32Load16U(arg) => {
                let addr = effective_addr(pop_i32(&mut stack), *arg);
                let ma = store.instances[inst_addr.0 as usize].mem_addrs[0];
                stack.push(Val::I32(store.memory(ma).read_u16(addr)? as i32));
                pc += 1;
            }
            I::I64Load8S(arg) => {
                let addr = effective_addr(pop_i32(&mut stack), *arg);
                let ma = store.instances[inst_addr.0 as usize].mem_addrs[0];
                stack.push(Val::I64(store.memory(ma).read_u8(addr)? as i8 as i64));
                pc += 1;
            }
            I::I64Load8U(arg) => {
                let addr = effective_addr(pop_i32(&mut stack), *arg);
                let ma = store.instances[inst_addr.0 as usize].mem_addrs[0];
                stack.push(Val::I64(store.memory(ma).read_u8(addr)? as i64));
                pc += 1;
            }
            I::I64Load16S(arg) => {
                let addr = effective_addr(pop_i32(&mut stack), *arg);
                let ma = store.instances[inst_addr.0 as usize].mem_addrs[0];
                stack.push(Val::I64(store.memory(ma).read_u16(addr)? as i16 as i64));
                pc += 1;
            }
            I::I64Load16U(arg) => {
                let addr = effective_addr(pop_i32(&mut stack), *arg);
                let ma = store.instances[inst_addr.0 as usize].mem_addrs[0];
                stack.push(Val::I64(store.memory(ma).read_u16(addr)? as i64));
                pc += 1;
            }
            I::I64Load32S(arg) => {
                let addr = effective_addr(pop_i32(&mut stack), *arg);
                let ma = store.instances[inst_addr.0 as usize].mem_addrs[0];
                stack.push(Val::I64(store.memory(ma).read_u32(addr)? as i32 as i64));
                pc += 1;
            }
            I::I64Load32U(arg) => {
                let addr = effective_addr(pop_i32(&mut stack), *arg);
                let ma = store.instances[inst_addr.0 as usize].mem_addrs[0];
                stack.push(Val::I64(store.memory(ma).read_u32(addr)? as i64));
                pc += 1;
            }
            I::I32Store(arg) => {
                let v = pop_i32(&mut stack) as u32;
                let addr = effective_addr(pop_i32(&mut stack), *arg);
                let ma = store.instances[inst_addr.0 as usize].mem_addrs[0];
                store.memory_mut(ma).write_u32(addr, v)?;
                pc += 1;
            }
            I::I64Store(arg) => {
                let v = pop_i64(&mut stack) as u64;
                let addr = effective_addr(pop_i32(&mut stack), *arg);
                let ma = store.instances[inst_addr.0 as usize].mem_addrs[0];
                store.memory_mut(ma).write_u64(addr, v)?;
                pc += 1;
            }
            I::F32Store(arg) => {
                let v = pop_f32(&mut stack).to_bits();
                let addr = effective_addr(pop_i32(&mut stack), *arg);
                let ma = store.instances[inst_addr.0 as usize].mem_addrs[0];
                store.memory_mut(ma).write_u32(addr, v)?;
                pc += 1;
            }
            I::F64Store(arg) => {
                let v = pop_f64(&mut stack).to_bits();
                let addr = effective_addr(pop_i32(&mut stack), *arg);
                let ma = store.instances[inst_addr.0 as usize].mem_addrs[0];
                store.memory_mut(ma).write_u64(addr, v)?;
                pc += 1;
            }
            I::I32Store8(arg) => {
                let v = pop_i32(&mut stack) as u8;
                let addr = effective_addr(pop_i32(&mut stack), *arg);
                let ma = store.instances[inst_addr.0 as usize].mem_addrs[0];
                store.memory_mut(ma).write_u8(addr, v)?;
                pc += 1;
            }
            I::I32Store16(arg) => {
                let v = pop_i32(&mut stack) as u16;
                let addr = effective_addr(pop_i32(&mut stack), *arg);
                let ma = store.instances[inst_addr.0 as usize].mem_addrs[0];
                store.memory_mut(ma).write_u16(addr, v)?;
                pc += 1;
            }
            I::I64Store8(arg) => {
                let v = pop_i64(&mut stack) as u8;
                let addr = effective_addr(pop_i32(&mut stack), *arg);
                let ma = store.instances[inst_addr.0 as usize].mem_addrs[0];
                store.memory_mut(ma).write_u8(addr, v)?;
                pc += 1;
            }
            I::I64Store16(arg) => {
                let v = pop_i64(&mut stack) as u16;
                let addr = effective_addr(pop_i32(&mut stack), *arg);
                let ma = store.instances[inst_addr.0 as usize].mem_addrs[0];
                store.memory_mut(ma).write_u16(addr, v)?;
                pc += 1;
            }
            I::I64Store32(arg) => {
                let v = pop_i64(&mut stack) as u32;
                let addr = effective_addr(pop_i32(&mut stack), *arg);
                let ma = store.instances[inst_addr.0 as usize].mem_addrs[0];
                store.memory_mut(ma).write_u32(addr, v)?;
                pc += 1;
            }
            I::MemorySize(mi) => {
                let ma = store.instances[inst_addr.0 as usize].mem_addrs[*mi as usize];
                stack.push(Val::I32(store.memory(ma).page_count() as i32));
                pc += 1;
            }
            I::MemoryGrow(mi) => {
                let delta = pop_i32(&mut stack) as u32;
                let ma = store.instances[inst_addr.0 as usize].mem_addrs[*mi as usize];
                let prev = store.memory_mut(ma).grow(delta);
                stack.push(Val::I32(prev));
                pc += 1;
            }
            I::MemoryFill(mi) => {
                let n = pop_i32(&mut stack) as u32;
                let val = pop_i32(&mut stack) as u8;
                let dst = pop_i32(&mut stack) as u32;
                let ma = store.instances[inst_addr.0 as usize].mem_addrs[*mi as usize];
                store.memory_mut(ma).fill(dst, val, n)?;
                pc += 1;
            }
            I::MemoryCopy { dst_mem, src_mem } => {
                let n = pop_i32(&mut stack) as u32;
                let src = pop_i32(&mut stack) as u32;
                let dst = pop_i32(&mut stack) as u32;
                let ma = store.instances[inst_addr.0 as usize].mem_addrs[*dst_mem as usize];
                let _ = src_mem;
                store.memory_mut(ma).copy_within_mem(dst, src, n)?;
                pc += 1;
            }
            I::MemoryInit { data_idx, mem_idx } => {
                let n = pop_i32(&mut stack) as u32;
                let s = pop_i32(&mut stack) as u32;
                let d = pop_i32(&mut stack) as u32;
                let (ma, bytes) = {
                    let inst = &store.instances[inst_addr.0 as usize];
                    let ma = inst.mem_addrs[*mem_idx as usize];
                    let seg_len = inst.data_segments[*data_idx as usize].as_ref().map_or(0, Vec::len);
                    if (s as u64 + n as u64) > seg_len as u64 {
                        return Err(Trap::MemoryOutOfBounds {
                            addr: s as u64,
                            size: n,
                            len: seg_len,
                        });
                    }
                    let slice = inst.data_segments[*data_idx as usize]
                        .as_ref()
                        .map(|v| v[s as usize..(s + n) as usize].to_vec())
                        .unwrap_or_default();
                    (ma, slice)
                };
                let mem = store.memory_mut(ma);
                let start = mem.check_range(d as u64, n)?;
                mem.data[start..start + bytes.len()].copy_from_slice(&bytes);
                pc += 1;
            }
            I::DataDrop(di) => {
                store.instances[inst_addr.0 as usize].data_segments[*di as usize] = None;
                pc += 1;
            }

            // ---- Constants ----
            I::I32Const(v) => {
                stack.push(Val::I32(*v));
                pc += 1;
            }
            I::I64Const(v) => {
                stack.push(Val::I64(*v));
                pc += 1;
            }
            I::F32Const(v) => {
                stack.push(Val::F32(*v));
                pc += 1;
            }
            I::F64Const(v) => {
                stack.push(Val::F64(*v));
                pc += 1;
            }

            // ---- i32 comparisons ----
            I::I32Eqz => {
                let a = pop_i32(&mut stack);
                stack.push(Val::I32(i32::from(a == 0)));
                pc += 1;
            }
            I::I32Eq => {
                let (b, a) = (pop_i32(&mut stack), pop_i32(&mut stack));
                stack.push(Val::I32(i32::from(a == b)));
                pc += 1;
            }
            I::I32Ne => {
                let (b, a) = (pop_i32(&mut stack), pop_i32(&mut stack));
                stack.push(Val::I32(i32::from(a != b)));
                pc += 1;
            }
            I::I32LtS => {
                let (b, a) = (pop_i32(&mut stack), pop_i32(&mut stack));
                stack.push(Val::I32(i32::from(a < b)));
                pc += 1;
            }
            I::I32LtU => {
                let (b, a) = (pop_i32(&mut stack) as u32, pop_i32(&mut stack) as u32);
                stack.push(Val::I32(i32::from(a < b)));
                pc += 1;
            }
            I::I32GtS => {
                let (b, a) = (pop_i32(&mut stack), pop_i32(&mut stack));
                stack.push(Val::I32(i32::from(a > b)));
                pc += 1;
            }
            I::I32GtU => {
                let (b, a) = (pop_i32(&mut stack) as u32, pop_i32(&mut stack) as u32);
                stack.push(Val::I32(i32::from(a > b)));
                pc += 1;
            }
            I::I32LeS => {
                let (b, a) = (pop_i32(&mut stack), pop_i32(&mut stack));
                stack.push(Val::I32(i32::from(a <= b)));
                pc += 1;
            }
            I::I32LeU => {
                let (b, a) = (pop_i32(&mut stack) as u32, pop_i32(&mut stack) as u32);
                stack.push(Val::I32(i32::from(a <= b)));
                pc += 1;
            }
            I::I32GeS => {
                let (b, a) = (pop_i32(&mut stack), pop_i32(&mut stack));
                stack.push(Val::I32(i32::from(a >= b)));
                pc += 1;
            }
            I::I32GeU => {
                let (b, a) = (pop_i32(&mut stack) as u32, pop_i32(&mut stack) as u32);
                stack.push(Val::I32(i32::from(a >= b)));
                pc += 1;
            }

            // ---- i64 comparisons ----
            I::I64Eqz => {
                let a = pop_i64(&mut stack);
                stack.push(Val::I32(i32::from(a == 0)));
                pc += 1;
            }
            I::I64Eq => {
                let (b, a) = (pop_i64(&mut stack), pop_i64(&mut stack));
                stack.push(Val::I32(i32::from(a == b)));
                pc += 1;
            }
            I::I64Ne => {
                let (b, a) = (pop_i64(&mut stack), pop_i64(&mut stack));
                stack.push(Val::I32(i32::from(a != b)));
                pc += 1;
            }
            I::I64LtS => {
                let (b, a) = (pop_i64(&mut stack), pop_i64(&mut stack));
                stack.push(Val::I32(i32::from(a < b)));
                pc += 1;
            }
            I::I64LtU => {
                let (b, a) = (pop_i64(&mut stack) as u64, pop_i64(&mut stack) as u64);
                stack.push(Val::I32(i32::from(a < b)));
                pc += 1;
            }
            I::I64GtS => {
                let (b, a) = (pop_i64(&mut stack), pop_i64(&mut stack));
                stack.push(Val::I32(i32::from(a > b)));
                pc += 1;
            }
            I::I64GtU => {
                let (b, a) = (pop_i64(&mut stack) as u64, pop_i64(&mut stack) as u64);
                stack.push(Val::I32(i32::from(a > b)));
                pc += 1;
            }
            I::I64LeS => {
                let (b, a) = (pop_i64(&mut stack), pop_i64(&mut stack));
                stack.push(Val::I32(i32::from(a <= b)));
                pc += 1;
            }
            I::I64LeU => {
                let (b, a) = (pop_i64(&mut stack) as u64, pop_i64(&mut stack) as u64);
                stack.push(Val::I32(i32::from(a <= b)));
                pc += 1;
            }
            I::I64GeS => {
                let (b, a) = (pop_i64(&mut stack), pop_i64(&mut stack));
                stack.push(Val::I32(i32::from(a >= b)));
                pc += 1;
            }
            I::I64GeU => {
                let (b, a) = (pop_i64(&mut stack) as u64, pop_i64(&mut stack) as u64);
                stack.push(Val::I32(i32::from(a >= b)));
                pc += 1;
            }

            // ---- f32 / f64 comparisons ----
            I::F32Eq => {
                let (b, a) = (pop_f32(&mut stack), pop_f32(&mut stack));
                stack.push(Val::I32(i32::from(a == b)));
                pc += 1;
            }
            I::F32Ne => {
                let (b, a) = (pop_f32(&mut stack), pop_f32(&mut stack));
                stack.push(Val::I32(i32::from(a != b)));
                pc += 1;
            }
            I::F32Lt => {
                let (b, a) = (pop_f32(&mut stack), pop_f32(&mut stack));
                stack.push(Val::I32(i32::from(a < b)));
                pc += 1;
            }
            I::F32Gt => {
                let (b, a) = (pop_f32(&mut stack), pop_f32(&mut stack));
                stack.push(Val::I32(i32::from(a > b)));
                pc += 1;
            }
            I::F32Le => {
                let (b, a) = (pop_f32(&mut stack), pop_f32(&mut stack));
                stack.push(Val::I32(i32::from(a <= b)));
                pc += 1;
            }
            I::F32Ge => {
                let (b, a) = (pop_f32(&mut stack), pop_f32(&mut stack));
                stack.push(Val::I32(i32::from(a >= b)));
                pc += 1;
            }
            I::F64Eq => {
                let (b, a) = (pop_f64(&mut stack), pop_f64(&mut stack));
                stack.push(Val::I32(i32::from(a == b)));
                pc += 1;
            }
            I::F64Ne => {
                let (b, a) = (pop_f64(&mut stack), pop_f64(&mut stack));
                stack.push(Val::I32(i32::from(a != b)));
                pc += 1;
            }
            I::F64Lt => {
                let (b, a) = (pop_f64(&mut stack), pop_f64(&mut stack));
                stack.push(Val::I32(i32::from(a < b)));
                pc += 1;
            }
            I::F64Gt => {
                let (b, a) = (pop_f64(&mut stack), pop_f64(&mut stack));
                stack.push(Val::I32(i32::from(a > b)));
                pc += 1;
            }
            I::F64Le => {
                let (b, a) = (pop_f64(&mut stack), pop_f64(&mut stack));
                stack.push(Val::I32(i32::from(a <= b)));
                pc += 1;
            }
            I::F64Ge => {
                let (b, a) = (pop_f64(&mut stack), pop_f64(&mut stack));
                stack.push(Val::I32(i32::from(a >= b)));
                pc += 1;
            }

            // ---- i32 arithmetic ----
            I::I32Clz => {
                let a = pop_i32(&mut stack);
                stack.push(Val::I32(a.leading_zeros() as i32));
                pc += 1;
            }
            I::I32Ctz => {
                let a = pop_i32(&mut stack);
                stack.push(Val::I32(a.trailing_zeros() as i32));
                pc += 1;
            }
            I::I32Popcnt => {
                let a = pop_i32(&mut stack);
                stack.push(Val::I32(a.count_ones() as i32));
                pc += 1;
            }
            I::I32Add => {
                let (b, a) = (pop_i32(&mut stack), pop_i32(&mut stack));
                stack.push(Val::I32(a.wrapping_add(b)));
                pc += 1;
            }
            I::I32Sub => {
                let (b, a) = (pop_i32(&mut stack), pop_i32(&mut stack));
                stack.push(Val::I32(a.wrapping_sub(b)));
                pc += 1;
            }
            I::I32Mul => {
                let (b, a) = (pop_i32(&mut stack), pop_i32(&mut stack));
                stack.push(Val::I32(a.wrapping_mul(b)));
                pc += 1;
            }
            I::I32DivS => {
                let (b, a) = (pop_i32(&mut stack), pop_i32(&mut stack));
                if b == 0 {
                    return Err(Trap::IntegerDivideByZero);
                }
                if a == i32::MIN && b == -1 {
                    return Err(Trap::IntegerOverflow);
                }
                stack.push(Val::I32(a.wrapping_div(b)));
                pc += 1;
            }
            I::I32DivU => {
                let (b, a) = (pop_i32(&mut stack) as u32, pop_i32(&mut stack) as u32);
                if b == 0 {
                    return Err(Trap::IntegerDivideByZero);
                }
                stack.push(Val::I32((a / b) as i32));
                pc += 1;
            }
            I::I32RemS => {
                let (b, a) = (pop_i32(&mut stack), pop_i32(&mut stack));
                if b == 0 {
                    return Err(Trap::IntegerDivideByZero);
                }
                stack.push(Val::I32(if a == i32::MIN && b == -1 { 0 } else { a.wrapping_rem(b) }));
                pc += 1;
            }
            I::I32RemU => {
                let (b, a) = (pop_i32(&mut stack) as u32, pop_i32(&mut stack) as u32);
                if b == 0 {
                    return Err(Trap::IntegerDivideByZero);
                }
                stack.push(Val::I32((a % b) as i32));
                pc += 1;
            }
            I::I32And => {
                let (b, a) = (pop_i32(&mut stack), pop_i32(&mut stack));
                stack.push(Val::I32(a & b));
                pc += 1;
            }
            I::I32Or => {
                let (b, a) = (pop_i32(&mut stack), pop_i32(&mut stack));
                stack.push(Val::I32(a | b));
                pc += 1;
            }
            I::I32Xor => {
                let (b, a) = (pop_i32(&mut stack), pop_i32(&mut stack));
                stack.push(Val::I32(a ^ b));
                pc += 1;
            }
            I::I32Shl => {
                let (b, a) = (pop_i32(&mut stack) as u32, pop_i32(&mut stack));
                stack.push(Val::I32(a.wrapping_shl(b)));
                pc += 1;
            }
            I::I32ShrS => {
                let (b, a) = (pop_i32(&mut stack) as u32, pop_i32(&mut stack));
                stack.push(Val::I32(a.wrapping_shr(b)));
                pc += 1;
            }
            I::I32ShrU => {
                let (b, a) = (pop_i32(&mut stack) as u32, pop_i32(&mut stack) as u32);
                stack.push(Val::I32(a.wrapping_shr(b) as i32));
                pc += 1;
            }
            I::I32Rotl => {
                let (b, a) = (pop_i32(&mut stack) as u32, pop_i32(&mut stack) as u32);
                stack.push(Val::I32(a.rotate_left(b & 31) as i32));
                pc += 1;
            }
            I::I32Rotr => {
                let (b, a) = (pop_i32(&mut stack) as u32, pop_i32(&mut stack) as u32);
                stack.push(Val::I32(a.rotate_right(b & 31) as i32));
                pc += 1;
            }

            // ---- i64 arithmetic ----
            I::I64Clz => {
                let a = pop_i64(&mut stack);
                stack.push(Val::I64(a.leading_zeros() as i64));
                pc += 1;
            }
            I::I64Ctz => {
                let a = pop_i64(&mut stack);
                stack.push(Val::I64(a.trailing_zeros() as i64));
                pc += 1;
            }
            I::I64Popcnt => {
                let a = pop_i64(&mut stack);
                stack.push(Val::I64(a.count_ones() as i64));
                pc += 1;
            }
            I::I64Add => {
                let (b, a) = (pop_i64(&mut stack), pop_i64(&mut stack));
                stack.push(Val::I64(a.wrapping_add(b)));
                pc += 1;
            }
            I::I64Sub => {
                let (b, a) = (pop_i64(&mut stack), pop_i64(&mut stack));
                stack.push(Val::I64(a.wrapping_sub(b)));
                pc += 1;
            }
            I::I64Mul => {
                let (b, a) = (pop_i64(&mut stack), pop_i64(&mut stack));
                stack.push(Val::I64(a.wrapping_mul(b)));
                pc += 1;
            }
            I::I64DivS => {
                let (b, a) = (pop_i64(&mut stack), pop_i64(&mut stack));
                if b == 0 {
                    return Err(Trap::IntegerDivideByZero);
                }
                if a == i64::MIN && b == -1 {
                    return Err(Trap::IntegerOverflow);
                }
                stack.push(Val::I64(a.wrapping_div(b)));
                pc += 1;
            }
            I::I64DivU => {
                let (b, a) = (pop_i64(&mut stack) as u64, pop_i64(&mut stack) as u64);
                if b == 0 {
                    return Err(Trap::IntegerDivideByZero);
                }
                stack.push(Val::I64((a / b) as i64));
                pc += 1;
            }
            I::I64RemS => {
                let (b, a) = (pop_i64(&mut stack), pop_i64(&mut stack));
                if b == 0 {
                    return Err(Trap::IntegerDivideByZero);
                }
                stack.push(Val::I64(if a == i64::MIN && b == -1 { 0 } else { a.wrapping_rem(b) }));
                pc += 1;
            }
            I::I64RemU => {
                let (b, a) = (pop_i64(&mut stack) as u64, pop_i64(&mut stack) as u64);
                if b == 0 {
                    return Err(Trap::IntegerDivideByZero);
                }
                stack.push(Val::I64((a % b) as i64));
                pc += 1;
            }
            I::I64And => {
                let (b, a) = (pop_i64(&mut stack), pop_i64(&mut stack));
                stack.push(Val::I64(a & b));
                pc += 1;
            }
            I::I64Or => {
                let (b, a) = (pop_i64(&mut stack), pop_i64(&mut stack));
                stack.push(Val::I64(a | b));
                pc += 1;
            }
            I::I64Xor => {
                let (b, a) = (pop_i64(&mut stack), pop_i64(&mut stack));
                stack.push(Val::I64(a ^ b));
                pc += 1;
            }
            I::I64Shl => {
                let (b, a) = (pop_i64(&mut stack) as u32, pop_i64(&mut stack));
                stack.push(Val::I64(a.wrapping_shl(b)));
                pc += 1;
            }
            I::I64ShrS => {
                let (b, a) = (pop_i64(&mut stack) as u32, pop_i64(&mut stack));
                stack.push(Val::I64(a.wrapping_shr(b)));
                pc += 1;
            }
            I::I64ShrU => {
                let (b, a) = (pop_i64(&mut stack) as u32, pop_i64(&mut stack) as u64);
                stack.push(Val::I64(a.wrapping_shr(b) as i64));
                pc += 1;
            }
            I::I64Rotl => {
                let (b, a) = (pop_i64(&mut stack) as u32, pop_i64(&mut stack) as u64);
                stack.push(Val::I64(a.rotate_left(b & 63) as i64));
                pc += 1;
            }
            I::I64Rotr => {
                let (b, a) = (pop_i64(&mut stack) as u32, pop_i64(&mut stack) as u64);
                stack.push(Val::I64(a.rotate_right(b & 63) as i64));
                pc += 1;
            }

            // ---- f32 arithmetic ----
            I::F32Abs => {
                let a = pop_f32(&mut stack);
                stack.push(Val::F32(a.abs()));
                pc += 1;
            }
            I::F32Neg => {
                let a = pop_f32(&mut stack);
                stack.push(Val::F32(-a));
                pc += 1;
            }
            I::F32Ceil => {
                let a = pop_f32(&mut stack);
                stack.push(Val::F32(a.ceil()));
                pc += 1;
            }
            I::F32Floor => {
                let a = pop_f32(&mut stack);
                stack.push(Val::F32(a.floor()));
                pc += 1;
            }
            I::F32Trunc => {
                let a = pop_f32(&mut stack);
                stack.push(Val::F32(a.trunc()));
                pc += 1;
            }
            I::F32Nearest => {
                let a = pop_f32(&mut stack);
                stack.push(Val::F32(a.round_ties_even()));
                pc += 1;
            }
            I::F32Sqrt => {
                let a = pop_f32(&mut stack);
                stack.push(Val::F32(a.sqrt()));
                pc += 1;
            }
            I::F32Add => {
                let (b, a) = (pop_f32(&mut stack), pop_f32(&mut stack));
                stack.push(Val::F32(a + b));
                pc += 1;
            }
            I::F32Sub => {
                let (b, a) = (pop_f32(&mut stack), pop_f32(&mut stack));
                stack.push(Val::F32(a - b));
                pc += 1;
            }
            I::F32Mul => {
                let (b, a) = (pop_f32(&mut stack), pop_f32(&mut stack));
                stack.push(Val::F32(a * b));
                pc += 1;
            }
            I::F32Div => {
                let (b, a) = (pop_f32(&mut stack), pop_f32(&mut stack));
                stack.push(Val::F32(a / b));
                pc += 1;
            }
            I::F32Min => {
                let (b, a) = (pop_f32(&mut stack), pop_f32(&mut stack));
                stack.push(Val::F32(wasm_f32_min(a, b)));
                pc += 1;
            }
            I::F32Max => {
                let (b, a) = (pop_f32(&mut stack), pop_f32(&mut stack));
                stack.push(Val::F32(wasm_f32_max(a, b)));
                pc += 1;
            }
            I::F32Copysign => {
                let (b, a) = (pop_f32(&mut stack), pop_f32(&mut stack));
                stack.push(Val::F32(a.copysign(b)));
                pc += 1;
            }

            // ---- f64 arithmetic ----
            I::F64Abs => {
                let a = pop_f64(&mut stack);
                stack.push(Val::F64(a.abs()));
                pc += 1;
            }
            I::F64Neg => {
                let a = pop_f64(&mut stack);
                stack.push(Val::F64(-a));
                pc += 1;
            }
            I::F64Ceil => {
                let a = pop_f64(&mut stack);
                stack.push(Val::F64(a.ceil()));
                pc += 1;
            }
            I::F64Floor => {
                let a = pop_f64(&mut stack);
                stack.push(Val::F64(a.floor()));
                pc += 1;
            }
            I::F64Trunc => {
                let a = pop_f64(&mut stack);
                stack.push(Val::F64(a.trunc()));
                pc += 1;
            }
            I::F64Nearest => {
                let a = pop_f64(&mut stack);
                stack.push(Val::F64(a.round_ties_even()));
                pc += 1;
            }
            I::F64Sqrt => {
                let a = pop_f64(&mut stack);
                stack.push(Val::F64(a.sqrt()));
                pc += 1;
            }
            I::F64Add => {
                let (b, a) = (pop_f64(&mut stack), pop_f64(&mut stack));
                stack.push(Val::F64(a + b));
                pc += 1;
            }
            I::F64Sub => {
                let (b, a) = (pop_f64(&mut stack), pop_f64(&mut stack));
                stack.push(Val::F64(a - b));
                pc += 1;
            }
            I::F64Mul => {
                let (b, a) = (pop_f64(&mut stack), pop_f64(&mut stack));
                stack.push(Val::F64(a * b));
                pc += 1;
            }
            I::F64Div => {
                let (b, a) = (pop_f64(&mut stack), pop_f64(&mut stack));
                stack.push(Val::F64(a / b));
                pc += 1;
            }
            I::F64Min => {
                let (b, a) = (pop_f64(&mut stack), pop_f64(&mut stack));
                stack.push(Val::F64(wasm_f64_min(a, b)));
                pc += 1;
            }
            I::F64Max => {
                let (b, a) = (pop_f64(&mut stack), pop_f64(&mut stack));
                stack.push(Val::F64(wasm_f64_max(a, b)));
                pc += 1;
            }
            I::F64Copysign => {
                let (b, a) = (pop_f64(&mut stack), pop_f64(&mut stack));
                stack.push(Val::F64(a.copysign(b)));
                pc += 1;
            }

            // ---- Conversions & sign-extensions ----
            I::I32WrapI64 => {
                let a = pop_i64(&mut stack);
                stack.push(Val::I32(a as i32));
                pc += 1;
            }
            I::I32TruncF32S => {
                let v = trunc_f32_to_i32_s(pop_f32(&mut stack))?;
                stack.push(Val::I32(v));
                pc += 1;
            }
            I::I32TruncF32U => {
                let v = trunc_f32_to_i32_u(pop_f32(&mut stack))?;
                stack.push(Val::I32(v));
                pc += 1;
            }
            I::I32TruncF64S => {
                let v = trunc_f64_to_i32_s(pop_f64(&mut stack))?;
                stack.push(Val::I32(v));
                pc += 1;
            }
            I::I32TruncF64U => {
                let v = trunc_f64_to_i32_u(pop_f64(&mut stack))?;
                stack.push(Val::I32(v));
                pc += 1;
            }
            I::I64ExtendI32S => {
                let a = pop_i32(&mut stack);
                stack.push(Val::I64(a as i64));
                pc += 1;
            }
            I::I64ExtendI32U => {
                let a = pop_i32(&mut stack) as u32;
                stack.push(Val::I64(a as i64));
                pc += 1;
            }
            I::I64TruncF32S => {
                let v = trunc_f32_to_i64_s(pop_f32(&mut stack))?;
                stack.push(Val::I64(v));
                pc += 1;
            }
            I::I64TruncF32U => {
                let v = trunc_f32_to_i64_u(pop_f32(&mut stack))?;
                stack.push(Val::I64(v));
                pc += 1;
            }
            I::I64TruncF64S => {
                let v = trunc_f64_to_i64_s(pop_f64(&mut stack))?;
                stack.push(Val::I64(v));
                pc += 1;
            }
            I::I64TruncF64U => {
                let v = trunc_f64_to_i64_u(pop_f64(&mut stack))?;
                stack.push(Val::I64(v));
                pc += 1;
            }
            I::F32ConvertI32S => {
                let a = pop_i32(&mut stack);
                stack.push(Val::F32(a as f32));
                pc += 1;
            }
            I::F32ConvertI32U => {
                let a = pop_i32(&mut stack) as u32;
                stack.push(Val::F32(a as f32));
                pc += 1;
            }
            I::F32ConvertI64S => {
                let a = pop_i64(&mut stack);
                stack.push(Val::F32(a as f32));
                pc += 1;
            }
            I::F32ConvertI64U => {
                let a = pop_i64(&mut stack) as u64;
                stack.push(Val::F32(a as f32));
                pc += 1;
            }
            I::F32DemoteF64 => {
                let a = pop_f64(&mut stack);
                stack.push(Val::F32(a as f32));
                pc += 1;
            }
            I::F64ConvertI32S => {
                let a = pop_i32(&mut stack);
                stack.push(Val::F64(a as f64));
                pc += 1;
            }
            I::F64ConvertI32U => {
                let a = pop_i32(&mut stack) as u32;
                stack.push(Val::F64(a as f64));
                pc += 1;
            }
            I::F64ConvertI64S => {
                let a = pop_i64(&mut stack);
                stack.push(Val::F64(a as f64));
                pc += 1;
            }
            I::F64ConvertI64U => {
                let a = pop_i64(&mut stack) as u64;
                stack.push(Val::F64(a as f64));
                pc += 1;
            }
            I::F64PromoteF32 => {
                let a = pop_f32(&mut stack);
                stack.push(Val::F64(a as f64));
                pc += 1;
            }
            I::I32ReinterpretF32 => {
                let a = pop_f32(&mut stack);
                stack.push(Val::I32(a.to_bits() as i32));
                pc += 1;
            }
            I::I64ReinterpretF64 => {
                let a = pop_f64(&mut stack);
                stack.push(Val::I64(a.to_bits() as i64));
                pc += 1;
            }
            I::F32ReinterpretI32 => {
                let a = pop_i32(&mut stack);
                stack.push(Val::F32(f32::from_bits(a as u32)));
                pc += 1;
            }
            I::F64ReinterpretI64 => {
                let a = pop_i64(&mut stack);
                stack.push(Val::F64(f64::from_bits(a as u64)));
                pc += 1;
            }
            I::I32Extend8S => {
                let a = pop_i32(&mut stack);
                stack.push(Val::I32(a as i8 as i32));
                pc += 1;
            }
            I::I32Extend16S => {
                let a = pop_i32(&mut stack);
                stack.push(Val::I32(a as i16 as i32));
                pc += 1;
            }
            I::I64Extend8S => {
                let a = pop_i64(&mut stack);
                stack.push(Val::I64(a as i8 as i64));
                pc += 1;
            }
            I::I64Extend16S => {
                let a = pop_i64(&mut stack);
                stack.push(Val::I64(a as i16 as i64));
                pc += 1;
            }
            I::I64Extend32S => {
                let a = pop_i64(&mut stack);
                stack.push(Val::I64(a as i32 as i64));
                pc += 1;
            }
            I::I32TruncSatF32S => {
                let a = pop_f32(&mut stack);
                stack.push(Val::I32(a as i32));
                pc += 1;
            }
            I::I32TruncSatF32U => {
                let a = pop_f32(&mut stack);
                stack.push(Val::I32((a as u32) as i32));
                pc += 1;
            }
            I::I32TruncSatF64S => {
                let a = pop_f64(&mut stack);
                stack.push(Val::I32(a as i32));
                pc += 1;
            }
            I::I32TruncSatF64U => {
                let a = pop_f64(&mut stack);
                stack.push(Val::I32((a as u32) as i32));
                pc += 1;
            }
            I::I64TruncSatF32S => {
                let a = pop_f32(&mut stack);
                stack.push(Val::I64(a as i64));
                pc += 1;
            }
            I::I64TruncSatF32U => {
                let a = pop_f32(&mut stack);
                stack.push(Val::I64((a as u64) as i64));
                pc += 1;
            }
            I::I64TruncSatF64S => {
                let a = pop_f64(&mut stack);
                stack.push(Val::I64(a as i64));
                pc += 1;
            }
            I::I64TruncSatF64U => {
                let a = pop_f64(&mut stack);
                stack.push(Val::I64((a as u64) as i64));
                pc += 1;
            }
        }
    }

    Ok(stack)
}
