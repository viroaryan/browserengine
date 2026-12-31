//! Brutal stress test of the whole engine pipeline: parse → style → layout → paint → JS.
//!
//! Generates random documents from a grammar of hostile but legal web content (deep
//! nesting, every layout mode mixed together, extreme and negative lengths, `calc()`,
//! transforms, tables inside flex inside grid, scripts that mutate the DOM) and random
//! byte-level corruptions of real pages. Each document is loaded, rendered, scrolled,
//! resized and rendered again. Nothing may panic, and no document may take more than a
//! few seconds: on a phone a hang is as bad as a crash.
//!
//! Deterministic: a failure names its seed. Rerun one case with
//! `NIRVANA_STRESS_SEED=<seed> cargo test -p nirvana_android --test brutal_pipeline_stress_test`;
//! `NIRVANA_STRESS_CASES=<n>` runs more; `NIRVANA_STRESS_VERBOSE=1` prints where a case panics.

use nirvana_engine::engine::NirvanaEngine;
use std::time::{Duration, Instant};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
    fn chance(&mut self, pct: u64) -> bool {
        self.below(100) < pct
    }
    fn pick<'a>(&mut self, xs: &[&'a str]) -> &'a str {
        xs[self.below(xs.len() as u64) as usize]
    }
}

const TAGS: &[&str] = &[
    "div", "span", "p", "section", "a", "b", "em", "ul", "li", "ol", "table", "tr", "td", "th", "tbody", "img",
    "input", "button", "select", "option", "textarea", "pre", "code", "h1", "h2", "svg", "canvas", "video",
    "details", "summary", "label", "form", "iframe", "br", "hr", "sup", "sub", "ruby", "rt", "blockquote",
    "figure", "figcaption", "dl", "dt", "dd", "nav", "header", "footer", "main", "article", "aside", "template",
    "slot", "progress", "meter", "picture", "source", "wbr", "bdi", "bdo", "dialog", "marquee", "x-custom",
];

const LENGTHS: &[&str] = &[
    "0", "1px", "-5px", "50%", "100%", "150%", "-20%", "10em", "3rem", "100vw", "100vh", "1e6px", "-1e6px",
    "calc(100% - 20px)", "calc(50% + 1em - 3px)", "calc(1px / 0)", "min(10px, 5%)", "max(1em, 50vw)",
    "clamp(10px, 5vw, 100px)", "auto", "fit-content", "min-content", "max-content", "0.5px", "33.3333%",
    "999999999px", "var(--x)", "var(--missing, 12px)", "inherit", "initial", "unset", "nonsense",
];

