//! Percentage heights inside flex items (CSS Flexbox §9.8) and inside absolutely
//! positioned boxes sized by `top` + `bottom` (CSS 2.1 §10.6.4).

use nirvana_engine::NirvanaEngine;

fn height(body: &str, id: &str) -> f64 {
    let html = format!(r#"<html><body style="margin:0">{body}</body></html>"#);
    let mut e = NirvanaEngine::new(800, 600);
    e.load_html(&html, None);
    e.render();
    let v = e
        .evaluate_js(&format!("String(document.getElementById('{id}').getBoundingClientRect().height)"))
        .expect("script runs");
    v.trim_matches('"').parse().unwrap()
}

#[test]
fn a_column_item_takes_its_flex_basis_and_children_see_it() {
    let body = r#"<div style="display:flex;flex-direction:column">
        <div id="item" style="height:0;flex:0 0 100px"><div id="c" style="height:100%"></div></div></div>"#;
    assert_eq!(height(body, "item"), 100.0);
    assert_eq!(height(body, "c"), 100.0);
}

#[test]
fn a_growing_column_item_passes_its_height_to_percent_children() {
    let body = r#"<div style="display:flex;flex-direction:column;height:300px">
        <div style="height:50px;flex:none"></div>
        <div style="flex:1"><div id="c" style="height:100%"></div></div></div>"#;
    assert_eq!(height(body, "c"), 250.0);
}

#[test]
fn an_abspos_box_with_top_and_bottom_has_a_definite_height() {
    let body = r#"<div style="position:relative;height:400px">
        <div style="position:absolute;top:0;bottom:0;left:0;right:0;display:flex;flex-direction:column">
        <div id="bar" style="height:20%"></div><div style="flex:1"></div></div></div>"#;
    assert_eq!(height(body, "bar"), 80.0);
}

#[test]
fn a_column_basis_does_not_go_below_the_content() {
    // min-height: auto keeps an item at least as tall as its content.
    let body = r#"<div style="display:flex;flex-direction:column">
        <div id="item" style="flex:0 0 20px"><div style="height:60px"></div></div></div>"#;
    assert_eq!(height(body, "item"), 60.0);
}
