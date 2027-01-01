//! What a live page looks like to the engine after its scripts ran: nodes, visible text,
//! page title and the script console, with timer and network steps run for a while after
//! the load, as the app's loop does. `live_probe URL [seconds]`.

use nirvana_engine::engine::{NirvanaEngine, fetch_navigation_offline_safe};
use std::time::{Duration, Instant};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let url = args.get(1).expect("usage: live_probe URL [seconds]");
    let secs: f64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(5.0);
    let mut e = NirvanaEngine::new(1080, 2400);
    e.set_background_image_loading(true);
    e.set_scale_factor(2.75);
    let t = Instant::now();
    let snap = e.create_nav_snapshot(url);
    let nav = match fetch_navigation_offline_safe(url, &snap) {
        Ok(n) => n,
        Err(err) => {
            println!("load failed: {err}");
            return;
        }
    };
    e.apply_prepared_navigation_progressive(nav);
    let first_paint = t.elapsed();
    e.run_pending_page_scripts();
    let scripts_done = t.elapsed();
    let until = Instant::now() + Duration::from_secs_f64(secs);
    while Instant::now() < until {
        let _ = e.step_timers(16);
        e.render();
        std::thread::sleep(Duration::from_millis(16));
    }
    let text_len = e.evaluate_js("(document.body && document.body.innerText || '').length");
    let title = e.evaluate_js("document.title");
    let sample = e.evaluate_js("(document.body && document.body.innerText || '').replace(/\\s+/g, ' ').slice(0, 300)");
    println!("url: {url}");
    println!("final: {}", e.current_url().unwrap_or_default());
    println!("first paint {:.0} ms, scripts done {:.0} ms", first_paint.as_secs_f64() * 1000.0, scripts_done.as_secs_f64() * 1000.0);
    println!("nodes after {secs}s: {}", e.dom().map_or(0, |d| d.node_count()));
    println!("title: {title:?}");
    println!("text length: {text_len:?}");
    println!("text: {sample:?}");
    let logs = e.js_logs();
    println!("console ({} lines):", logs.len());
    for l in logs.iter().filter(|l| l.contains("rror") || l.contains("xception")).take(15) {
        println!("  {}", l.chars().take(240).collect::<String>());
    }
}
