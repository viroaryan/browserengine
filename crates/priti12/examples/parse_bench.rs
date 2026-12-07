//! Parses every `.js` file in a directory and reports speed: `cargo run --release -p priti12 --example parse_bench -- DIR`
fn main() {
    let dir = std::env::args().nth(1).expect("usage: parse_bench DIR");
    let mut total_bytes = 0usize;
    let mut total = std::time::Duration::ZERO;
    let mut entries: Vec<_> = std::fs::read_dir(&dir).expect("dir").flatten().map(|e| e.path()).collect();
    entries.sort();
    for path in entries {
        if path.extension().is_none_or(|e| e != "js") {
            continue;
        }
        let src = std::fs::read_to_string(&path).unwrap_or_default();
        let module = path.file_name().is_some_and(|n| n.to_string_lossy().starts_with("module"));
        let t = std::time::Instant::now();
        let r = if module { priti12::parse_module(&src) } else { priti12::parse_script(&src) };
        let el = t.elapsed();
        total += el;
        total_bytes += src.len();
        let mbps = src.len() as f64 / el.as_secs_f64() / 1e6;
        println!("{:>9} bytes {:>8.1} ms {:>6.1} MB/s {} {}", src.len(), el.as_secs_f64() * 1e3, mbps, if r.is_ok() { "ok" } else { "FAIL" }, path.file_name().unwrap_or_default().to_string_lossy());
    }
    println!("total {:.1} MB in {:.1} ms = {:.1} MB/s", total_bytes as f64 / 1e6, total.as_secs_f64() * 1e3, total_bytes as f64 / total.as_secs_f64() / 1e6);
}
