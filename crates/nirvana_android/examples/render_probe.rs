//! Numeric render-quality probe.
//!
//! Renders a URL (or a local HTML file) and prints machine-readable metrics so
//! rendering quality can be tracked without human eyes: pixel statistics,
//! display-list composition, layout pathologies, and a saved PNG for the record.
//!
//! Usage:
//!   cargo run -p nirvana_android --release --example render_probe -- <url|file> [out-dir]

use nirvana_gfx::display_list::DisplayCommand;
use nirvana_layout::box_type::{BoxType, LayoutBox};
use nirvana_engine::engine::NirvanaEngine;
use std::collections::BTreeMap;

const WIDTH: u32 = 1080;
const HEIGHT: u32 = 2400;
const SCALE: f32 = 2.75;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        eprintln!("usage: render_probe <url|file> [out-dir]");
        std::process::exit(2);
    }
    let target = &args[1];
    let out_dir = args
        .get(2)
        .cloned()
        .unwrap_or_else(|| "probes".to_string());
    std::fs::create_dir_all(&out_dir).expect("create probe dir");

    let mut engine = NirvanaEngine::new(WIDTH, HEIGHT);
    engine.set_scale_factor(SCALE);
    if std::env::var("NIRVANA_PROBE_DARK").is_ok_and(|v| v == "1") {
        engine.set_prefers_dark(true);
    }

    let t0 = std::time::Instant::now();
    let load_result = if target.starts_with("http://") || target.starts_with("https://") {
        engine.navigate(target)
    } else {
        let path = std::path::Path::new(target);
        match std::fs::read_to_string(path) {
            Ok(html) => {
                engine.load_html(&html, None);
                Ok(())
            }
            Err(e) => Err(e.to_string()),
        }
    };
    // Let page scripts and timers run, following script navigations (redirects,
    // challenge pages) the way the app does. NIRVANA_PROBE_WAIT_MS=0 skips this.
    let wait_ms: u64 = std::env::var("NIRVANA_PROBE_WAIT_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    let started = std::time::Instant::now();
    while started.elapsed() < std::time::Duration::from_millis(wait_ms) {
        engine.step_timers(50);
        if let Some(next) = engine.take_script_navigation() {
            println!("script_navigation\t{}", next.chars().take(160).collect::<String>());
            if let Err(e) = engine.navigate(&next) {
                println!("load_error\t{}", e.replace('\t', " "));
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    let load_ms = t0.elapsed().as_secs_f32() * 1000.0;

    if let Err(e) = &load_result {
        println!("load_error\t{}", e.replace('\t', " "));
    }

    let t1 = std::time::Instant::now();
    engine.render();
    let render_ms = t1.elapsed().as_secs_f32() * 1000.0;

    let px = engine.pixels();
    let mut opaque = 0usize;
    let mut colored = 0usize;
    let mut lum_sum = 0f64;
    let mut lum_sq = 0f64;
    let mut colors: BTreeMap<u32, u32> = BTreeMap::new();
    let mut dark = 0usize;

    for chunk in px.as_chunks::<4>().0 {
        let (r, g, b, a) = (chunk[0] as f64, chunk[1] as f64, chunk[2] as f64, chunk[3]);
        if a > 0 {
            opaque += 1;
        }
        if (r - g).abs() + (g - b).abs() > 12.0 {
            colored += 1;
        }
        let lum = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        lum_sum += lum;
        lum_sq += lum * lum;
        if lum < 96.0 {
            dark += 1;
        }
        let key = ((chunk[0] as u32) << 16) | ((chunk[1] as u32) << 8) | chunk[2] as u32;
        *colors.entry(key).or_insert(0) += 1;
    }

    let total = (WIDTH * HEIGHT) as f64;
    let mean = lum_sum / total;
    let var = (lum_sq / total) - mean * mean;
    let opaque_pct = (opaque as f64 / total) * 100.0;
    let colored_pct = (colored as f64 / total) * 100.0;
    let dominant = colors
        .iter()
        .max_by_key(|(_, count)| **count)
        .map(|(key, count)| (format!("#{:06x}", key), *count))
        .unwrap_or(("#000000".to_string(), 0));

    let dom_ref = engine.dom();
    let mut styled_bg_boxes = 0usize;
    let mut hidden_boxes = 0usize;
    let mut box_count = 0usize;
    let mut zero_size = 0usize;
    let mut overflow_x = 0usize;
    let mut overflow_tags: BTreeMap<String, usize> = BTreeMap::new();
    let mut max_y = 0f32;
    if let Some(root) = engine.layout_root() {
        walk(root, &mut |b: &LayoutBox| {
            box_count += 1;
            let d = &b.dimensions;
            if matches!(b.box_type, BoxType::BlockNode(_) | BoxType::InlineNode(_))
                && b.display_mode != nirvana_style::values::Display::None
                && (d.content.width() <= 0.0 || d.content.height() <= 0.0)
            {
                zero_size += 1;
            }
            if d.content.x() + d.content.width() > WIDTH as f32 / SCALE + 8.0 {
                overflow_x += 1;
                if let Some(id) = b.node_id()
                    && let Some(tag) = dom_ref.and_then(|d| d.tag_name(id))
                {
                    *overflow_tags.entry(tag.to_string()).or_insert(0) += 1;
                }
            }
            max_y = max_y.max(d.content.y() + d.content.height());
            if let Some(nid) = b.node_id()
                && let Some(st) = engine.style_tree().and_then(|s| s.get_style(nid))
            {
                if st.background_color.a > 0 {
                    styled_bg_boxes += 1;
                }
                if st.visibility_hidden || st.offscreen_hidden {
                    hidden_boxes += 1;
                }
            }
        });
    }

    let mut text_cmds = 0usize;
    let mut text_chars = 0usize;
    let mut backgrounds = 0usize;
    let mut borders = 0usize;
    let mut images = 0usize;
    let mut gradients = 0usize;
    let mut font_sizes: BTreeMap<u32, usize> = BTreeMap::new();
    if let Some(list) = engine.display_list() {
        for cmd in &list.commands {
            match cmd {
                DisplayCommand::Text { text, font_size, .. } => {
                    text_cmds += 1;
                    text_chars += text.chars().count();
                    *font_sizes.entry((*font_size * 100.0) as u32).or_insert(0) += 1;
                }
                DisplayCommand::SolidColor { .. } | DisplayCommand::RoundedRect { .. } => {
                    backgrounds += 1
                }
                DisplayCommand::Border { .. } | DisplayCommand::RoundedBorder { .. } => borders += 1,
                DisplayCommand::DrawImage { .. } => images += 1,
                DisplayCommand::Gradient { .. } => gradients += 1,
                _ => {}
            }
        }
    }

    let m = engine.frame_metrics();
    let slug: String = target
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    let png_path = format!("{}/{}.png", out_dir, slug);
    if let Err(e) = engine.save_png(std::path::Path::new(&png_path)) {
        println!("save_error\t{}", e);
    }

    println!("target\t{}", target);
    println!("title\t{}", engine.page_title().unwrap_or(""));
    println!("crashed\t{}\tsandbox\t{}", engine.is_crashed(), engine.sandbox_profile().label());
    println!("budget_reasons\t{}", engine.budget_reasons().join(","));
    println!("counters\t{}", engine.telemetry_json());
    println!("nav_error\t{:?}", engine.last_nav_error.clone());
    println!(
        "dom_nodes\t{}",
        engine.dom().map(|d| d.nodes().count()).unwrap_or(0)
    );
    println!(
        "snippet\t{}",
        engine.page_text_snippet(160).replace('\n', " ")
    );
    println!("load_ms\t{:.1}", load_ms);
    println!("render_ms\t{:.1}", render_ms);
    println!("pixels\t{}", WIDTH * HEIGHT);
    println!("opaque_pct\t{:.2}", opaque_pct);
    println!("colored_pct\t{:.2}", colored_pct);
    println!("unique_colors\t{}", colors.len());
    println!("dominant_color\t{}\t{}", dominant.0, dominant.1);
    println!("mean_luminance\t{:.1}", mean);
    println!("luminance_stddev\t{:.1}", var.max(0.0).sqrt());
    println!("dark_pixel_pct\t{:.2}", (dark as f64 / total) * 100.0);
    println!("layout_boxes\t{}", box_count);
    println!("zero_size_boxes\t{}", zero_size);
    println!("overflow_x_boxes\t{}", overflow_x);
    if let Some(root) = engine.layout_root() {
        let vw = WIDTH as f32 / SCALE;
        let (escapes, page_right) = find_escapes(&engine, root, vw);
        println!("escapes\t{}\tpage_width\t{:.0}\tviewport\t{:.0}", escapes.len(), page_right, vw);
        // What the user can actually scroll sideways, in CSS px.
        let (mx, _) = engine.max_scroll();
        println!("max_scroll_x\t{:.0}", mx);
        for e in escapes.iter().take(12) {
            println!("ESCAPE {} x={:.0} y={:.0} right={:.0} {:?}", e.who, e.x, e.y, e.right, e.text);
        }
    }
    println!("max_content_y\t{:.1}", max_y);
    let tag_summary: Vec<String> = overflow_tags.iter().map(|(k, v)| format!("{k}:{v}")).collect();
    println!("overflow_tags\t{}", tag_summary.join(","));
    println!("display_commands\t{}", engine.display_list().map(|l| l.len()).unwrap_or(0));
    println!("text_commands\t{}", text_cmds);
    println!("text_chars\t{}", text_chars);
    println!("background_fills\t{}", backgrounds);
    println!("borders\t{}", borders);
    println!("image_cmds\t{}", images);
    println!("gradient_cmds\t{}", gradients);
    println!("styled_bg_boxes\t{}", styled_bg_boxes);
    let (sheets, rules, bg_decls) = engine.stylesheet_stats();
    println!("stylesheets\t{}\trules\t{}\tbg_decls\t{}", sheets, rules, bg_decls);
    println!("hidden_boxes\t{}", hidden_boxes);
    println!("font_size_buckets\t{}", font_sizes.len());
    println!(
        "stage_ms\tparse={:.1}\tstyle={:.1}\tlayout={:.1}\traster={:.1}",
        m.parse_time_ms, m.style_time_ms, m.layout_time_ms, m.raster_time_ms
    );
    println!("png\t{}", png_path);

    if args.iter().any(|a| a == "--dump-display-list")
        && let Some(list) = engine.display_list()
    {
        for (i, cmd) in list.commands.iter().enumerate().take(60) {
            println!("DL[{i}] {}", format!("{cmd:?}").chars().take(220).collect::<String>());
        }
    }

    // NIRVANA_PROBE_WHY=tag or .class: for the first rendered element that matches, list
    // the author rules that apply to it with their declarations (`NIRVANA_PROBE_WHY_PROP`
    // keeps only rules that set that property).
    if let Ok(want) = std::env::var("NIRVANA_PROBE_WHY")
        && let Some(dom) = engine.dom()
    {
        let prop = std::env::var("NIRVANA_PROBE_WHY_PROP").ok();
        let is_match = |n: nirvana_dom::NodeId| match want.strip_prefix('.') {
            Some(cls) => dom
                .get_attribute(n, "class")
                .is_some_and(|c| c.split_whitespace().any(|x| x == cls)),
            None => dom.tag_name(n).is_some_and(|t| t.eq_ignore_ascii_case(&want)),
        };
        let mut stack = vec![dom.root_id()];
        while let Some(n) = stack.pop() {
            // Shadow children sit directly under their host, so this walks shadow trees too.
            stack.extend(dom.children(n));
            if !is_match(n) {
                continue;
            }
            let disp = engine.style_tree().and_then(|t| t.get_style(n)).map(|s| format!("{:?}", s.display));
            if disp.as_deref() == Some("None") {
                continue;
            }
            println!("WHY <{want}> display={disp:?}");
            for (si, sheet) in engine.author_stylesheets().iter().enumerate() {
                for rule in &sheet.rules {
                    if prop.as_deref().is_some_and(|p| rule.get_property(p).is_none()) {
                        continue;
                    }
                    for sel in &rule.selectors {
                        if nirvana_style::matcher::matches_selector(n, sel, dom) {
                            let decls: Vec<String> = rule
                                .declarations
                                .iter()
                                .map(|d| format!("{}: {:?}", d.name, d.value))
                                .collect();
                            println!("WHY sheet {si} {sel:?} {{ {} }}", decls.join("; "));
                        }
                    }
                }
            }
            break;
        }
    }

    if args.iter().any(|a| a == "--inspect")
        && let Some(root) = engine.layout_root()
    {
        let ix: f32 = args
            .iter()
            .position(|a| a == "--inspect-x")
            .and_then(|i| args.get(i + 1))
            .and_then(|v| v.parse().ok())
            .unwrap_or(100.0);
        let iy: f32 = args
            .iter()
            .position(|a| a == "--inspect-y")
            .and_then(|i| args.get(i + 1))
            .and_then(|v| v.parse().ok())
            .unwrap_or(100.0);
        println!("--- INSPECT BOXES COVERING ({ix}, {iy}) ---");
        let dom_r = engine.dom();
        let st_r = engine.style_tree();
        walk(root, &mut |b: &LayoutBox| {
            let bb = b.dimensions.border_box();
            if bb.x() <= ix && bb.right() >= ix && bb.y() <= iy && bb.bottom() >= iy
                && let Some(nid) = b.node_id() {
                    let tag = dom_r.and_then(|d| d.tag_name(nid)).unwrap_or("?");
                    let id_attr = dom_r.and_then(|d| d.get_attribute(nid, "id")).unwrap_or("");
                    let cls = dom_r.and_then(|d| d.get_attribute(nid, "class")).unwrap_or("");
                    let st_info = st_r.and_then(|s| s.get_style(nid)).map(|s| {
                        format!(
                            "disp={:?} grid={} tracks={:?} cols={} pos={:?} color=({},{},{},{}) bg=({},{},{},{}) w={:?} h={:?} ml={:?} mt={:?}",
                            s.display,
                            s.is_grid,
                            s.grid_tracks,
                            s.grid_cols,
                            s.position,
                            s.color.r, s.color.g, s.color.b, s.color.a,
                            s.background_color.r, s.background_color.g, s.background_color.b, s.background_color.a,
                            s.width, s.height, s.margin_left, s.margin_top,
                        )
                    }).unwrap_or_default();
                    println!("BOX <{tag} id={id_attr:?} class={cls:?}> bb=({:.1},{:.1},{:.1}x{:.1}) txt={:?} {st_info}", bb.x(), bb.y(), bb.width(), bb.height(), b.text_content);
                }
        });
    }
}

/// One piece of content that ends up outside the viewport with no ancestor clipping it,
/// so on a phone it is cut off at the screen edge or widens the page.
struct Escape {
    who: String,
    x: f32,
    y: f32,
    right: f32,
    text: String,
}

/// Walks the layout tree carrying the horizontal clip of `overflow != visible` ancestors,
/// and collects text and images that leave `[0, vw]` unclipped. Returns the escapes and
/// the page's unclipped content width (what a horizontal scroll would reach).
fn find_escapes(engine: &NirvanaEngine, root: &LayoutBox, vw: f32) -> (Vec<Escape>, f32) {
    fn go(
        engine: &NirvanaEngine,
        b: &LayoutBox,
        clip: (f32, f32),
        who: &str,
        vw: f32,
        out: &mut Vec<Escape>,
        page_right: &mut f32,
    ) {
        let bb = b.dimensions.border_box();
        let mut clip = clip;
        let mut who = who.to_string();
        if let Some(nid) = b.node_id() {
            if let Some(dom) = engine.dom()
                && let Some(tag) = dom.tag_name(nid)
            {
                let cls = dom.get_attribute(nid, "class").unwrap_or("");
                let id = dom.get_attribute(nid, "id").unwrap_or("");
                who = format!("{tag}{}{}", if id.is_empty() { String::new() } else { format!("#{id}") }, if cls.is_empty() { String::new() } else { format!(".{}", cls.split_whitespace().take(2).collect::<Vec<_>>().join(".")) });
            }
            if let Some(st) = engine.style_tree().and_then(|t| t.get_style(nid))
                && st.overflow_x != nirvana_style::values::Overflow::Visible
            {
                clip = (clip.0.max(bb.x()), clip.1.min(bb.right()));
            }
        }
        let is_leaf = b.text_content.as_deref().is_some_and(|t| !t.trim().is_empty())
            || (b.children.is_empty() && bb.width() > 0.0 && bb.height() > 0.0 && who.starts_with("img"));
        if is_leaf && bb.width() > 0.0 {
            let visible_right = bb.right().min(clip.1);
            let visible_left = bb.x().max(clip.0);
            if visible_right > visible_left {
                *page_right = page_right.max(visible_right);
                if visible_right > vw + 1.0 || visible_left < -1.0 {
                    out.push(Escape {
                        who: who.clone(),
                        x: bb.x(),
                        y: bb.y(),
                        right: bb.right(),
                        text: b.text_content.clone().unwrap_or_default().chars().take(40).collect(),
                    });
                }
            }
        }
        for c in &b.children {
            go(engine, c, clip, &who, vw, out, page_right);
        }
    }
    let mut out = Vec::new();
    let mut page_right = 0.0f32;
    go(engine, root, (f32::MIN, f32::MAX), "", vw, &mut out, &mut page_right);
    (out, page_right)
}

fn walk(b: &LayoutBox, f: &mut impl FnMut(&LayoutBox)) {
    f(b);
    for child in &b.children {
        walk(child, f);
    }
}
