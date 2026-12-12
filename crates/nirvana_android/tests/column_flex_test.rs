//! Column flex containers resolve flexible lengths (CSS Flexbox §9.7): items shrink to fit a
//! definite height, `flex: 1` sections share it, and the automatic minimum size holds.

use nirvana_engine::engine::NirvanaEngine;

fn rect(engine: &mut NirvanaEngine, id: &str) -> (f32, f32) {
    let s = engine
        .evaluate_js(&format!(
            "(function(){{var r=document.getElementById('{id}').getBoundingClientRect();return r.top+','+r.height}})()"
        ))
        .expect("script runs");
    let mut it = s.split(',').map(|v| v.parse::<f32>().expect("number"));
    (it.next().unwrap(), it.next().unwrap())
}

fn load(body: &str) -> NirvanaEngine {
    let html = format!(r#"<html><body style="margin:0">{body}</body></html>"#);
    let mut engine = NirvanaEngine::new(800, 600);
    engine.load_html(&html, None);
    engine.render();
    engine
}

#[test]
fn an_app_shell_keeps_its_footer_on_screen() {
    let mut e = load(
        r#"<div style="display:flex; flex-direction:column; height:100vh">
             <header id="h" style="height:50px"></header>
             <main id="m" style="flex:1; overflow:auto"><div style="height:3000px"></div></main>
             <footer id="f" style="height:60px"></footer>
           </div>"#,
    );
    assert_eq!(rect(&mut e, "h"), (0.0, 50.0));
    assert_eq!(rect(&mut e, "m"), (50.0, 490.0));
    assert_eq!(rect(&mut e, "f"), (540.0, 60.0));
}

#[test]
fn a_percent_height_column_grows_its_flex_item() {
    let mut e = load(
        r#"<div style="height:400px"><div style="display:flex; flex-direction:column; height:100%">
             <div id="a" style="height:20px"></div>
             <div id="b" style="flex:1"></div>
           </div></div>"#,
    );
    assert_eq!(rect(&mut e, "b"), (20.0, 380.0));
}

#[test]
fn an_item_shrinks_to_its_content_and_no_further() {
    // Specified 200px, content 100px, container 10px: the automatic minimum is 100px.
    let mut e = load(
        r#"<div style="display:flex; flex-direction:column; height:10px">
             <div id="i" style="height:200px"><div style="height:100px"></div></div>
           </div>"#,
    );
    assert_eq!(rect(&mut e, "i").1, 100.0);
}

#[test]
fn shrinking_is_weighted_by_flex_shrink_and_base_size() {
    let mut e = load(
        r#"<div style="display:flex; flex-direction:column; height:300px">
             <div id="a" style="height:200px; min-height:0"></div>
             <div id="b" style="height:200px; min-height:0; flex-shrink:3"></div>
           </div>"#,
    );
    // 100px overflow split 1:3.
    assert_eq!(rect(&mut e, "a"), (0.0, 175.0));
    assert_eq!(rect(&mut e, "b"), (175.0, 125.0));
}

#[test]
fn flex_shrink_zero_and_visible_content_do_not_shrink() {
    let mut e = load(
        r#"<div style="display:flex; flex-direction:column; height:100px">
             <div id="a" style="height:80px; flex-shrink:0"></div>
             <div id="b"><div style="height:80px"></div></div>
           </div>"#,
    );
    assert_eq!(rect(&mut e, "a"), (0.0, 80.0));
    assert_eq!(rect(&mut e, "b"), (80.0, 80.0));
}

#[test]
fn a_max_height_column_shrinks_its_scroller() {
    let mut e = load(
        r#"<div style="display:flex; flex-direction:column; max-height:200px">
             <div id="t" style="height:40px; flex-shrink:0"></div>
             <div id="s" style="overflow-y:auto"><div style="height:1000px"></div></div>
           </div>"#,
    );
    assert_eq!(rect(&mut e, "s"), (40.0, 160.0));
}

#[test]
fn gaps_are_kept_while_shrinking() {
    let mut e = load(
        r#"<div style="display:flex; flex-direction:column; height:100px; row-gap:10px">
             <div id="a" style="height:100px; min-height:0"></div>
             <div id="b" style="height:100px; min-height:0"></div>
           </div>"#,
    );
    assert_eq!(rect(&mut e, "a"), (0.0, 45.0));
    assert_eq!(rect(&mut e, "b"), (55.0, 45.0));
}

#[test]
fn a_percent_height_child_of_a_column_item_uses_the_container_height() {
    let mut e = load(
        r#"<div style="display:flex; flex-direction:column; height:300px">
             <div id="a" style="height:50%"></div>
           </div>"#,
    );
    assert_eq!(rect(&mut e, "a").1, 150.0);
}

#[test]
fn a_wrapping_column_starts_a_new_line_beside_the_first() {
    let mut e = load(
        r#"<div style="display:flex; flex-direction:column; flex-wrap:wrap; height:100px; column-gap:10px">
             <div id="a" style="height:60px; width:30px"></div>
             <div id="b" style="height:60px; width:30px"></div>
           </div>"#,
    );
    let left = |e: &mut NirvanaEngine, id: &str| -> f32 {
        e.evaluate_js(&format!("String(document.getElementById('{id}').getBoundingClientRect().left)"))
            .unwrap()
            .parse()
            .unwrap()
    };
    assert_eq!(rect(&mut e, "a"), (0.0, 60.0));
    assert_eq!(rect(&mut e, "b"), (0.0, 60.0));
    // `align-content: normal` stretches both lines across the 800px row (each line grows
    // by (800 - 70) / 2), so the second line starts at 30 + 365 + 10.
    assert_eq!(left(&mut e, "b"), 405.0);
    let mut e = load(
        r#"<div style="display:flex; flex-direction:column; flex-wrap:wrap; height:100px; column-gap:10px; align-content:flex-start">
             <div id="a" style="height:60px; width:30px"></div>
             <div id="b" style="height:60px; width:30px"></div>
           </div>"#,
    );
    assert_eq!(left(&mut e, "b"), 40.0);
}

#[test]
fn min_height_min_content_keeps_a_scroller_at_its_content_height() {
    let mut e = load(
        r#"<div style="display:flex; flex-direction:column; height:40px">
             <div id="s" style="overflow:auto; min-height:min-content"><div style="height:80px"></div></div>
           </div>"#,
    );
    assert_eq!(rect(&mut e, "s").1, 80.0);
}
