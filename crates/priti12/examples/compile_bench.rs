//! Parses and compiles every `.js` file in a directory, timing the two passes apart:
//! `cargo run --release -p priti12 --example compile_bench -- DIR`
//! (compiled as the engine compiles page scripts: with their source kept, so functions
//! are compiled lazily on first call)
fn main() {
    let dir = std::env::args().nth(1).expect("usage: compile_bench DIR");
    let mut entries: Vec<_> = std::fs::read_dir(&dir).expect("dir").flatten().map(|e| e.path()).collect();
    entries.sort();
    let (mut tp, mut tc, mut bytes) = (0.0f64, 0.0f64, 0usize);
    for path in entries {
        if path.extension().is_none_or(|e| e != "js") {
            continue;
        }
        let src = std::fs::read_to_string(&path).unwrap_or_default();
        let t = std::time::Instant::now();
        let Ok(program) = priti12::parse_script(&src) else {
            println!("parse FAIL {}", path.display());
            continue;
        };
        let p = t.elapsed().as_secs_f64() * 1e3;
        let t = std::time::Instant::now();
        let ok = priti12::compiler::compile_script_with_source(&program, None, std::rc::Rc::from(src.as_str())).is_ok();
        let c = t.elapsed().as_secs_f64() * 1e3;
        tp += p;
        tc += c;
        bytes += src.len();
        println!("{:>9} bytes parse {:>7.1} ms compile {:>7.1} ms {} {}", src.len(), p, c, if ok { "ok" } else { "FAIL" }, path.file_name().unwrap_or_default().to_string_lossy());
    }
    let mb = bytes as f64 / 1e6;
    println!("total {mb:.1} MB: parse {tp:.1} ms ({:.1} MB/s), compile {tc:.1} ms ({:.1} MB/s)", mb / tp * 1e3, mb / tc * 1e3);
}
