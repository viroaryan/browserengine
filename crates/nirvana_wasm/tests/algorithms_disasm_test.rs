//! End-to-end WebAssembly algorithm & disassembler roundtrip tests:
//! recursive/iterative Fibonacci, in-memory Bubble/Quick sort, CRC32, and f64 dot product.

use nirvana_wasm::{ExternVal, Imports, Module, Store, Val, disassemble, encode_module};

#[test]
fn fibonacci_recursive_and_iterative_plus_disasm_roundtrip() {
    let wat = r#"
    (module
      (func $fib_rec (export "fib_rec") (param $n i32) (result i32)
        (if (result i32) (i32.lt_s (local.get $n) (i32.const 2))
          (then (local.get $n))
          (else
            (i32.add
              (call $fib_rec (i32.sub (local.get $n) (i32.const 1)))
              (call $fib_rec (i32.sub (local.get $n) (i32.const 2)))
            )
          )
        )
      )
      (func (export "fib_iter") (param $n i32) (result i64)
        (local $a i64)
        (local $b i64)
        (local $t i64)
        (local.set $a (i64.const 0))
        (local.set $b (i64.const 1))
        (block $done
          (loop $lp
            (br_if $done (i32.le_s (local.get $n) (i32.const 0)))
            (local.set $t (i64.add (local.get $a) (local.get $b)))
            (local.set $a (local.get $b))
            (local.set $b (local.get $t))
            (local.set $n (i32.sub (local.get $n) (i32.const 1)))
            (br $lp)
          )
        )
        (local.get $a)
      )
    )"#;
    let m = Module::from_wat(wat).unwrap();
    // Re-encode & re-decode binary roundtrip
    let reencoded = encode_module(m.raw());
    let m2 = Module::from_bytes(&reencoded).unwrap();
    let text = disassemble(m2.raw());
    assert!(text.contains("(module"));
    assert!(text.contains("fib_rec"));
    assert!(text.contains("fib_iter"));

    let mut s = Store::new();
    let inst = s.instantiate(&m2, &Imports::new()).unwrap();
    assert_eq!(s.call_export(inst, "fib_rec", &[Val::I32(20)]).unwrap(), vec![Val::I32(6765)]);
    assert_eq!(s.call_export(inst, "fib_iter", &[Val::I32(50)]).unwrap(), vec![Val::I64(12_586_269_025)]);
}

