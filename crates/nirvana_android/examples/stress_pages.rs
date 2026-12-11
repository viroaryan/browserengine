//! Heavy-page stress and performance probe.
//!
//! Generates deterministic synthetic pages shaped like the heaviest real sites (news front
//! pages, long wiki articles, app shells with thousands of nested components, giant tables,
//! CSS-variable heavy design systems, image grids, script-built DOMs) plus adversarial
//! pages (very deep nesting, very wide sibling lists, huge text nodes), then loads,
//! renders, scrolls and re-renders each one and reports timings and peak memory.
//!
//! Each page runs in its own child process so an abort (stack overflow, OOM) is caught and
//! reported as a crash instead of killing the whole run.
//!
//! Usage:
//!   cargo run -p nirvana_android --release --example stress_pages            (all pages)
//!   cargo run -p nirvana_android --release --example stress_pages -- <name>  (one page)
//!   cargo run -p nirvana_android --release --example stress_pages -- --list

use nirvana_engine::engine::NirvanaEngine;
use std::fmt::Write as _;
use std::time::Instant;

const WIDTH: u32 = 1080;
const HEIGHT: u32 = 2400;
const SCALE: f32 = 2.75;

/// Small deterministic PRNG so every run builds byte-identical pages.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn range(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
}

const WORDS: &[&str] = &[
    "browser", "engine", "layout", "render", "people", "market", "update", "india", "cricket",
    "weather", "policy", "launch", "review", "science", "health", "travel", "music", "video",
    "design", "system", "network", "future", "global", "report", "budget", "energy", "climate",
    "startup", "mobile", "android", "screen", "pixel", "stream", "series", "season", "player",
];

fn words(rng: &mut Rng, n: usize) -> String {
    let mut s = String::new();
    for i in 0..n {
        if i > 0 {
            s.push(' ');
        }
        s.push_str(WORDS[rng.range(WORDS.len() as u64) as usize]);
    }
    s
}

