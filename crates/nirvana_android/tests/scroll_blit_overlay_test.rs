//! Scrolling a page with fixed or sticky content moves the rest of the frame with a pixel
//! shift and repaints only the rows that content covers. These tests scroll such pages
//! step by step and require every frame to match a full repaint of the same position.

use nirvana_engine::engine::NirvanaEngine;

const W: u32 = 360;
const H: u32 = 640;

fn engine(html: &str) -> NirvanaEngine {
    let mut e = NirvanaEngine::new(W, H);
    e.set_scale_factor(2.0);
    e.load_html(html, None);
    e.render();
    e
}

/// Scrolls `steps` times by `dy` CSS px; after each step the frame must equal a full
/// repaint. Returns how many of the steps were drawn by shifting.
fn scroll_and_compare(e: &mut NirvanaEngine, steps: usize, dy: f32) -> u64 {
    let before = e.shifted_scroll_frames();
    for step in 0..steps {
        e.scroll_by(0.0, dy);
        let shifted = e.pixels().to_vec();
        e.render();
        let full = e.pixels();
        let bad: Vec<usize> = shifted
            .chunks(4)
            .zip(full.chunks(4))
            .enumerate()
            .filter(|(_, (a, b))| a.iter().zip(b.iter()).any(|(x, y)| x.abs_diff(*y) > 2))
            .map(|(i, _)| i / W as usize)
            .collect();
        assert!(
            bad.is_empty(),
            "step {step} (scroll {:?}): {} pixels differ, rows {}..={}",
            e.scroll_offset(),
            bad.len(),
            bad[0],
            bad[bad.len() - 1]
        );
    }
    e.shifted_scroll_frames() - before
}

fn tall_content() -> String {
    (0..60)
        .map(|i| {
            format!(
                "<div style='height:40px;background:rgb({},{},{})'>row {i}</div>",
                (i * 37) % 256,
                (i * 91) % 256,
                (i * 53) % 256
            )
        })
        .collect()
}

#[test]
fn fixed_header_and_bottom_bar_stay_put_while_the_page_shifts() {
    let html = format!(
        "<!doctype html><meta name=viewport content='width=device-width'>\
         <body style='margin:0'>\
         <div style='position:fixed;top:0;left:0;right:0;height:48px;background:#123;color:#fff;\
                     box-shadow:0 2px 6px rgba(0,0,0,.5)'>header</div>\
         <div style='position:fixed;bottom:0;left:0;right:0;height:40px;background:#eee;\
                     border-top:1px solid rgba(0,0,0,.2)'>bar</div>\
         {}</body>",
        tall_content()
    );
    let mut e = engine(&html);
    assert_eq!(scroll_and_compare(&mut e, 30, 13.0), 30, "every step should shift");
    assert_eq!(scroll_and_compare(&mut e, 10, -21.0), 10, "scrolling back up too");
}

#[test]
fn sticky_header_pins_and_unpins_correctly_under_shifting() {
    let html = format!(
        "<!doctype html><meta name=viewport content='width=device-width'>\
         <body style='margin:0'><div style='height:120px;background:#fc0'>intro</div>\
         <section><div style='position:sticky;top:0;height:36px;background:#06c;color:#fff'>sticky</div>\
         {}</section><div style='height:900px;background:#ddd'>after</div></body>",
        tall_content()
    );
    let mut e = engine(&html);
    // Past the point where it pins, and on until its section scrolls away.
    let shifted = scroll_and_compare(&mut e, 120, 23.0);
    assert!(shifted >= 100, "only {shifted} of 120 steps shifted");
}

#[test]
fn a_closed_slide_out_menu_does_not_force_full_repaints() {
    // A full-height fixed drawer parked off screen to the left, as most mobile menus are.
    let html = format!(
        "<!doctype html><meta name=viewport content='width=device-width'>\
         <body style='margin:0'>\
         <nav style='position:fixed;top:0;left:-300px;width:280px;height:100%;background:#333'>menu</nav>\
         <div style='position:fixed;top:0;left:0;right:0;height:44px;background:#900'></div>\
         {}</body>",
        tall_content()
    );
    let mut e = engine(&html);
    assert_eq!(scroll_and_compare(&mut e, 25, 17.0), 25, "the hidden menu must not block shifting");
}

#[test]
fn transformed_and_translucent_fixed_content_is_repainted_exactly() {
    let html = format!(
        "<!doctype html><meta name=viewport content='width=device-width'>\
         <body style='margin:0'>\
         <div style='position:fixed;top:60px;right:10px;width:50px;height:50px;background:#0a0;\
                     opacity:.6;transform:rotate(30deg)'></div>\
         <div style='position:fixed;top:0;left:0;right:0;height:30px;background:rgba(255,0,0,.4)'></div>\
         {}</body>",
        tall_content()
    );
    let mut e = engine(&html);
    assert_eq!(scroll_and_compare(&mut e, 25, 19.0), 25);
}
