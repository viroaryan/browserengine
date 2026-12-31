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
        // Stop by wall clock too, as the engine does for page scripts. The deadline is
        // checked every 1,024 steps, so a loop calling a heavy builtin (a 100k-element
        // join per iteration) overshoots by ~150 ms in a release build, which becomes
        // tens of seconds under the fuzzer's sanitizer: run this target with a longer
        // -timeout (see smoke.sh) rather than report that as a hang.
        vm.deadline = Some(std::time::Instant::now() + std::time::Duration::from_millis(500));
        vm.max_live_objects = 10_000;
        let _ = vm.eval(src);
    }
});
