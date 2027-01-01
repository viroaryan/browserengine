//! Tap response on a loaded page: the time `handle_click` takes, which is what the app's
//! `onSingleTapUp` waits for before it shows the frame (`nativeHandleClick`; the click
//! handlers run and the page is painted again inside it when anything changed).
//!
//! Start the corpus server with `pageload_bench --serve bench/pageload/corpus --hold`, then:
//! `tap_bench BASE_URL [page ...]`. Each page is loaded twice (the second load is the one
//! measured), then tapped on a grid of `TAPS` points spread over the first screen.
//! Prints the median, 95th percentile and worst tap, and how many taps missed a 60 Hz
//! frame (16.7 ms).

use nirvana_engine::engine::{NirvanaEngine, fetch_navigation_offline_safe};
use std::time::Instant;

const WIDTH: u32 = 1080;
const HEIGHT: u32 = 2400;
const SCALE: f32 = 2.75;
const COLS: u32 = 4;
const ROWS: u32 = 10;

fn load(engine: &mut NirvanaEngine, url: &str) -> Result<(), String> {
    let snap = engine.create_nav_snapshot(url);
    let prepared = fetch_navigation_offline_safe(url, &snap)?;
    engine.apply_prepared_navigation_progressive(prepared);
    engine.run_pending_page_scripts();
    engine.render();
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let base = args.get(1).expect("usage: tap_bench BASE_URL [page ...]").trim_end_matches('/');
    let mut pages: Vec<&str> = args[2..].iter().map(String::as_str).collect();
    if pages.is_empty() {
        pages = vec!["news", "wiki", "shop", "docs", "feed", "spa"];
    }
    let verbose = std::env::var_os("TAP_VERBOSE").is_some();
    println!("page\tmedian_ms\tp95_ms\tworst_ms\tover_16.7\ttaps");
    for page in pages {
        let url = format!("{base}/{page}/index.html");
        let mut engine = NirvanaEngine::new(WIDTH, HEIGHT);
        engine.set_scale_factor(SCALE);
        if let Err(e) = load(&mut engine, &url).and_then(|_| load(&mut engine, &url)) {
            println!("{page}\tFAILED\t{e}");
            continue;
        }
        let mut times = Vec::new();
        for r in 0..ROWS {
            for c in 0..COLS {
                let x = (c as f32 + 0.5) * WIDTH as f32 / COLS as f32;
                let y = (r as f32 + 0.5) * HEIGHT as f32 / ROWS as f32;
                let t = Instant::now();
                let hit = engine.handle_click(x, y);
                let ms = t.elapsed().as_secs_f64() * 1000.0;
                if verbose {
                    let m = engine.frame_metrics();
                    eprintln!(
                        "{ms:.2} at ({x:.0}, {y:.0}) hit={} style={:.2} layout={:.2} dlist={:.2} raster={:.2}",
                        hit.as_ref().map_or("-".to_string(), |h| h.tag.clone()),
                        m.style_time_ms,
                        m.layout_time_ms,
                        m.display_list_time_ms,
                        m.raster_time_ms
                    );
                }
                times.push(ms);
            }
        }
        let over = times.iter().filter(|&&t| t > 16.7).count();
        times.sort_by(|a, b| a.total_cmp(b));
        let pct = |p: f64| times[((times.len() - 1) as f64 * p).round() as usize];
        println!("{page}\t{:.2}\t{:.2}\t{:.2}\t{over}\t{}", pct(0.5), pct(0.95), times[times.len() - 1], times.len());
    }
}