const PROPS: &[(&str, &[&str])] = &[
    ("display", &["block", "inline", "flex", "inline-flex", "grid", "inline-grid", "table", "table-row", "table-cell",
        "none", "contents", "list-item", "inline-block", "flow-root", "ruby", "-webkit-box"]),
    ("position", &["static", "relative", "absolute", "fixed", "sticky"]),
    ("float", &["left", "right", "none", "inline-start"]),
    ("clear", &["both", "left", "right"]),
    ("overflow", &["hidden", "scroll", "auto", "visible", "clip"]),
    ("flex", &["1", "0 0 auto", "1 1 0%", "-1", "999 0 1px", "none"]),
    ("flex-direction", &["row", "column", "row-reverse", "column-reverse"]),
    ("flex-wrap", &["wrap", "nowrap", "wrap-reverse"]),
    ("grid-template-columns", &["1fr 1fr", "repeat(3, 1fr)", "repeat(auto-fill, minmax(50px, 1fr))", "100px auto",
        "subgrid", "repeat(1000, 1px)", "minmax(0, 1fr) 0fr", "[a] 1fr [b] 2fr [c]"]),
    ("grid-column", &["1 / -1", "span 3", "2 / 1", "span 1000", "a / c"]),
    ("grid-area", &["1 / 1 / 3 / 3", "auto", "-1 / -1"]),
    ("gap", &["0", "10px", "5%", "-3px", "1e5px"]),
    ("transform", &["rotate(45deg)", "scale(0)", "scale(-1, 2)", "translate(50%, -50%)", "matrix(1,0,0,1,0,0)",
        "skew(89.9deg)", "scale(1e9)", "rotate(1turn) translateX(10px)", "perspective(0) rotateY(90deg)"]),
    ("opacity", &["0", "0.5", "1", "-1", "2"]),
    ("z-index", &["-1", "0", "9999999", "auto", "2147483647"]),
    ("font-size", &["0", "1px", "16px", "200px", "smaller", "larger", "-5px", "1e5px", "xx-large"]),
    ("line-height", &["0", "1", "normal", "-2", "100px", "1e4"]),
    ("white-space", &["pre", "nowrap", "pre-wrap", "break-spaces", "normal"]),
    ("word-break", &["break-all", "keep-all", "break-word"]),
    ("writing-mode", &["vertical-rl", "vertical-lr", "horizontal-tb", "sideways-rl"]),
    ("direction", &["rtl", "ltr"]),
    ("column-count", &["2", "3", "1000", "0"]),
    ("border", &["1px solid red", "10px dashed blue", "0", "1e4px double #000", "3px dotted"]),
    ("border-radius", &["50%", "10px", "1e9px", "10px / 20px"]),
    ("box-shadow", &["0 0 10px #000", "inset 0 0 1e4px red", "0 0 0 1000px rgba(0,0,0,.5)"]),
    ("filter", &["blur(5px)", "blur(1e4px)", "drop-shadow(0 0 3px red)", "grayscale(1)", "url(#x)"]),
    ("background", &["red", "linear-gradient(red, blue)", "radial-gradient(circle, red 0, blue 100%)",
        "conic-gradient(red, blue)", "url(data:image/png;base64,AAAA)", "repeating-linear-gradient(45deg, red 0 1px, blue 1px 2px)"]),
    ("color", &["red", "#fff", "rgb(300, -1, 0)", "hsl(400 200% 50%)", "oklch(0.7 0.1 200)", "currentcolor", "transparent",
        "color-mix(in srgb, red, blue)", "light-dark(red, blue)"]),
    ("text-overflow", &["ellipsis", "clip"]),
    ("-webkit-line-clamp", &["1", "3", "0"]),
    ("aspect-ratio", &["1", "16 / 9", "0", "1 / 0"]),
    ("content-visibility", &["auto", "hidden"]),
    ("contain", &["strict", "layout", "paint"]),
    ("animation", &["spin 1s infinite", "none", "x 0s"]),
    ("transition", &["all 1s", "width 0s"]),
    ("clip-path", &["circle(50%)", "inset(10px)", "polygon(0 0, 100% 0, 50% 100%)"]),
    ("mask-image", &["linear-gradient(black, transparent)"]),
    ("table-layout", &["fixed", "auto"]),
    ("vertical-align", &["middle", "top", "-10px", "super"]),
    ("text-align", &["center", "justify", "right", "start"]),
    ("letter-spacing", &["-100px", "10px", "1e4px"]),
    ("text-indent", &["-9999px", "50%"]),
    // Added after a 5,000-page run found overflows in transformed layers: more
    // transforms, effects and text decoration with extreme values.
    ("transform", &["matrix3d(1,0,0,0,0,1,0,0,0,0,1,0,1e9,1e9,0,1)", "translateZ(1e6px) rotateX(89.99deg)", "scale3d(1e5, -1e5, 0)"]),
    ("rotate", &["45deg", "x 90deg", "1 1 1 1e9deg"]),
    ("scale", &["0", "1e6", "-1 1"]),
    ("translate", &["1e9px 1e9px", "50% -50%", "0 0 1e6px"]),
    ("perspective", &["0", "1px", "none", "1e9px"]),
    ("zoom", &["0", "0.01", "50", "1e4"]),
    ("backdrop-filter", &["blur(10px)", "blur(1e5px)", "invert(1)"]),
    ("mix-blend-mode", &["multiply", "difference", "plus-lighter", "luminosity"]),
    ("isolation", &["isolate"]),
    ("text-shadow", &["0 0 1e4px red", "1px 1px 0 #000, -1px -1px 0 #fff", "1e9px 1e9px 0 red"]),
    ("outline", &["1e4px solid red", "3px dotted", "1px auto"]),
    ("outline-offset", &["-1e6px", "10px"]),
    ("text-decoration", &["underline 1e4px wavy red", "line-through", "overline dotted"]),
    ("word-spacing", &["-1e5px", "1em"]),
    ("tab-size", &["0", "1e9", "-1"]),
    ("list-style", &["square inside", "decimal outside", "none", "upper-roman"]),
    ("object-fit", &["cover", "contain", "none", "scale-down"]),
    ("shape-outside", &["circle(50%)", "inset(1e5px)", "polygon(0 0, 1e9px 0, 0 1e9px)"]),
    ("columns", &["1e4px 3", "auto 2", "1px 1000"]),
    ("container-type", &["inline-size", "size"]),
    ("counter-increment", &["c 2147483647", "c -2147483648"]),
    ("counter-reset", &["c 2147483647", "c -2147483648"]),
    ("font-weight", &["1", "1000", "bold", "-1"]),
    ("font-stretch", &["50%", "200%"]),
    ("text-transform", &["uppercase", "full-width", "capitalize"]),
    ("hyphens", &["auto", "manual"]),
    ("scroll-snap-type", &["y mandatory", "both proximity"]),
];

