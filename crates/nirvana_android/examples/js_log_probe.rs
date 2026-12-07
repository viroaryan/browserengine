//! Loads a URL, lets its scripts and timers run, and prints the page's console output.
//! Used to find JavaScript failures on real sites.
//!
//! usage: cargo run -p nirvana_android --release --example js_log_probe -- <url>
use nirvana_engine::engine::NirvanaEngine;

fn main() {
    let url = std::env::args().nth(1).expect("usage: js_log_probe <url>");
    let mut engine = NirvanaEngine::new(412, 915);
    if let Err(e) = engine.navigate(&url) {
        eprintln!("navigate failed: {e}");
    }
    for _ in 0..20 {
        engine.render();
    }
    if let Some(js) = engine.js_runtime() {
        for l in js.logs() {
            println!("[{:?}] {}", l.level, l.message.chars().take(400).collect::<String>());
        }
    }
    // NIRVANA_PROBE_EVAL="<js>" prints the result of a script run after the page settles.
    if let (Ok(src), Some(js)) = (std::env::var("NIRVANA_PROBE_EVAL"), engine.js_runtime_mut()) {
        match js.eval(&src) {
            Ok(v) => println!("eval: {v}"),
            Err(e) => println!("eval error: {e}"),
        }
    }
    if let Some(dom) = engine.dom() {
        println!("nodes: {}", dom.nodes().count());
    }
}
