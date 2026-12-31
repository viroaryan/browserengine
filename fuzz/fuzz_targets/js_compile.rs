#![no_main]
use libfuzzer_sys::fuzz_target;

// Parser plus bytecode compiler, without a VM: thousands of inputs a second, so the
// compiler (scopes, destructuring, generators, classes, modules) gets deep coverage that
// `js_eval` can't reach at its tens of inputs a second.
fuzz_target!(|data: &[u8]| {
    let Ok(src) = std::str::from_utf8(data) else { return };
    if let Ok(program) = priti12::parser::parse_script(src) {
        let _ = priti12::compiler::compile_script(&program);
    }
    if let Ok(program) = priti12::parser::parse_module(src) {
        let _ = priti12::compiler::compile_module(&program, "https://example.com/m.js");
    }
});