const SIZE_PROPS: &[&str] = &[
    "width", "height", "min-width", "max-width", "min-height", "max-height", "margin", "padding", "top", "left",
    "right", "bottom", "margin-left", "padding-top", "inset", "flex-basis", "column-gap",
];

const TEXTS: &[&str] = &[
    "Hello world", "", " ", "नमस्ते दुनिया", "مرحبا بالعالم", "你好，世界", "こんにちは", "😀👍🏽‍🔥", "a\u{200d}b",
    "Supercalifragilisticexpialidocious_with_no_breaks_at_all_anywhere_in_this_word",
    "&amp; &lt; &gt; &nbsp; &#x1F600; &bogus; &#0; &#xD800;", "\u{202e}reversed\u{202c}", "x\u{0301}\u{0302}\u{0303}",
    "Lorem ipsum dolor sit amet, consectetur adipiscing elit, sed do eiusmod tempor incididunt.",
];

const SCRIPTS: &[&str] = &[
    "document.body.appendChild(document.createElement('div')).textContent = 'added';",
    "for (const e of document.querySelectorAll('*')) e.style.width = (Math.random() * 300) + 'px';",
    "document.body.innerHTML += '<table><tr><td>x</td></tr></table>';",
    "const d = document.querySelector('div'); if (d) d.remove();",
    "document.title = 'x'.repeat(10000);",
    "try { document.body.attachShadow({mode:'open'}).innerHTML = '<slot></slot><b>s</b>'; } catch (e) {}",
    "let n = document.body; for (let i = 0; i < 200; i++) { const c = document.createElement('span'); n.appendChild(c); n = c; }",
    "requestAnimationFrame(() => { document.body.style.display = 'grid'; });",
    "setTimeout(() => { document.body.textContent = ''; }, 0);",
    "Promise.resolve().then(() => { throw new Error('unhandled'); });",
    "document.documentElement.style.fontSize = '1e6px';",
    "for (let i = 0; i < 300; i++) document.body.insertAdjacentHTML('beforeend', '<p style=\"float:left\">' + i + '</p>');",
    "customElements.define('x-custom', class extends HTMLElement { connectedCallback() { this.textContent = 'ce'; } });",
    "const s = document.createElement('style'); s.textContent = '* { display: flex !important }'; document.head.appendChild(s);",
    "document.body.getBoundingClientRect(); document.body.offsetHeight; getComputedStyle(document.body).width;",
    "new MutationObserver(() => {}).observe(document.body, {subtree: true, childList: true}); document.body.append('m');",
    "window.scrollTo(0, 1e9); window.scrollBy(-1e9, -1e9);",
    "throw new TypeError('top-level');",
];

