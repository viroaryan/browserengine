//! Nirvana visual fidelity harness.
//!
//! For every site in a list it renders the page with Nirvana and with a reference
//! browser (headless Chrome/Edge, used only as a test oracle), compares the two
//! screenshots and writes a report ranked worst-first, plus a history line so every
//! engine change can be measured.
//!
//! ```text
//! nirvana-harness run [--sites harness/sites.txt] [--out harness/out] [--width 412]
//!                     [--height 915] [--label NAME] [--only SUBSTR] [--timeout 60]
//!                     [--reuse-reference] [--reference PATH]
//! nirvana-harness shot <url-or-file> <out.png> <width> <height>
//! ```
#![forbid(unsafe_code)]

mod cdp;
mod compare;
mod png;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use compare::{Image, compare};

const MOBILE_UA: &str = "Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // Run on an 8 MiB stack so large minified JS bundles (e.g. YouTube Polymer/Closure)
    // never trip Windows' tiny 1 MiB default main-thread stack limit during parsing.
    let code = std::thread::Builder::new()
        .name("nirvana-main".into())
        .stack_size(8 * 1024 * 1024)
        .spawn(move || match args.first().map(String::as_str) {
            Some("shot") => cmd_shot(&args[1..]),
            Some("run") => cmd_run(&args[1..]),
            Some("compare") => cmd_compare(&args[1..]),
            _ => {
                eprintln!(
                    "usage:\n  nirvana-harness run [--sites FILE] [--out DIR] [--width W] [--height H] \
                     [--label NAME] [--only SUBSTR] [--timeout SECS] [--reuse-reference] [--reference PATH]\n  \
                     nirvana-harness shot <url-or-file> <out.png> <width> <height>\n  \
                     nirvana-harness compare <reference.png> <actual.png> [heatmap.png]"
                );
                2
            }
        })
        .map(|h| h.join().unwrap_or(1))
        .unwrap_or(1);
    std::process::exit(code);
}

// -------------------------------------------------------------------------------------
// shot: render one page with Nirvana (run as a child process for crash/hang isolation)
// -------------------------------------------------------------------------------------

