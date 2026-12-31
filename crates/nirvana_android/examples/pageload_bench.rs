//! End-to-end page-load benchmark over the fixed corpus in `bench/pageload/corpus`.
//!
//! Loads each page over HTTP the way the Android app does (fetch and parse off the UI
//! thread, a first paint without scripts, then the page's scripts and a second frame) and
//! reports where the time goes:
//!
//! - `html`: main document download; `parse`: HTML parse; `subres`: stylesheet, script
//!   and image downloads plus CSS parse and image decode; `fonts`: web fonts.
//! - `commit`: first-paint commit minus its frame (state reset, style sheets; plus the JS
//!   realm when a document-start script needs it before the frame).
//! - `realm`: building the page's JS realm after the first frame. The app does it in the
//!   first easy timer tick, inside the wait before the scripts run, so it is not added to
//!   any stage the user sees; `total` includes it all the same.
//! - `style`, `layout`, `dlist` (display-list build), `raster`, `other` (frame time not in
//!   those, e.g. canvas set-up) for the first paint and for the frame after scripts.
//! - `script`: running the page scripts (`run_pending_page_scripts` minus its frame).
//! - `total`: navigation start to the frame after scripts; `peak`: peak RSS in MB.
//!
//! Every run is a fresh process (a cold engine), so one-time costs such as font
//! discovery count, as they do on a phone after the app starts. The median of the runs
//! is printed; `--json FILE` also writes every run.
//!
//! Usage (see bench/pageload/run.sh, which serves the corpus and builds the example):
//!   pageload_bench [--runs N] [--warm] [--warm-up] [--json FILE] BASE_URL [page ...]
//!   pageload_bench --one URL [--warm]   (one run, prints a JSON line; used by the parent)
//!
//! `--warm-up` runs the app's start-up warm-up (`warm_up_script_environment`) first, so
//! cold numbers are those of a first page opened after the app has started.
//! `--warm` loads the page once in the same process before the measured load, so the
//! numbers are those of a later navigation in a running app.

use nirvana_engine::engine::{NirvanaEngine, fetch_navigation_offline_safe};
use std::time::Instant;

const WIDTH: u32 = 1080;
const HEIGHT: u32 = 2400;
const SCALE: f32 = 2.75;
const PAGES: &[&str] = &["news", "wiki", "shop", "docs", "feed", "spa"];
const FIELDS: &[&str] = &[
    "html", "parse", "subres", "fonts", "commit", "fp_style", "fp_layout", "fp_dlist", "fp_raster",
    "fp_other", "first_paint", "realm", "script", "style", "layout", "dlist", "raster", "other", "total",
    "nodes", "peak",
];

fn peak_rss_mb() -> f64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("VmHWM:"))
                .and_then(|l| l.split_whitespace().nth(1)?.parse::<f64>().ok())
        })
        .map_or(-1.0, |kb| kb / 1024.0)
}

/// `key=123ms` out of the navigation's load breakdown string.
fn breakdown_ms(s: &str, key: &str) -> f64 {
    let pat = format!("{key}=");
    s.split(|c: char| c.is_whitespace() || c == '(' || c == ')')
        .find_map(|tok| tok.strip_prefix(&pat)?.strip_suffix("ms")?.parse::<f64>().ok())
        .unwrap_or(0.0)
}

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

