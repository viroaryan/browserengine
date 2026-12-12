#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if data.len() > 8192 {
        return;
    }
    if let Ok(src) = std::str::from_utf8(data) {
        let _ = priti12::parser::parse_script(src);
        let mut vm = priti12::Vm::new();
        vm.budget = 20_000;
        vm.max_live_objects = 10_000;
        let _ = vm.eval(src);
    }
});
