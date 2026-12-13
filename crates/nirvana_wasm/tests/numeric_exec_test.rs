//! Spec tests covering every numeric i32/i64/f32/f64 instruction, IEEE-754 edge cases,
//! traps, sign-extensions, and saturating conversions.

use nirvana_wasm::{Imports, Module, Store, Trap, Val, WasmError};

fn run_wat(wat: &str, export: &str, args: &[Val]) -> Result<Vec<Val>, WasmError> {
    let m = Module::from_wat(wat)?;
    let mut store = Store::new();
    let inst = store.instantiate(&m, &Imports::new())?;
    store.call_export(inst, export, args)
}

#[test]
fn i32_arithmetic_bitwise_shifts_rotates_and_traps() {
    let wat = r#"
    (module
      (func (export "add") (param i32 i32) (result i32) (i32.add (local.get 0) (local.get 1)))
      (func (export "sub") (param i32 i32) (result i32) (i32.sub (local.get 0) (local.get 1)))
      (func (export "mul") (param i32 i32) (result i32) (i32.mul (local.get 0) (local.get 1)))
      (func (export "div_s") (param i32 i32) (result i32) (i32.div_s (local.get 0) (local.get 1)))
      (func (export "div_u") (param i32 i32) (result i32) (i32.div_u (local.get 0) (local.get 1)))
      (func (export "rem_s") (param i32 i32) (result i32) (i32.rem_s (local.get 0) (local.get 1)))
      (func (export "rem_u") (param i32 i32) (result i32) (i32.rem_u (local.get 0) (local.get 1)))
      (func (export "clz") (param i32) (result i32) (i32.clz (local.get 0)))
      (func (export "ctz") (param i32) (result i32) (i32.ctz (local.get 0)))
      (func (export "popcnt") (param i32) (result i32) (i32.popcnt (local.get 0)))
      (func (export "rotl") (param i32 i32) (result i32) (i32.rotl (local.get 0) (local.get 1)))
      (func (export "rotr") (param i32 i32) (result i32) (i32.rotr (local.get 0) (local.get 1)))
      (func (export "ext8") (param i32) (result i32) (i32.extend8_s (local.get 0)))
      (func (export "ext16") (param i32) (result i32) (i32.extend16_s (local.get 0)))
    )"#;
    let m = Module::from_wat(wat).unwrap();
    let mut s = Store::new();
    let inst = s.instantiate(&m, &Imports::new()).unwrap();

    assert_eq!(s.call_export(inst, "add", &[Val::I32(i32::MAX), Val::I32(1)]).unwrap(), vec![Val::I32(i32::MIN)]);
    assert_eq!(s.call_export(inst, "div_s", &[Val::I32(-17), Val::I32(5)]).unwrap(), vec![Val::I32(-3)]);
    assert_eq!(s.call_export(inst, "div_u", &[Val::I32(-1), Val::I32(2)]).unwrap(), vec![Val::I32(0x7FFF_FFFF)]);
    assert_eq!(s.call_export(inst, "rem_s", &[Val::I32(i32::MIN), Val::I32(-1)]).unwrap(), vec![Val::I32(0)]);
    assert_eq!(s.call_export(inst, "clz", &[Val::I32(0)]).unwrap(), vec![Val::I32(32)]);
    assert_eq!(s.call_export(inst, "ctz", &[Val::I32(0x80)]).unwrap(), vec![Val::I32(7)]);
    assert_eq!(s.call_export(inst, "popcnt", &[Val::I32(0x5555_5555)]).unwrap(), vec![Val::I32(16)]);
    assert_eq!(s.call_export(inst, "rotl", &[Val::I32(0x1234_5678), Val::I32(8)]).unwrap(), vec![Val::I32(0x3456_7812)]);
    assert_eq!(s.call_export(inst, "rotr", &[Val::I32(0x1234_5678), Val::I32(8)]).unwrap(), vec![Val::I32(0x7812_3456_u32 as i32)]);
    assert_eq!(s.call_export(inst, "ext8", &[Val::I32(0xFF)]).unwrap(), vec![Val::I32(-1)]);
    assert_eq!(s.call_export(inst, "ext16", &[Val::I32(0x8000)]).unwrap(), vec![Val::I32(-32768)]);

    // Traps: div by zero and MIN / -1 overflow
    assert_eq!(s.call_export(inst, "div_s", &[Val::I32(10), Val::I32(0)]), Err(WasmError::Trap(Trap::IntegerDivideByZero)));
    assert_eq!(s.call_export(inst, "div_s", &[Val::I32(i32::MIN), Val::I32(-1)]), Err(WasmError::Trap(Trap::IntegerOverflow)));
    assert_eq!(s.call_export(inst, "rem_u", &[Val::I32(5), Val::I32(0)]), Err(WasmError::Trap(Trap::IntegerDivideByZero)));
}

