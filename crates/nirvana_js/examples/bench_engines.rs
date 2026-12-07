//! Runs every `bench/js/*.js` workload on Boa, priti12 and V8 (Node, with JIT and
//! `--jitless`), best of 3 each, checks the engines agree, and writes
//! `bench/results.json` and `bench/RESULTS.md`.
//!
//! usage: cargo run --release -p nirvana_js --example bench_engines
use std::fmt::Write as _;
use std::process::Command;
use std::time::Instant;

use boa_engine::{Context, Source};

struct Row {
    name: String,
    boa: Option<f64>,
    priti: Option<f64>,
    v8_jitless: Option<f64>,
    v8: Option<f64>,
    agree: bool,
    boa_note: Option<String>,
    note: String,
}

fn best_of<F: FnMut() -> Result<String, String>>(mut f: F) -> (Option<f64>, String) {
    let mut best = f64::INFINITY;
    let mut out = String::new();
    for _ in 0..3 {
        let t = Instant::now();
        match f() {
            Ok(r) => {
                best = best.min(t.elapsed().as_secs_f64() * 1e3);
                out = r;
            }
            Err(e) => return (None, e),
        }
    }
    (Some(best), out)
}

fn node(file: &str, jitless: bool) -> (Option<f64>, String) {
    let mut cmd = Command::new("node");
    if jitless {
        cmd.arg("--jitless");
    }
    let Ok(o) = cmd.arg("bench/node_runner.js").arg(file).output() else {
        return (None, "node not found".into());
    };
    let text = String::from_utf8_lossy(&o.stdout);
    let ms = text.split("\"ms\":").nth(1).and_then(|s| s.split(',').next()).and_then(|s| s.parse().ok());
    let res = text.split("\"result\":\"").nth(1).and_then(|s| s.rsplit_once("\"}")).map(|(r, _)| r.to_string());
    match (ms, res) {
        (Some(ms), Some(r)) => (Some(ms), r),
        _ => (None, String::from_utf8_lossy(&o.stderr).lines().next().unwrap_or("error").to_string()),
    }
}

fn fmt(v: Option<f64>) -> String {
    v.map(|x| format!("{x:.1}")).unwrap_or_else(|| "—".into())
}

fn main() {
    let mut files: Vec<_> = std::fs::read_dir("bench/js").expect("run from the repo root").flatten().map(|e| e.path()).collect();
    files.sort();
    let mut rows = Vec::new();
    for path in files {
        let name = path.file_stem().unwrap().to_string_lossy().to_string();
        let src = std::fs::read_to_string(&path).unwrap();
        let file = path.to_string_lossy().to_string();
        eprintln!("running {name}...");
        let (boa, rb) = best_of(|| {
            let mut ctx = Context::default();
            let v = ctx.eval(Source::from_bytes(src.as_bytes())).map_err(|e| e.to_string())?;
            v.to_string(&mut ctx).map(|s| s.to_std_string_escaped()).map_err(|e| e.to_string())
        });
        let (priti, rp) = best_of(|| {
            let mut vm = priti12::Vm::new();
            let v = vm.eval(&src)?;
            vm.to_string(&v).map(|s| s.to_string()).map_err(|e| vm.describe_error(&e))
        });
        let (v8_jitless, rj) = node(&file, true);
        let (v8, rv) = node(&file, false);
        // V8 is the reference answer.
        let agree = priti.is_some() && rp == rv;
        let boa_note = match boa {
            None => Some(format!("Boa failed: {rb}")),
            Some(_) if rb != rv => Some(format!("Boa returned {rb}; V8 and priti12 returned {rv}")),
            _ => None,
        };
        let note = if agree { rp.clone() } else { format!("boa={rb} priti12={rp} v8={rv} v8-jitless={rj}") };
        rows.push(Row { name, boa, priti, v8_jitless, v8, agree, boa_note, note });
    }

    let mut md = String::from("# priti12 benchmark results\n\n");
    md.push_str("Times are milliseconds, best of 3 (lower is better). Same machine, release build.\n");
    md.push_str("`V8 jitless` is V8 with only its Ignition interpreter (the fair interpreter-vs-interpreter comparison); `V8` is full V8 with its JIT compilers.\n\n");
    md.push_str("| Benchmark | Boa | priti12 | V8 jitless | V8 (JIT) | priti12 vs Boa | Same result as V8 |\n|---|---:|---:|---:|---:|---:|:---:|\n");
    let mut json = String::from("[\n");
    let (mut gb, mut gj, mut gv, mut n) = (0.0f64, 0.0f64, 0.0f64, 0usize);
    for (i, r) in rows.iter().enumerate() {
        let speed = match (r.boa, r.priti) {
            (Some(b), Some(p)) => format!("{:.2}×", b / p),
            _ => "—".into(),
        };
        let _ = writeln!(md, "| {} | {} | {} | {} | {} | {} | {} |", r.name, fmt(r.boa), fmt(r.priti), fmt(r.v8_jitless), fmt(r.v8), speed, if r.agree { "✓" } else { "✗" });
        if let (Some(b), Some(p), Some(j), Some(v)) = (r.boa, r.priti, r.v8_jitless, r.v8) {
            gb += (b / p).ln();
            gj += (j / p).ln();
            gv += (v / p).ln();
            n += 1;
        }
        let _ = write!(
            json,
            "  {{\"name\":\"{}\",\"boa\":{},\"priti12\":{},\"v8_jitless\":{},\"v8\":{},\"agree\":{}}}{}\n",
            r.name,
            r.boa.map_or("null".into(), |x| format!("{x:.2}")),
            r.priti.map_or("null".into(), |x| format!("{x:.2}")),
            r.v8_jitless.map_or("null".into(), |x| format!("{x:.2}")),
            r.v8.map_or("null".into(), |x| format!("{x:.2}")),
            r.agree,
            if i + 1 < rows.len() { "," } else { "" }
        );
        if !r.agree {
            eprintln!("MISMATCH {}: {}", r.name, r.note);
        }
    }
    json.push_str("]\n");
    let boa_issues: Vec<String> = rows.iter().filter_map(|r| r.boa_note.as_ref().map(|n| format!("- `{}`: {n}", r.name))).collect();
    if !boa_issues.is_empty() {
        let _ = write!(md, "\nWhere Boa got a different answer or failed (the last column compares priti12 with V8):\n\n{}\n", boa_issues.join("\n"));
    }
    if n > 0 {
        let g = |x: f64| (x / n as f64).exp();
        let _ = writeln!(
            md,
            "\n**Geometric mean over {n} benchmarks:** priti12 is {:.2}× Boa's speed, {:.2}× V8-jitless's speed, and {:.3}× full V8's speed (values above 1 mean priti12 is faster).",
            g(gb),
            g(gj),
            g(gv)
        );
    }
    std::fs::write("bench/RESULTS.md", &md).unwrap();
    std::fs::write("bench/results.json", &json).unwrap();
    println!("{md}");
}
