//! Long words and `text-overflow: ellipsis` (CSS Text 3 §5, CSS Overflow 3 §3.2).

use nirvana_engine::NirvanaEngine;

fn render(body: &str) -> NirvanaEngine {
    let html = format!(r#"<html><body style="margin:0">{body}</body></html>"#);
    let mut engine = NirvanaEngine::new(800, 600);
    engine.load_html(&html, None);
    engine.render();
    engine
}

fn rect(engine: &mut NirvanaEngine, id: &str, side: &str) -> f64 {
    let v = engine
        .evaluate_js(&format!("String(document.getElementById('{id}').getBoundingClientRect().{side})"))
        .expect("script runs");
    v.trim_matches('"').parse().expect("a number")
}

#[test]
fn a_long_word_stays_whole_unless_the_page_allows_breaking() {
    let mut e = render(
        r#"<div style="width:150px;font-size:30px"><span id="a">TestChecksThatTheBrokenContent</span></div>
           <div style="width:150px;font-size:30px;overflow-wrap:anywhere"><span id="b">TestChecksThatTheBrokenContent</span></div>"#,
    );
    let a = rect(&mut e, "a", "height");
    let b = rect(&mut e, "b", "height");
    assert!(a < 40.0, "a word with no break points stays on one line, got height {a}");
    assert!(b > 60.0, "overflow-wrap: anywhere still breaks it, got height {b}");
}

#[test]
fn ellipsis_cuts_text_inside_a_link() {
    let mut e = render(
        r#"<div style="width:100px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis"><a id="a" href="x">some long link text that overflows</a></div>"#,
    );
    let w = rect(&mut e, "a", "width");
    assert!(w <= 100.5, "the link text is cut to the box with an ellipsis, got width {w}");
    assert!(w > 60.0, "most of the box is still used, got width {w}");
}

#[test]
fn ellipsis_cuts_one_long_word_in_wrapping_text() {
    let mut e = render(
        r#"<div style="width:150px;overflow:hidden;text-overflow:ellipsis;font-size:20px"><span id="a">Short words then Averyveryverylongwordthatcannotfit</span></div>"#,
    );
    let w = rect(&mut e, "a", "width");
    assert!(w <= 150.5, "the long word is cut with an ellipsis, got width {w}");
}