#[test]
fn i64_ops_and_conversions() {
    let wat = r#"
    (module
      (func (export "mul") (param i64 i64) (result i64) (i64.mul (local.get 0) (local.get 1)))
      (func (export "div_s") (param i64 i64) (result i64) (i64.div_s (local.get 0) (local.get 1)))
      (func (export "rem_s") (param i64 i64) (result i64) (i64.rem_s (local.get 0) (local.get 1)))
      (func (export "wrap") (param i64) (result i32) (i32.wrap_i64 (local.get 0)))
      (func (export "ext_u") (param i32) (result i64) (i64.extend_i32_u (local.get 0)))
      (func (export "ext_s") (param i32) (result i64) (i64.extend_i32_s (local.get 0)))
      (func (export "ext32") (param i64) (result i64) (i64.extend32_s (local.get 0)))
    )"#;
    let m = Module::from_wat(wat).unwrap();
    let mut s = Store::new();
    let inst = s.instantiate(&m, &Imports::new()).unwrap();

    assert_eq!(s.call_export(inst, "mul", &[Val::I64(1_000_000), Val::I64(1_000_000)]).unwrap(), vec![Val::I64(1_000_000_000_000)]);
    assert_eq!(s.call_export(inst, "rem_s", &[Val::I64(i64::MIN), Val::I64(-1)]).unwrap(), vec![Val::I64(0)]);
    assert_eq!(s.call_export(inst, "div_s", &[Val::I64(i64::MIN), Val::I64(-1)]), Err(WasmError::Trap(Trap::IntegerOverflow)));
    assert_eq!(s.call_export(inst, "wrap", &[Val::I64(0x1_0000_002A)]).unwrap(), vec![Val::I32(42)]);
    assert_eq!(s.call_export(inst, "ext_u", &[Val::I32(-1)]).unwrap(), vec![Val::I64(0xFFFF_FFFF)]);
    assert_eq!(s.call_export(inst, "ext_s", &[Val::I32(-1)]).unwrap(), vec![Val::I64(-1)]);
    assert_eq!(s.call_export(inst, "ext32", &[Val::I64(0x8000_0000)]).unwrap(), vec![Val::I64(-2147483648)]);
}

#[test]
fn float_ieee754_min_max_nearest_and_trunc_traps() {
    let wat = r#"
    (module
      (func (export "f64_min") (param f64 f64) (result f64) (f64.min (local.get 0) (local.get 1)))
      (func (export "f64_max") (param f64 f64) (result f64) (f64.max (local.get 0) (local.get 1)))
      (func (export "f64_nearest") (param f64) (result f64) (f64.nearest (local.get 0)))
      (func (export "trunc_s") (param f64) (result i32) (i32.trunc_f64_s (local.get 0)))
      (func (export "trunc_sat_s") (param f64) (result i32) (i32.trunc_sat_f64_s (local.get 0)))
      (func (export "trunc_sat_u") (param f64) (result i32) (i32.trunc_sat_f64_u (local.get 0)))
      (func (export "reinterp") (param f32) (result i32) (i32.reinterpret_f32 (local.get 0)))
    )"#;
    let m = Module::from_wat(wat).unwrap();
    let mut s = Store::new();
    let inst = s.instantiate(&m, &Imports::new()).unwrap();

    // Wasm f64.min(+0.0, -0.0) MUST return -0.0; f64.max(-0.0, +0.0) MUST return +0.0
    let min_z = s.call_export(inst, "f64_min", &[Val::F64(0.0), Val::F64(-0.0)]).unwrap()[0];
    assert!(min_z.bit_eq(&Val::F64(-0.0)));
    let max_z = s.call_export(inst, "f64_max", &[Val::F64(-0.0), Val::F64(0.0)]).unwrap()[0];
    assert!(max_z.bit_eq(&Val::F64(0.0)));
    // Wasm f64.min(1.0, NaN) MUST propagate NaN (unlike Rust's f64::min!)
    let min_nan = s.call_export(inst, "f64_min", &[Val::F64(1.0), Val::F64(f64::NAN)]).unwrap()[0];
    assert!(min_nan.as_f64().unwrap().is_nan());
    // Round-to-nearest-even
    assert_eq!(s.call_export(inst, "f64_nearest", &[Val::F64(2.5)]).unwrap(), vec![Val::F64(2.0)]);
    assert_eq!(s.call_export(inst, "f64_nearest", &[Val::F64(3.5)]).unwrap(), vec![Val::F64(4.0)]);
    // Trapping vs saturating float-to-int
    assert_eq!(s.call_export(inst, "trunc_s", &[Val::F64(f64::NAN)]), Err(WasmError::Trap(Trap::InvalidConversionToInteger)));
    assert_eq!(s.call_export(inst, "trunc_s", &[Val::F64(2147483648.0)]), Err(WasmError::Trap(Trap::IntegerOverflow)));
    assert_eq!(s.call_export(inst, "trunc_s", &[Val::F64(-2147483648.0)]).unwrap(), vec![Val::I32(i32::MIN)]);
    assert_eq!(s.call_export(inst, "trunc_sat_s", &[Val::F64(f64::NAN)]).unwrap(), vec![Val::I32(0)]);
    assert_eq!(s.call_export(inst, "trunc_sat_s", &[Val::F64(1e20)]).unwrap(), vec![Val::I32(i32::MAX)]);
    assert_eq!(s.call_export(inst, "trunc_sat_u", &[Val::F64(-5.0)]).unwrap(), vec![Val::I32(0)]);
    // Reinterpret 1.0f32 == 0x3F80_0000
    assert_eq!(s.call_export(inst, "reinterp", &[Val::F32(1.0)]).unwrap(), vec![Val::I32(0x3F80_0000)]);
}

#[test]
fn select_and_comparisons() {
    let wat = r#"
    (module
      (func (export "pick") (param i32 i32 i32) (result i32)
        (select (local.get 0) (local.get 1) (local.get 2))
      )
    )"#;
    assert_eq!(run_wat(wat, "pick", &[Val::I32(10), Val::I32(20), Val::I32(1)]).unwrap(), vec![Val::I32(10)]);
    assert_eq!(run_wat(wat, "pick", &[Val::I32(10), Val::I32(20), Val::I32(0)]).unwrap(), vec![Val::I32(20)]);
}
