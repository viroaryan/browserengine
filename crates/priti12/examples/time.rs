//! Times a script: `time "<source>"`.
fn main() {
    let src = std::env::args().nth(1).expect("usage: time SOURCE");
    let mut vm = priti12::Vm::new();
    let t = std::time::Instant::now();
    let r = vm.eval(&src).map(|v| vm.display(&v));
    println!("{:?} in {:.1} ms", r, t.elapsed().as_secs_f64() * 1e3);
}
