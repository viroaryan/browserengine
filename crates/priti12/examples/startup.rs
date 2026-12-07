//! Prints how long creating a fresh realm (`Vm::new`, built-ins + prelude) takes, and
//! how the prelude's share splits between parsing, compiling and running.
fn best(mut f: impl FnMut()) -> f64 {
    let mut best = f64::INFINITY;
    for _ in 0..20 {
        let t = std::time::Instant::now();
        f();
        best = best.min(t.elapsed().as_secs_f64() * 1e3);
    }
    best
}

fn main() {
    let src = include_str!("../src/prelude.js");
    println!("Vm::new          {:.3} ms", best(|| drop(priti12::Vm::new())));
    println!("prelude parse    {:.3} ms", best(|| drop(priti12::parse_script(src).unwrap())));
    let program = priti12::parse_script(src).unwrap();
    println!("prelude compile  {:.3} ms", best(|| drop(priti12::compiler::compile_script(&program).unwrap())));
    let mut vm = priti12::Vm::new();
    println!("prelude re-run   {:.3} ms", best(|| drop(vm.eval(src))));
}
