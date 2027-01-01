//! CSS scroll anchoring: when something above the part being read grows (a late picture,
//! an ad, a font), the text on screen stays where it is, as in other browsers.

use nirvana_engine::engine::NirvanaEngine;

fn page(extra: &str) -> String {
    let mut s = format!(
        r#"<!doctype html><body style="margin:0"><div id="banner" style="height:200px{extra}"></div>"#
    );
    for i in 0..60 {
        s.push_str(&format!(r#"<p id="p{i}" style="height:100px;margin:0">Paragraph {i}</p>"#));
    }
    s.push_str("</body>");
    s
}

fn engine(html: &str) -> NirvanaEngine {
    let mut e = NirvanaEngine::new(400, 800);
    e.set_scale_factor(1.0);
    e.load_html(html, None);
    e.render();
    e
}

fn top_on_screen(e: &mut NirvanaEngine, id: &str) -> f64 {
    e.evaluate_js(&format!("document.getElementById('{id}').getBoundingClientRect().top"))
        .unwrap()
        .parse()
        .unwrap()
}

#[test]
fn growing_content_above_keeps_the_text_in_place() {
    let mut e = engine(&page(""));
    e.scroll_to(0.0, 2000.0);
    e.render();
    let before = top_on_screen(&mut e, "p20");
    // A picture above arrives: 600px taller.
    e.evaluate_js("document.getElementById('banner').style.height = '800px'; 1").unwrap();
    e.render();
    assert_eq!(e.scroll_offset().1, 2600.0, "the page scrolls along with it");
    assert!((top_on_screen(&mut e, "p20") - before).abs() < 1.0);
    // Shrinking works the same way.
    e.evaluate_js("document.getElementById('banner').style.height = '100px'; 1").unwrap();
    e.render();
    assert_eq!(e.scroll_offset().1, 1900.0);
}

#[test]
fn at_the_top_or_with_overflow_anchor_none_the_page_does_not_move() {
    let mut e = engine(&page(""));
    e.evaluate_js("document.getElementById('banner').style.height = '800px'; 1").unwrap();
    e.render();
    assert_eq!(e.scroll_offset().1, 0.0, "at the top, a new banner shows");

    let mut e = engine(&page("").replace("<body style=\"margin:0\">", "<body style=\"margin:0;overflow-anchor:none\">"));
    e.scroll_to(0.0, 2000.0);
    e.render();
    e.evaluate_js("document.getElementById('banner').style.height = '800px'; 1").unwrap();
    e.render();
    assert_eq!(e.scroll_offset().1, 2000.0);
}

#[test]
fn a_change_below_the_screen_does_not_move_the_page() {
    let mut e = engine(&page(""));
    e.scroll_to(0.0, 2000.0);
    e.render();
    e.evaluate_js("document.getElementById('p50').style.height = '700px'; 1").unwrap();
    e.render();
    assert_eq!(e.scroll_offset().1, 2000.0);
}
