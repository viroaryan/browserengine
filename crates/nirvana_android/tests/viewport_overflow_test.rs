//! `overflow` on html or body belongs to the viewport (CSS Overflow 3 §3.3). Wikipedia's
//! mobile site sets `html, body { height: 100%; overflow-x: hidden }` with a page far
//! taller than that: the body must not clip its contents to one screen.

use nirvana_engine::engine::NirvanaEngine;

const W: u32 = 360;
const H: u32 = 640;

fn page(html_css: &str, body_css: &str) -> String {
    let rows: String = (0..60)
        .map(|i| format!("<div style='height:100px;background:rgb({},0,200)'>row {i}</div>", (i * 4) % 255))
        .collect();
    format!(
        "<html style='{html_css}'><head><meta name=viewport content='width=device-width'></head>\
         <body style='margin:0;{body_css}'>{rows}</body></html>"
    )
}

/// True when the bottom row of the frame still shows a content row (blue channel 200).
fn bottom_row_painted(e: &NirvanaEngine) -> bool {
    let y = H - 2;
    let row = &e.pixels()[(y * W * 4) as usize..((y + 1) * W * 4) as usize];
    row.chunks(4).all(|p| p[2] == 200)
}

fn scrolled_far(html_css: &str, body_css: &str) -> (bool, bool) {
    let mut e = NirvanaEngine::new(W, H);
    e.load_html(&page(html_css, body_css), None);
    e.render();
    // Small steps take the shift-and-repaint path, like a finger scroll.
    for _ in 0..40 {
        e.scroll_by(0.0, 50.0);
    }
    let shifted = bottom_row_painted(&e);
    e.render();
    (shifted, bottom_row_painted(&e))
}

#[test]
fn body_overflow_hidden_does_not_cut_the_page_at_one_screen() {
    assert_eq!(scrolled_far("height:100%", "height:100%;overflow-x:hidden"), (true, true));
}

#[test]
fn root_overflow_hidden_does_not_cut_the_page_either() {
    assert_eq!(scrolled_far("height:100%;overflow-x:hidden", "height:100%"), (true, true));
}

#[test]
fn a_body_still_clips_when_the_root_takes_the_viewport_overflow() {
    // Root overflow goes to the viewport, so the body's own `overflow:hidden` is a real
    // clip on its 100%-tall box: rows past the first screen stay hidden. The clipped rows
    // are not scrollable overflow (CSS Overflow 3 §2.2), so the page has nowhere to scroll.
    let mut e = NirvanaEngine::new(W, H);
    e.load_html(&page("height:100%;overflow:hidden", "height:100%;overflow:hidden"), None);
    e.render();
    assert_eq!(e.max_scroll().1, 0.0, "clipped rows must not extend the page");
    for _ in 0..40 {
        e.scroll_by(0.0, 50.0);
    }
    e.render();
    assert_eq!(e.scroll_offset().1, 0.0);
}
