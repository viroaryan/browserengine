//! Runs Web Platform Tests reftests with Nirvana.
//!
//! A reftest is a page with `<link rel="match" href="ref.html">` (or `rel="mismatch"`):
//! it passes when the test page renders the same pixels as its reference (or different
//! ones, for a mismatch). `<meta name="fuzzy">` allows the small differences the test
//! names. Every page renders in its own child process at 800 x 600, scale 1, so a crash or
//! hang fails one test and never the run.
//!
//! ```text
//! wpt_reftest run <wpt-root> <base-url> <dir-or-file>... [--filter SUBSTR] [--out results.tsv]
//! wpt_reftest shot <url> <out.rgba>
//! ```
//!
//! `<base-url>` serves `<wpt-root>` (for example `python3 -m http.server` in that folder),
//! so absolute links such as `/fonts/ahem.css` resolve like on the WPT server.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use nirvana_engine::engine::NirvanaEngine;

const W: u32 = 800;
const H: u32 = 600;
const TIMEOUT: Duration = Duration::from_secs(30);

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(String::as_str) {
        Some("shot") if args.len() >= 3 => shot(&args[1], &args[2]),
        Some("run") if args.len() >= 4 => run(&args[1..]),
        _ => {
            eprintln!("usage: wpt_reftest run <wpt-root> <base-url> <dir-or-file>... [--filter S] [--out FILE]\n       wpt_reftest shot <url> <out.rgba>");
            2
        }
    };
    std::process::exit(code);
}

fn shot(url: &str, out: &str) -> i32 {
    let mut engine = NirvanaEngine::new(W, H);
    engine.set_scale_factor(1.0);
    engine.set_device_width_layout(true);
    if let Err(e) = engine.navigate(url) {
        eprintln!("load error: {e}");
        return 3;
    }
    engine.render();
    // WPT `reftest-wait`: the page removes the class from <html> once it is ready
    // (often after a couple of animation frames). Run frames until then, up to 3 s,
    // as the WPT harness does before taking the screenshot.
    let waiting = |e: &mut NirvanaEngine| {
        e.evaluate_js("document.documentElement.classList.contains('reftest-wait') ? 'y' : 'n'")
            .map(|v| v.contains('y'))
            .unwrap_or(false)
    };
    // The WPT runner tells a waiting page that its first frame is on screen with a
    // `TestRendered` event on the root element; tests that change something after the
    // first paint (dynamic restyle tests) wait for it.
    if waiting(&mut engine) {
        let _ = engine.evaluate_js("document.documentElement.dispatchEvent(new Event('TestRendered', {bubbles: true})); 0");
    }
    let mut frames = 0;
    while frames < 180 && waiting(&mut engine) {
        engine.step_timers(16);
        // As the app does: a frame with a running animation is drawn.
        if engine.advance_animations() {
            engine.render();
        }
        frames += 1;
    }
    if frames > 0 {
        // Like the WPT runner, which waits for the next animation frame and paint after
        // `reftest-wait` goes away: run one more frame.
        engine.step_timers(16);
        engine.advance_animations();
        engine.render();
    }
    // WPT_DEBUG=<js expression>: print it, the frames run and the console, for triage.
    if let Ok(expr) = std::env::var("WPT_DEBUG") {
        eprintln!("frames={frames} eval={:?} console={:?}", engine.evaluate_js(&expr), engine.js_logs());
    }
    let px = engine.pixels();
    if px.len() < (W * H * 4) as usize {
        eprintln!("framebuffer too small: {}", px.len());
        return 4;
    }
    match std::fs::write(out, &px[..(W * H * 4) as usize]) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("write: {e}");
            5
        }
    }
}

/// Reference links of a test page: (href, is_match).
fn references(html: &str) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    let lower = html.to_ascii_lowercase();
    let mut from = 0;
    while let Some(i) = lower[from..].find("<link") {
        let start = from + i;
        let end = lower[start..].find('>').map_or(lower.len(), |e| start + e);
        let tag = &html[start..end];
        let tag_l = &lower[start..end];
        let rel = attr(tag, tag_l, "rel").unwrap_or_default().to_ascii_lowercase();
        if (rel == "match" || rel == "mismatch")
            && let Some(href) = attr(tag, tag_l, "href")
        {
            out.push((href, rel == "match"));
        }
        from = end;
    }
    out
}

