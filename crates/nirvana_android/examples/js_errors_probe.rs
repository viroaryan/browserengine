//! Which real sites does the JS engine break? Loads each URL the way the app does (scripts
//! and timers run, script navigations are followed), then prints the script errors the page
//! hit and saves a PNG, so a JS engine fix can be checked against the page it was for.
//!
//! Usage:
//!   cargo run -p nirvana_android --release --example js_errors_probe -- <out-dir> <url|file>...
//!
//! Output, one block per site: `site <url> load_ms=.. errors=N`, then one `  error ...` line
//! per distinct uncaught error or console.error message (first 200 characters).
//! NIRVANA_PROBE_WAIT_MS (default 3000) is how long timers run after the load;
//! NIRVANA_PROBE_JS is a script to run then, whose result is printed.

use nirvana_engine::engine::NirvanaEngine;
use std::collections::BTreeSet;

const WIDTH: u32 = 1080;
const HEIGHT: u32 = 2400;
const SCALE: f32 = 2.75;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 {
        eprintln!("usage: js_errors_probe <out-dir> <url|file>...");
        std::process::exit(2);
    }
    let out_dir = &args[1];
    std::fs::create_dir_all(out_dir).expect("create out dir");
    let wait_ms: u64 = std::env::var("NIRVANA_PROBE_WAIT_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(3000);
    for (n, target) in args[2..].iter().enumerate() {
        let t0 = std::time::Instant::now();
        let mut engine = NirvanaEngine::new(WIDTH, HEIGHT);
        engine.set_scale_factor(SCALE);
        let load = if target.starts_with("http://") || target.starts_with("https://") {
            engine.navigate(target)
        } else {
            match std::fs::read_to_string(target) {
                Ok(html) => {
                    engine.load_html(&html, None);
                    Ok(())
                }
                Err(e) => Err(e.to_string()),
            }
        };
        let started = std::time::Instant::now();
        let mut hops = 0;
        while started.elapsed() < std::time::Duration::from_millis(wait_ms) {
            engine.step_timers(50);
            if let Some(next) = engine.take_script_navigation()
                && hops < 5
            {
                hops += 1;
                let _ = engine.navigate(&next);
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let load_ms = t0.elapsed().as_millis();
        // NIRVANA_PROBE_JS: a script run after the wait, its result printed (to look at
        // the page's DOM and computed styles).
        if let Ok(js) = std::env::var("NIRVANA_PROBE_JS") {
            match engine.evaluate_js(&js) {
                Ok(v) => println!("  js {v}"),
                Err(e) => println!("  js_error {e}"),
            }
        }
        engine.render();
        let png = format!("{out_dir}/site{n:02}.png");
        let _ = engine.save_png(&png);
        let errors: BTreeSet<String> = engine
            .js_logs()
            .into_iter()
            .filter(|l| l.starts_with("[Error]"))
            .map(|l| l.chars().take(std::env::var("NIRVANA_PROBE_CHARS").ok().and_then(|v| v.parse().ok()).unwrap_or(200)).collect())
            .collect();
        println!("site {target} load_ms={load_ms} errors={} png={png}", errors.len());
        if let Err(e) = load {
            println!("  load_error {}", e.chars().take(200).collect::<String>());
        }
        for e in errors {
            println!("  error {e}");
        }
    }
}
