fn main() {
    let p = std::env::args().nth(1).expect("file");
    let src = std::fs::read_to_string(p).unwrap();
    let mut vm = priti12::Vm::new();
    match vm.eval(&src) { Ok(v) => println!("{}", vm.display(&v)), Err(e) => println!("ERROR {e}") }
}
