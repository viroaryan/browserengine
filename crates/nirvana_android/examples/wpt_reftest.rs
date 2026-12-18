//! Runs Web Platform Tests reftests with Nirvana.
//!
//! A reftest is a page with `<link rel="match" href="ref.html">` (or `rel="mismatch"`):
//! it passes when the test page renders the same pixels as its reference (or different
//! ones, for a mismatch). `<meta name="fuzzy">` allows the small differences the test
//! names. Every page renders in its own child process at 800 x 600, scale 1, so a crash or
//! hang fails one test and never the run.
//!
//! Script tests (pages that load `/resources/testharness.js`) run with `th`: each
//! subtest scores on its own, as on wpt.fyi, and the harness status (`OK`, `ERROR`,
//! `TIMEOUT`) is reported per page.
//!
//! ```text
//! wpt_reftest run <wpt-root> <base-url> <dir-or-file>... [--filter SUBSTR] [--out results.tsv]
//! wpt_reftest th <wpt-root> <base-url> <dir-or-file>... [--filter SUBSTR] [--out results.tsv]
//! wpt_reftest shot <url> <out.rgba>
//! wpt_reftest thpage <url> <out.json>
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
        Some("th") if args.len() >= 4 => run_testharness(&args[1..]),
        Some("thpage") if args.len() >= 3 => th_page(&args[1], &args[2]),
        _ => {
            eprintln!("usage: wpt_reftest run <wpt-root> <base-url> <dir-or-file>... [--filter S] [--out FILE]\n       wpt_reftest th <wpt-root> <base-url> <dir-or-file>... [--filter S] [--out FILE]\n       wpt_reftest shot <url> <out.rgba>");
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
    child_run(me, "shot", url, tmp)
}

/// Runs `me <mode> <url> <tmp>` in a child process and reads what it wrote to `tmp`.
fn child_run(me: &Path, mode: &str, url: &str, tmp: &Path) -> Shot {
    let _ = std::fs::remove_file(tmp);
    let child = Command::new(me)
        .args([mode, url, &tmp.to_string_lossy()])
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
    // Script-only tests run in the page the server makes for them (`X.any.html`).
    if let Some(page) = script_test_page(path) {
        if filter.is_none_or(|f| name.contains(f)) {
            out.push(page);
        }
        return;
    }
    let is_page = [".html", ".htm", ".xht", ".xhtml"].iter().any(|ext| name.ends_with(ext));
    if !is_page || name.contains("-ref.") || name.contains("/reference/") {
        return;
    }
    if filter.is_some_and(|f| !name.contains(f)) {
        return;
    }
    out.push(path.to_path_buf());
}

/// For a `.any.js` or `.window.js` test that runs in a window, the path of the page the
/// server makes for it (`.any.html`, `.window.html`). `None` for anything else, and for
/// `.any.js` tests whose `// META: global=` leaves the window out.
fn script_test_page(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?.to_str()?;
    let (stem, page_ext) = if let Some(stem) = name.strip_suffix(".any.js") {
        (stem, ".any.html")
    } else {
        let stem = name.strip_suffix(".window.js")?;
        (stem, ".window.html")
    };
    if page_ext == ".any.html" {
        let source = std::fs::read_to_string(path).ok()?;
        let globals = source
            .lines()
            .map(str::trim)
            .take_while(|l| l.is_empty() || l.starts_with("//"))
            .filter_map(|l| l.strip_prefix("//").map(str::trim))
            .filter_map(|l| l.strip_prefix("META:").map(str::trim))
            .find_map(|l| l.strip_prefix("global=").map(str::to_string));
        if let Some(g) = globals
            && !g.split(',').any(|x| matches!(x.trim(), "window" | "default"))
        {
            return None;
        }
    }
    Some(path.with_file_name(format!("{stem}{page_ext}")))
}

