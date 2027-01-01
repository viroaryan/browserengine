//! A search as the app runs it: loads `<url>`, runs the page's timers for `<seconds>`,
//! follows each script navigation (`location.replace`, a challenge's redirect) the way
//! the app does, and prints the time, each hop, the page text the app judges and the
//! script errors; saves the last frame.
//!
//! Usage:
//!   cargo run -p nirvana_android --release --example search_nav_probe -- <out.png> <url> <seconds>

use nirvana_engine::engine::NirvanaEngine;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 4 {
        eprintln!("usage: search_nav_probe <out.png> <url> <seconds>");
        std::process::exit(2);
    }
    let secs: u64 = a[3].parse().unwrap_or(8);
    let mut e = NirvanaEngine::new(1080, 2400);
    e.set_scale_factor(2.75);
    let start = std::time::Instant::now();
    if let Err(err) = e.navigate(&a[2]) {
        println!("load_error {err}");
    }
    println!("loaded {} ms", start.elapsed().as_millis());
    let mut hops = 0;
    while start.elapsed() < std::time::Duration::from_secs(secs) {
        e.step_timers(40);
        if let Some(next) = e.take_script_navigation() {
            hops += 1;
            println!("hop {hops} at {} ms: {}", start.elapsed().as_millis(), next.chars().take(160).collect::<String>());
            if let Err(err) = e.navigate(&next) {
                println!("  load_error {err}");
            }
            if hops > 4 {
                break;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    e.render();
    if let Ok(extra) = std::env::var("NIRVANA_PROBE_EVAL") {
        println!("eval: {}", e.evaluate_js(&extra).unwrap_or_else(|x| x.to_string()));
    }
    println!("url: {}", e.current_url().unwrap_or(""));
    println!("text: {}", e.page_text_snippet(300).replace('\n', " "));
    let _ = e.save_png(&a[1]);
    for l in e.js_logs().into_iter().filter(|l| l.starts_with("[Error]") || l.starts_with("[Warn]")).take(10) {
        println!("  log {}", l.chars().take(300).collect::<String>());
    }
}
