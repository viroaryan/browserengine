//! `@container` queries, container query units (`cqw` … `cqmax`), `vmin` / `vmax`, size
//! and paint containment, and `content-visibility`, end to end: parse, style, layout,
//! measure the containers, restyle and lay out again.

use nirvana_engine::engine::NirvanaEngine;

fn load(body: &str, css: &str) -> NirvanaEngine {
    let html = format!(
        r#"<html><head><style>body {{ margin: 0; font: 16px/20px serif; }} {css}</style></head><body>{body}</body></html>"#
    );
    let mut engine = NirvanaEngine::new(800, 600);
    engine.load_html(&html, None);
    engine.render();
    engine
}

fn js(engine: &mut NirvanaEngine, expr: &str) -> String {
    engine.evaluate_js(expr).expect("script runs")
}

fn rect(engine: &mut NirvanaEngine, id: &str, side: &str) -> f32 {
    js(engine, &format!("String(document.getElementById('{id}').getBoundingClientRect().{side})"))
        .parse::<f32>()
        .expect("number")
}

fn width(engine: &mut NirvanaEngine, id: &str) -> f32 {
    rect(engine, id, "width")
}

fn height(engine: &mut NirvanaEngine, id: &str) -> f32 {
    rect(engine, id, "height")
}

fn color(engine: &mut NirvanaEngine, id: &str) -> String {
    js(engine, &format!("getComputedStyle(document.getElementById('{id}')).color"))
}

const GREEN: &str = "rgb(0, 128, 0)";
const RED: &str = "rgb(255, 0, 0)";

#[test]
fn a_rule_applies_by_the_width_of_its_container_not_the_viewport() {
    let mut e = load(
        r#"<div class="c" style="width:300px"><p id="narrow">x</p></div>
<div class="c" style="width:500px"><p id="wide">x</p></div>"#,
        ".c { container-type: inline-size } p { color: red }
         @container (min-width: 400px) { p { color: green } }",
    );
    assert_eq!(color(&mut e, "narrow"), RED, "a 300px container is below 400px");
    assert_eq!(color(&mut e, "wide"), GREEN);
}

#[test]
fn a_named_query_skips_nearer_containers_with_other_names() {
    let mut e = load(
        r#"<div class="outer" style="width:600px"><div class="inner" style="width:200px"><p id="t">x</p></div></div>"#,
        ".outer { container: page / inline-size } .inner { container: card / inline-size }
         p { color: red }
         @container page (width > 500px) { p { color: green } }",
    );
    assert_eq!(color(&mut e, "t"), GREEN, "the query reads the 600px `page`, not the 200px `card`");
}

#[test]
fn an_unnamed_size_query_reads_the_nearest_size_container() {
    // The nearer `container-name` only box is not a size container: a size query skips it.
    let mut e = load(
        r#"<div class="outer" style="width:600px"><div class="named" style="width:200px"><p id="t">x</p></div></div>"#,
        ".outer { container-type: inline-size } .named { container-name: x }
         p { color: red }
         @container (width > 500px) { p { color: green } }",
    );
    assert_eq!(color(&mut e, "t"), GREEN);
}

#[test]
fn a_comma_separated_prelude_matches_when_any_query_does() {
    let mut e = load(
        r#"<div class="c" style="width:50px"><p id="a">x</p></div>
<div class="c" style="width:100px"><p id="b">x</p></div>
<div class="c" style="width:200px"><p id="d">x</p></div>"#,
        ".c { container-type: inline-size } p { color: red }
         @container (width < 75px), (width > 150px) { p { color: green } }",
    );
    assert_eq!(color(&mut e, "a"), GREEN);
    assert_eq!(color(&mut e, "b"), RED);
    assert_eq!(color(&mut e, "d"), GREEN);
}

#[test]
fn nested_container_rules_all_have_to_match() {
    let mut e = load(
        r#"<div class="c" style="width:500px"><p id="t">x</p></div>"#,
        ".c { container-type: inline-size } p { color: red }
         @container (width > 400px) { @container (width < 450px) { p { color: green } } }
         @container (width > 400px) { @container (width < 600px) { p { background: green } } }",
    );
    assert_eq!(color(&mut e, "t"), RED, "500px is not below 450px");
    assert_eq!(
        js(&mut e, "getComputedStyle(document.getElementById('t')).backgroundColor"),
        GREEN
    );
}

