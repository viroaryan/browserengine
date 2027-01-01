//! A live page's search flow as a person uses it: taps the element matching `<tap>`,
//! types `<text>` into whatever took focus, waits, then prints how many elements match
//! `<expect>` and the script errors; saves the frame.
//!
//! Usage:
//!   cargo run -p nirvana_android --release --example tap_type_probe -- <out.png> <url> <tap> <text> <expect>

use nirvana_engine::engine::NirvanaEngine;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 6 {
        eprintln!("usage: tap_type_probe <out.png> <url> <tap-selector> <text> <expect-selector>");
        std::process::exit(2);
    }
    let mut e = NirvanaEngine::new(1080, 2400);
    e.set_scale_factor(2.75);
    if let Err(err) = e.navigate(&a[2]) {
        println!("load_error {err}");
    }
    let wait = |e: &mut NirvanaEngine, ms: u64| {
        let t = std::time::Instant::now();
        while t.elapsed() < std::time::Duration::from_millis(ms) {
            e.step_timers(50);
            e.render();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    };
    wait(&mut e, 4000);
    if let Ok(before) = std::env::var("NIRVANA_PROBE_BEFORE") {
        println!("before: {}", e.evaluate_js(&before).unwrap_or_else(|x| x.to_string()));
    }
    let rect = e
        .evaluate_js(&format!(
            "var el = document.querySelector({:?}); el ? (function (b) {{ return [b.left + b.width / 2, b.top + b.height / 2].join(','); }})(el.getBoundingClientRect()) : ''",
            a[3]
        ))
        .unwrap_or_default();
    println!("tap target at {rect:?}");
    if let Some((x, y)) = rect.split_once(',').and_then(|(x, y)| Some((x.parse::<f32>().ok()?, y.parse::<f32>().ok()?))) {
        let s = e.render_scale();
        e.handle_click(x * s, y * s);
        wait(&mut e, 1500);
    }
    if let Ok(extra) = std::env::var("NIRVANA_PROBE_EVAL") {
        println!("eval: {}", e.evaluate_js(&extra).unwrap_or_else(|x| x.to_string()));
    }
    println!("focused: {}", e.evaluate_js("var f = document.activeElement; f ? f.tagName + '#' + f.id + '.' + f.className : ''").unwrap_or_default());
    e.insert_text(&a[4]);
    wait(&mut e, 4000);
    println!(
        "expect {:?}: {}",
        a[5],
        e.evaluate_js(&format!("String(document.querySelectorAll({:?}).length)", a[5])).unwrap_or_default()
    );
    let _ = e.save_png(&a[1]);
    for l in e.js_logs().into_iter().filter(|l| l.starts_with("[Error]")).take(8) {
        println!("  error {}", l.chars().take(300).collect::<String>());
    }
}
