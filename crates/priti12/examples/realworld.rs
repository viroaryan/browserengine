//! Runs a real-world JavaScript workload (a library bundle plus a test script) and prints
//! `globalThis.__result` once all promise jobs and shimmed timers have run.
//!
//!   cargo run --release -p priti12 --example realworld -- <file.js>
//!
//! The file is expected to define `globalThis.__runTimer()` (from the harness shim in
//! `tools/realworld`): it runs the earliest pending `setTimeout` callback and returns
//! whether one ran. Timing goes to stderr as `time_ms=<n>`.

fn main() {
    let path = std::env::args().nth(1).expect("usage: realworld <file.js>");
    let src = std::fs::read_to_string(&path).expect("read file");
    let start = std::time::Instant::now();
    let mut vm = priti12::Vm::new();
    let out = run(&mut vm, &src);
    eprintln!("time_ms={}", start.elapsed().as_millis());
    println!("{out}");
}

fn run(vm: &mut priti12::Vm, src: &str) -> String {
    if let Err(e) = vm.eval(src) {
        return format!("ERROR {e}");
    }
    for _ in 0..100_000 {
        if let Err(e) = vm.run_jobs() {
            let d = vm.describe_error(&e);
            return format!("ERROR (job) {d}");
        }
        match vm.eval("typeof __runTimer === 'function' && __runTimer()") {
            Ok(v) if vm.display(&v) == "true" => continue,
            Ok(_) => break,
            Err(e) => return format!("ERROR (timer) {e}"),
        }
    }
    match vm.eval("String(globalThis.__result)") {
        Ok(v) => vm.display(&v),
        Err(e) => format!("ERROR (result) {e}"),
    }
}
