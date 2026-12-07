//! Compares parse speed of Boa and priti12 on every `.js` file in a directory.
use boa_engine::{Context, Source};
fn main() {
    let dir = std::env::args().nth(1).expect("usage: parse_compare DIR");
    let (mut tb, mut tp, mut bytes) = (0.0f64, 0.0f64, 0usize);
    let mut ctx = Context::default();
    for e in std::fs::read_dir(&dir).expect("dir").flatten() {
        let path = e.path();
        if path.extension().is_none_or(|x| x != "js") || path.to_string_lossy().contains("module") {
            continue;
        }
        let src = std::fs::read_to_string(&path).unwrap_or_default();
        let t = std::time::Instant::now();
        let b = boa_engine::Script::parse(Source::from_bytes(src.as_bytes()), None, &mut ctx).is_ok();
        tb += t.elapsed().as_secs_f64();
        let t = std::time::Instant::now();
        let p = priti12::parse_script(&src).is_ok();
        tp += t.elapsed().as_secs_f64();
        bytes += src.len();
        if b != p {
            println!("disagree on {}: boa ok={b} priti12 ok={p}", path.display());
        }
    }
    println!("{:.1} MB  boa {:.0} ms ({:.1} MB/s)  priti12 {:.0} ms ({:.1} MB/s)", bytes as f64 / 1e6, tb * 1e3, bytes as f64 / tb / 1e6, tp * 1e3, bytes as f64 / tp / 1e6);
}
