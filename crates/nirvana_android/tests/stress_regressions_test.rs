//! Documents reduced from failing seeds of `brutal_pipeline_stress_test`, kept so the
//! default stress run need not hit the same seed again to catch a regression.

use nirvana_engine::engine::NirvanaEngine;
use std::cell::Cell;
use std::sync::Once;

thread_local! {
    static PANICKED: Cell<bool> = const { Cell::new(false) };
}

/// Renders `html` the way the stress test does and fails on any panic, also one that
/// `resize` catches and turns into an error page.
fn render(html: &str) {
    static HOOK: Once = Once::new();
    HOOK.call_once(|| {
        let hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            PANICKED.with(|p| p.set(true));
            hook(info);
        }));
    });
    PANICKED.with(|p| p.set(false));
    let mut e = NirvanaEngine::new(412, 800);
    e.load_html(html, None);
    e.render();
    e.scroll_by(0.0, 5000.0);
    e.render();
    e.scroll_by(-300.0, -100000.0);
    e.resize(200, 1600);
    e.render();
    e.resize(1, 1);
    e.render();
    assert!(!PANICKED.with(Cell::get), "the pipeline panicked");
}

#[test]
fn a_tall_inline_wrapper_is_checked_to_f32_precision() {
    // A wrapper 3,200,000px tall at y = 161,080: its bottom edge, rebuilt as origin + height,
    // rounds a few f32 steps away from its children's bottom. That is rounding, not
    // a wrong box, but the debug check allowed only 0.01px (seed 104323).
    render(concat!(
        "<img class=\"c2\" id=\"i3\">x\u{301}\u{302}\u{303}<ruby style=\"flex: 0 0 auto;word-break: break-all;\">Lorem ipsum dolor sit amet, consectetur adipiscing elit, sed do eiusmod tempor incididunt.<code style=\"zoom: 50;<textarea class=\"c3\" id=\"i3\"><h2 style=\"inset: calc(50% + 1em - 3px);\">\u{3053}\u{3093}\u{306b}\u{3061}\u{306f}<h2 style=\"\">a\u{200d}b</h2><meter style=\"content-v",
        "isibility: auto;\">\u{202e}reversed\u{202c}<img style=\"clear: right;\">Lorem ipsum dolor sit amet, consectetur adipiscing elit, sed do eiusmod tempor incididunt.min-height: clamp(10px, 5vw, 100px);\" class=\"c2\" id=\"i1\"><ruby style=\"line-height: 1e4;\">Supercalifragilisticexpialidocious_with_no_breaks_at_all_anywhere_in_this_word",
    ));
}

#[test]
fn nested_inline_wrappers_far_down_the_page_agree_on_their_bounds() {
    // An 18px run at y = 1e9 ends where it starts in f32 (seed 57761).
    render(
        "<textarea height=\"1e9\">L</textarea><dd style=\"letter-spacing: -100px;\">Hello world<b style=\"white-space: nowrap;\"><code>\u{3053}\u{3093}\u{306b}\u{3061}\u{306f}<span>\u{3053}\u{3093}\u{306b}\u{3061}\u{306f}</span></code></b></dd>",
    );
}
