//! Prints the bytecode of a script: `disasm "<source>"`.
fn dump(code: &priti12::bytecode::FunctionCode, depth: usize) {
    let pad = "  ".repeat(depth);
    println!("{pad}function {} (locals {}, strict {})", code.name, code.nlocals, code.strict);
    for (i, op) in code.code.iter().enumerate() {
        println!("{pad}  {i:>4}  {op:?}");
    }
    for f in &code.functions {
        dump(f, depth + 1);
    }
}

fn main() {
    let src = std::env::args().nth(1).expect("usage: disasm SOURCE");
    let program = priti12::parse_script(&src).expect("parse");
    let code = priti12::compiler::compile_script(&program).expect("compile");
    dump(&code, 0);
}