fn cmd_shot(args: &[String]) -> i32 {
    if args.len() < 4 {
        eprintln!("shot needs <url-or-file> <out.png> <width> <height>");
        return 2;
    }
    let target = &args[0];
    let out = PathBuf::from(&args[1]);
    let width: u32 = args[2].parse().unwrap_or(412);
    let height: u32 = args[3].parse().unwrap_or(915);

    let start = Instant::now();
    let mut engine = nirvana_engine::engine::NirvanaEngine::new(width, height);
    // NIRVANA_DARK=1: render as on a phone in dark mode (prefers-color-scheme: dark).
    engine.set_prefers_dark(std::env::var_os("NIRVANA_DARK").is_some());
    engine.set_scale_factor(1.0);
    // A/B switch for measuring what page scripts change.
    if std::env::var_os("NIRVANA_NO_JS").is_some() {
        engine.set_js_enabled(false);
    }
    let profile = std::env::var("NIRVANA_PROFILE").is_ok();
    let t0 = std::time::Instant::now();
    // NIRVANA_STEPS=n: run n timer steps instead (pages that stream media for longer).
    // Those steps also wait in real time, so fetches started by timers can finish.
    let custom_steps: Option<u32> = std::env::var("NIRVANA_STEPS").ok().and_then(|v| v.parse().ok());
    let steps = custom_steps.unwrap_or(20);
    let mut nav_target = target.to_string();
    for hop in 0..3 {
        let local = Path::new(&nav_target);
        let result = if hop == 0 && local.is_file() {
            match fs::read_to_string(local) {
                Ok(html) => {
                    engine.load_html(&html, None);
                    Ok(())
                }
                Err(e) => Err(e.to_string()),
            }
        } else {
            engine.navigate(&nav_target)
        };
        if let Err(e) = result {
            println!("ERROR {}", e.replace('\n', " "));
            return 1;
        }
        let mut redirected = false;
        for i in 0..steps {
            if custom_steps.is_some() {
                std::thread::sleep(std::time::Duration::from_millis(50));
            } else if engine.has_pending_network() {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            let t = std::time::Instant::now();
            engine.step_timers(50);
            if profile {
                eprintln!("PROFILE timer step {i}: {} ms", t.elapsed().as_millis());
            }
            if hop < 2
                && let Some(next_url) = engine.take_js_navigation()
                && next_url != nav_target
            {
                nav_target = next_url;
                redirected = true;
                break;
            }
        }
        if redirected {
            continue;
        }
        if let Some(next_url) = engine.take_js_navigation()
            && hop < 2
            && next_url != nav_target
        {
            nav_target = next_url;
            continue;
        }
        break;
    }
    let t = std::time::Instant::now();
    engine.render();
    if profile {
        eprintln!("PROFILE render: {} ms (after load: {} ms)", t.elapsed().as_millis(), t0.elapsed().as_millis());
    }
    // Debug aid: evaluate an expression in the page after load.
    if let Ok(expr) = std::env::var("NIRVANA_JS_EVAL") {
        match engine.evaluate_js(&expr) {
            Ok(v) => eprintln!("EVAL {v}"),
            Err(e) => eprintln!("EVAL error: {e}"),
        }
    }
    if std::env::var_os("NIRVANA_JS_LOG").is_some() {
        for line in engine.js_logs() {
            let short: String = line.chars().take(400).collect();
            eprintln!("JS {short}");
        }
    }
    let (w, h) = engine.dimensions();
    // NIRVANA_GPU_COMPARE=1: paint the same display list with nirvana_gpu and report
    // how far it is from the CPU canvas (and save the GPU frame next to the PNG).
    if std::env::var_os("NIRVANA_GPU_COMPARE").is_some() {
        gpu_compare(&engine, w, h, &out);
    }
    let png = png::encode_rgba(w, h, engine.pixels());
    if let Err(e) = fs::write(&out, png) {
        println!("ERROR writing {}: {e}", out.display());
        return 1;
    }
    let m = engine.frame_metrics();
    println!(
        "OK total_ms={:.0} parse_ms={:.1} nodes={} http={}",
        start.elapsed().as_secs_f64() * 1000.0,
        m.parse_time_ms,
        engine.dom().map(|d| d.node_count()).unwrap_or(0),
        engine.last_http_status()
    );
    0
}

fn gpu_compare(engine: &nirvana_engine::engine::NirvanaEngine, w: u32, h: u32, out: &Path) {
    let Some(list) = engine.display_list() else {
        eprintln!("GPU no display list");
        return;
    };
    if !nirvana_gpu::Renderer::supports(list) {
        eprintln!("GPU unsupported display list (backdrop blur): CPU path would be used");
        return;
    }
    let mut r = match nirvana_gpu::Renderer::new() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("GPU unavailable: {e}");
            return;
        }
    };
    let mut gpu = vec![0u8; (w * h * 4) as usize];
    let (sx, sy) = engine.scroll_offset();
    let mut stats = None;
    // Second frame shows steady-state cost (atlas and textures already uploaded).
    for _ in 0..2 {
        match r.render(list, w, h, -sx, -sy, engine.render_scale(), engine.canvas_background(), &mut gpu) {
            Ok(s) => stats = Some(s),
            Err(e) => {
                eprintln!("GPU render failed: {e}");
                return;
            }
        }
    }
    // Steady-state wall time per frame, median of 7: GPU (build + draw + readback)
    // versus painting the same list on the CPU canvas.
    let median = |mut v: Vec<f64>| {
        v.sort_by(f64::total_cmp);
        v[v.len() / 2]
    };
    let (scale, bg) = (engine.render_scale(), engine.canvas_background());
    let gpu_wall = median(
        (0..7)
            .map(|_| {
                let t = Instant::now();
                let _ = r.render(list, w, h, -sx, -sy, scale, bg, &mut gpu);
                t.elapsed().as_secs_f64() * 1000.0
            })
            .collect(),
    );
    let mut canvas = nirvana_gfx::Canvas::new(w, h);
    let cpu_wall = median(
        (0..7)
            .map(|_| {
                let t = Instant::now();
                canvas.clear_with_color(bg);
                canvas.render_display_list_with_scale(list, -sx, -sy, scale);
                t.elapsed().as_secs_f64() * 1000.0
            })
            .collect(),
    );
    eprintln!("GPU frame_ms={gpu_wall:.2} cpu_paint_ms={cpu_wall:.2}");
    let cpu = engine.pixels();
    let (mut max, mut over1, mut over8) = (0u8, 0usize, 0usize);
    for (a, b) in cpu.iter().zip(&gpu) {
        let d = a.abs_diff(*b);
        max = max.max(d);
        over1 += (d > 1) as usize;
        over8 += (d > 8) as usize;
    }
    let s = stats.expect("stats");
    eprintln!(
        "GPU {} instances={} draws={} build_ms={:.2} gpu_ms={:.2} readback_ms={:.2} | diff max={max} >1:{over1} >8:{over8} of {} channels",
        r.adapter_name(),
        s.instances,
        s.draw_calls,
        s.build_ms,
        s.gpu_ms,
        s.readback_ms,
        cpu.len()
    );
    let gpu_path = out.with_extension("gpu.png");
    let _ = fs::write(&gpu_path, png::encode_rgba(w, h, &gpu));
}