fn style(r: &mut Rng) -> String {
    let mut out = String::new();
    for _ in 0..r.below(7) {
        if r.chance(45) {
            out.push_str(&format!("{}: {}; ", r.pick(SIZE_PROPS), r.pick(LENGTHS)));
        } else {
            let (p, vs) = PROPS[r.below(PROPS.len() as u64) as usize];
            out.push_str(&format!("{p}: {}; ", r.pick(vs)));
        }
    }
    if r.chance(10) {
        out.push_str("--x: 37px; ");
    }
    out
}

fn element(r: &mut Rng, depth: u32, out: &mut String, budget: &mut u32) {
    if *budget == 0 {
        return;
    }
    *budget -= 1;
    let tag = r.pick(TAGS);
    out.push('<');
    out.push_str(tag);
    if r.chance(70) {
        out.push_str(&format!(" style=\"{}\"", style(r)));
    }
    if r.chance(30) {
        out.push_str(&format!(" class=\"c{}\" id=\"i{}\"", r.below(5), r.below(5)));
    }
    if r.chance(10) {
        out.push_str(&format!(
            " {}",
            r.pick(&["colspan=\"1000\"", "rowspan=\"0\"", "hidden", "dir=\"rtl\"", "src=\"data:image/gif;base64,R0lGODlhAQABAAAAACw=\"",
                "width=\"-1\"", "height=\"1e9\"", "contenteditable", "tabindex=\"-1\"", "open", "lang=\"hi\""])
        ));
    }
    out.push('>');
    if r.chance(60) {
        out.push_str(r.pick(TEXTS));
    }
    if depth > 0 {
        for _ in 0..r.below(5) {
            element(r, depth - 1, out, budget);
        }
    }
    // Sometimes leave elements unclosed, or close the wrong one: the parser must recover.
    match r.below(12) {
        0 => {}
        1 => out.push_str("</p>"),
        _ => out.push_str(&format!("</{tag}>")),
    }
}

fn document(seed: u64) -> String {
    let mut r = Rng(seed);
    let mut html = String::from("<!doctype html><html><head><style>");
    for _ in 0..r.below(8) {
        let sel = r.pick(&["*", "div", ".c1", "#i2", "p:first-child", "li:nth-child(2n+1)", "div > span", "a:hover",
            "td + td", ":not(.c0)", ":has(> img)", "::before", "::after", ":is(h1, h2)", "body", "html", ":root"]);
        html.push_str(&format!("{sel} {{ {} }} ", style(&mut r)));
        if r.chance(20) {
            html.push_str("::before { content: 'pre' counter(x); counter-increment: x; } ");
        }
        if r.chance(10) {
            html.push_str("@media (max-width: 500px) { div { display: none } } @keyframes spin { to { transform: rotate(1turn) } } ");
        }
        if r.chance(10) {
            html.push_str("@container (min-width: 10px) { p { color: red } } @layer a { b { color: blue } } ");
        }
    }
    html.push_str("</style></head><body>");
    let mut budget = 60 + r.below(200) as u32;
    let depth = 2 + r.below(6) as u32;
    while budget > 0 {
        element(&mut r, depth, &mut html, &mut budget);
    }
    if r.chance(60) {
        for _ in 0..1 + r.below(3) {
            html.push_str(&format!("<script>{}</script>", r.pick(SCRIPTS)));
        }
    }
    html.push_str("</body></html>");
    html
}

/// Byte-level corruption of a generated document: cut, duplicate, swap, insert junk.
fn corrupt(seed: u64, doc: &str) -> String {
    let mut r = Rng(seed ^ 0xDEAD_BEEF);
    let mut b: Vec<char> = doc.chars().collect();
    for _ in 0..1 + r.below(20) {
        if b.is_empty() {
            break;
        }
        let i = r.below(b.len() as u64) as usize;
        match r.below(6) {
            0 => {
                b.truncate(i);
            }
            1 => {
                let j = (i + r.below(200) as usize).min(b.len());
                let chunk: Vec<char> = b[i..j].to_vec();
                b.splice(i..i, chunk);
            }
            2 => {
                b.remove(i);
            }
            3 => {
                let junk = r.pick(&["<", ">", "</", "<!--", "]]>", "<![CDATA[", "\"", "'", "&", "\0", "\u{FFFD}", "{", "}", ";", "/*", "</style>", "<script>", "</table>"]);
                b.splice(i..i, junk.chars());
            }
            4 => {
                let j = r.below(b.len() as u64) as usize;
                b.swap(i, j);
            }
            _ => b[i] = char::from_u32(r.below(0x3000) as u32).unwrap_or('x'),
        }
    }
    b.into_iter().collect()
}

