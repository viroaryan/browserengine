//! Inputs found by `fuzz/fuzz_targets/wasm_text.rs` that used to hang or blow up memory.

use nirvana_wasm::{Module, parse_wat};

/// A lone `;` in WebAssembly text made the tokenizer push empty tokens forever, until it
/// ran out of memory. It is now a parse error.
#[test]
fn lone_semicolon_is_a_parse_error() {
    let fuzz_input = include_str!("fixtures/fuzz/wat_lone_semicolon.wat");
    for src in [fuzz_input, "(mod;ule)", "(module ;)", ";"] {
        assert!(parse_wat(src).is_err(), "accepted: {src:?}");
        assert!(Module::from_wat(src).is_err());
    }
}

/// `(type ())` used to slice past the end of the empty list and panic.
#[test]
fn type_without_func_is_a_parse_error() {
    let fuzz_input = include_str!("fixtures/fuzz/wat_empty_type.wat");
    for src in [fuzz_input, "(module (type ()))", "(module (type $t ()))", "(module (type (param i32)))"] {
        assert!(Module::from_wat(src).is_err(), "accepted: {src:?}");
    }
    assert!(Module::from_wat("(module (type (func (param i32))))").is_ok());
}

/// `(func (type 2))` with fewer than three types indexed past the type list and panicked.
#[test]
fn unknown_type_index_is_a_parse_error() {
    let fuzz_input = include_str!("fixtures/fuzz/wat_unknown_type.wat");
    for src in [
        fuzz_input,
        "(module (func (type 0)))",
        "(module (type (func)) (func (type 1)))",
        "(module (import \"m\" \"f\" (func (type 3))))",
    ] {
        assert!(Module::from_wat(src).is_err(), "accepted: {src:?}");
    }
    assert!(Module::from_wat("(module (type (func)) (func (type 0)))").is_ok());
}

#[test]
fn comments_still_parse() {
    let src = "(module ;; line comment\n (; block (; nested ;) ;) (func (export \"f\")))";
    assert!(Module::from_wat(src).is_ok());
}
