//! WebAssembly 1.0 binary decoding & static validation spec tests.

use nirvana_wasm::leb128::{BinaryReader, write_i32, write_i64, write_u32};
use nirvana_wasm::{Module, WasmError, validate_bytes, wat2wasm};

#[test]
fn leb128_roundtrips_and_rejects_overlong() {
    for &v in &[0u32, 1, 127, 128, 16383, 16384, u32::MAX / 2, u32::MAX] {
        let mut buf = Vec::new();
        write_u32(&mut buf, v);
        let mut r = BinaryReader::new(&buf);
        assert_eq!(r.read_u32().unwrap(), v);
        assert!(r.is_eof());
    }
    for &v in &[0i32, 1, -1, 63, -64, 64, -65, i32::MIN, i32::MAX] {
        let mut buf = Vec::new();
        write_i32(&mut buf, v);
        let mut r = BinaryReader::new(&buf);
        assert_eq!(r.read_i32().unwrap(), v);
        assert!(r.is_eof());
    }
    for &v in &[0i64, 1, -1, i64::MIN, i64::MAX, 1_000_000_000_000, -1_000_000_000_000] {
        let mut buf = Vec::new();
        write_i64(&mut buf, v);
        let mut r = BinaryReader::new(&buf);
        assert_eq!(r.read_i64().unwrap(), v);
        assert!(r.is_eof());
    }
    // Overlong 6-byte u32 must fail
    let mut r = BinaryReader::new(&[0x80, 0x80, 0x80, 0x80, 0x80, 0x00]);
    assert!(r.read_u32().is_err());
    // 5th byte with non-zero unused upper bits must fail
    let mut r = BinaryReader::new(&[0x80, 0x80, 0x80, 0x80, 0x10]);
    assert!(r.read_u32().is_err());
    // Invalid sign extension bits in 5th byte of i32 must fail
    let mut r = BinaryReader::new(&[0x80, 0x80, 0x80, 0x80, 0x40]);
    assert!(r.read_i32().is_err());
}

#[test]
fn rejects_malformed_headers_and_section_order() {
    assert!(!validate_bytes(&[]));
    assert!(!validate_bytes(&[0x00, 0x61, 0x73, 0x6D])); // truncated
    assert!(!validate_bytes(&[0x00, 0x61, 0x73, 0x6E, 1, 0, 0, 0])); // bad magic
    assert!(!validate_bytes(&[0x00, 0x61, 0x73, 0x6D, 2, 0, 0, 0])); // bad version
    // Valid empty module
    assert!(validate_bytes(&[0x00, 0x61, 0x73, 0x6D, 1, 0, 0, 0]));
    // Out-of-order sections: Export (7) before Type (1)
    let bad_order = [0x00, 0x61, 0x73, 0x6D, 1, 0, 0, 0, 7, 1, 0, 1, 1, 0];
    assert!(matches!(Module::from_bytes(&bad_order), Err(WasmError::Decode(_))));
    // Function section without matching Code section
    let mismatch = [0x00, 0x61, 0x73, 0x6D, 1, 0, 0, 0, 1, 4, 1, 0x60, 0, 0, 3, 2, 1, 0];
    assert!(matches!(Module::from_bytes(&mismatch), Err(WasmError::Decode(_))));
}

#[test]
fn validates_polymorphic_stack_after_unreachable_br_return() {
    let valid_wat = r#"
    (module
      (func (export "dead_ops") (result i32)
        (unreachable)
        (i32.add)
        (drop)
        (i64.mul)
        (drop)
        (i32.const 1)
      )
      (func (export "dead_after_br") (result i32)
        (block (result i32)
          (i32.const 42)
          (br 0)
          (i32.add)
        )
      )
      (func (export "dead_after_ret") (result f64)
        (f64.const 3.5)
        (return)
        (i32.eqz)
        (drop)
      )
    )"#;
    let bytes = wat2wasm(valid_wat).unwrap();
    Module::from_bytes(&bytes).expect("valid polymorphic stack");

    // Concrete i32 pushed after `unreachable` still cannot feed `i64.mul` (Spec Appendix A).
    let invalid_poly = wat2wasm("(module (func (unreachable) (i32.add) (i64.mul) (drop)))").unwrap();
    assert!(!validate_bytes(&invalid_poly));
}

#[test]
fn rejects_type_mismatches_and_structural_errors() {
    let bad_cases = [
        // Return type mismatch
        "(module (func (result i32) (i64.const 1)))",
        // Stack underflow
        "(module (func (result i32) (i32.add)))",
        // Extra leftover value
        "(module (func (result i32) (i32.const 1) (i32.const 2)))",
        // Duplicate export name
        r#"(module (func (export "f")) (func (export "f")))"#,
        // Immutable global.set
        "(module (global $g i32 (i32.const 5)) (func (global.set $g (i32.const 6))))",
        // Alignment larger than natural alignment (i32.load8_u natural align = 1 byte)
        "(module (memory 1) (func (param i32) (result i32) (i32.load8_u align=4 (local.get 0))))",
        // Memory min > max
        "(module (memory 5 2))",
        // Memory > 65536 pages
        "(module (memory 65537))",
        // Start function with non-empty signature
        "(module (func $s (result i32) (i32.const 0)) (start $s))",
        // If without else returning a value
        "(module (func (param i32) (result i32) (if (result i32) (local.get 0) (then (i32.const 1)))))",
        // Select operand type mismatch
        "(module (func (result i32) (select (i32.const 1) (i64.const 2) (i32.const 1))))",
    ];
    for (idx, wat) in bad_cases.iter().enumerate() {
        let bytes = wat2wasm(wat).unwrap_or_else(|e| panic!("case {idx} wat parse failed: {e}"));
        let res = Module::from_bytes(&bytes);
        assert!(res.is_err(), "case {idx} must fail validation: {wat}");
    }
}

#[test]
fn preserves_custom_sections_and_name_metadata() {
    let mut bytes = wat2wasm(r#"(module (func (export "noop")))"#).unwrap();
    // Append a custom section named "custom_meta" with payload b"hello-nirvana"
    let name = b"custom_meta";
    let payload = b"hello-nirvana";
    bytes.push(0); // custom section id
    bytes.push((1 + name.len() + payload.len()) as u8);
    bytes.push(name.len() as u8);
    bytes.extend_from_slice(name);
    bytes.extend_from_slice(payload);

    let m = Module::from_bytes(&bytes).unwrap();
    let secs = m.custom_sections("custom_meta");
    assert_eq!(secs.len(), 1);
    assert_eq!(secs[0], b"hello-nirvana");
    assert!(m.custom_sections("missing").is_empty());
}