/// The page source for a test file: the file itself, or for a script-only test the
/// script it wraps (the page is made by the server).
fn page_source(file: &Path) -> Option<(String, bool)> {
    if let Ok(html) = std::fs::read_to_string(file) {
        return Some((html, false));
    }
    let name = file.file_name()?.to_str()?;
    let js = name
        .strip_suffix(".any.html")
        .map(|s| format!("{s}.any.js"))
        .or_else(|| name.strip_suffix(".window.html").map(|s| format!("{s}.window.js")))?;
    std::fs::read_to_string(file.with_file_name(js)).ok().map(|s| (s, true))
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

/// Installed before the page's scripts: once testharness.js has defined its API, asks
/// for the results when the harness completes and keeps them as JSON in
/// `window.__wptResult`.
const HARNESS_HOOK: &str = r#"(function () {
  var hooked = false, real;
  function done(tests, status) {
    var out = [];
    for (var i = 0; i < tests.length; i++) {
      out.push([String(tests[i].name), tests[i].status, String(tests[i].message || '')]);
    }
    window.__wptResult = JSON.stringify({ status: status.status, message: String(status.message || ''), tests: out });
  }
  function hook() {
    if (hooked || typeof real !== 'function') return;
    try { real(done); hooked = true; } catch (e) {}
  }
  Object.defineProperty(window, 'add_completion_callback', {
    configurable: true,
    get: function () { return real; },
    set: function (v) { real = v; Promise.resolve().then(hook); }
  });
  document.addEventListener('DOMContentLoaded', hook);
  window.addEventListener('load', hook);
})();"#;

/// The script test page `url`: runs it until the harness completes (with the page's
/// timers on a simulated clock, so a harness timeout comes in seconds of real time) and
/// writes the harness result JSON to `out`.
fn th_page(url: &str, out: &str) -> i32 {
    let mut engine = NirvanaEngine::new(W, H);
    engine.set_scale_factor(1.0);
    engine.set_device_width_layout(true);
    engine.add_document_start_script(HARNESS_HOOK);
    if let Err(e) = engine.navigate(url) {
        eprintln!("load error: {e}");
        return 3;
    }
    engine.render();
    let started = Instant::now();
    let result = |e: &mut NirvanaEngine| {
        e.evaluate_js("typeof window.__wptResult === 'string' ? window.__wptResult : ''")
            .ok()
            .filter(|v| !v.is_empty())
    };
    // 70 s of page time covers testharness's long timeout (60 s).
    let mut json = None;
    for _ in 0..(70_000 / 16) {
        if let Some(j) = result(&mut engine) {
            json = Some(j);
            break;
        }
        if started.elapsed() > Duration::from_secs(20) {
            break;
        }
        // Worker threads run on real time: keep the page clock from racing ahead of them,
        // or a test's own timeout fires before a worker has started.
        if engine.live_workers() > 0 {
            std::thread::sleep(Duration::from_millis(16));
        }
        engine.step_timers(16);
        if engine.advance_animations() {
            engine.render();
        }
    }
    // WPT_DEBUG=<js expression>: print it and the console when the harness gave no result.
    if json.is_none()
        && let Ok(expr) = std::env::var("WPT_DEBUG")
    {
        eprintln!("eval={:?} console={:?}", engine.evaluate_js(&expr), engine.js_logs());
    }
    let json = json.unwrap_or_else(|| r#"{"status":2,"message":"no harness result","tests":[]}"#.to_string());
    match std::fs::write(out, json) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("write: {e}");
            5
        }
    }
}

/// Whether `html` is a testharness.js test page.
fn is_testharness(html: &str) -> bool {
    html.contains("/resources/testharness.js") && references(html).is_empty()
}

const SUBTEST_STATUS: [&str; 5] = ["PASS", "FAIL", "TIMEOUT", "NOTRUN", "PRECONDITION_FAILED"];
const HARNESS_STATUS: [&str; 4] = ["OK", "ERROR", "TIMEOUT", "PRECONDITION_FAILED"];

/// A harness result: (harness status, message, subtests as (name, status, message)).
type HarnessResult = (usize, String, Vec<(String, usize, String)>);