/// Loads `html` and runs `drive` on it, on its own big-stack thread.
/// Returns how long it took, or the panic message. A document still running after
/// `HANG_LIMIT` is reported as a hang and its thread is left behind, so one stuck
/// document cannot stall the whole run.
fn exercise(html: String, drive: Drive, seed: u64) -> Result<Duration, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(move || {
            let out = run_document(html, drive, seed);
            let _ = tx.send(out);
        })
        .expect("spawn");
    match rx.recv_timeout(HANG_LIMIT) {
        Ok(out) => out,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(format!("hung for over {HANG_LIMIT:?}")),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err("thread aborted".into()),
    }
}

/// What a run does with a loaded document.
type Drive = fn(&mut NirvanaEngine, &mut Rng);

/// Render, scroll far both ways, resize to tall-narrow and to 1x1.
fn view(e: &mut NirvanaEngine, _: &mut Rng) {
    e.render();
    e.scroll_by(0.0, 5000.0);
    e.render();
    e.scroll_by(-300.0, -100000.0);
    e.resize(200, 1600);
    e.render();
    e.resize(1, 1);
    e.render();
}

const TYPED: &[&str] = &["a", "hello world", "\u{202e}rtl\u{202c}", "😀👍🏽", "\n", "\t", "<b>x</b>", "'; alert(1); //", "\0", ""];
const QUERIES: &[&str] = &["e", "Lorem", "こんにちは", "", "\u{301}", "$", "reversed", "ab"];

/// What a person does on a page: taps, typing into whatever got focus, selection, find in
/// page, drags, timers and animations, zoom, dark mode, desktop mode, script calls.
fn interact(e: &mut NirvanaEngine, r: &mut Rng) {
    e.render();
    let verbose = std::env::var_os("NIRVANA_STRESS_VERBOSE").is_some();
    for _ in 0..12 + r.below(12) {
        let (x, y) = (r.below(460) as f32 - 20.0, r.below(900) as f32 - 50.0);
        let action = r.below(14);
        let t = Instant::now();
        match action {
            0 | 1 => {
                let _ = e.handle_click(x, y);
            }
            2 => e.insert_text(r.pick(TYPED)),
            3 => e.delete_backward(),
            4 => e.set_selection(r.below(50) as usize, r.below(5000) as usize),
            5 => {
                let _ = e.find_in_page(r.pick(QUERIES), r.below(4) as usize);
            }
            6 => {
                let _ = e.drag_start(x, y, x + 30.0, y + 40.0);
                let _ = e.drag_move(x - 500.0, y + 2000.0);
                e.drag_end(x, y, r.chance(50));
            }
            7 => {
                let _ = e.step_timers(r.below(5000));
            }
            8 => {
                let _ = e.advance_animations();
            }
            9 => e.set_scale_factor([0.25, 1.0, 2.75, 4.0][r.below(4) as usize]),
            10 => e.set_prefers_dark(r.chance(50)),
            11 => e.set_desktop_mode(r.chance(50)),
            12 => {
                let _ = e.evaluate_js(r.pick(SCRIPTS));
            }
            _ => {
                e.begin_scroll_gesture(x, y);
                e.scroll_by(r.below(400) as f32 - 200.0, r.below(4000) as f32 - 1000.0);
            }
        }
        if let Some(_picker) = e.take_select_picker() {
            let _ = e.choose_select_options(&[0, 1, 99]);
        }
        if r.chance(40) {
            e.render();
        }
        if verbose && t.elapsed() > Duration::from_millis(200) {
            eprintln!("  action {action} at ({x}, {y}) took {:?}", t.elapsed());
        }
    }
    e.blur();
    let _ = e.export_talkback_tree_json();
    e.render();
}

