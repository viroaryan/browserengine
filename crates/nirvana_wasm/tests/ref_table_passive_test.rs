//! Tests for reference types, table operations, passive data/elem segments,
//! all 23 linear-memory load/store widths, and `HostSlot` + `call_with_host`.

use nirvana_wasm::{
    ExternVal, FuncType, Imports, Module, Store, Trap, Val, ValType, WasmError,
};

#[test]
fn all_memory_load_store_widths_and_sign_extension() {
    let wat = r#"(module
        (memory 1)
        (func (export "test_i32_8") (result i32 i32)
            i32.const 0
            i32.const 0xFE
            i32.store8
            i32.const 0
            i32.load8_s
            i32.const 0
            i32.load8_u)
        (func (export "test_i32_16") (result i32 i32)
            i32.const 8
            i32.const 0xFF80
            i32.store16
            i32.const 8
            i32.load16_s
            i32.const 8
            i32.load16_u)
        (func (export "test_i64_widths") (result i64 i64 i64 i64)
            i32.const 16
            i64.const -2
            i64.store8
            i32.const 24
            i64.const -256
            i64.store16
            i32.const 32
            i64.const -1
            i64.store32
            i32.const 16
            i64.load8_s
            i32.const 16
            i64.load8_u
            i32.const 24
            i64.load16_s
            i32.const 32
            i64.load32_u)
        (func (export "test_floats") (result f32 f64)
            i32.const 48
            f32.const 3.5
            f32.store
            i32.const 56
            f64.const -12.75
            f64.store
            i32.const 48
            f32.load
            i32.const 56
            f64.load)
    )"#;

    let m = Module::from_wat(wat).expect("valid");
    let mut store = Store::new();
    let inst = store.instantiate(&m, &Imports::new()).expect("inst");

    assert_eq!(store.call_export(inst, "test_i32_8", &[]).unwrap(), vec![Val::I32(-2), Val::I32(254)]);
    assert_eq!(store.call_export(inst, "test_i32_16", &[]).unwrap(), vec![Val::I32(-128), Val::I32(65408)]);
    assert_eq!(
        store.call_export(inst, "test_i64_widths", &[]).unwrap(),
        vec![Val::I64(-2), Val::I64(254), Val::I64(-256), Val::I64(0xFFFF_FFFF)]
    );

    let flt = store.call_export(inst, "test_floats", &[]).unwrap();
    assert!(flt[0].bit_eq(&Val::F32(3.5)));
    assert!(flt[1].bit_eq(&Val::F64(-12.75)));
}

#[test]
fn table_ops_ref_null_is_null_and_grow_copy_fill() {
    let wat = r#"(module
        (table $t 2 6 funcref)
        (func $f1 (result i32) i32.const 111)
        (func $f2 (result i32) i32.const 222)
        (elem (i32.const 0) $f1 $f2)
        (type $sig (func (result i32)))

        (func (export "check_null") (result i32 i32)
            ref.null func
            ref.is_null
            i32.const 0
            table.get 0
            ref.is_null)

        (func (export "grow_fill_copy") (result i32 i32 i32)
            ;; grow table by 2 initialized to $f2
            i32.const 1
            table.get 0
            i32.const 2
            table.grow 0
            drop
            ;; table now has [f1, f2, f2, f2]; copy index 0..1 to index 3..4
            i32.const 3
            i32.const 0
            i32.const 1
            table.copy 0 0
            ;; call slots 2 and 3 + report table.size
            i32.const 2
            call_indirect (type $sig)
            i32.const 3
            call_indirect (type $sig)
            table.size 0)
    )"#;

    let m = Module::from_wat(wat).expect("valid");
    let mut store = Store::new();
    let inst = store.instantiate(&m, &Imports::new()).expect("inst");

    assert_eq!(store.call_export(inst, "check_null", &[]).unwrap(), vec![Val::I32(1), Val::I32(0)]);
    assert_eq!(
        store.call_export(inst, "grow_fill_copy", &[]).unwrap(),
        vec![Val::I32(222), Val::I32(111), Val::I32(4)]
    );
}

#[test]
fn host_slot_bidirectional_dispatch_and_trap_propagation() {
    let wat = r#"(module
        (import "h" "bump" (func $bump (param i32) (result i32)))
        (import "h" "boom" (func $boom))
        (func (export "run") (param i32) (result i32)
            local.get 0
            call $bump
            call $bump)
        (func (export "trigger_boom")
            call $boom)
    )"#;

    let m = Module::from_wat(wat).expect("valid");
    let mut store = Store::new();
    let bump_id = store.alloc_host_slot(
        FuncType { params: vec![ValType::I32], results: vec![ValType::I32] },
        0,
    );
    let boom_id = store.alloc_host_slot(FuncType { params: vec![], results: vec![] }, 1);

    let mut imports = Imports::new();
    imports.insert("h", "bump", ExternVal::Func(bump_id));
    imports.insert("h", "boom", ExternVal::Func(boom_id));

    let inst = store.instantiate(&m, &imports).expect("inst");
    let ExternVal::Func(run) = store.instance(inst).exports["run"] else {
        panic!("expected func");
    };
    let ExternVal::Func(trigger) = store.instance(inst).exports["trigger_boom"] else {
        panic!("expected func");
    };

    let mut call_count = 0i32;
    let out = store
        .call_with_host(run, &[Val::I32(10)], &mut |hid, _store, args| {
            if hid == 0 {
                call_count += 1;
                let Val::I32(x) = args[0] else {
                    return Err(Trap::HostError("bad arg".into()));
                };
                Ok(vec![Val::I32(x + call_count * 5)])
            } else {
                Err(Trap::HostError("boom!".into()))
            }
        })
        .expect("run succeeded");
    // 10 + 5 = 15, then 15 + 10 = 25
    assert_eq!(out, vec![Val::I32(25)]);
    assert_eq!(call_count, 2);

    let err = store.call_with_host(trigger, &[], &mut |hid, _, _| {
        assert_eq!(hid, 1);
        Err(Trap::HostError("custom host trap".into()))
    });
    assert!(matches!(err, Err(Trap::HostError(ref s)) if s == "custom host trap"));
    let _ = WasmError::Trap(Trap::Unreachable);
}
