#![no_main]
use libfuzzer_sys::fuzz_target;

// WebAssembly text format: parse, encode to binary and load the result.
fuzz_target!(|data: &[u8]| {
    if data.len() > 32_768 {
        return;
    }
    let Ok(src) = std::str::from_utf8(data) else {
        return;
    };
    let _ = nirvana_wasm::parse_wat(src);
    let _ = nirvana_wasm::Module::from_wat(src);
});
