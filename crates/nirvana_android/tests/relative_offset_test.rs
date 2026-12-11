//! `position: relative` moves a box by its insets without disturbing its neighbours.

use nirvana_engine::engine::NirvanaEngine;

fn top_of(engine: &mut NirvanaEngine, id: &str) -> f32 {
    engine
        .evaluate_js(&format!("String(document.getElementById('{id}').getBoundingClientRect().top)"))
        .expect("script runs")
        .parse()
        .expect("number")
}

fn page(green_css: &str) -> NirvanaEngine {
    let html = format!(
        r#"<html><body style="margin:0">
        <div id="a" style="height:150px; padding:25px; width:50px"></div>
        <div id="b" style="{green_css}"></div>
        </body></html>"#
    );
    let mut engine = NirvanaEngine::new(800, 600);
    engine.load_html(&html, None);
    engine.render();
    engine
}

#[test]
fn bottom_moves_a_relative_box_up() {
    let mut e = page("position:relative; bottom:200px; height:10px");
    assert_eq!(top_of(&mut e, "b"), 0.0);
}

#[test]
fn bottom_moves_an_empty_box_with_padding_and_border_up() {
    let mut e = page("position:relative; bottom:200px; height:0; padding:25px; width:50px; border-bottom:transparent solid 50px");
    assert_eq!(top_of(&mut e, "b"), 0.0);
}

#[test]
fn top_wins_over_bottom_and_left_over_right() {
    let mut e = page("position:relative; top:-100px; bottom:900px; height:10px");
    assert_eq!(top_of(&mut e, "b"), 100.0);
}

#[test]
fn top_moves_a_relative_box_down() {
    let mut e = page("position:relative; top:30px; height:10px");
    assert_eq!(top_of(&mut e, "b"), 230.0);
}

#[test]
fn top_moves_a_relative_box_up() {
    let mut e = page("position:relative; top:-30px; height:10px");
    assert_eq!(top_of(&mut e, "b"), 170.0);
}

#[test]
fn the_next_sibling_stays_where_the_flow_put_it() {
    let html = r#"<html><body style="margin:0">
        <div id="r" style="position:relative; top:40px; height:10px"></div>
        <div id="n" style="height:10px"></div>
        </body></html>"#;
    let mut e = NirvanaEngine::new(800, 600);
    e.load_html(html, None);
    e.render();
    assert_eq!(top_of(&mut e, "r"), 40.0);
    assert_eq!(top_of(&mut e, "n"), 10.0);
}

#[test]
fn flex_and_grid_items_keep_their_relative_offset() {
    let html = r#"<html><body style="margin:0">
        <div style="display:flex; height:50px"><div id="f" style="position:relative; top:-5px; left:7px; width:10px"></div></div>
        <div style="display:grid; height:50px"><div id="g" style="position:relative; top:6px"></div></div>
        </body></html>"#;
    let mut e = NirvanaEngine::new(800, 600);
    e.load_html(html, None);
    e.render();
    assert_eq!(top_of(&mut e, "f"), -5.0);
    let left: f32 = e
        .evaluate_js("String(document.getElementById('f').getBoundingClientRect().left)")
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(left, 7.0);
    assert_eq!(top_of(&mut e, "g"), 56.0);
}

fn height_of(engine: &mut NirvanaEngine, id: &str) -> f32 {
    engine
        .evaluate_js(&format!("String(document.getElementById('{id}').getBoundingClientRect().height)"))
        .expect("script runs")
        .parse()
        .expect("number")
}

#[test]
fn percent_heights_and_insets_resolve_against_a_definite_parent_height() {
    let html = r#"<html><body style="margin:0">
        <div style="height:200px"><div id="h" style="height:50%"></div><div id="r" style="position:relative; top:10%; height:5px"></div></div>
        <div style="min-height:100px"><div id="i" style="position:relative; top:calc(10px + 10%); height:5px"></div></div>
        </body></html>"#;
    let mut e = NirvanaEngine::new(800, 600);
    e.load_html(html, None);
    e.render();
    assert_eq!(height_of(&mut e, "h"), 100.0);
    assert_eq!(top_of(&mut e, "r"), 120.0);
    // Against an indefinite height a percentage inset is `auto`.
    assert_eq!(top_of(&mut e, "i"), 200.0);
}

#[test]
fn a_stretched_flex_item_is_a_definite_height_for_its_children() {
    let html = r#"<html><body style="margin:0">
        <div style="display:flex; flex-wrap:wrap">
          <div><div id="c" style="height:100%; width:100px"></div></div>
          <div style="height:100px"></div>
        </div>
        </body></html>"#;
    let mut e = NirvanaEngine::new(800, 600);
    e.load_html(html, None);
    e.render();
    assert_eq!(height_of(&mut e, "c"), 100.0);
}