/// Reads the JSON `__wptResult` holds. A small reader for its fixed shape: an object
/// with `status`, `message` and `tests`, a list of `[name, status, message]`.
fn parse_result(json: &str) -> Option<HarnessResult> {
    let mut p = JsonReader { s: json.as_bytes(), i: 0 };
    let v = p.value()?;
    let Json::Obj(fields) = v else { return None };
    let get = |k: &str| fields.iter().find(|(n, _)| n == k).map(|(_, v)| v);
    let status = match get("status")? {
        Json::Num(n) => *n as usize,
        _ => return None,
    };
    let message = match get("message") {
        Some(Json::Str(m)) => m.clone(),
        _ => String::new(),
    };
    let mut tests = Vec::new();
    if let Some(Json::Arr(items)) = get("tests") {
        for item in items {
            if let Json::Arr(t) = item
                && let [Json::Str(name), Json::Num(st), rest @ ..] = t.as_slice()
            {
                let msg = match rest.first() {
                    Some(Json::Str(m)) => m.clone(),
                    _ => String::new(),
                };
                tests.push((name.clone(), *st as usize, msg));
            }
        }
    }
    Some((status, message, tests))
}

enum Json {
    Null,
    Bool,
    Num(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

struct JsonReader<'a> {
    s: &'a [u8],
    i: usize,
}

impl JsonReader<'_> {
    fn ws(&mut self) {
        while self.s.get(self.i).is_some_and(|c| c.is_ascii_whitespace()) {
            self.i += 1;
        }
    }