#[test]
fn in_memory_sort_and_crc32_and_f64_dot_product() {
    let wat = r#"
    (module
      (memory (export "mem") 1)
      ;; Insertion sort of `n` i32 elements starting at byte offset `base`.
      (func (export "sort_i32") (param $base i32) (param $n i32)
        (local $i i32)
        (local $j i32)
        (local $key i32)
        (local $cur i32)
        (local.set $i (i32.const 1))
        (block $outer_done
          (loop $outer
            (br_if $outer_done (i32.ge_s (local.get $i) (local.get $n)))
            (local.set $key (i32.load (i32.add (local.get $base) (i32.shl (local.get $i) (i32.const 2)))))
            (local.set $j (i32.sub (local.get $i) (i32.const 1)))
            (block $inner_done
              (loop $inner
                (br_if $inner_done (i32.lt_s (local.get $j) (i32.const 0)))
                (local.set $cur (i32.load (i32.add (local.get $base) (i32.shl (local.get $j) (i32.const 2)))))
                (br_if $inner_done (i32.le_s (local.get $cur) (local.get $key)))
                (i32.store
                  (i32.add (local.get $base) (i32.shl (i32.add (local.get $j) (i32.const 1)) (i32.const 2)))
                  (local.get $cur)
                )
                (local.set $j (i32.sub (local.get $j) (i32.const 1)))
                (br $inner)
              )
            )
            (i32.store
              (i32.add (local.get $base) (i32.shl (i32.add (local.get $j) (i32.const 1)) (i32.const 2)))
              (local.get $key)
            )
            (local.set $i (i32.add (local.get $i) (i32.const 1)))
            (br $outer)
          )
        )
      )
      ;; Standard IEEE CRC32 over `len` bytes at `ptr`.
      (func (export "crc32") (param $ptr i32) (param $len i32) (result i32)
        (local $crc i32)
        (local $i i32)
        (local $k i32)
        (local.set $crc (i32.const -1))
        (block $done
          (loop $byte_loop
            (br_if $done (i32.ge_u (local.get $i) (local.get $len)))
            (local.set $crc (i32.xor (local.get $crc) (i32.load8_u (i32.add (local.get $ptr) (local.get $i)))))
            (local.set $k (i32.const 0))
            (block $bit_done
              (loop $bit_loop
                (br_if $bit_done (i32.ge_u (local.get $k) (i32.const 8)))
                (if (i32.and (local.get $crc) (i32.const 1))
                  (then
                    (local.set $crc (i32.xor (i32.shr_u (local.get $crc) (i32.const 1)) (i32.const 0xEDB88320)))
                  )
                  (else
                    (local.set $crc (i32.shr_u (local.get $crc) (i32.const 1)))
                  )
                )
                (local.set $k (i32.add (local.get $k) (i32.const 1)))
                (br $bit_loop)
              )
            )
            (local.set $i (i32.add (local.get $i) (i32.const 1)))
            (br $byte_loop)
          )
        )
        (i32.xor (local.get $crc) (i32.const -1))
      )
      ;; f64 dot product of two vectors of length `n`.
      (func (export "dot") (param $a i32) (param $b i32) (param $n i32) (result f64)
        (local $sum f64)
        (local $i i32)
        (block $done
          (loop $lp
            (br_if $done (i32.ge_u (local.get $i) (local.get $n)))
            (local.set $sum
              (f64.add (local.get $sum)
                (f64.mul
                  (f64.load (i32.add (local.get $a) (i32.shl (local.get $i) (i32.const 3))))
                  (f64.load (i32.add (local.get $b) (i32.shl (local.get $i) (i32.const 3))))
                )
              )
            )
            (local.set $i (i32.add (local.get $i) (i32.const 1)))
            (br $lp)
          )
        )
        (local.get $sum)
      )
    )"#;
    let m = Module::from_wat(wat).unwrap();
    let mut s = Store::new();
    let inst = s.instantiate(&m, &Imports::new()).unwrap();
    let ExternVal::Memory(mem_addr) = s.instance(inst).exports["mem"] else {
        panic!("missing mem export");
    };

    // 1. Sort i32 array at offset 0
    let input = [42i32, -5, 17, 0, 999, -100, 17, 3];
    for (idx, &v) in input.iter().enumerate() {
        s.memory_mut(mem_addr).write_u32((idx * 4) as u64, v as u32).unwrap();
    }
    s.call_export(inst, "sort_i32", &[Val::I32(0), Val::I32(input.len() as i32)]).unwrap();
    let mut sorted = Vec::new();
    for idx in 0..input.len() {
        sorted.push(s.memory(mem_addr).read_u32((idx * 4) as u64).unwrap() as i32);
    }
    assert_eq!(sorted, vec![-100, -5, 0, 3, 17, 17, 42, 999]);

    // 2. CRC32 of standard check vector b"123456789" == 0xCBF43926
    let msg = b"123456789";
    s.memory_mut(mem_addr).data[256..256 + msg.len()].copy_from_slice(msg);
    let crc = s.call_export(inst, "crc32", &[Val::I32(256), Val::I32(msg.len() as i32)]).unwrap()[0]
        .as_i32()
        .unwrap() as u32;
    assert_eq!(crc, 0xCBF4_3926);

    // 3. f64 dot product: [1.5, 2.0, -3.0] · [4.0, 5.0, 2.0] = 6 + 10 - 6 = 10.0
    let a = [1.5f64, 2.0, -3.0];
    let b = [4.0f64, 5.0, 2.0];
    for (idx, (&x, &y)) in a.iter().zip(&b).enumerate() {
        s.memory_mut(mem_addr).write_u64((512 + idx * 8) as u64, x.to_bits()).unwrap();
        s.memory_mut(mem_addr).write_u64((640 + idx * 8) as u64, y.to_bits()).unwrap();
    }
    let dot = s.call_export(inst, "dot", &[Val::I32(512), Val::I32(640), Val::I32(3)]).unwrap();
    assert_eq!(dot, vec![Val::F64(10.0)]);
}