fn run_one(url: &str, warm: bool, warm_up: bool) -> Result<Vec<(&'static str, f64)>, String> {
    let mut engine = NirvanaEngine::new(WIDTH, HEIGHT);
    engine.set_scale_factor(SCALE);
    if warm_up {
        // What the app does on its page thread at start-up, before the first URL.
        let t = Instant::now();
        NirvanaEngine::warm_up_script_environment();
        if std::env::var_os("PAGELOAD_VERBOSE").is_some() {
            eprintln!("warm-up: {:.1} ms", ms(t));
        }
    }
    if warm {
        // A first load of the same page: process-wide caches (fonts, UA sheet, JS
        // prelude, HTTP connections) are warm, as for any later navigation in the app.
        let snap = engine.create_nav_snapshot(url);
        let prepared = fetch_navigation_offline_safe(url, &snap)?;
        engine.apply_prepared_navigation_progressive(prepared);
        engine.run_pending_page_scripts();
    }
    let started = Instant::now();
    let snap = engine.create_nav_snapshot(url);
    let prepared = fetch_navigation_offline_safe(url, &snap)?;
    let fetch_ms = ms(started);
    if prepared.http_status != 200 {
        return Err(format!("HTTP {} for {url}", prepared.http_status));
    }
    let breakdown = prepared.load_breakdown.clone();
    if std::env::var_os("PAGELOAD_VERBOSE").is_some() {
        eprintln!("breakdown: {breakdown}");
    }
    let parse = f64::from(prepared.parse_time_ms);
    let html = breakdown_ms(&breakdown, "html");
    let subres = breakdown_ms(&breakdown, "wave");
    let fonts = breakdown_ms(&breakdown, "fonts");

    let t = Instant::now();
    engine.apply_prepared_navigation_progressive(prepared);
    let commit_total = ms(t);
    let fp = engine.frame_metrics();
    let first_paint = ms(started);

    // The app builds the page's script realm in the first easy tick after the first frame,
    // inside the wait before the scripts run; timed here on its own.
    let t = Instant::now();
    engine.prepare_pending_realm();
    let realm = ms(t);

    let t = Instant::now();
    engine.run_pending_page_scripts();
    let scripts_total = ms(t);
    let m = engine.frame_metrics();
    let total = ms(started);
    let nodes = engine.dom().map_or(0, |d| d.node_count()) as f64;
    if std::env::var_os("PAGELOAD_VERBOSE").is_some() {
        eprintln!("style_reused={} layout_reused={}", m.style_reused, m.layout_reused);
        for l in engine.js_logs() {
            eprintln!("js: {l}");
        }
        if let Some(dom) = engine.dom() {
            let mut shown = 0;
            for id in dom.nodes() {
                if dom.tag_name(id).is_some_and(|t| t == "time") && shown < 2 {
                    shown += 1;
                    let t: String = dom.children(id).into_iter().filter_map(|c| match dom.get_node(c).map(|n| &n.data) {
                        Some(nirvana_dom::node::NodeData::Text(t)) => Some(t.clone()),
                        _ => None,
                    }).collect();
                    eprintln!("time text: {t:?}");
                }
            }
        }
    }

    let f = |v: f32| f64::from(v);
    let fp_frame = f(fp.total_frame_time_ms);
    let frame = f(m.total_frame_time_ms);
    let other = |m: &nirvana_engine::engine::FrameMetrics| {
        f(m.total_frame_time_ms - m.style_time_ms - m.layout_time_ms - m.raster_time_ms).max(0.0)
    };
    Ok(vec![
        ("html", html),
        ("parse", parse),
        ("subres", subres),
        ("fonts", fonts),
        ("fetch", fetch_ms),
        ("commit", (commit_total - fp_frame).max(0.0)),
        ("fp_style", f(fp.style_time_ms)),
        ("fp_layout", f(fp.layout_time_ms)),
        ("fp_dlist", f(fp.display_list_time_ms)),
        ("fp_raster", f(fp.raster_time_ms - fp.display_list_time_ms)),
        ("fp_other", other(&fp)),
        ("first_paint", first_paint),
        ("realm", realm),
        ("script", (scripts_total - frame).max(0.0)),
        ("style", f(m.style_time_ms)),
        ("layout", f(m.layout_time_ms)),
        ("dlist", f(m.display_list_time_ms)),
        ("raster", f(m.raster_time_ms - m.display_list_time_ms)),
        ("other", other(&m)),
        ("total", total),
        ("nodes", nodes),
        ("peak", peak_rss_mb()),
    ])
}

