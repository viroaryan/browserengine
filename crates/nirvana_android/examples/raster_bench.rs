//! Full-viewport raster time of one loaded page, without the load around it.
//!
//! Loads the page (scripts included) on a 1080 x 2400 phone viewport at 2.75x, then paints
//! the whole viewport 40 times from a dropped framebuffer and prints the best and mean
//! raster time (display-list build excluded). Run with `RAYON_NUM_THREADS=1` for one core.
//!
//!   target/release/examples/pageload_bench --serve bench/pageload/corpus --hold &
//!   RAYON_NUM_THREADS=1 target/release/examples/raster_bench http://127.0.0.1:PORT/news/index.html

use nirvana_engine::engine::{NirvanaEngine, fetch_navigation_offline_safe};

fn main() {
    let Some(url) = std::env::args().nth(1) else {
        eprintln!("usage: raster_bench URL");
        std::process::exit(2);
    };
    let mut engine = NirvanaEngine::new(1080, 2400);
    engine.set_scale_factor(2.75);
    let snap = engine.create_nav_snapshot(&url);
    let nav = match fetch_navigation_offline_safe(&url, &snap) {
        Ok(nav) => nav,
        Err(e) => {
            eprintln!("load failed: {e}");
            std::process::exit(1);
        }
    };
    engine.apply_prepared_navigation(nav);
    let runs = 40;
    let (mut best, mut sum) = (f32::MAX, 0.0);
    for _ in 0..runs {
        // A dropped framebuffer is painted in full again.
        engine.release_framebuffer();
        engine.render();
        let m = engine.frame_metrics();
        let raster = m.raster_time_ms - m.display_list_time_ms;
        best = best.min(raster);
        sum += raster;
    }
    println!("raster best {best:.2} ms mean {:.2} ms over {runs} frames", sum / runs as f32);
}