fn attr(tag: &str, tag_l: &str, name: &str) -> Option<String> {
    let mut from = 0;
    while let Some(i) = tag_l[from..].find(name) {
        let at = from + i;
        let before_ok = at == 0 || tag_l.as_bytes()[at - 1].is_ascii_whitespace();
        let rest = tag_l[at + name.len()..].trim_start();
        if before_ok && rest.starts_with('=') {
            let vstart = tag.len() - rest.len() + 1;
            let v = tag[vstart..].trim_start();
            let (q, body) = match v.chars().next() {
                Some(c @ ('"' | '\'')) => (Some(c), &v[1..]),
                _ => (None, v),
            };
            let value = match q {
                Some(c) => body.split(c).next().unwrap_or(""),
                None => body.split(|c: char| c.is_ascii_whitespace() || c == '/').next().unwrap_or(""),
            };
            return Some(value.to_string());
        }
        from = at + name.len();
    }
    None
}

/// `<meta name=fuzzy content="[ref:]maxDifference=a-b;totalPixels=c-d">`: (max diff, max pixels).
fn fuzzy(html: &str) -> (u8, usize) {
    let lower = html.to_ascii_lowercase();
    let mut from = 0;
    while let Some(i) = lower[from..].find("<meta") {
        let start = from + i;
        let end = lower[start..].find('>').map_or(lower.len(), |e| start + e);
        let (tag, tag_l) = (&html[start..end], &lower[start..end]);
        if attr(tag, tag_l, "name").is_some_and(|n| n.eq_ignore_ascii_case("fuzzy"))
            && let Some(content) = attr(tag, tag_l, "content")
        {
            let content = content.rsplit(':').next().unwrap_or("");
            let nums: Vec<usize> = content
                .split(';')
                .map(|part| {
                    let v = part.rsplit('=').next().unwrap_or("").trim();
                    let hi = v.rsplit('-').next().unwrap_or(v).trim();
                    hi.parse().unwrap_or(0)
                })
                .collect();
            if nums.len() == 2 {
                return (nums[0].min(255) as u8, nums[1]);
            }
        }
        from = end;
    }
    (0, 0)
}

enum Shot {
    Ok(Vec<u8>),
    Failed(String),
}

fn render(me: &Path, url: &str, tmp: &Path) -> Shot {
    let _ = std::fs::remove_file(tmp);
    let child = Command::new(me)
        .args(["shot", url, &tmp.to_string_lossy()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => return Shot::Failed(format!("spawn: {e}")),
    };
    let t0 = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => {
                return match std::fs::read(tmp) {
                    Ok(px) => Shot::Ok(px),
                    Err(e) => Shot::Failed(format!("read: {e}")),
                };
            }
            Ok(Some(status)) => return Shot::Failed(format!("crash ({status})")),
            Ok(None) if t0.elapsed() > TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                return Shot::Failed("timeout".into());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => return Shot::Failed(format!("wait: {e}")),
        }
    }
}

/// (pixels that differ, largest channel difference).
fn diff(a: &[u8], b: &[u8]) -> (usize, u8) {
    let mut count = 0;
    let mut max = 0u8;
    for (pa, pb) in a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0.iter()) {
        let d = pa[..3].iter().zip(&pb[..3]).map(|(x, y)| x.abs_diff(*y)).max().unwrap_or(0);
        if d > 0 {
            count += 1;
            max = max.max(d);
        }
    }
    (count, max)
}

fn collect(path: &Path, filter: Option<&str>, out: &mut Vec<PathBuf>) {
    if path.is_dir() {
        let mut entries: Vec<PathBuf> = std::fs::read_dir(path).into_iter().flatten().flatten().map(|e| e.path()).collect();
        entries.sort();
        for e in entries {
            if e.is_dir() && matches!(e.file_name().and_then(|n| n.to_str()), Some("support" | "resources" | "reference")) {
                continue;
            }
            collect(&e, filter, out);
        }
        return;
    }
    let name = path.to_string_lossy();
    let is_page = [".html", ".htm", ".xht", ".xhtml"].iter().any(|ext| name.ends_with(ext));
    if !is_page || name.contains("-ref.") || name.contains("/reference/") {
        return;
    }
    if filter.is_some_and(|f| !name.contains(f)) {
        return;
    }
    out.push(path.to_path_buf());
}

