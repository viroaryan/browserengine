//! `<meta name="viewport">` handling: layout width selection like mobile Chromium.

use nirvana_engine::engine::{NirvanaEngine, meta_viewport_layout_width};
use nirvana_html::parse_html;

fn width_for(head: &str) -> Option<f32> {
    let dom = parse_html(&format!("<html><head>{head}</head><body>x</body></html>"));
    meta_viewport_layout_width(&dom, 412.0)
}

#[test]
fn device_width_uses_the_screen_width() {
    assert_eq!(
        width_for(r#"<meta name="viewport" content="width=device-width, initial-scale=1">"#),
        Some(412.0)
    );
}

#[test]
fn explicit_width_is_used_verbatim() {
    assert_eq!(width_for(r#"<meta name="viewport" content="width=600">"#), Some(600.0));
}

#[test]
fn initial_scale_alone_derives_the_width() {
    assert_eq!(width_for(r#"<meta name="viewport" content="initial-scale=1.0">"#), Some(412.0));
    assert_eq!(width_for(r#"<meta name="viewport" content="initial-scale=2">"#), Some(206.0));
}

#[test]
fn missing_or_unusable_tag_gives_no_width() {
    assert_eq!(width_for(""), None);
    assert_eq!(width_for(r#"<meta name="viewport" content="user-scalable=no">"#), None);
    assert_eq!(width_for(r#"<meta name="description" content="width=device-width">"#), None);
}

#[test]
fn semicolon_separators_and_case_are_tolerated() {
    assert_eq!(
        width_for(r#"<meta name="Viewport" content="WIDTH=Device-Width; initial-scale=1">"#),
        Some(412.0)
    );
}

#[test]
fn app_supplied_html_without_a_tag_keeps_the_device_width() {
    let mut engine = NirvanaEngine::new(412, 800);
    engine.set_scale_factor(1.0);
    engine.load_html("<html><body><p>start page</p></body></html>", None);
    engine.render();
    assert!((engine.page_zoom() - 1.0).abs() < 1e-3, "zoom {}", engine.page_zoom());
}

#[test]
fn app_supplied_html_honours_an_explicit_width() {
    let mut engine = NirvanaEngine::new(412, 800);
    engine.set_scale_factor(1.0);
    engine.load_html(
        r#"<html><head><meta name="viewport" content="width=824"></head><body>x</body></html>"#,
        None,
    );
    engine.render();
    assert!((engine.page_zoom() - 0.5).abs() < 1e-3, "zoom {}", engine.page_zoom());
}
