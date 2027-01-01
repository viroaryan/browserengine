//! Drives a page through steps and reports what scripts see, for checking that a real
//! site's buttons, menus and in-page navigation work.
//!
//! `site_steps <out-dir> <url> <step>...`, where a step is:
//! - `js:<code>`: runs `code` in the page and prints its result;
//! - `wait:<ms>`: runs timers and network for that long (and follows script navigations);
//! - `tap:<x>,<y>`: taps at that point of the screen, in device pixels, and loads a link
//!   the page let through; `tapstay:<x>,<y>` taps without loading it;
//! - `type:<text>`: types into the focused field; `enter:` presses Enter in it;
//! - `scroll:<dy>`: scrolls by `dy` device pixels;
//! - `shot:<name>`: saves `<out-dir>/<name>.png`;
//! - `save:<file>=<code>`: writes the string `code` returns to `<out-dir>/<file>`.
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
            "save" => {
                // `save:<name>=<code>`: writes the (string) result of `code` to a file.
                let (name, code) = rest.split_once('=').unwrap_or((rest, "document.documentElement.outerHTML"));
                let v = engine.evaluate_js(code).unwrap_or_default();
                let v = serde_unquote(&v);
                let path = format!("{out_dir}/{name}");
                let _ = std::fs::write(&path, v);
                println!("save {path}");
            }
            "dl" => {
                // `dl:<x>,<y>` (CSS px): the display list's structure around the hit boxes
                // that contain the point, for finding why a tap misses.
                use nirvana_gfx::display_list::DisplayCommand as C;
                engine.render();
                let (x, y) = rest.split_once(',').unwrap_or(("0", "0"));
                let (x, y): (f32, f32) = (x.parse().unwrap_or(0.0), y.parse().unwrap_or(0.0));
                if let Some(list) = engine.display_list() {
                    let mut depth = 0usize;
                    for (i, c) in list.commands.iter().enumerate() {
                        let pad = " ".repeat(depth.min(40));
                        match c {
                            C::FixedBegin | C::StickyBegin { .. } | C::PushTransform { .. } | C::PushClip { .. } | C::PushRoundedClip { .. } | C::PushLayer(_) => {
                                println!("{i} {pad}{:?}", c);
                                depth += 1;
                            }
                            C::FixedEnd | C::StickyEnd | C::PopTransform | C::PopClip | C::PopLayer => {
                                depth = depth.saturating_sub(1);
                                println!("{i} {}{:?}", " ".repeat(depth.min(40)), c);
                            }
                            C::HitBox { rect, node } if rect.x() <= x && x < rect.right() && rect.y() <= y && y < rect.bottom() => {
                                println!("{i} {pad}HIT {node:?} {rect:?}");
                            }
                            _ if std::env::var_os("DL_ALL").is_some() => {
                                let d = format!("{c:?}");
                                println!("{i} {pad}{}", d.chars().take(140).collect::<String>());
                            }
                            _ => {}
                        }
                    }
                }
            }
            "boxes" => {
                // `boxes:<tag>`: the layout boxes under the first element with that tag.
                engine.render();
                if let Some(root) = engine.layout_root() {
                    let mut stack = vec![root];
                    while let Some(b) = stack.pop() {
                        if tag_of(&engine, b).as_deref() == Some(rest) {
                            dump_boxes(&engine, b, 0);
                            break;
                        }
                        stack.extend(b.children.iter().rev());
                    }
                }
            }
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
            "type" => {
                engine.commit_text(rest);
                println!("type {rest}");
            }
            "enter" => {
                let submitted = engine.press_enter();
                println!("enter submitted={submitted}");
                if let Some(next) = engine.take_script_navigation() {
                    println!("  navigate {next}");
                    let _ = engine.navigate(&next);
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

/// The text of a JSON string literal (how `evaluate_js` returns a string), else `v`.
fn serde_unquote(v: &str) -> String {
    let Some(inner) = v.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else { return v.to_string() };
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('u') => {
                let hex: String = chars.by_ref().take(4).collect();
                if let Some(ch) = u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                    out.push(ch);
                }
            }
            Some(o) => out.push(o),
            None => {}
        }
    }
    out
}

fn tag_of(engine: &NirvanaEngine, b: &nirvana_layout::box_type::LayoutBox) -> Option<String> {
    let id = b.node_id()?;
    match &engine.dom()?.get_node(id)?.data {
        nirvana_dom::node::NodeData::Element(e) => Some(e.tag_name.to_ascii_lowercase()),
        nirvana_dom::node::NodeData::Text(t) => Some(format!("#text({:?})", t.chars().take(20).collect::<String>())),
        _ => None,
    }
}

fn dump_boxes(engine: &NirvanaEngine, b: &nirvana_layout::box_type::LayoutBox, depth: usize) {
    if depth > 14 {
        return;
    }
    let d = b.dimensions.border_box();
    println!(
        "{:indent$}{} node={:?} border=({:.1},{:.1} {:.1}x{:.1}) mode={:?} type={:?} runs={}",
        "",
        tag_of(engine, b).unwrap_or_else(|| "-".into()),
        b.node_id().is_some(),
        d.x(),
        d.y(),
        d.width(),
        d.height(),
        b.display_mode,
        b.box_type,
        b.text_runs.len(),
        indent = depth * 2
    );
    for c in &b.children {
        dump_boxes(engine, c, depth + 1);
    }
}
