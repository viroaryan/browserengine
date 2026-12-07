//! Compares Boa and priti12 on CPU-bound scripts, and reports how many real-site
//! scripts in a directory priti12 can compile today.
//!
//! usage: run_compare [DIR]
use boa_engine::{Context, Source};

const BENCHES: &[(&str, &str)] = &[
    ("fib(25) recursion", "function fib(n) { return n < 2 ? n : fib(n - 1) + fib(n - 2); } fib(25)"),
    ("loop arithmetic 3M", "let s = 0; for (let i = 0; i < 3000000; i++) { s = (s + i * 7) % 1000003; } s"),
    (
        "object property churn",
        "let t = 0; for (let i = 0; i < 300000; i++) { const o = { a: i, b: i * 2, c: { d: i } }; t += o.a + o.b + o.c.d; } t",
    ),
    (
        "array push/map/reduce",
        "let a = []; for (let i = 0; i < 200000; i++) a.push(i); a.map(x => x * 2).filter(x => x % 3 === 0).reduce((s, x) => s + x, 0)",
    ),
    ("string building", "let s = ''; for (let i = 0; i < 100000; i++) { s += String.fromCharCode(97 + (i % 26)); } s.length"),
    (
        "closures + method calls",
        "function P(x) { this.x = x; } P.prototype.add = function (y) { return new P(this.x + y); }; let p = new P(0); for (let i = 0; i < 300000; i++) p = p.add(1); p.x",
    ),
];

fn main() {
    println!("{:<26} {:>10} {:>10} {:>8}  result", "benchmark", "boa ms", "priti12 ms", "speedup");
    for (name, src) in BENCHES {
        let mut ctx = Context::default();
        let t = std::time::Instant::now();
        let b = ctx.eval(Source::from_bytes(src.as_bytes())).map(|v| v.display().to_string()).unwrap_or_else(|e| format!("ERR {e}"));
        let tb = t.elapsed().as_secs_f64() * 1e3;
        let mut vm = priti12::Vm::new();
        let t = std::time::Instant::now();
        let p = vm.eval(src).map(|v| vm.display(&v)).unwrap_or_else(|e| format!("ERR {e}"));
        let tp = t.elapsed().as_secs_f64() * 1e3;
        let agree = if b == p { p.clone() } else { format!("DISAGREE boa={b} priti12={p}") };
        println!("{name:<26} {tb:>10.1} {tp:>10.1} {:>7.1}x  {agree}", tb / tp);
    }

    let Some(dir) = std::env::args().nth(1) else { return };
    let (mut ok, mut total) = (0, 0);
    let mut reasons: std::collections::BTreeMap<String, usize> = Default::default();
    for e in std::fs::read_dir(&dir).expect("dir").flatten() {
        let path = e.path();
        if path.extension().is_none_or(|x| x != "js") || path.to_string_lossy().contains("module") {
            continue;
        }
        let src = std::fs::read_to_string(&path).unwrap_or_default();
        let Ok(program) = priti12::parse_script(&src) else { continue };
        total += 1;
        match priti12::compiler::compile_script(&program) {
            Ok(_) => ok += 1,
            Err(e) => *reasons.entry(e.message.clone()).or_default() += 1,
        }
    }
    println!("\ncompiles {ok}/{total} real-site scripts");
    for (r, n) in reasons {
        println!("  {n:>3}  {r}");
    }
}