    fn eat(&mut self, c: u8) -> bool {
        self.ws();
        if self.s.get(self.i) == Some(&c) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    fn value(&mut self) -> Option<Json> {
        self.ws();
        match *self.s.get(self.i)? {
            b'{' => {
                self.i += 1;
                let mut fields = Vec::new();
                if self.eat(b'}') {
                    return Some(Json::Obj(fields));
                }
                loop {
                    self.ws();
                    let Json::Str(k) = self.value()? else { return None };
                    if !self.eat(b':') {
                        return None;
                    }
                    fields.push((k, self.value()?));
                    if self.eat(b'}') {
                        return Some(Json::Obj(fields));
                    }
                    if !self.eat(b',') {
                        return None;
                    }
                }
            }
            b'[' => {
                self.i += 1;
                let mut items = Vec::new();
                if self.eat(b']') {
                    return Some(Json::Arr(items));
                }
                loop {
                    items.push(self.value()?);
                    if self.eat(b']') {
                        return Some(Json::Arr(items));
                    }
                    if !self.eat(b',') {
                        return None;
                    }
                }
            }
            b'"' => self.string().map(Json::Str),
            b't' if self.s[self.i..].starts_with(b"true") => {
                self.i += 4;
                Some(Json::Bool)
            }
            b'f' if self.s[self.i..].starts_with(b"false") => {
                self.i += 5;
                Some(Json::Bool)
            }
            b'n' if self.s[self.i..].starts_with(b"null") => {
                self.i += 4;
                Some(Json::Null)
            }
            _ => {
                let start = self.i;
                while self.s.get(self.i).is_some_and(|c| c.is_ascii_digit() || b"+-.eE".contains(c)) {
                    self.i += 1;
                }
                std::str::from_utf8(&self.s[start..self.i]).ok()?.parse().ok().map(Json::Num)
            }
        }
    }

    fn string(&mut self) -> Option<String> {
        self.i += 1;
        let mut out: Vec<u16> = Vec::new();
        let mut bytes: Vec<u8> = Vec::new();
        let flush = |bytes: &mut Vec<u8>, out: &mut Vec<u16>| {
            out.extend(String::from_utf8_lossy(bytes).encode_utf16());
            bytes.clear();
        };
        loop {
            let c = *self.s.get(self.i)?;
            self.i += 1;
            match c {
                b'"' => {
                    flush(&mut bytes, &mut out);
                    return Some(String::from_utf16_lossy(&out));
                }
                b'\\' => {
                    flush(&mut bytes, &mut out);
                    let e = *self.s.get(self.i)?;
                    self.i += 1;
                    match e {
                        b'n' => out.push(u16::from(b'\n')),
                        b't' => out.push(u16::from(b'\t')),
                        b'r' => out.push(u16::from(b'\r')),
                        b'b' => out.push(8),
                        b'f' => out.push(12),
                        b'u' => {
                            let hex = std::str::from_utf8(self.s.get(self.i..self.i + 4)?).ok()?;
                            out.push(u16::from_str_radix(hex, 16).ok()?);
                            self.i += 4;
                        }
                        other => out.push(u16::from(other)),
                    }
                }
                _ => bytes.push(c),
            }
        }
    }
}

/// One line of a results file: tabs and newlines in names and messages become spaces.
fn clean(s: &str) -> String {
    s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

fn run_testharness(args: &[String]) -> i32 {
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
    let tmp_dir = std::env::temp_dir().join(format!("wpt_th_{}", std::process::id()));
    std::fs::create_dir_all(&tmp_dir).expect("temp dir");
    let mut files = Vec::new();
    for input in &inputs {
        collect(&root.join(input), filter.as_deref(), &mut files);
    }
    let (mut pages, mut harness_ok, mut sub_pass, mut sub_total) = (0usize, 0usize, 0usize, 0usize);
    let mut lines = Vec::new();
    for file in &files {
        let Some((html, script_test)) = page_source(file) else { continue };
        if !script_test && !is_testharness(&html) {
            continue;
        }
        pages += 1;
        let rel = file.strip_prefix(&root).unwrap_or(file).to_string_lossy().replace('\\', "/");
        let url = format!("{base}/{rel}");
        let parsed = match child_run(&me, "thpage", &url, &tmp_dir.join("result.json")) {
            Shot::Ok(bytes) => parse_result(&String::from_utf8_lossy(&bytes)).ok_or_else(|| "unreadable result".to_string()),
            Shot::Failed(why) => Err(why),
        };
        match parsed {
            Err(why) => {
                lines.push(format!("BROKEN\t{rel}\t{}", clean(&why)));
            }
            Ok((status, message, tests)) => {
                let hs = HARNESS_STATUS.get(status).copied().unwrap_or("ERROR");
                if status == 0 {
                    harness_ok += 1;
                }
                lines.push(format!("{hs}\t{rel}\t{}", clean(&message)));
                for (name, st, msg) in tests {
                    sub_total += 1;
                    if st == 0 {
                        sub_pass += 1;
                    }
                    let ss = SUBTEST_STATUS.get(st).copied().unwrap_or("FAIL");
                    lines.push(format!("{ss}\t{rel} | {}\t{}", clean(&name), clean(&msg)));
                }
            }
        }
        if let Some(last) = lines.last() {
            println!("{last}");
        }
    }
    println!(
        "TOTAL\tpages {pages}\tharness ok {harness_ok}\tsubtests {sub_pass}/{sub_total}\t{:.1}%",
        if sub_total > 0 { sub_pass as f64 * 100.0 / sub_total as f64 } else { 0.0 }
    );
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_tests_map_to_their_generated_pages() {
        let dir = std::env::temp_dir().join(format!("wpt_any_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let write = |n: &str, s: &str| std::fs::write(dir.join(n), s).unwrap();
        write("a.any.js", "// META: global=window,worker\ntest(() => {});\n");
        write("b.any.js", "// META: global=dedicatedworker\ntest(() => {});\n");
        write("c.window.js", "test(() => {});\n");
        assert_eq!(script_test_page(&dir.join("a.any.js")), Some(dir.join("a.any.html")));
        assert_eq!(script_test_page(&dir.join("b.any.js")), None);
        assert_eq!(script_test_page(&dir.join("c.window.js")), Some(dir.join("c.window.html")));
        assert_eq!(script_test_page(&dir.join("d.html")), None);
        let (src, script) = page_source(&dir.join("a.any.html")).unwrap();
        assert!(script && src.contains("global=window"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reads_a_harness_result() {
        let json = r#"{"status":0,"message":"","tests":[["a \"b\"",0,""],["c\u00e9",1,"assert_equals: expected 1 but got 2"]]}"#;
        let (status, _, tests) = parse_result(json).expect("parses");
        assert_eq!(status, 0);
        assert_eq!(tests.len(), 2);
        assert_eq!(tests[0].0, "a \"b\"");
        assert_eq!(tests[1], ("c\u{e9}".to_string(), 1, "assert_equals: expected 1 but got 2".to_string()));
    }

    #[test]
    fn rejects_broken_json() {
        assert!(parse_result("{\"status\":").is_none());
        assert!(parse_result("[]").is_none());
    }

    #[test]
    fn spots_testharness_pages() {
        assert!(is_testharness(r#"<script src="/resources/testharness.js"></script>"#));
        assert!(!is_testharness(r#"<link rel="match" href="a-ref.html"><script src="/resources/testharness.js"></script>"#));
        assert!(!is_testharness("<p>reftest</p>"));
    }
}
