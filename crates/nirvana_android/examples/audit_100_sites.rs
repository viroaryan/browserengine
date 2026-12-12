//! Strict 100-Website Production Audit Harness.
//!
//! Loads, renders, scrolls, and audits 100 diverse real-world websites in release mode
//! across 8 strict quality dimensions:
//! 1. Load latency & HTTP/TLS/network health
//! 2. Stability (crashes, panics, watchdog trips)
//! 3. Render & 60 FPS dirty-band scroll latency (`style_ms`, `layout_ms`, `raster_ms`, `scroll_ms`)
//! 4. Horizontal overflow audit (`overflow_x_boxes` + top offending tags)
//! 5. Visual richness (`non_bg_pct`, `unique_colors`, `text_cmds`, `image_cmds`, `stylesheets/rules`)
//! 6. Control/button containment audit (detects text/icons spilling outside button/badge boxes)
//! 7. Per-site PASS / WARN / FAIL grading + TSV report
//! 8. Automatic PNG snapshots of worst failures & flagship sites for visual inspection
//!
//! Usage:
//!   cargo run -p nirvana_android --release --example audit_100_sites -- <out-dir>

use nirvana_engine::engine::NirvanaEngine;
use nirvana_gfx::display_list::DisplayCommand;
use nirvana_layout::box_type::LayoutBox;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::Write;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Instant;

const WIDTH: u32 = 1080;
const HEIGHT: u32 = 2400;
const SCALE: f32 = 2.75;
const VIEWPORT_CSS_W: f32 = WIDTH as f32 / SCALE;

const SITES: &[&str] = &[
    // 1-20: Docs, Standards & Languages
    "https://example.com",
    "http://info.cern.ch",
    "https://www.gnu.org",
    "https://www.ietf.org",
    "https://www.w3.org",
    "https://www.rfc-editor.org",
    "https://www.rust-lang.org",
    "https://doc.rust-lang.org/book/",
    "https://crates.io",
    "https://docs.rs",
    "https://www.python.org",
    "https://docs.python.org/3/",
    "https://go.dev",
    "https://pkg.go.dev",
    "https://nodejs.org",
    "https://developer.mozilla.org/en-US/",
    "https://www.mozilla.org",
    "https://git-scm.com",
    "https://www.sqlite.org",
    "https://www.postgresql.org",
    // 21-35: Linux / OS / Dev Tools
    "https://www.kernel.org",
    "https://www.linux.org",
    "https://archlinux.org",
    "https://www.debian.org",
    "https://ubuntu.com",
    "https://www.freebsd.org",
    "https://ziglang.org",
    "https://llvm.org",
    "https://gcc.gnu.org",
    "https://cmake.org",
    "https://www.docker.com",
    "https://kubernetes.io",
    "https://nginx.org",
    "https://httpd.apache.org",
    "https://redis.io",
    // 36-45: Search & Wikis
    "https://html.duckduckgo.com/html/?q=rust+programming",
    "https://www.bing.com/search?q=rust+programming",
    "https://en.m.wikipedia.org/wiki/Rust_(programming_language)",
    "https://en.wikipedia.org/wiki/World_Wide_Web",
    "https://hi.wikipedia.org",
    "https://simple.wikipedia.org/wiki/Main_Page",
    "https://en.wiktionary.org",
    "https://archive.org",
    "https://www.gutenberg.org",
    "https://arxiv.org",
    // 46-65: News / Tech / Media
    "https://news.ycombinator.com",
    "https://lobste.rs",
    "https://slashdot.org",
    "https://arstechnica.com",
    "https://techcrunch.com",
    "https://www.theverge.com",
    "https://www.wired.com",
    "https://www.bbc.com/news",
    "https://apnews.com",
    "https://www.npr.org",
    "https://www.theguardian.com/international",
    "https://www.aljazeera.com",
    "https://indianexpress.com",
    "https://www.thehindu.com",
    "https://www.ndtv.com",
    "https://www.espn.com",
    "https://www.cricbuzz.com",
    "https://lwn.net",
    "https://www.phoronix.com",
    "https://opensource.com",
    // 66-80: AI / Cloud / Dev Platforms / Modern SaaS
    "https://www.arivna.com",
    "https://www.anthropic.com",
    "https://docs.anthropic.com",
    "https://openai.com",
    "https://huggingface.co",
    "https://github.com/rust-lang/rust",
    "https://about.gitlab.com",
    "https://codeberg.org",
    "https://stackoverflow.com",
    "https://superuser.com",
    "https://dev.to",
    "https://medium.com",
    "https://www.npmjs.com",
    "https://pypi.org",
    "https://rubygems.org",
    // 81-100: Education / Gov / Consumer / Classic Web
    "https://www.mit.edu",
    "https://www.stanford.edu",
    "https://www.harvard.edu",
    "https://www.nasa.gov",
    "https://www.nih.gov",
    "https://www.who.int",
    "https://www.un.org/en/",
    "https://www.weather.gov",
    "https://time.is",
    "https://www.worldometers.info",
    "https://www.imdb.com",
    "https://www.goodreads.com",
    "https://www.craigslist.org",
    "https://old.reddit.com",
    "https://httpbin.org/html",
    "https://motherfuckingwebsite.com",
    "https://stripe.com",
    "http://neverssl.com",
    "https://www.iana.org",
    "https://www.icann.org",
];

