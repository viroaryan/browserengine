//! Back and forward open a page where it was left, as in other browsers: the place is
//! kept while the page grows (a picture arriving late), given up when the user scrolls,
//! and not used when the page asks for `history.scrollRestoration = "manual"`.

use nirvana_engine::engine::NirvanaEngine;

const LONG: &str = r#"<!doctype html><body style="margin:0"><div id="top" style="height:6000px;background:linear-gradient(#fff,#000)"></div></body>"#;

fn engine() -> NirvanaEngine {
    let mut e = NirvanaEngine::new(400, 800);
    e.set_scale_factor(1.0);
    e
}

#[test]
fn the_next_page_opens_where_it_was_left() {
    let mut e = engine();
    e.restore_scroll_on_next_load(0.0, 2400.0);
    e.load_html(LONG, None);
    e.render();
    assert_eq!(e.scroll_offset(), (0.0, 2400.0));
    // Only that page: the one after it opens at the top.
    e.load_html(LONG, None);
    e.render();
    assert_eq!(e.scroll_offset(), (0.0, 0.0));
}

#[test]
fn the_place_is_kept_while_the_page_grows() {
    let mut e = engine();
    e.restore_scroll_on_next_load(0.0, 3000.0);
    e.load_html(r#"<body style="margin:0"><div id="box" style="height:1000px"></div></body>"#, None);
    e.render();
    assert_eq!(e.scroll_offset().1, 200.0, "as far as the short page goes");
    // A picture arrives and the page grows: it goes on to the place.
    e.evaluate_js("document.getElementById('box').style.height = '6000px'; 1").unwrap();
    e.render();
    assert_eq!(e.scroll_offset().1, 3000.0);
}

#[test]
fn a_user_scroll_or_a_manual_page_keeps_its_own_place() {
    let mut e = engine();
    e.restore_scroll_on_next_load(0.0, 3000.0);
    e.load_html(r#"<body style="margin:0"><div id="box" style="height:1000px"></div></body>"#, None);
    e.render();
    e.begin_scroll_gesture(100.0, 100.0);
    e.scroll_to(0.0, 50.0);
    e.evaluate_js("document.getElementById('box').style.height = '6000px'; 1").unwrap();
    e.render();
    assert_eq!(e.scroll_offset().1, 50.0, "the user's scroll wins");

    let mut e = engine();
    e.restore_scroll_on_next_load(0.0, 2000.0);
    e.load_html(r#"<script>history.scrollRestoration = 'manual';</script><div style="height:6000px"></div>"#, None);
    e.render();
    assert_eq!(e.scroll_offset().1, 0.0);
}