// -------------------------------------------------------------------------------------
// run: the full comparison loop
// -------------------------------------------------------------------------------------

struct Options {
    sites: PathBuf,
    out: PathBuf,
    width: u32,
    height: u32,
    label: String,
    only: Option<String>,
    timeout: Duration,
    reuse_reference: bool,
    reference: Option<PathBuf>,
}

fn parse_options(args: &[String]) -> Result<Options, String> {
    let mut o = Options {
        sites: PathBuf::from("harness/sites.txt"),
        out: PathBuf::from("harness/out"),
        width: 412,
        height: 915,
        label: String::from("run"),
        only: None,
        timeout: Duration::from_secs(60),
        reuse_reference: false,
        reference: None,
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = || it.next().cloned().ok_or(format!("{a} needs a value"));
        match a.as_str() {
            "--sites" => o.sites = PathBuf::from(val()?),
            "--out" => o.out = PathBuf::from(val()?),
            "--width" => o.width = val()?.parse().map_err(|_| "bad --width")?,
            "--height" => o.height = val()?.parse().map_err(|_| "bad --height")?,
            "--label" => o.label = val()?,
            "--only" => o.only = Some(val()?),
            "--timeout" => {
                o.timeout = Duration::from_secs(val()?.parse().map_err(|_| "bad --timeout")?)
            }
            "--reuse-reference" => o.reuse_reference = true,
            "--reference" => o.reference = Some(PathBuf::from(val()?)),
            other => return Err(format!("unknown option {other}")),
        }
    }
    Ok(o)
}

fn find_reference_browser(explicit: Option<&PathBuf>) -> Option<PathBuf> {
    if let Some(p) = explicit {
        return Some(p.clone());
    }
    if let Ok(p) = std::env::var("NIRVANA_REFERENCE_BROWSER") {
        return Some(PathBuf::from(p));
    }
    [
        r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
        "/usr/bin/google-chrome",
        "/usr/bin/chromium",
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    ]
    .iter()
    .map(PathBuf::from)
    .find(|p| p.exists())
}

/// Runs a command with a wall-clock timeout; returns (success, stdout).
fn run_with_timeout(mut cmd: Command, timeout: Duration) -> (bool, String) {
    let child = cmd.stdout(Stdio::piped()).stderr(Stdio::null()).spawn();
    let Ok(mut child) = child else {
        return (false, "failed to spawn".into());
    };
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut out = String::new();
                if let Some(mut s) = child.stdout.take() {
                    use std::io::Read;
                    let _ = s.read_to_string(&mut out);
                }
                return (status.success(), out);
            }
            Ok(None) if start.elapsed() > timeout => {
                let _ = child.kill();
                let _ = child.wait();
                return (false, format!("TIMEOUT after {}s", timeout.as_secs()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => return (false, e.to_string()),
        }
    }
}

fn slug(url: &str) -> String {
    let s: String = url
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '.' { c } else { '_' })
        .collect();
    s.trim_matches('_').chars().take(80).collect()
}

// -------------------------------------------------------------------------------------
// compare: score two screenshots taken elsewhere (e.g. Chrome and Nirvana on a phone)
// -------------------------------------------------------------------------------------

