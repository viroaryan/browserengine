//! Scroll smoothness on a loaded page, the way a finger drag runs in the app: one
//! `scroll_by` per display frame (`NirvanaView` calls `nativeScrollBy` and then copies the
//! framebuffer out; it does not render again). `SCROLL_RENDER=1` also renders each frame.
//!
//! Start the corpus server with `pageload_bench --serve bench/pageload/corpus --hold`, then:
//! `scroll_bench BASE_URL [page ...]`. Each page is loaded twice (the second load is the
//! one measured, with process caches warm, like any later page in the app), its scripts
//! run, and then it is dragged down by `STEP` screen pixels per frame for `FRAMES` frames.
//! Prints per-frame median, 95th percentile and worst time, and how many frames missed a
//! 60 Hz frame (16.7 ms) or a 120 Hz frame (8.3 ms).

use nirvana_engine::engine::{NirvanaEngine, fetch_navigation_offline_safe};
use std::time::Instant;

const WIDTH: u32 = 1080;
const HEIGHT: u32 = 2400;
const SCALE: f32 = 2.75;
const FRAMES: usize = 120;
const STEP: f32 = 45.0;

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
    let base = args.get(1).expect("usage: scroll_bench BASE_URL [page ...]").trim_end_matches('/');
    let mut pages: Vec<&str> = args[2..].iter().map(String::as_str).collect();
    if pages.is_empty() {
        pages = vec!["news", "wiki", "shop", "docs", "feed", "spa"];
    }
    println!("page\tmedian_ms\tp95_ms\tworst_ms\tover_16.7\tover_8.3\tscrolled_px");
    for page in pages {
        let url = format!("{base}/{page}/index.html");
        let mut engine = NirvanaEngine::new(WIDTH, HEIGHT);
        engine.set_scale_factor(SCALE);
        if let Err(e) = load(&mut engine, &url).and_then(|_| load(&mut engine, &url)) {
            println!("{page}\tFAILED\t{e}");
            continue;
        }
        let y0 = engine.scroll_offset().1;
        let x = std::env::var("SCROLL_X").ok().and_then(|v| v.parse().ok()).unwrap_or(WIDTH as f32 / 2.0);
        engine.begin_scroll_gesture(x, HEIGHT as f32 / 2.0);
        let with_render = std::env::var_os("SCROLL_RENDER").is_some();
        let mut times = Vec::with_capacity(FRAMES);
        for _ in 0..FRAMES {
            let t = Instant::now();
            engine.scroll_by(0.0, STEP);
            if with_render {
                engine.render();
            }
            times.push(t.elapsed().as_secs_f64() * 1000.0);
            if std::env::var_os("SCROLL_VERBOSE").is_some() {
                let m = engine.frame_metrics();
                eprintln!("{:.2} page_y={:.0} style={:.2} layout={:.2} dlist={:.2} raster={:.2} reused={}/{}", times[times.len() - 1], engine.scroll_offset().1, m.style_time_ms, m.layout_time_ms, m.display_list_time_ms, m.raster_time_ms, m.style_reused, m.layout_reused);
            }
        }
        let scrolled = engine.scroll_offset().1 - y0;
        let over = |ms: f64| times.iter().filter(|&&t| t > ms).count();
        let (o16, o8) = (over(16.7), over(8.3));
        times.sort_by(|a, b| a.total_cmp(b));
        let pct = |p: f64| times[((times.len() - 1) as f64 * p).round() as usize];
        println!(
            "{page}\t{:.2}\t{:.2}\t{:.2}\t{o16}\t{o8}\t{scrolled:.0}",
            pct(0.5),
            pct(0.95),
            times[times.len() - 1],
        );
    }
}
