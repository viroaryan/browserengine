fn main() {
    let p = std::env::args().nth(1).expect("file");
    let src = std::fs::read_to_string(p).unwrap();
    let mut vm = priti12::Vm::new();
    match vm.eval(&src) { Ok(v) => println!("{}", vm.display(&v)), Err(e) => println!("ERROR {e}") }
    // A script that finishes its work in promise jobs (an async benchmark harness) leaves a
    // `__jsAfter` function behind; once the jobs have run, print what it reports.
    if let Err(e) = vm.run_jobs_toplevel() {
        let msg = vm.describe_error(&e);
        println!("ERROR {msg}");
    }
    if let Ok(v) = vm.eval("typeof __jsAfter === 'function' ? __jsAfter() : undefined")
        && !matches!(v, priti12::Value::Undefined)
    {
        println!("{}", vm.display(&v));
    }
    #[cfg(feature = "op-stats")]
    {
        let counts = priti12::op_stats::snapshot();
        let total: u64 = counts.iter().map(|c| c.0).sum();
        eprintln!("ops executed: {total}");
        for (n, name) in counts.iter().take(40) {
            eprintln!("{n:>12} {:5.1}% {name}", *n as f64 * 100.0 / total as f64);
        }
        eprintln!("top pairs:");
        for (n, name) in priti12::op_stats::pairs().iter().take(40) {
            eprintln!("{n:>12} {:5.1}% {name}", *n as f64 * 100.0 / total as f64);
        }
    }
}