#[test]
fn a_query_can_change_the_layout_of_the_container_contents() {
    let mut e = load(
        r#"<div class="card" style="width:600px"><div id="a" class="item">x</div></div>
<div class="card" style="width:300px"><div id="b" class="item">x</div></div>"#,
        ".card { container-type: inline-size } .item { width: 100% }
         @container (min-width: 500px) { .item { width: 50% } }",
    );
    assert_eq!(width(&mut e, "a"), 300.0, "half of the 600px card");
    assert_eq!(width(&mut e, "b"), 300.0, "the whole of the 300px card");
}

#[test]
fn queries_follow_the_container_when_the_viewport_changes() {
    let mut e = load(
        r#"<div class="c"><p id="t">x</p></div>"#,
        ".c { container-type: inline-size; width: 50% } p { color: red }
         @container (min-width: 350px) { p { color: green } }",
    );
    assert_eq!(color(&mut e, "t"), GREEN, "50% of 800px is 400px");
    e.resize(600, 600);
    e.render();
    assert_eq!(color(&mut e, "t"), RED, "50% of 600px is 300px");
}

#[test]
fn container_units_resolve_against_the_query_container() {
    let mut e = load(
        r#"<div class="c" style="width:400px; height:200px"><div id="i" style="width:50cqi; height:25cqb"></div>
<div id="w" style="width:10cqw; height:10cqh"></div>
<div id="m" style="width:10cqmin; height:10cqmax"></div></div>"#,
        ".c { container-type: size }",
    );
    assert_eq!(width(&mut e, "i"), 200.0);
    assert_eq!(height(&mut e, "i"), 50.0);
    assert_eq!(width(&mut e, "w"), 40.0);
    assert_eq!(height(&mut e, "w"), 20.0);
    assert_eq!(width(&mut e, "m"), 20.0, "cqmin is the smaller side");
    assert_eq!(height(&mut e, "m"), 40.0, "cqmax is the larger side");
}

#[test]
fn container_units_inside_calc_and_without_a_container() {
    let mut e = load(
        r#"<div class="c" style="width:300px"><div id="a" style="width:calc(50cqi + 10px)"></div></div>
<div id="b" style="width:10cqi; height:10cqb"></div>"#,
        ".c { container-type: inline-size }",
    );
    assert_eq!(width(&mut e, "a"), 160.0);
    // No query container: the units use the viewport (800 x 600).
    assert_eq!(width(&mut e, "b"), 80.0);
    assert_eq!(height(&mut e, "b"), 60.0);
}

#[test]
fn block_container_units_skip_inline_size_containers() {
    // `cqb` needs a `size` container; the inline-size one in between does not count.
    let mut e = load(
        r#"<div class="s" style="width:500px; height:300px"><div class="i" style="width:200px"><div id="t" style="width:10cqi; height:10cqb"></div></div></div>"#,
        ".s { container-type: size } .i { container-type: inline-size }",
    );
    assert_eq!(width(&mut e, "t"), 20.0, "cqi reads the nearer inline-size container");
    assert_eq!(height(&mut e, "t"), 30.0, "cqb reads the size container's 300px");
}