fn median(v: &mut [f64]) -> f64 {
    v.sort_by(|a, b| a.total_cmp(b));
    let n = v.len();
    if n == 0 {
        0.0
    } else if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--one") {
        let url = args.get(1).expect("--one URL");
        let warm = args[2..].iter().any(|a| a == "--warm");
        let warm_up = args[2..].iter().any(|a| a == "--warm-up");
        match run_one(url, warm, warm_up) {
            Ok(fields) => {
                let body: Vec<String> = fields.iter().map(|(k, v)| format!("\"{k}\":{v:.3}")).collect();
                println!("RESULT {{{}}}", body.join(","));
            }
            Err(e) => {
                eprintln!("error: {e}");
                std::process::exit(1);
            }
        }
        return;
    }

    let mut runs = 5usize;
    let mut warm = false;
    let mut warm_up = false;
    let mut json_out: Option<String> = None;
    let mut rest = Vec::new();
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--runs" => runs = it.next().and_then(|n| n.parse().ok()).expect("--runs N"),
            "--json" => json_out = it.next(),
            "--warm" => warm = true,
            "--warm-up" => warm_up = true,
            _ => rest.push(a),
        }
    }
    let Some(base) = rest.first().cloned() else {
        eprintln!("usage: pageload_bench [--runs N] [--json FILE] BASE_URL [page ...]");
        std::process::exit(2);
    };
    let base = base.trim_end_matches('/').to_string();
    let pages: Vec<String> =
        if rest.len() > 1 { rest[1..].to_vec() } else { PAGES.iter().map(|s| (*s).to_string()).collect() };

    let exe = std::env::current_exe().expect("current exe");
    let mut all_json = Vec::new();
    println!("page\t{}", FIELDS.join("\t"));
    let mut sum_total = 0.0;
    let mut sum_fp = 0.0;
    for page in &pages {
        let url = format!("{base}/{page}/index.html");
        let mut samples: Vec<Vec<(String, f64)>> = Vec::new();
        for _ in 0..runs {
            let mut cmd = std::process::Command::new(&exe);
            cmd.arg("--one").arg(&url);
            if warm {
                cmd.arg("--warm");
            }
            if warm_up {
                cmd.arg("--warm-up");
            }
            let out = cmd.output().expect("spawn");
            let stdout = String::from_utf8_lossy(&out.stdout);
            let Some(line) = stdout.lines().find_map(|l| l.strip_prefix("RESULT ")) else {
                let err = String::from_utf8_lossy(&out.stderr);
                println!("{page}\tFAILED\t{}", err.lines().last().unwrap_or(""));
                break;
            };
            all_json.push(format!("{{\"page\":\"{page}\",\"run\":{line}}}"));
            let fields = line
                .trim_matches(|c| c == '{' || c == '}')
                .split(',')
                .filter_map(|kv| {
                    let (k, v) = kv.split_once(':')?;
                    Some((k.trim_matches('"').to_string(), v.parse::<f64>().ok()?))
                })
                .collect();
            samples.push(fields);
        }
        if samples.is_empty() {
            continue;
        }
        let med = |key: &str| {
            let mut v: Vec<f64> =
                samples.iter().filter_map(|s| s.iter().find(|(k, _)| k == key).map(|(_, v)| *v)).collect();
            median(&mut v)
        };
        sum_total += med("total");
        sum_fp += med("first_paint");
        let cols: Vec<String> = FIELDS
            .iter()
            .map(|f| if *f == "nodes" { format!("{:.0}", med(f)) } else { format!("{:.1}", med(f)) })
            .collect();
        println!("{page}\t{}", cols.join("\t"));
    }
    let mode = match (warm, warm_up) {
        (true, _) => "warm",
        (false, true) => "cold after start-up warm-up",
        (false, false) => "cold",
    };
    println!("SUM first_paint={sum_fp:.1}ms total={sum_total:.1}ms ({mode}, median of {runs} runs per page)");
    if let Some(path) = json_out {
        std::fs::write(&path, format!("[\n{}\n]\n", all_json.join(",\n"))).expect("write json");
    }
}