/// Prints `content=<n> blocks=<n> pixels=<n>` using the same metric as `run`.
fn cmd_compare(args: &[String]) -> i32 {
    if args.len() < 2 {
        eprintln!("usage: nirvana-harness compare <reference.png> <actual.png> [heatmap.png]");
        return 2;
    }
    let (Some(r), Some(a)) = (load_png(Path::new(&args[0])), load_png(Path::new(&args[1]))) else {
        eprintln!("could not read both images");
        return 1;
    };
    let c = compare(&r, &a);
    if let Some(out) = args.get(2) {
        let _ = fs::write(out, png::encode_rgba(c.heatmap.width, c.heatmap.height, &c.heatmap.rgba));
    }
    println!("content={:.2} blocks={:.2} pixels={:.2}", c.content_score, c.block_score, c.pixel_score);
    0
}

fn load_png(path: &Path) -> Option<Image> {
    let bytes = fs::read(path).ok()?;
    let img = nirvana_gfx::image::decode_image(&bytes).ok()?;
    Some(Image {
        width: img.width,
        height: img.height,
        rgba: img.rgba_pixels,
    })
}

struct SiteResult {
    url: String,
    slug: String,
    status: String,
    engine_info: String,
    block: f64,
    content: f64,
    pixel: f64,
}