fn run(args: &[String]) -> i32 {
    let root = PathBuf::from(&args[0]);
    let base = args[1].trim_end_matches('/').to_string();
    let mut filter = None;
    let mut out_file = None;
    let mut inputs = Vec::new();
    let mut i = 2;
    while i < args.len() {
        match args[i].as_str() {
            "--filter" => {
                filter = args.get(i + 1).cloned();
                i += 1;
            }
            "--out" => {
                out_file = args.get(i + 1).cloned();
                i += 1;
            }
            other => inputs.push(other.to_string()),
        }
        i += 1;
    }
    let me = std::env::current_exe().expect("own path");
    let tmp_dir = std::env::temp_dir().join(format!("wpt_reftest_{}", std::process::id()));
    std::fs::create_dir_all(&tmp_dir).expect("temp dir");
    let mut files = Vec::new();
    for input in &inputs {
        collect(&root.join(input), filter.as_deref(), &mut files);
    }
    let url_of = |p: &Path| -> String {
        let rel = p.strip_prefix(&root).unwrap_or(p).to_string_lossy().replace('\\', "/");
        format!("{base}/{rel}")
    };
    let (mut pass, mut fail, mut broken) = (0usize, 0usize, 0usize);
    let mut lines = Vec::new();
    for file in &files {
        let Ok(html) = std::fs::read_to_string(file) else { continue };
        let refs = references(&html);
        if refs.is_empty() {
            continue;
        }
        let (max_diff, max_px) = fuzzy(&html);
        let test_url = url_of(file);
        let rel_name = file.strip_prefix(&root).unwrap_or(file).to_string_lossy().to_string();
        let (status, detail) = match render(&me, &test_url, &tmp_dir.join("test.rgba")) {
            Shot::Failed(why) => ("BROKEN", why),
            Shot::Ok(test_px) => {
                let mut result = ("PASS", String::new());
                for (href, is_match) in &refs {
                    let ref_path = file.parent().unwrap_or(&root).join(href.split(['?', '#']).next().unwrap_or(href));
                    // Keep the reference's query: refs such as `animation-update-ref.html?translate=40px`
                    // read their expected state from it.
                    let query = href.find(['?', '#']).map_or("", |i| &href[i..]);
                    let ref_url = if href.starts_with('/') { format!("{base}{href}") } else { format!("{}{query}", url_of(&ref_path)) };
                    match render(&me, &ref_url, &tmp_dir.join("ref.rgba")) {
                        Shot::Failed(why) => {
                            result = ("BROKEN", format!("reference {href}: {why}"));
                            break;
                        }
                        Shot::Ok(ref_px) => {
                            let (count, max) = diff(&test_px, &ref_px);
                            let same = count == 0 || (max <= max_diff && count <= max_px);
                            if same != *is_match {
                                let kind = if *is_match { "differs from" } else { "matches mismatch" };
                                result = ("FAIL", format!("{kind} {href}: {count} px, max diff {max}"));
                                break;
                            }
                        }
                    }
                }
                result
            }
        };
        match status {
            "PASS" => pass += 1,
            "FAIL" => fail += 1,
            _ => broken += 1,
        }
        println!("{status}\t{rel_name}\t{detail}");
        lines.push(format!("{status}\t{rel_name}\t{detail}"));
    }
    let total = pass + fail + broken;
    println!("TOTAL\t{total}\tpass {pass}\tfail {fail}\tbroken {broken}\t{:.1}%", if total > 0 { pass as f64 * 100.0 / total as f64 } else { 0.0 });
    if let Some(out) = out_file
        && let Ok(mut f) = std::fs::File::create(out)
    {
        for l in &lines {
            let _ = writeln!(f, "{l}");
        }
    }
    let _ = std::fs::remove_dir_all(&tmp_dir);
    0
}