fn run_document(html: String, drive: Drive, seed: u64) -> Result<Duration, String> {
    let started = Instant::now();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut e = NirvanaEngine::new(412, 800);
        e.load_html(&html, None);
        drive(&mut e, &mut Rng(seed ^ 0x5EED));
        let _ = e.pixels().len();
        // A panic during `resize` is caught inside the engine and swapped for an error
        // page, so it never reaches `catch_unwind` here; the engine counts it instead.
        if e.panic_count() > 0 {
            return Err(format!("caught inside the engine: {}", e.crash_reason().unwrap_or("?")));
        }
        Ok(())
    }));
    match result {
        Ok(Ok(())) => Ok(started.elapsed()),
        Ok(Err(msg)) => Err(msg),
        Err(p) => Err(p
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()))
            .unwrap_or_else(|| "non-string panic".into())),
    }
}

fn env_u64(name: &str) -> Option<u64> {
    std::env::var(name).ok().and_then(|v| v.parse().ok())
}

/// A debug build is several times slower; the per-document limit is for release builds.
const SLOW_LIMIT: Duration = if cfg!(debug_assertions) { Duration::from_secs(60) } else { Duration::from_secs(8) };
/// Past this a document counts as hung.
const HANG_LIMIT: Duration = if cfg!(debug_assertions) { Duration::from_secs(240) } else { Duration::from_secs(40) };

fn run_cases(make: impl Fn(u64) -> String, label: &str, drive: Drive) {
    let seeds: Vec<u64> = match env_u64("NIRVANA_STRESS_SEED") {
        Some(s) => vec![s],
        None => (0..env_u64("NIRVANA_STRESS_CASES").unwrap_or(120)).map(|i| 1000 + i * 31).collect(),
    };
    // Silence the default panic printer: failures are collected and reported below.
    // NIRVANA_STRESS_VERBOSE=1 keeps it, to see where a failing seed panics
    // (with RUST_BACKTRACE=1, the whole stack).
    let hook = std::panic::take_hook();
    if std::env::var_os("NIRVANA_STRESS_VERBOSE").is_none() {
        std::panic::set_hook(Box::new(|_| {}));
    }
    let mut failures = Vec::new();
    let mut slowest = (Duration::ZERO, 0);
    for seed in seeds {
        let doc = make(seed);
        // NIRVANA_STRESS_DUMP=<dir> keeps each document, to replay a failing one.
        if let Some(dir) = std::env::var_os("NIRVANA_STRESS_DUMP") {
            let _ = std::fs::write(std::path::Path::new(&dir).join(format!("{label}-{seed}.html")), &doc);
        }
        match exercise(doc, drive, seed) {
            Ok(t) => {
                if t > slowest.0 {
                    slowest = (t, seed);
                }
                if t > SLOW_LIMIT {
                    eprintln!("{label} seed {seed}: took {t:?}");
                    failures.push(format!("{label} seed {seed}: took {t:?}"));
                }
            }
            Err(msg) => {
                eprintln!("{label} seed {seed}: {msg}");
                failures.push(format!("{label} seed {seed}: {msg}"));
            }
        }
    }
    std::panic::set_hook(hook);
    eprintln!("{label}: slowest document {:?} (seed {})", slowest.0, slowest.1);
    assert!(failures.is_empty(), "{} failure(s):\n{}", failures.len(), failures.join("\n"));
}

#[test]
fn random_hostile_documents_render_without_panicking_or_hanging() {
    run_cases(document, "generated", view);
}

#[test]
fn corrupted_documents_render_without_panicking_or_hanging() {
    run_cases(|s| corrupt(s, &document(s)), "corrupted", view);
}

#[test]
fn hostile_documents_survive_taps_typing_and_find_in_page() {
    run_cases(|s| if s % 2 == 0 { document(s) } else { corrupt(s, &document(s)) }, "interacted", interact);
}
