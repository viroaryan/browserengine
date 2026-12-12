//! `row-gap` / `column-gap` in flex containers (CSS Box Alignment 3 §8).

use nirvana_engine::NirvanaEngine;

fn rect(body: &str, id: &str) -> (f64, f64) {
    let html = format!(r#"<html><body style="margin:0">{body}</body></html>"#);
    let mut e = NirvanaEngine::new(800, 600);
    e.load_html(&html, None);
    e.render();
    let v = e
        .evaluate_js(&format!("var r=document.getElementById('{id}').getBoundingClientRect(); r.left+'x'+r.top"))
        .expect("script runs");
    let v = v.trim_matches('"').to_string();
    let (x, y) = v.split_once('x').expect("XxY");
    (x.parse().unwrap(), y.parse().unwrap())
}

#[test]
fn column_gap_does_not_add_space_between_wrapped_rows() {
    let body = r#"<div style="display:flex;flex-wrap:wrap;width:200px;column-gap:50px">
        <div style="width:100px;height:50px;flex:none"></div>
        <div id="b" style="width:100px;height:50px;flex:none"></div></div>"#;
    assert_eq!(rect(body, "b"), (0.0, 50.0));
}

#[test]
fn row_gap_does_not_add_space_between_items_in_a_row() {
    let body = r#"<div style="display:flex;width:300px;row-gap:40px">
        <div style="width:100px;height:50px;flex:none"></div>
        <div id="b" style="width:100px;height:50px;flex:none"></div></div>"#;
    assert_eq!(rect(body, "b"), (100.0, 0.0));
}

#[test]
fn percentage_column_gap_uses_the_container_width() {
    let body = r#"<div style="display:flex;width:400px;column-gap:10%">
        <div style="width:100px;height:50px;flex:none"></div>
        <div id="b" style="width:100px;height:50px;flex:none"></div></div>"#;
    assert_eq!(rect(body, "b"), (140.0, 0.0));
}

#[test]
fn wrapped_column_lines_follow_justify_and_align_content() {
    let body = r#"<div style="display:flex;flex-flow:column wrap;width:200px;height:100px;
        justify-content:center;align-content:center">
        <div style="width:40px;height:40px"></div>
        <div style="width:40px;height:40px"></div>
        <div id="c" style="width:40px;height:40px"></div></div>"#;
    // Two 40px-wide lines centred in 200px start at x=60; the lone item in line 2 is
    // centred in the 100px height.
    assert_eq!(rect(body, "c"), (100.0, 30.0));
}
