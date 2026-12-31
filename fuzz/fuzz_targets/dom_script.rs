#![no_main]
use libfuzzer_sys::fuzz_target;

// A page script driving the DOM bindings. The input is HTML, a NUL byte, then the script;
// it runs under the same budget a page gets, then one timer tick and the ready events.
fuzz_target!(|data: &[u8]| {
    use nirvana_js::JsRuntime;
    use nirvana_js::budget::ScriptBudget;
    use std::cell::RefCell;
    use std::rc::Rc;
    if data.len() > 16_384 {
        return;
    }
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let (html, script) = text.split_once('\0').unwrap_or(("<body><div id=a></div></body>", text));
    let (dom, _) = nirvana_html::parse_html_with_limit(html, 2_000);
    let mut rt = JsRuntime::with_dom(Rc::new(RefCell::new(dom)));
    rt.vm_mut().max_live_objects = 20_000;
    let mut budget = ScriptBudget::new(500, 20_000, 8);
    let _ = rt.eval_budgeted(script, &mut budget);
    rt.dispatch_dom_content_loaded(Some(&mut budget));
    let _ = rt.step_timers_with_budget(16, &mut budget);
});
