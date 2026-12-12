//! Very deep pages: content nested hundreds of levels deep (common in generated markup:
//! page builders, React trees, comment threads) still shows, and trees built deeper still by
//! a script show their text instead of losing it. Everything runs on a stack the size of
//! the app's render thread.

use nirvana_engine::engine::NirvanaEngine;
use nirvana_gfx::display_list::DisplayCommand;

fn on_render_stack(f: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(8 << 20)
        .spawn(f)
        .unwrap()
        .join()
        .expect("deep page must not crash");
}

fn nested(levels: usize, inner: &str) -> String {
    let mut h = String::from("<html><body>");
    h.push_str(&"<div>".repeat(levels));
    h.push_str(inner);
    h.push_str(&"</div>".repeat(levels));
    h.push_str("</body></html>");
    h
}

fn painted_text(e: &NirvanaEngine) -> Vec<String> {
    e.display_list()
        .expect("rendered")
        .commands
        .iter()
        .filter_map(|c| match c {
            DisplayCommand::Text { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn content_400_levels_deep_is_laid_out_and_painted() {
    on_render_stack(|| {
        let mut e = NirvanaEngine::new(400, 400);
        e.load_html(&nested(400, "<p id='deep' style='height:40px;margin:0'>Deep reply</p>"), None);
        e.render();
        let rect = e.evaluate_js("var r = document.getElementById('deep').getBoundingClientRect(); r.width + 'x' + r.height").unwrap();
        assert_eq!(rect, "384x40", "the deep paragraph has its box");
        assert!(painted_text(&e).iter().any(|t| t.contains("Deep reply")));
    });
}

#[test]
fn content_at_the_parsers_limit_still_shows() {
    on_render_stack(|| {
        let mut e = NirvanaEngine::new(400, 400);
        e.load_html(&nested(505, "<p id='deep' style='height:40px;margin:0'>At the limit</p>"), None);
        e.render();
        let rect = e.evaluate_js("var r = document.getElementById('deep').getBoundingClientRect(); r.width + 'x' + r.height").unwrap();
        assert_eq!(rect, "384x40");
        assert!(painted_text(&e).iter().any(|t| t.contains("At the limit")));
    });
}

#[test]
fn script_built_trees_deeper_than_any_limit_keep_their_text() {
    on_render_stack(|| {
        let mut e = NirvanaEngine::new(400, 400);
        e.load_html("<html><body><div id=r></div><p>After</p></body></html>", None);
        e.evaluate_js(
            "var d = document.getElementById('r');\
             for (var i = 0; i < 3000; i++) { var c = document.createElement('div'); d.appendChild(c); d = c; }\
             d.appendChild(document.createTextNode('Bottom of the thread'));\
             var img = document.createElement('span'); img.style.cssText = 'display:inline-block;width:20px;height:20px'; d.appendChild(img);\
             1",
        )
        .unwrap();
        e.render();
        let text = painted_text(&e);
        assert!(text.iter().any(|t| t.contains("Bottom of the thread")), "{text:?}");
        assert!(text.iter().any(|t| t.contains("After")), "content after the deep tree still shows: {text:?}");
        // Hidden deep content stays hidden.
        e.evaluate_js("d.parentNode.style.display = 'none'; 1").unwrap();
        e.render();
        assert!(!painted_text(&e).iter().any(|t| t.contains("Bottom of the thread")));
    });
}
