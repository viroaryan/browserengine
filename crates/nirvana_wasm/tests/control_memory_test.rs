//! Control flow, multi-value blocks, indirect calls, linear memory, bulk memory,
//! host imports, start functions, call stack limits, and fuel metering tests.

use std::rc::Rc;

use nirvana_wasm::{ExternVal, FuncType, Imports, Module, Store, Trap, Val, ValType, WasmError};

#[test]
fn br_table_loops_and_multivalue_blocks() {
    let wat = r#"
    (module
      (func (export "switch") (param $x i32) (result i32)
        (block $d (result i32)
          (block $b2
            (block $b1
              (block $b0
                (local.get $x)
                (br_table $b0 $b1 $b2)
              )
              (br $d (i32.const 100))
            )
            (br $d (i32.const 200))
          )
          (i32.const 300)
        )
      )
      (func (export "swap") (param i32 i64) (result i64 i32)
        (local.get 0)
        (local.get 1)
        (block (param i32 i64) (result i64 i32)
          (drop)
          (drop)
          (local.get 1)
          (local.get 0)
        )
      )
    )"#;
    let m = Module::from_wat(wat).unwrap();
    let mut s = Store::new();
    let inst = s.instantiate(&m, &Imports::new()).unwrap();

    assert_eq!(s.call_export(inst, "switch", &[Val::I32(0)]).unwrap(), vec![Val::I32(100)]);
    assert_eq!(s.call_export(inst, "switch", &[Val::I32(1)]).unwrap(), vec![Val::I32(200)]);
    assert_eq!(s.call_export(inst, "switch", &[Val::I32(2)]).unwrap(), vec![Val::I32(300)]);
    assert_eq!(s.call_export(inst, "swap", &[Val::I32(7), Val::I64(99)]).unwrap(), vec![Val::I64(99), Val::I32(7)]);
}

#[test]
fn linear_memory_bulk_ops_and_oob_trap() {
    let wat = r#"
    (module
      (memory (export "mem") 1 2)
      (data (i32.const 16) "Nirvana")
      (func (export "grow") (param i32) (result i32) (memory.grow (local.get 0)))
      (func (export "size") (result i32) (memory.size))
      (func (export "load_u8") (param i32) (result i32) (i32.load8_u (local.get 0)))
      (func (export "load_wrap") (param i32) (result i32) (i32.load offset=4 (local.get 0)))
      (func (export "fill_and_copy")
        (memory.fill (i32.const 64) (i32.const 0x41) (i32.const 8))
        (memory.copy (i32.const 100) (i32.const 16) (i32.const 7))
      )
    )"#;
    let m = Module::from_wat(wat).unwrap();
    let mut s = Store::new();
    let inst = s.instantiate(&m, &Imports::new()).unwrap();

    // Active data initialized at offset 16
    assert_eq!(s.call_export(inst, "load_u8", &[Val::I32(16)]).unwrap(), vec![Val::I32(b'N' as i32)]);
    assert_eq!(s.call_export(inst, "load_u8", &[Val::I32(22)]).unwrap(), vec![Val::I32(b'a' as i32)]);
    // memory.fill + memory.copy
    s.call_export(inst, "fill_and_copy", &[]).unwrap();
    assert_eq!(s.call_export(inst, "load_u8", &[Val::I32(64)]).unwrap(), vec![Val::I32(0x41)]);
    assert_eq!(s.call_export(inst, "load_u8", &[Val::I32(100)]).unwrap(), vec![Val::I32(b'N' as i32)]);
    // memory.grow within and past max
    assert_eq!(s.call_export(inst, "grow", &[Val::I32(1)]).unwrap(), vec![Val::I32(1)]);
    assert_eq!(s.call_export(inst, "size", &[]).unwrap(), vec![Val::I32(2)]);
    assert_eq!(s.call_export(inst, "grow", &[Val::I32(1)]).unwrap(), vec![Val::I32(-1)]);
    // Address wrap-around (`0xFFFF_FFFC + offset 4`) MUST trap OOB, never wrap to 0!
    assert!(matches!(
        s.call_export(inst, "load_wrap", &[Val::I32(-4)]),
        Err(WasmError::Trap(Trap::MemoryOutOfBounds { .. }))
    ));
}