/// A design-system stylesheet: utility classes, components, media queries, custom
/// properties, pseudo-classes, attribute selectors and long descendant chains.
fn design_system_css(rng: &mut Rng, rules: usize) -> String {
    let mut css = String::from(
        ":root{--brand:#1a73e8;--brand-2:color-mix(in srgb,var(--brand) 70%,white);--gap:12px;\
         --radius:calc(var(--gap) / 2);--shadow:0 1px 3px rgba(0,0,0,.2),0 4px 12px rgba(0,0,0,.1);\
         --font:'Inter',system-ui,-apple-system,sans-serif}\n\
         *,*::before,*::after{box-sizing:border-box}\n\
         body{margin:0;font-family:var(--font);color:#202124;background:#fff;line-height:1.5}\n\
         .header{position:sticky;top:0;z-index:10;display:flex;align-items:center;gap:var(--gap);\
         padding:8px 16px;background:rgba(255,255,255,.9);backdrop-filter:blur(8px);box-shadow:var(--shadow)}\n\
         .nav a{color:var(--brand);text-decoration:none;padding:4px 8px;border-radius:var(--radius)}\n\
         .nav a:hover{background:var(--brand-2)}\n\
         .grid{display:grid;grid-template-columns:repeat(auto-fill,minmax(160px,1fr));gap:var(--gap);padding:var(--gap)}\n\
         .card{display:flex;flex-direction:column;border-radius:var(--radius);box-shadow:var(--shadow);overflow:hidden;\
         transition:transform .2s ease;background:linear-gradient(180deg,#fff,#f8f9fa)}\n\
         .card:hover{transform:translateY(-2px) scale(1.01)}\n\
         .card img{width:100%;aspect-ratio:16/9;object-fit:cover}\n\
         .card .title{font-weight:600;font-size:1.05rem;margin:8px;display:-webkit-box;-webkit-line-clamp:2;overflow:hidden}\n\
         .card .meta{font-size:.8rem;color:#5f6368;margin:0 8px 8px}\n\
         .btn{display:inline-flex;align-items:center;justify-content:center;padding:8px 16px;border:0;\
         border-radius:999px;background:var(--brand);color:#fff;font:500 14px/1 var(--font)}\n\
         .btn[disabled]{opacity:.5}\n\
         .modal{position:fixed;inset:0;display:none;place-items:center;background:rgba(0,0,0,.5)}\n\
         .modal.open{display:grid}\n\
         table{border-collapse:collapse;width:100%}td,th{border:1px solid #ddd;padding:4px 8px}\n\
         tr:nth-child(2n){background:#f6f8fa}\n\
         @media (max-width:600px){.grid{grid-template-columns:repeat(2,1fr)}.nav{display:none}}\n\
         @media (prefers-color-scheme:dark){body{background:#111;color:#eee}}\n",
    );
    for i in 0..rules {
        let kind = rng.range(8);
        let c = rng.range(4000);
        match kind {
            0 => writeln!(css, ".u-p{c}{{padding:{}px}}", c % 40).ok(),
            1 => writeln!(
                css,
                ".c{c} .c{} > .c{}:not(.x{}){{color:#{:06x};margin:{}px {}px}}",
                rng.range(4000),
                rng.range(4000),
                i,
                rng.next() & 0xffffff,
                c % 20,
                c % 13
            )
            .ok(),
            2 => writeln!(
                css,
                "[data-k=\"v{c}\"] .c{} ~ span{{font-size:calc(1rem + {}px);--local-{i}:var(--brand)}}",
                rng.range(4000),
                c % 7
            )
            .ok(),
            3 => writeln!(
                css,
                "@media (min-width:{}px){{.c{c}{{display:flex;gap:{}px}}}}",
                300 + c % 900,
                c % 30
            )
            .ok(),
            4 => writeln!(
                css,
                ".c{c}{{position:relative}}.c{c}::before{{content:\"\";position:absolute;inset:0;background:radial-gradient(circle,#{:06x},transparent)}}",
                rng.next() & 0xffffff
            )
            .ok(),
            5 => writeln!(
                css,
                "div div .c{c} a:hover,div .c{c}:focus-within{{outline:2px solid var(--brand);transform:rotate({}deg)}}",
                c % 30
            )
            .ok(),
            6 => writeln!(
                css,
                ".c{c}:nth-child({}n+{}){{border-left:3px solid hsl({} 70% 50%)}}",
                c % 5 + 1,
                c % 3,
                c % 360
            )
            .ok(),
            _ => writeln!(
                css,
                "#id{c}{{width:min(100%,{}px);height:clamp(10px,{}vw,200px);filter:drop-shadow(0 0 2px #0003)}}",
                200 + c,
                c % 50
            )
            .ok(),
        };
    }
    css
}

/// A tiny opaque PNG as a data URI (valid zlib "stored" block, no compression needed).
fn png_data_uri(w: u32, h: u32, seed: u8) -> String {
    fn crc32(data: &[u8]) -> u32 {
        let mut c: u32 = 0xffff_ffff;
        for &b in data {
            c ^= b as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
            }
        }
        !c
    }
    fn adler(data: &[u8]) -> u32 {
        let (mut a, mut b) = (1u32, 0u32);
        for &d in data {
            a = (a + d as u32) % 65521;
            b = (b + a) % 65521;
        }
        (b << 16) | a
    }
    fn chunk(out: &mut Vec<u8>, ty: &[u8], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let mut c = ty.to_vec();
        c.extend_from_slice(data);
        out.extend_from_slice(&c);
        out.extend_from_slice(&crc32(&c).to_be_bytes());
    }
    let mut raw = Vec::new();
    for y in 0..h {
        raw.push(0u8);
        for x in 0..w {
            raw.extend_from_slice(&[
                (x as u8).wrapping_add(seed),
                (y as u8).wrapping_mul(3),
                seed.wrapping_mul(7),
            ]);
        }
    }
    let mut z = vec![0x78, 0x01];
    for (i, block) in raw.chunks(65535).enumerate() {
        let last = (i + 1) * 65535 >= raw.len();
        z.push(if last { 1 } else { 0 });
        let len = block.len() as u16;
        z.extend_from_slice(&len.to_le_bytes());
        z.extend_from_slice(&(!len).to_le_bytes());
        z.extend_from_slice(block);
    }
    z.extend_from_slice(&adler(&raw).to_be_bytes());
    let mut png = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    chunk(&mut png, b"IHDR", &ihdr);
    chunk(&mut png, b"IDAT", &z);
    chunk(&mut png, b"IEND", &[]);
    const B64: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::from("data:image/png;base64,");
    for c in png.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        s.push(B64[(n >> 18) as usize & 63] as char);
        s.push(B64[(n >> 12) as usize & 63] as char);
        s.push(if c.len() > 1 { B64[(n >> 6) as usize & 63] as char } else { '=' });
        s.push(if c.len() > 2 { B64[n as usize & 63] as char } else { '=' });
    }
    s
}

