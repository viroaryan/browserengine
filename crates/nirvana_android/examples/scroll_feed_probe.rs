//! Does a live feed keep loading as it is scrolled? Opens `<url>`, scrolls to the bottom
//! `rounds` times (waiting between), and prints how many elements match `<selector>`
//! after each scroll, with the script errors the page hit. Saves the last frame as PNG.
//!
//! Usage:
//!   cargo run -p nirvana_android --release --example scroll_feed_probe -- <out.png> <url> <selector> [rounds]

use nirvana_engine::engine::NirvanaEngine;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 4 {
        eprintln!("usage: scroll_feed_probe <out.png> <url> <selector> [rounds]");
        std::process::exit(2);
    }
    let rounds: usize = args.get(4).and_then(|r| r.parse().ok()).unwrap_or(5);
    let mut e = NirvanaEngine::new(1080, 2400);
    e.set_scale_factor(2.75);
    if let Err(err) = e.navigate(&args[2]) {
        println!("load_error {err}");
    }
    let wait = |e: &mut NirvanaEngine, ms: u64| {
        let t = std::time::Instant::now();
        while t.elapsed() < std::time::Duration::from_millis(ms) {
            e.step_timers(50);
            e.render();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    };
    wait(&mut e, 4000);
    let count = |e: &mut NirvanaEngine| {
        e.evaluate_js(&format!("String(document.querySelectorAll({:?}).length)", args[3])).unwrap_or_default()
    };
    println!("start count={} height={:?}", count(&mut e), e.document_dimensions());
    for r in 1..=rounds {
        let (_, h) = e.document_dimensions();
        e.scroll_to(0.0, h);
        e.render();
        wait(&mut e, 3000);
        println!("scroll {r} count={} height={:?} y={:?}", count(&mut e), e.document_dimensions(), e.scroll_offset());
    }
    let _ = e.save_png(&args[1]);
    for l in e.js_logs().into_iter().filter(|l| l.starts_with("[Error]")).take(8) {
        println!("  error {}", l.chars().take(300).collect::<String>());
    }
}