#[derive(Debug, Clone)]
struct AuditRow {
    idx: usize,
    url: &'static str,
    grade: &'static str, // PASS | WARN | FAIL | PANIC
    reasons: String,
    nav_ok: bool,
    crashed: bool,
    panicked: bool,
    load_ms: f32,
    render_ms: f32,
    style_ms: f32,
    layout_ms: f32,
    raster_ms: f32,
    scroll_ms: f32,
    dom_nodes: usize,
    sheets: usize,
    rules: usize,
    boxes: usize,
    overflow_x: usize,
    overflow_top_tags: String,
    btn_spill: usize,
    text_cmds: usize,
    image_cmds: usize,
    non_bg_pct: f32,
    unique_colors: usize,
    title: String,
    err: String,
}

fn walk(b: &LayoutBox, f: &mut impl FnMut(&LayoutBox)) {
    f(b);
    for c in &b.children {
        walk(c, f);
    }
}

fn child_spills_box(parent_bb: nirvana_core::geometry::Rect, b: &LayoutBox) -> bool {
    let bb = b.dimensions.border_box();
    if bb.width() > 0.5 && bb.height() > 0.5
        && (bb.bottom() > parent_bb.bottom() + 4.0 || bb.right() > parent_bb.right() + 4.0) {
            return true;
        }
    for c in &b.children {
        if !c.is_out_of_flow() && child_spills_box(parent_bb, c) {
            return true;
        }
    }
    false
}