fn cmd_run(args: &[String]) -> i32 {
    let o = match parse_options(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    let sites_text = match fs::read_to_string(&o.sites) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("cannot read {}: {e}", o.sites.display());
            return 2;
        }
    };
    let sites: Vec<String> = sites_text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter(|l| o.only.as_ref().is_none_or(|f| l.contains(f.as_str())))
        .map(String::from)
        .collect();
    let browser = find_reference_browser(o.reference.as_ref());
    if browser.is_none() {
        eprintln!("warning: no reference browser found; set NIRVANA_REFERENCE_BROWSER");
    }
    let self_exe = std::env::current_exe().expect("current exe");
    let _ = fs::create_dir_all(o.out.join("sites"));
    // The reference browser resolves relative paths against its own directory, so every
    // path handed to it must be absolute.
    let mut o = o;
    o.out = std::path::absolute(&o.out).unwrap_or(o.out.clone());
    // Isolated throwaway profile so the reference browser never touches the user's own.
    let profile = cdp::profile_dir(&o.out);
    // One reference browser serves every site (started on first use).
    let mut reference: Option<cdp::Reference> = None;

    let mut results = Vec::new();
    for (i, url) in sites.iter().enumerate() {
        let s = slug(url);
        let dir = o.out.join("sites").join(&s);
        let _ = fs::create_dir_all(&dir);
        let ref_png = dir.join("reference.png");
        let nir_png = dir.join("nirvana.png");
        let diff_png = dir.join("diff.png");
        eprint!("[{}/{}] {url} ... ", i + 1, sites.len());

        let target_for_browser = if Path::new(url).is_file() {
            fs::canonicalize(url)
                .map(|p| format!("file:///{}", p.display().to_string().trim_start_matches(r"\\?\").replace('\\', "/")))
                .unwrap_or(url.clone())
        } else {
            url.clone()
        };
        if let Some(b) = &browser
            && !(o.reuse_reference && ref_png.exists())
        {
            let _ = fs::remove_file(&ref_png);
            if reference.is_none() {
                match cdp::Reference::launch(b, &profile) {
                    Ok(r) => reference = Some(r),
                    Err(e) => eprint!("(reference browser: {e}) "),
                }
            }
            if let Some(r) = reference.as_mut() {
                match r.capture(&target_for_browser, o.width, o.height, MOBILE_UA, o.timeout) {
                    Ok(png) => {
                        let _ = fs::write(&ref_png, png);
                    }
                    Err(e) => {
                        eprint!("(reference: {e}) ");
                        // A wedged browser is restarted for the next site.
                        reference = None;
                    }
                }
            }
        }

        let _ = fs::remove_file(&nir_png);
        let mut cmd = Command::new(&self_exe);
        cmd.arg("shot")
            .arg(url)
            .arg(&nir_png)
            .arg(o.width.to_string())
            .arg(o.height.to_string());
        let (ok, out) = run_with_timeout(cmd, o.timeout);
        let engine_info = out.lines().last().unwrap_or("").trim().to_string();
        let engine_info = if ok {
            engine_info
        } else if engine_info.is_empty() {
            "CRASH (no output)".to_string()
        } else {
            engine_info
        };

        let (reference, actual) = (load_png(&ref_png), load_png(&nir_png));
        let (status, block, content, pixel) = match (&reference, &actual) {
            // The site refused Nirvana's request (bot protection, geo or method block):
            // there is no page to compare, and it says nothing about rendering.
            _ if refused_by_site(&engine_info) => ("blocked".to_string(), 0.0, 0.0, 0.0),
            (Some(r), Some(a)) => {
                let c = compare(r, a);
                let _ = fs::write(
                    &diff_png,
                    png::encode_rgba(c.heatmap.width, c.heatmap.height, &c.heatmap.rgba),
                );
                ("ok".to_string(), c.block_score, c.content_score, c.pixel_score)
            }
            (None, _) => ("no-reference".to_string(), 0.0, 0.0, 0.0),
            (_, None) => ("engine-failed".to_string(), 0.0, 0.0, 0.0),
        };
        eprintln!("{status} content={content:.1} block={block:.1}  [{engine_info}]");
        results.push(SiteResult {
            url: url.clone(),
            slug: s,
            status,
            engine_info,
            block,
            content,
            pixel,
        });
    }

    write_report(&o, &results);
    0
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// True when the engine's main document came back as a refusal rather than a page.
fn refused_by_site(engine_info: &str) -> bool {
    let http = engine_info
        .split_whitespace()
        .find_map(|w| w.strip_prefix("http="))
        .and_then(|v| v.parse::<u16>().ok())
        .unwrap_or(0);
    matches!(http, 202 | 401 | 403 | 405 | 429 | 451 | 503)
}

fn json_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn write_report(o: &Options, results: &[SiteResult]) {
    let scored: Vec<&SiteResult> = results.iter().filter(|r| r.status == "ok").collect();
    let avg = |f: fn(&SiteResult) -> f64| {
        if scored.is_empty() {
            0.0
        } else {
            scored.iter().map(|r| f(r)).sum::<f64>() / scored.len() as f64
        }
    };
    // Engine failures count as 0 in the overall score so crashes can't inflate it.
    // Sites that refused the request, or have no reference, measure nothing and are
    // left out rather than averaged in as zeros.
    let counted: Vec<&SiteResult> = results
        .iter()
        .filter(|r| r.status != "blocked" && r.status != "no-reference")
        .collect();
    let overall = if counted.is_empty() {
        0.0
    } else {
        counted.iter().map(|r| r.content).sum::<f64>() / counted.len() as f64
    };
    let (avg_content, avg_block, avg_pixel) =
        (avg(|r| r.content), avg(|r| r.block), avg(|r| r.pixel));
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    // results.json
    let mut json = String::from("{\n");
    json.push_str(&format!(
        "  \"label\": \"{}\",\n  \"timestamp\": {ts},\n  \"overall\": {overall:.2},\n  \"sites\": [\n",
        json_escape(&o.label)
    ));
    for (i, r) in results.iter().enumerate() {
        json.push_str(&format!(
            "    {{\"url\": \"{}\", \"status\": \"{}\", \"content\": {:.2}, \"block\": {:.2}, \"pixel\": {:.2}, \"engine\": \"{}\"}}{}\n",
            json_escape(&r.url),
            r.status,
            r.content,
            r.block,
            r.pixel,
            json_escape(&r.engine_info),
            if i + 1 < results.len() { "," } else { "" }
        ));
    }
    json.push_str("  ]\n}\n");
    let _ = fs::write(o.out.join("results.json"), json);

    // history.csv (one line per run)
    let history = o.out.join("history.csv");
    let mut hist = fs::read_to_string(&history)
        .unwrap_or_else(|_| "timestamp,label,sites,failed,overall,content,block,pixel\n".into());
    hist.push_str(&format!(
        "{ts},{},{},{},{overall:.2},{avg_content:.2},{avg_block:.2},{avg_pixel:.2}\n",
        o.label.replace(',', ";"),
        counted.len(),
        counted.len() - scored.len()
    ));
    let _ = fs::write(&history, hist);

    // report.html (worst first)
    let mut sorted: Vec<&SiteResult> = results.iter().collect();
    sorted.sort_by(|a, b| a.content.total_cmp(&b.content));
    let mut rows = String::new();
    for r in sorted {
        let base = format!("sites/{}", r.slug);
        let class = match r.content {
            c if r.status != "ok" || c < 50.0 => "bad",
            c if c < 80.0 => "mid",
            _ => "good",
        };
        rows.push_str(&format!(
            r#"<section class="site {class}">
  <header><a href="{url}">{url_txt}</a>
    <span class="score">{content:.1}</span>
    <span class="meta">layout blocks {block:.1}% · pixels {pixel:.1}% · {status} · {engine}</span></header>
  <div class="shots">
    <figure><img loading="lazy" src="{base}/reference.png"><figcaption>Reference</figcaption></figure>
    <figure><img loading="lazy" src="{base}/nirvana.png"><figcaption>Nirvana</figcaption></figure>
    <figure><img loading="lazy" src="{base}/diff.png"><figcaption>Mismatch (red)</figcaption></figure>
  </div>
</section>
"#,
            url = html_escape(&r.url),
            url_txt = html_escape(&r.url),
            content = r.content,
            block = r.block,
            pixel = r.pixel,
            status = html_escape(&r.status),
            engine = html_escape(&r.engine_info),
        ));
    }
    let report = format!(
        r#"<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8"><title>Nirvana fidelity — {label}</title>
<style>
:root {{ color-scheme: light dark; --bg:#f6f6f4; --fg:#1d1d1b; --muted:#6b6b66; --card:#fff; --line:#e2e2dd; }}
@media (prefers-color-scheme: dark) {{ :root {{ --bg:#161615; --fg:#ececea; --muted:#9a9a94; --card:#1f1f1e; --line:#33332f; }} }}
body {{ margin:0; font:15px/1.45 system-ui, sans-serif; background:var(--bg); color:var(--fg); }}
main {{ max-width:1400px; margin:0 auto; padding:32px 24px 64px; }}
h1 {{ font-size:22px; margin:0 0 4px; }}
.summary {{ color:var(--muted); margin-bottom:28px; }}
.summary b {{ color:var(--fg); font-variant-numeric:tabular-nums; }}
.site {{ background:var(--card); border:1px solid var(--line); border-radius:10px; padding:14px 16px; margin-bottom:18px; }}
.site header {{ display:flex; gap:14px; align-items:baseline; flex-wrap:wrap; margin-bottom:10px; }}
.site header a {{ color:var(--fg); font-weight:600; text-decoration:none; }}
.score {{ font-variant-numeric:tabular-nums; font-weight:700; padding:1px 8px; border-radius:6px; }}
.bad .score {{ background:#f3d6d3; color:#8a1f14; }} .mid .score {{ background:#f3e7c9; color:#6b4b00; }} .good .score {{ background:#d5ecd9; color:#1d5b2a; }}
.meta {{ color:var(--muted); font-size:13px; }}
.shots {{ display:grid; grid-template-columns:repeat(3, 1fr); gap:12px; }}
figure {{ margin:0; }} figure img {{ width:100%; border:1px solid var(--line); border-radius:4px; background:#fff; }}
figcaption {{ color:var(--muted); font-size:12px; margin-top:4px; }}
</style></head>
<body><main>
<h1>Nirvana visual fidelity — {label}</h1>
<p class="summary">Overall <b>{overall:.1}</b> (content-block match, failures count as 0) ·
content <b>{avg_content:.1}%</b> · layout blocks <b>{avg_block:.1}%</b> · pixels <b>{avg_pixel:.1}%</b> ·
{n} sites, {failed} failed, {blocked} blocked by the site (not scored) · worst first</p>
{rows}
</main></body></html>
"#,
        label = html_escape(&o.label),
        n = results.len(),
        failed = counted.len() - scored.len(),
        blocked = results.len() - counted.len(),
    );
    let _ = fs::write(o.out.join("report.html"), report);
    eprintln!(
        "\noverall {overall:.1} | content {avg_content:.1}% | blocks {avg_block:.1}% | pixels {avg_pixel:.1}% | {} sites, {} failed, {} not scored (blocked / no reference)\nreport: {}",
        counted.len(),
        counted.len() - scored.len(),
        results.len() - counted.len(),
        o.out.join("report.html").display()
    );
}