#[test]
fn call_indirect_table_dispatch_and_traps() {
    let wat = r#"
    (module
      (type $bin (func (param i32 i32) (result i32)))
      (type $un (func (param i32) (result i32)))
      (table 4 funcref)
      (elem (i32.const 0) func $add $sub $neg)
      (func $add (type $bin) (i32.add (local.get 0) (local.get 1)))
      (func $sub (type $bin) (i32.sub (local.get 0) (local.get 1)))
      (func $neg (type $un) (i32.sub (i32.const 0) (local.get 0)))
      (func (export "dispatch") (param i32 i32 i32) (result i32)
        (call_indirect (type $bin) (local.get 0) (local.get 1) (local.get 2))
      )
    )"#;
    let m = Module::from_wat(wat).unwrap();
    let mut s = Store::new();
    let inst = s.instantiate(&m, &Imports::new()).unwrap();

    assert_eq!(s.call_export(inst, "dispatch", &[Val::I32(9), Val::I32(4), Val::I32(0)]).unwrap(), vec![Val::I32(13)]);
    assert_eq!(s.call_export(inst, "dispatch", &[Val::I32(9), Val::I32(4), Val::I32(1)]).unwrap(), vec![Val::I32(5)]);
    // Type mismatch at slot 2 ($neg takes 1 param, expected 2)
    assert_eq!(
        s.call_export(inst, "dispatch", &[Val::I32(9), Val::I32(4), Val::I32(2)]),
        Err(WasmError::Trap(Trap::IndirectCallTypeMismatch))
    );
    // Uninitialized null funcref at slot 3
    assert!(matches!(
        s.call_export(inst, "dispatch", &[Val::I32(9), Val::I32(4), Val::I32(3)]),
        Err(WasmError::Trap(Trap::UndefinedElement { index: 3 }))
    ));
    // Out-of-bounds table index 9
    assert!(matches!(
        s.call_export(inst, "dispatch", &[Val::I32(9), Val::I32(4), Val::I32(9)]),
        Err(WasmError::Trap(Trap::TableOutOfBounds { index: 9, len: 4 }))
    ));
}

#[test]
fn host_imports_start_func_stack_overflow_and_fuel() {
    let wat = r#"
    (module
      (import "env" "host_mul" (func $hm (param i32 i32) (result i32)))
      (global $g (mut i32) (i32.const 0))
      (func $init (global.set $g (call $hm (i32.const 6) (i32.const 7))))
      (start $init)
      (func (export "get_g") (result i32) (global.get $g))
      (func $inf (export "inf") (call $inf))
      (func (export "spin")
        (loop $l (br $l))
      )
    )"#;
    let m = Module::from_wat(wat).unwrap();
    let mut s = Store::new();
    let hm = s.alloc_host_func(
        FuncType::new(vec![ValType::I32, ValType::I32], vec![ValType::I32]),
        Rc::new(|_store, args| Ok(vec![Val::I32(args[0].as_i32().unwrap() * args[1].as_i32().unwrap())])),
    );
    let mut imports = Imports::new();
    imports.insert("env", "host_mul", ExternVal::Func(hm));
    let inst = s.instantiate(&m, &imports).unwrap();

    // Start function already ran host_mul(6, 7) = 42!
    assert_eq!(s.call_export(inst, "get_g", &[]).unwrap(), vec![Val::I32(42)]);

    // Infinite recursion traps CallStackExhausted cleanly
    assert_eq!(s.call_export(inst, "inf", &[]), Err(WasmError::Trap(Trap::CallStackExhausted)));

    // Infinite loop stopped cleanly by fuel budget
    s.set_fuel(Some(500));
    assert_eq!(s.call_export(inst, "spin", &[]), Err(WasmError::Trap(Trap::FuelExhausted)));
    assert_eq!(s.remaining_fuel(), Some(0));
}

/// Runaway recursion must trap on any thread, whatever each call costs on the host
/// stack: here a 256 KiB thread (smaller than any the browser uses) and a 64 KiB budget.
/// Before the stack budget, only the 1,024-call depth limit stopped it, and in a debug
/// build that overflowed even a 2 MiB thread and aborted the process.
#[test]
fn runaway_recursion_traps_on_a_small_thread_stack() {
    std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(|| {
            let wat = r#"(module (func $inf (export "inf") (call $inf)))"#;
            let m = Module::from_wat(wat).unwrap();
            let mut s = Store::new();
            s.max_stack_bytes = 64 * 1024;
            let inst = s.instantiate(&m, &Imports::new()).unwrap();
            assert_eq!(s.call_export(inst, "inf", &[]), Err(WasmError::Trap(Trap::CallStackExhausted)));
            // The budget is per outermost call: the store works normally afterwards.
            assert_eq!(s.call_export(inst, "inf", &[]), Err(WasmError::Trap(Trap::CallStackExhausted)));
        })
        .unwrap()
        .join()
        .expect("recursion must trap, not overflow the stack");
}
