#![no_main]
use libfuzzer_sys::fuzz_target;

// Parser only: thousands of inputs a second, where `js_eval` (a new VM per input)
// manages tens.
fuzz_target!(|data: &[u8]| {
    if let Ok(src) = std::str::from_utf8(data) {
        let _ = priti12::parser::parse_script(src);
        let _ = priti12::parser::parse_module(src);
    }
});