fn page(name: &str) -> Option<String> {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15 ^ name.len() as u64);
    let mut h = String::with_capacity(1 << 20);
    match name {
        // A news front page: sticky header, nav, 1500 article cards in a grid, ad slots.
        "news" => {
            write!(h, "<!doctype html><html><head><meta name=viewport content='width=device-width'><title>News</title><style>{}</style></head><body>", design_system_css(&mut rng, 3000)).ok();
            h.push_str("<header class=header><b>NEWS</b><nav class=nav>");
            for i in 0..40 {
                write!(h, "<a href='/s{i}'>{}</a>", words(&mut rng, 1)).ok();
            }
            h.push_str("</nav><button class=btn>Sign in</button></header><main class=grid>");
            for i in 0..1500 {
                write!(
                    h,
                    "<article class='card c{} c{}' data-k='v{}'><a href='/a{i}'><img alt='' width=320 height=180 src='/img/{i}.jpg'><div class=title>{}</div></a><div class=meta><span>{}</span> · <time>{}h ago</time></div></article>",
                    rng.range(4000),
                    rng.range(4000),
                    rng.range(4000),
                    words(&mut rng, 12),
                    words(&mut rng, 2),
                    i % 24
                )
                .ok();
                if i % 50 == 0 {
                    h.push_str("<div class='ad'><iframe src='about:blank' width=300 height=250></iframe></div>");
                }
            }
            h.push_str("</main><div class=modal><div class=card>Cookies? <button class=btn>Accept</button></div></div></body></html>");
        }
        // A long encyclopedia article: headings, paragraphs with links, infobox table,
        // references list, nested lists, math-like inline spans.
        "wiki" => {
            write!(h, "<!doctype html><html><head><style>{}body{{max-width:960px;margin:auto}} .ref{{font-size:80%}} sup{{line-height:0}}</style></head><body><h1>Article</h1>", design_system_css(&mut rng, 800)).ok();
            h.push_str("<table class=infobox style='float:right;width:22em'>");
            for _ in 0..40 {
                write!(h, "<tr><th>{}</th><td>{}</td></tr>", words(&mut rng, 2), words(&mut rng, 6)).ok();
            }
            h.push_str("</table>");
            for s in 0..120 {
                write!(h, "<h2 id=s{s}>{}</h2>", words(&mut rng, 4)).ok();
                for _ in 0..6 {
                    h.push_str("<p>");
                    for k in 0..60 {
                        if k % 9 == 0 {
                            write!(h, "<a href='/wiki/{}'>{}</a> ", rng.range(9999), words(&mut rng, 2)).ok();
                        } else if k % 17 == 0 {
                            write!(h, "<sup class=ref>[{}]</sup> ", rng.range(400)).ok();
                        } else {
                            write!(h, "{} ", words(&mut rng, 1)).ok();
                        }
                    }
                    h.push_str("</p>");
                }
                h.push_str("<ul>");
                for _ in 0..8 {
                    write!(h, "<li>{}<ul><li>{}</li><li><i>{}</i></li></ul></li>", words(&mut rng, 8), words(&mut rng, 5), words(&mut rng, 4)).ok();
                }
                h.push_str("</ul>");
            }
            h.push_str("<ol class=refs>");
            for i in 0..400 {
                write!(h, "<li id=r{i}><cite>{}</cite> <a href='https://example.org/{i}'>link</a></li>", words(&mut rng, 10)).ok();
            }
            h.push_str("</ol></body></html>");
        }
        // An app shell: deeply nested component wrappers (depth ~40), flex everywhere,
        // thousands of buttons/inputs/popups, CSS variables redefined per component.
        "app" => {
            write!(h, "<!doctype html><html><head><style>{} .w{{display:flex;flex-direction:column;--depth:calc(var(--depth,0) + 1);padding-left:1px}} .row{{display:flex;gap:4px;align-items:center}} .menu{{position:absolute;display:none}} .tooltip{{position:absolute;opacity:0;transition:opacity .2s}}</style></head><body>", design_system_css(&mut rng, 2000)).ok();
            for block in 0..120 {
                for _ in 0..40 {
                    write!(h, "<div class='w c{}'>", rng.range(4000)).ok();
                }
                for r in 0..10 {
                    write!(
                        h,
                        "<div class=row><button class=btn aria-haspopup=menu>{}</button><input placeholder='{}' value=''><span class=tooltip>tip</span><ul class=menu>{}</ul><select><option>a<option>b</select><label><input type=checkbox {}> {}</label></div>",
                        words(&mut rng, 2),
                        words(&mut rng, 2),
                        (0..5).map(|k| format!("<li><a href='#m{block}-{r}-{k}'>item</a></li>")).collect::<String>(),
                        if r % 2 == 0 { "checked" } else { "" },
                        words(&mut rng, 3)
                    )
                    .ok();
                }
                for _ in 0..40 {
                    h.push_str("</div>");
                }
            }
            h.push_str("</body></html>");
        }
        // A spreadsheet-like data table: 3000 rows x 12 columns.
        "table" => {
            h.push_str("<!doctype html><html><head><style>table{border-collapse:collapse}td,th{border:1px solid #ccc;padding:2px 6px;text-align:right}tr:nth-child(odd){background:#fafafa}td:first-child{text-align:left;font-weight:bold}</style></head><body><table><thead><tr>");
            for c in 0..12 {
                write!(h, "<th>Col {c}</th>").ok();
            }
            h.push_str("</tr></thead><tbody>");
            for r in 0..3000 {
                h.push_str("<tr>");
                write!(h, "<td>{}</td>", words(&mut rng, 2)).ok();
                for _ in 1..12 {
                    write!(h, "<td>{}.{:02}</td>", rng.range(100000), rng.range(100)).ok();
                }
                h.push_str("</tr>");
                let _ = r;
            }
            h.push_str("</tbody></table></body></html>");
        }
        // An image gallery: 400 inline images (data URIs, 256x256) + CSS backgrounds.
        "images" => {
            h.push_str("<!doctype html><html><head><style>.g{display:flex;flex-wrap:wrap;gap:4px}.g img{width:120px;height:120px;object-fit:cover;border-radius:8px}.bg{width:100%;height:200px;background-size:cover;background-position:center}</style></head><body><div class=g>");
            let uris: Vec<String> = (0..16).map(|i| png_data_uri(256, 256, i as u8 * 13)).collect();
            for i in 0..400 {
                write!(h, "<img alt='photo {i}' src='{}'>", uris[i % uris.len()]).ok();
            }
            h.push_str("</div>");
            for i in 0..20 {
                write!(h, "<div class=bg style=\"background-image:url('{}')\"></div>", uris[(i * 3) % uris.len()]).ok();
            }
            h.push_str("</body></html>");
        }
        // One giant image, as large as a camera photo.
        "bigimage" => {
            write!(h, "<!doctype html><html><body><img style='width:100%' src='{}'><p>caption</p></body></html>", png_data_uri(4000, 3000, 7)).ok();
        }
        // CSS-heavy: 20k rules, deep var() chains, many @media blocks.
        "css" => {
            write!(h, "<!doctype html><html><head><style>{}", design_system_css(&mut rng, 20000)).ok();
            h.push_str(":root{--v0:4px;");
            for i in 1..200 {
                write!(h, "--v{i}:calc(var(--v{}) + 1px);", i - 1).ok();
            }
            h.push_str("}.deepvar{padding:var(--v199)}</style></head><body>");
            for i in 0..3000 {
                write!(h, "<div class='deepvar c{} c{}' data-k='v{}'><span>{}</span><a href=#>{}</a></div>", rng.range(4000), i % 4000, rng.range(4000), words(&mut rng, 4), words(&mut rng, 1)).ok();
            }
            h.push_str("</body></html>");
        }
        // A script-built page: JS creates 4000 nodes, then a timer keeps mutating it
        // (like a live ticker / carousel), forcing repeated re-renders.
        "jsdom" => {
            h.push_str("<!doctype html><html><head><style>.item{padding:4px;border-bottom:1px solid #eee}.live{color:red}</style></head><body><div id=root></div><script>\
                var root=document.getElementById('root');var frag=document.createDocumentFragment();\
                for(var i=0;i<4000;i++){var d=document.createElement('div');d.className='item';d.textContent='Item '+i;frag.appendChild(d);}\
                root.appendChild(frag);var n=0;setInterval(function(){n++;var el=root.children[n%4000];el.classList.toggle('live');el.textContent='Updated '+n;},16);\
                </script></body></html>");
        }
        // Adversarial: 20000 levels of nesting (real sites have hit thousands via bugs).
        "deep" => {
            h.push_str("<!doctype html><html><body>");
            for _ in 0..20000 {
                h.push_str("<div><span>");
            }
            h.push_str("deep");
            h.push_str("</body></html>");
        }
        // Adversarial: deep inline nesting (b/i/span), which the parser does not cap the same way.
        "deepinline" => {
            h.push_str("<!doctype html><html><body><p>");
            for i in 0..20000 {
                h.push_str(if i % 3 == 0 { "<b>" } else if i % 3 == 1 { "<i>" } else { "<span>" });
                h.push('x');
            }
            h.push_str("</p></body></html>");
        }
        // Adversarial: 100k siblings in one block.
        "wide" => {
            h.push_str("<!doctype html><html><body><div>");
            for i in 0..100_000 {
                write!(h, "<span>{i} </span>").ok();
            }
            h.push_str("</div></body></html>");
        }
        // Adversarial: a 4 MB text node (logs, minified data dumps rendered as text).
        "hugetext" => {
            h.push_str("<!doctype html><html><body><pre>");
            for i in 0..80_000 {
                writeln!(h, "{i:08} {}", words(&mut rng, 6)).ok();
            }
            h.push_str("</pre><p>");
            for _ in 0..200_000 {
                h.push_str("word ");
            }
            h.push_str("</p></body></html>");
        }
        // Effects: transforms, 3D, filters, gradients, shadows, opacity, blend, clip.
        "effects" => {
            h.push_str("<!doctype html><html><head><style>.e{width:120px;height:80px;margin:10px;display:inline-block;border-radius:12px;\
                background:linear-gradient(135deg,#f06,#48f);box-shadow:0 10px 30px rgba(0,0,0,.4)}\
                .e:nth-child(5n){transform:perspective(400px) rotateY(35deg)}.e:nth-child(5n+1){filter:blur(3px) saturate(2)}\
                .e:nth-child(5n+2){opacity:.6;mix-blend-mode:multiply;clip-path:circle(40%)}\
                .e:nth-child(5n+3){transform:rotate(12deg) scale(1.2) skew(5deg);text-shadow:2px 2px 4px #000}\
                .e:nth-child(5n+4){backdrop-filter:blur(10px);background:conic-gradient(red,yellow,lime,aqua,blue,magenta,red)}</style></head><body>");
            for i in 0..1500 {
                write!(h, "<div class=e>{}</div>", words(&mut rng, 2)).ok();
                let _ = i;
            }
            h.push_str("</body></html>");
        }
        _ => return None,
    }
    Some(h)
}