#[test]
fn vmin_and_vmax_use_the_smaller_and_larger_viewport_side() {
    let mut e = load(r#"<div id="t" style="width:10vmin; height:10vmax"></div>"#, "");
    assert_eq!(width(&mut e, "t"), 60.0);
    assert_eq!(height(&mut e, "t"), 80.0);
}

#[test]
fn size_containment_sizes_the_box_as_if_empty() {
    let mut e = load(
        r#"<div id="a" style="contain:size"><div style="height:100px"></div></div>
<div id="b" style="contain:size; contain-intrinsic-size: 10px 120px"><div style="height:100px"></div></div>
<div id="c" style="contain:strict; min-height:30px">text</div>
<div id="d"><div style="height:100px"></div></div>"#,
        "",
    );
    assert_eq!(height(&mut e, "a"), 0.0);
    assert_eq!(height(&mut e, "b"), 120.0, "contain-intrinsic-size stands in for the contents");
    assert_eq!(height(&mut e, "c"), 30.0);
    assert_eq!(height(&mut e, "d"), 100.0, "no containment: the contents count");
}

#[test]
fn a_size_container_does_not_grow_with_its_contents() {
    let mut e = load(
        r#"<div id="c" style="container-type:size; width:100px; aspect-ratio:1"><div style="height:400px"></div></div>"#,
        "",
    );
    assert_eq!(height(&mut e, "c"), 100.0, "the aspect ratio decides, not the 400px child");
}

#[test]
fn inline_size_containment_ignores_the_contents_when_shrinking_to_fit() {
    let mut e = load(
        r#"<div id="f" style="float:left; container-type:inline-size; padding:5px">a long line of text</div>
<div id="g" style="float:left; clear:left">a long line of text</div>"#,
        "",
    );
    assert_eq!(width(&mut e, "f"), 10.0, "only the padding is left");
    assert!(width(&mut e, "g") > 100.0, "an uncontained float fits its text");
}

#[test]
fn size_containment_does_not_apply_to_plain_inlines_or_tables() {
    let mut e = load(
        r#"<span id="s" style="contain:size">text</span>
<div id="t" style="display:inline-table; contain:size">PASS</div>"#,
        "",
    );
    assert!(width(&mut e, "s") > 10.0);
    assert!(height(&mut e, "t") > 10.0, "tables keep their size");
}

#[test]
fn content_visibility_hidden_skips_the_contents() {
    let mut e = load(
        r#"<div id="h" style="content-visibility:hidden"><div id="kid" style="height:100px">x</div></div>
<div id="hs" style="content-visibility:hidden; contain-intrinsic-size: auto 40px"><div style="height:100px"></div></div>
<div id="a" style="content-visibility:auto"><div style="height:100px"></div></div>"#,
        "",
    );
    assert_eq!(height(&mut e, "h"), 0.0);
    assert_eq!(height(&mut e, "hs"), 40.0);
    assert_eq!(height(&mut e, "a"), 100.0, "`auto` content on screen is rendered as usual");
}

#[test]
fn content_visibility_hidden_does_not_hide_an_inline() {
    let mut e = load(r#"<p><span id="s" style="content-visibility:hidden">visible text</span></p>"#, "");
    assert!(width(&mut e, "s") > 20.0);
}

/// RGBA of the framebuffer at CSS pixel (x, y) (scale factor 1).
fn pixel(engine: &NirvanaEngine, x: usize, y: usize) -> [u8; 4] {
    let px = engine.pixels();
    let i = (y * 800 + x) * 4;
    [px[i], px[i + 1], px[i + 2], px[i + 3]]
}

#[test]
fn paint_containment_clips_overflowing_contents() {
    let body = r#"<div style="width:100px; height:100px; CONTAIN"><div style="width:300px; height:100px; background:rgb(255,0,0)"></div></div>"#;
    let mut clipped = load(&body.replace("CONTAIN", "contain:paint"), "");
    clipped.render();
    assert_eq!(&pixel(&clipped, 200, 50)[..3], &[255, 255, 255], "contain: paint clips at the padding box");
    assert_eq!(&pixel(&clipped, 50, 50)[..3], &[255, 0, 0]);

    let mut hidden = load(&body.replace("CONTAIN", "content-visibility:auto"), "");
    hidden.render();
    assert_eq!(&pixel(&hidden, 200, 50)[..3], &[255, 255, 255], "content-visibility implies paint containment");

    let mut open = load(&body.replace("CONTAIN", ""), "");
    open.render();
    assert_eq!(&pixel(&open, 200, 50)[..3], &[255, 0, 0], "without containment the child overflows");
}

#[test]
fn container_units_in_a_gradient_follow_the_container() {
    let mut e = load(
        r#"<div style="container-type:size; width:400px; height:300px"><div id="g" style="width:100px; height:100px; background:linear-gradient(rgb(0,128,0) 5cqw, rgb(0,0,255) 10cqh)"></div></div>"#,
        "",
    );
    e.render();
    // 5cqw = 20px of solid green, 10cqh = 30px where blue begins.
    let top = pixel(&e, 50, 10);
    let bottom = pixel(&e, 50, 60);
    assert_eq!(&top[..3], &[0, 128, 0]);
    assert_eq!(&bottom[..3], &[0, 0, 255]);
}
