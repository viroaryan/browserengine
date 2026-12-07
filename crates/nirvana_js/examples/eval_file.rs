//! Runs JS files, in order, in one fresh `JsRuntime` with an empty page, then lets timers
//! run. Prints each result, the console, and how long each step took.
//!
//! usage: cargo run --release -p nirvana_js --example eval_file -- a.js [b.js ...]
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

fn main() {
    let dom = Rc::new(RefCell::new(nirvana_html::parse_html("<html><head></head><body></body></html>")));
    let mut rt = nirvana_js::JsRuntime::with_dom(dom);
    for path in std::env::args().skip(1) {
        let src = std::fs::read_to_string(&path).expect("read file");
        let t = Instant::now();
        let mut budget = nirvana_js::budget::ScriptBudget::new(5_000, 50_000_000, 64);
        rt.set_script_name(Some(&path));
        let r = rt.eval_budgeted(&src, &mut budget);
        eprintln!("{path}: {:?} in {} ms", r.map(|s| s.chars().take(200).collect::<String>()), t.elapsed().as_millis());
    }
    let t = Instant::now();
    for _ in 0..20 {
        rt.step_timers(50);
    }
    eprintln!("timers: {} ms", t.elapsed().as_millis());
    for l in rt.logs() {
        println!("[{:?}] {}", l.level, l.message.chars().take(300).collect::<String>());
    }
}
