//! Drives a page through steps and reports what scripts see, for checking that a real
//! site's buttons, menus and in-page navigation work.
//!
//! `site_steps <out-dir> <url> <step>...`, where a step is:
//! - `js:<code>`: runs `code` in the page and prints its result;
//! - `wait:<ms>`: runs timers and network for that long (and follows script navigations);
//! - `tap:<x>,<y>`: taps at that point of the screen, in device pixels, and loads a link
//!   the page let through; `tapstay:<x>,<y>` taps without loading it;
//! - `scroll:<dy>`: scrolls by `dy` device pixels;
//! - `shot:<name>`: saves `<out-dir>/<name>.png`.
//!
//! At the end it prints the page's console errors, like `js_errors_probe`.

use nirvana_engine::engine::NirvanaEngine;
use std::collections::BTreeSet;
use std::time::{Duration, Instant};

const WIDTH: u32 = 1080;
const HEIGHT: u32 = 2400;
const SCALE: f32 = 2.75;

fn pump(engine: &mut NirvanaEngine, ms: u64, hops: &mut u32) {
    let started = Instant::now();
    while started.elapsed() < Duration::from_millis(ms) {
        engine.step_timers(50);
        if let Some(next) = engine.take_script_navigation()
            && *hops < 5
        {
            *hops += 1;
            println!("  navigate {next}");
            let _ = engine.navigate(&next);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 {
        eprintln!("usage: site_steps <out-dir> <url> <step>...");
        std::process::exit(2);
    }
    let out_dir = &args[1];
    std::fs::create_dir_all(out_dir).expect("create out dir");
    let mut engine = NirvanaEngine::new(WIDTH, HEIGHT);
    engine.set_scale_factor(SCALE);
    if let Err(e) = engine.navigate(&args[2]) {
        println!("load_error {}", e.chars().take(200).collect::<String>());
    }
    let mut hops = 0;
    for step in &args[3..] {
        let (kind, rest) = step.split_once(':').unwrap_or((step.as_str(), ""));
        match kind {
            "js" => match engine.evaluate_js(rest) {
                Ok(v) => println!("js {} => {}", rest.chars().take(60).collect::<String>(), v.chars().take(600).collect::<String>()),
                Err(e) => println!("js {} threw {}", rest.chars().take(60).collect::<String>(), e.chars().take(300).collect::<String>()),
            },
            "wait" => pump(&mut engine, rest.parse().unwrap_or(1000), &mut hops),
            "tap" | "tapstay" => {
                let (x, y) = rest.split_once(',').unwrap_or(("0", "0"));
                engine.render();
                let hit = engine.handle_click(x.parse().unwrap_or(0.0), y.parse().unwrap_or(0.0));
                let href = hit.as_ref().and_then(|h| h.href.clone());
                println!("tap {rest} hit={} tag={} href={href:?}", hit.is_some(), hit.as_ref().map_or("", |h| h.tag.as_str()));
                // The app loads a link the page let through, as the browser shell does.
                if let Some(h) = href.filter(|_| kind == "tap") {
                    let base = engine.evaluate_js("location.href").unwrap_or_default();
                    let base = base.trim_matches('"').to_string();
                    let abs = nirvana_url::Url::parse(&base).ok().and_then(|b| b.join(&h).ok()).map(|u| u.as_str().to_string()).unwrap_or(h);
                    println!("  load {abs}");
                    let _ = engine.navigate(&abs);
                }
            }
            "scroll" => {
                engine.scroll_by(0.0, rest.parse().unwrap_or(0.0));
                engine.render();
            }
            "shot" => {
                engine.render();
                let png = format!("{out_dir}/{rest}.png");
                let _ = engine.save_png(&png);
                println!("shot {png}");
            }
            _ => println!("unknown step {step}"),
        }
    }
    let errors: BTreeSet<String> = engine
        .js_logs()
        .into_iter()
        .filter(|l| l.starts_with("[Error]"))
        .map(|l| l.chars().take(300).collect())
        .collect();
    println!("errors={}", errors.len());
    for e in errors {
        println!("  error {e}");
    }
}