fn slug(url: &str) -> String {
    url.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

fn main() {
    assert_eq!(SITES.len(), 100, "Must audit exactly 100 websites");
    let out_dir = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "audit_100".to_string());
    std::fs::create_dir_all(&out_dir).expect("create out_dir");
    let snap_dir = format!("{out_dir}/snaps");
    std::fs::create_dir_all(&snap_dir).expect("create snap_dir");

    let queue = Arc::new(Mutex::new((0usize, Vec::<AuditRow>::new())));
    let workers = 6usize;
    let total_t0 = Instant::now();

    std::thread::scope(|s| {
        for _ in 0..workers {
            let q = Arc::clone(&queue);
            let snap_dir_ref = &snap_dir;
            s.spawn(move || loop {
                let next = {
                    let mut guard = q.lock().unwrap();
                    if guard.0 >= SITES.len() {
                        None
                    } else {
                        let i = guard.0;
                        guard.0 += 1;
                        Some((i, SITES[i]))
                    }
                };
                let Some((idx, url)) = next else { break };

                let row = match catch_unwind(AssertUnwindSafe(|| {
                    let mut engine = NirvanaEngine::new(WIDTH, HEIGHT);
                    engine.set_scale_factor(SCALE);

                    let t0 = Instant::now();
                    let nav_res = engine.navigate(url);
                    let load_ms = t0.elapsed().as_secs_f32() * 1000.0;

                    if let Err(err) = nav_res {
                        return AuditRow {
                            idx: idx + 1,
                            url,
                            grade: "FAIL",
                            reasons: "nav_error".to_string(),
                            nav_ok: false,
                            crashed: engine.is_crashed(),
                            panicked: false,
                            load_ms,
                            render_ms: 0.0,
                            style_ms: 0.0,
                            layout_ms: 0.0,
                            raster_ms: 0.0,
                            scroll_ms: 0.0,
                            dom_nodes: 0,
                            sheets: 0,
                            rules: 0,
                            boxes: 0,
                            overflow_x: 0,
                            overflow_top_tags: String::new(),
                            btn_spill: 0,
                            text_cmds: 0,
                            image_cmds: 0,
                            non_bg_pct: 0.0,
                            unique_colors: 0,
                            title: String::new(),
                            err,
                        };
                    }

                    let t1 = Instant::now();
                    engine.render();
                    let render_ms = t1.elapsed().as_secs_f32() * 1000.0;
                    let m = engine.frame_metrics();

                    // Measure dirty-band scroll latency (60 FPS target = <= 16.6ms)
                    let t_scroll = Instant::now();
                    engine.scroll_by(0.0, 220.0);
                    let scroll_ms = t_scroll.elapsed().as_secs_f32() * 1000.0;
                    engine.scroll_to(0.0, 0.0);

                    let px = engine.pixels();
                    let bg = &px[0..4];
                    let mut non_bg = 0usize;
                    let mut sample_total = 0usize;
                    let mut colors = std::collections::HashSet::<u32>::new();
                    for chunk in px.as_chunks::<4>().0.iter().step_by(8) {
                        sample_total += 1;
                        if chunk.as_slice() != bg {
                            non_bg += 1;
                        }
                        if colors.len() < 4096 {
                            let key = ((chunk[0] as u32) << 16)
                                | ((chunk[1] as u32) << 8)
                                | chunk[2] as u32;
                            colors.insert(key);
                        }
                    }
                    let non_bg_pct = if sample_total > 0 {
                        (non_bg as f32 / sample_total as f32) * 100.0
                    } else {
                        0.0
                    };

                    let dom_ref = engine.dom();
                    let st_ref = engine.style_tree();
                    let dom_nodes = dom_ref.map(|d| d.nodes().count()).unwrap_or(0);
                    let (sheets, rules, _) = engine.stylesheet_stats();
                    let mut boxes = 0usize;
                    let mut overflow_x = 0usize;
                    let mut overflow_tags: BTreeMap<String, usize> = BTreeMap::new();
                    let mut btn_spill = 0usize;

                    if let Some(root) = engine.layout_root() {
                        walk(root, &mut |b: &LayoutBox| {
                            boxes += 1;
                            let d = &b.dimensions;
                            if d.content.x() + d.content.width() > VIEWPORT_CSS_W + 8.0 {
                                overflow_x += 1;
                                if let Some(id) = b.node_id()
                                    && let Some(tag) = dom_ref.and_then(|dr| dr.tag_name(id))
                                {
                                    *overflow_tags.entry(tag.to_string()).or_insert(0) += 1;
                                }
                            }
                            // Audit button / pill containment: check if children spill outside styled buttons
                            if let Some(id) = b.node_id()
                                && let Some(tag) = dom_ref.and_then(|dr| dr.tag_name(id))
                                && (tag.eq_ignore_ascii_case("button")
                                    || (tag.eq_ignore_ascii_case("a")
                                        && st_ref
                                            .and_then(|s| s.get_style(id))
                                            .is_some_and(|st| {
                                                st.border_radius > 2.0
                                                    && (st.background_color.a > 0
                                                        || st.border_top_width > 0.0)
                                            })))
                            {
                                let pbb = b.dimensions.border_box();
                                if pbb.height() >= 18.0
                                    && pbb.height() <= 64.0
                                    && b.children.iter().any(|c| {
                                        !c.is_out_of_flow() && child_spills_box(pbb, c)
                                    })
                                {
                                    btn_spill += 1;
                                }
                            }
                        });
                    }

                    let mut top_tags: Vec<(String, usize)> = overflow_tags.into_iter().collect();
                    top_tags.sort_by_key(|a| std::cmp::Reverse(a.1));
                    let overflow_top_tags: String = top_tags
                        .into_iter()
                        .take(3)
                        .map(|(k, v)| format!("{k}:{v}"))
                        .collect::<Vec<_>>()
                        .join(",");

                    let mut text_cmds = 0usize;
                    let mut image_cmds = 0usize;
                    if let Some(dl) = engine.display_list() {
                        for cmd in &dl.commands {
                            match cmd {
                                DisplayCommand::Text { .. } => text_cmds += 1,
                                DisplayCommand::DrawImage { .. } => image_cmds += 1,
                                _ => {}
                            }
                        }
                    }

                    let crashed = engine.is_crashed();
                    let title = engine
                        .page_title()
                        .unwrap_or("")
                        .replace(['\t', '\r', '\n'], " ");

                    // Strict grading criteria
                    let mut fail_reasons: Vec<&str> = Vec::new();
                    let mut warn_reasons: Vec<&str> = Vec::new();
                    if crashed {
                        fail_reasons.push("crashed");
                    }
                    if non_bg_pct < 0.3 || (text_cmds == 0 && image_cmds == 0) {
                        fail_reasons.push("blank_render");
                    }
                    if overflow_x > 25 {
                        fail_reasons.push("heavy_overflow_x");
                    } else if overflow_x > 0 {
                        warn_reasons.push("overflow_x");
                    }
                    if btn_spill > 3 {
                        fail_reasons.push("button_spill");
                    } else if btn_spill > 0 {
                        warn_reasons.push("minor_btn_spill");
                    }
                    if render_ms > 500.0 {
                        warn_reasons.push("slow_render");
                    }
                    if scroll_ms > 20.0 {
                        warn_reasons.push("slow_scroll");
                    }
                    if load_ms > 5000.0 {
                        warn_reasons.push("slow_load");
                    }

                    let grade = if !fail_reasons.is_empty() {
                        "FAIL"
                    } else if !warn_reasons.is_empty() {
                        "WARN"
                    } else {
                        "PASS"
                    };
                    let mut all_r = fail_reasons;
                    all_r.extend(warn_reasons);

                    // Save PNG snapshots for all FAILs and key sample sites
                    if grade == "FAIL" || (idx + 1) % 10 == 0 || btn_spill > 0 {
                        let p = format!("{}/{:03}_{}.png", snap_dir_ref, idx + 1, slug(url));
                        let _ = engine.save_png(Path::new(&p));
                    }

                    AuditRow {
                        idx: idx + 1,
                        url,
                        grade,
                        reasons: all_r.join(","),
                        nav_ok: true,
                        crashed,
                        panicked: false,
                        load_ms,
                        render_ms,
                        style_ms: m.style_time_ms,
                        layout_ms: m.layout_time_ms,
                        raster_ms: m.raster_time_ms,
                        scroll_ms,
                        dom_nodes,
                        sheets,
                        rules,
                        boxes,
                        overflow_x,
                        overflow_top_tags,
                        btn_spill,
                        text_cmds,
                        image_cmds,
                        non_bg_pct,
                        unique_colors: colors.len(),
                        title,
                        err: String::new(),
                    }
                })) {
                    Ok(r) => r,
                    Err(_) => AuditRow {
                        idx: idx + 1,
                        url,
                        grade: "PANIC",
                        reasons: "rust_panic".to_string(),
                        nav_ok: false,
                        crashed: true,
                        panicked: true,
                        load_ms: 0.0,
                        render_ms: 0.0,
                        style_ms: 0.0,
                        layout_ms: 0.0,
                        raster_ms: 0.0,
                        scroll_ms: 0.0,
                        dom_nodes: 0,
                        sheets: 0,
                        rules: 0,
                        boxes: 0,
                        overflow_x: 0,
                        overflow_top_tags: String::new(),
                        btn_spill: 0,
                        text_cmds: 0,
                        image_cmds: 0,
                        non_bg_pct: 0.0,
                        unique_colors: 0,
                        title: String::new(),
                        err: "RUST PANIC".to_string(),
                    },
                };

                println!(
                    "[{:03}/100] {:5} | load={:5.0}ms ren={:5.1}ms scr={:4.1}ms | ovx={:3} btn_sp={:2} | txt={:4} img={:3} bg={:4.1}% | {} | {}",
                    row.idx,
                    row.grade,
                    row.load_ms,
                    row.render_ms,
                    row.scroll_ms,
                    row.overflow_x,
                    row.btn_spill,
                    row.text_cmds,
                    row.image_cmds,
                    row.non_bg_pct,
                    row.url,
                    if !row.err.is_empty() {
                        row.err.clone()
                    } else {
                        row.reasons.clone()
                    }
                );

                q.lock().unwrap().1.push(row);
            });
        }
    });

    let mut rows = std::mem::take(&mut queue.lock().unwrap().1);
    rows.sort_by_key(|r| r.idx);

    // Write TSV report
    let tsv_path = format!("{out_dir}/audit_100.tsv");
    let mut f = File::create(&tsv_path).expect("create tsv");
    writeln!(
        f,
        "idx\turl\tgrade\treasons\tnav_ok\tcrashed\tpanicked\tload_ms\trender_ms\tstyle_ms\tlayout_ms\traster_ms\tscroll_ms\tdom_nodes\tsheets\trules\tboxes\toverflow_x\toverflow_tags\tbtn_spill\ttext_cmds\timage_cmds\tnon_bg_pct\tunique_colors\ttitle\terr"
    )
    .unwrap();
    for r in &rows {
        writeln!(
            f,
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{:.1}\t{:.1}\t{:.1}\t{:.1}\t{:.1}\t{:.1}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{:.2}\t{}\t{}\t{}",
            r.idx,
            r.url,
            r.grade,
            r.reasons,
            r.nav_ok,
            r.crashed,
            r.panicked,
            r.load_ms,
            r.render_ms,
            r.style_ms,
            r.layout_ms,
            r.raster_ms,
            r.scroll_ms,
            r.dom_nodes,
            r.sheets,
            r.rules,
            r.boxes,
            r.overflow_x,
            r.overflow_top_tags,
            r.btn_spill,
            r.text_cmds,
            r.image_cmds,
            r.non_bg_pct,
            r.unique_colors,
            r.title,
            r.err.replace(['\t', '\r', '\n'], " ")
        )
        .unwrap();
    }

    let pass = rows.iter().filter(|r| r.grade == "PASS").count();
    let warn = rows.iter().filter(|r| r.grade == "WARN").count();
    let fail = rows.iter().filter(|r| r.grade == "FAIL").count();
    let panic_n = rows.iter().filter(|r| r.panicked).count();
    let crash_n = rows.iter().filter(|r| r.crashed).count();
    let nav_ok = rows.iter().filter(|r| r.nav_ok).count();
    let nav_fail = rows.iter().filter(|r| !r.nav_ok).count();
    let blank_n = rows
        .iter()
        .filter(|r| r.nav_ok && (r.non_bg_pct < 0.3 || (r.text_cmds == 0 && r.image_cmds == 0)))
        .count();
    let zero_ovx = rows.iter().filter(|r| r.nav_ok && r.overflow_x == 0).count();
    let heavy_ovx = rows.iter().filter(|r| r.nav_ok && r.overflow_x > 25).count();
    let btn_spill_sites = rows.iter().filter(|r| r.nav_ok && r.btn_spill > 0).count();
    let scroll_60fps = rows.iter().filter(|r| r.nav_ok && r.scroll_ms <= 16.7).count();

    let mut load_times: Vec<f32> = rows.iter().filter(|r| r.nav_ok).map(|r| r.load_ms).collect();
    let mut render_times: Vec<f32> = rows.iter().filter(|r| r.nav_ok).map(|r| r.render_ms).collect();
    let mut scroll_times: Vec<f32> = rows.iter().filter(|r| r.nav_ok).map(|r| r.scroll_ms).collect();
    load_times.sort_by(|a, b| a.total_cmp(b));
    render_times.sort_by(|a, b| a.total_cmp(b));
    scroll_times.sort_by(|a, b| a.total_cmp(b));
    let pct = |v: &[f32], p: f32| -> f32 {
        if v.is_empty() {
            return 0.0;
        }
        let idx = ((v.len() - 1) as f32 * p).round() as usize;
        v[idx.min(v.len() - 1)]
    };

    println!("\n================ STRICT 100-WEBSITE AUDIT SUMMARY ================");
    println!("Wall time: {:.1}s | TSV: {tsv_path}", total_t0.elapsed().as_secs_f32());
    println!("Grades: PASS={pass} | WARN={warn} | FAIL={fail} | PANIC={panic_n}");
    println!("Network: nav_ok={nav_ok}/100 | nav_fail={nav_fail} | crashes={crash_n}");
    println!("Visual: blank_renders={blank_n} | zero_overflow_x={zero_ovx}/{nav_ok} | heavy_overflow_x(>25)={heavy_ovx} | button_spill_sites={btn_spill_sites}");
    println!(
        "Latency p50 / p90: load={:.0}ms / {:.0}ms | render={:.1}ms / {:.1}ms | scroll={:.1}ms / {:.1}ms (<=16.7ms: {scroll_60fps}/{nav_ok})",
        pct(&load_times, 0.50),
        pct(&load_times, 0.90),
        pct(&render_times, 0.50),
        pct(&render_times, 0.90),
        pct(&scroll_times, 0.50),
        pct(&scroll_times, 0.90),
    );
}