const PAGES: &[&str] = &[
    "news", "wiki", "app", "table", "images", "bigimage", "css", "jsdom", "deep", "deepinline",
    "wide", "hugetext", "effects",
];

fn peak_rss_mb() -> f64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("VmHWM:"))
                .and_then(|l| l.split_whitespace().nth(1)?.parse::<f64>().ok())
        })
        .map(|kb| kb / 1024.0)
        .unwrap_or(-1.0)
}

fn rss_mb() -> f64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("VmRSS:"))
                .and_then(|l| l.split_whitespace().nth(1)?.parse::<f64>().ok())
        })
        .map(|kb| kb / 1024.0)
        .unwrap_or(-1.0)
}

fn run_one(name: &str) {
    let trace = std::env::var_os("STRESS_MEM").is_some();
    let from_file = if name.ends_with(".html") { std::fs::read_to_string(name).ok() } else { None };
    let Some(html) = from_file.or_else(|| page(name)) else {
        eprintln!("unknown page {name}");
        std::process::exit(2);
    };
    let bytes = html.len();
    if trace {
        eprintln!("[mem] html built: rss {:.0} MB", rss_mb());
    }
    let mut engine = NirvanaEngine::new(WIDTH, HEIGHT);
    engine.set_scale_factor(SCALE);
    if trace {
        eprintln!("[mem] engine new: rss {:.0} MB", rss_mb());
    }

    let t0 = Instant::now();
    engine.load_html(&html, None);
    let load_ms = t0.elapsed().as_secs_f64() * 1000.0;
    if trace {
        eprintln!("[mem] after load: rss {:.0} MB peak {:.0} MB", rss_mb(), peak_rss_mb());
    }
    let parse_ms = engine.frame_metrics().parse_time_ms as f64;

    let t1 = Instant::now();
    engine.render();
    let first_ms = t1.elapsed().as_secs_f64() * 1000.0;
    if trace {
        eprintln!("[mem] after render: rss {:.0} MB peak {:.0} MB", rss_mb(), peak_rss_mb());
    }
    let m = engine.frame_metrics();

    // Scroll through the page in ten steps.
    let t2 = Instant::now();
    let (_, max_y) = engine.max_scroll();
    for i in 1..=10 {
        engine.scroll_to(0.0, max_y * i as f32 / 10.0);
    }
    let scroll_ms = t2.elapsed().as_secs_f64() * 1000.0 / 10.0;

    // Ten timer ticks with re-render (live pages mutate continuously).
    let t3 = Instant::now();
    for _ in 0..10 {
        engine.step_timers(16);
        engine.render();
    }
    let rerender_ms = t3.elapsed().as_secs_f64() * 1000.0 / 10.0;

    let nodes = engine.dom().map(|d| d.node_count()).unwrap_or(0);
    let cmds = engine.display_list().map(|d| d.commands.len()).unwrap_or(0);
    if std::env::var_os("STRESS_CMDS").is_some()
        && let Some(dl) = engine.display_list()
    {
        let mut kinds: std::collections::BTreeMap<String, usize> = Default::default();
        for c in &dl.commands {
            let k = format!("{c:?}");
            let k = k.split(|ch: char| !ch.is_alphanumeric()).next().unwrap_or("").to_string();
            *kinds.entry(k).or_default() += 1;
        }
        eprintln!("{kinds:?}");
    }
    let (_, doc_h) = engine.document_dimensions();
    println!(
        "{name}\tok\tbytes={}\tnodes={nodes}\tcmds={cmds}\tdoc_h={:.0}\tload={load_ms:.0}ms(parse {parse_ms:.0})\tfirst_render={first_ms:.0}ms(style {:.0} layout {:.0} raster {:.0})\tscroll={scroll_ms:.1}ms\trerender={rerender_ms:.0}ms\tpeak_rss={:.0}MB\tcrashed={}",
        bytes,
        doc_h,
        m.style_time_ms,
        m.layout_time_ms,
        m.raster_time_ms,
        peak_rss_mb(),
        engine.is_crashed(),
    );
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--list") {
        for p in PAGES {
            println!("{p}");
        }
        return;
    }
    if let Some(name) = args.get(1) {
        run_one(name);
        return;
    }
    let exe = std::env::current_exe().expect("current exe");
    let mut crashed = 0;
    for p in PAGES {
        let t = Instant::now();
        let out = std::process::Command::new(&exe).arg(p).output().expect("spawn child");
        let stdout = String::from_utf8_lossy(&out.stdout);
        if out.status.success() && stdout.contains("\tok\t") {
            print!("{stdout}");
        } else {
            crashed += 1;
            let err = String::from_utf8_lossy(&out.stderr);
            let last: Vec<&str> = err.lines().rev().take(3).collect();
            println!(
                "{p}\tCRASH\tstatus={:?}\tafter={:.0}ms\t{}",
                out.status.code(),
                t.elapsed().as_secs_f64() * 1000.0,
                last.into_iter().rev().collect::<Vec<_>>().join(" | ")
            );
        }
    }
    println!("pages={} crashed={crashed}", PAGES.len());
}
