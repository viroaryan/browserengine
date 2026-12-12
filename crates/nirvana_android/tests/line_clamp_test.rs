//! `line-clamp` and `-webkit-line-clamp` (CSS Overflow 4 §5), the `lh` unit, and text
//! next to an absolutely positioned child.

use nirvana_engine::engine::NirvanaEngine;

fn height(engine: &mut NirvanaEngine, id: &str) -> f32 {
    engine
        .evaluate_js(&format!("String(document.getElementById('{id}').getBoundingClientRect().height)"))
        .expect("script runs")
        .parse::<f32>()
        .expect("number")
}

fn load(body: &str) -> NirvanaEngine {
    let html = format!(
        r#"<html><head><style>.t {{ font: 16px / 32px serif; white-space: pre; }}</style></head><body style="margin:0">{body}</body></html>"#
    );
    let mut engine = NirvanaEngine::new(800, 600);
    engine.load_html(&html, None);
    engine.render();
    engine
}

const FIVE: &str = "Line 1\nLine 2\nLine 3\nLine 4\nLine 5";

#[test]
fn the_prefixed_clamp_needs_a_vertical_webkit_box() {
    let mut e = load(&format!(
        r#"<div id="a" class="t" style="-webkit-line-clamp:2">{FIVE}</div>
<div id="b" class="t" style="display:-webkit-box;-webkit-line-clamp:2">{FIVE}</div>
<div id="c" class="t" style="display:-webkit-box;-webkit-box-orient:vertical;-webkit-line-clamp:2;overflow:hidden">{FIVE}</div>"#
    ));
    assert_eq!(height(&mut e, "a"), 160.0, "no -webkit-box: nothing is clamped");
    assert_eq!(height(&mut e, "c"), 64.0, "vertical -webkit-box keeps two lines");
    // A horizontal box is a flex row: its one anonymous item holds all five lines.
    assert_eq!(height(&mut e, "b"), 160.0);
}

#[test]
fn the_standard_clamp_needs_no_webkit_box() {
    let mut e = load(&format!(r#"<div id="a" class="t" style="line-clamp:3">{FIVE}</div>"#));
    assert_eq!(height(&mut e, "a"), 96.0);
}

#[test]
fn the_prefixed_value_wins_inside_a_webkit_box() {
    let mut e = load(&format!(
        r#"<div id="a" class="t" style="line-clamp:2;display:-webkit-box;-webkit-box-orient:vertical;-webkit-line-clamp:4">{FIVE}</div>"#
    ));
    assert_eq!(height(&mut e, "a"), 128.0);
}

#[test]
fn lines_inside_an_independent_formatting_context_do_not_count() {
    // The `overflow: auto` child is one solid piece: its two lines are not counted, so the
    // third counted line is "Line 5" and the block ends there.
    let mut e = load(
        r#"<div id="a" class="t" style="line-clamp:3">Line 1
Line 2<div style="overflow:auto">Line 3
Line 4</div>Line 5
Line 6</div>"#,
    );
    assert_eq!(height(&mut e, "a"), 160.0);
}

#[test]
fn lines_in_nested_blocks_count_and_the_rest_is_hidden() {
    let mut e = load(&format!(
        r#"<div id="a" class="t" style="line-clamp:4"><div id="inner">{FIVE}</div><div id="after">After</div></div>"#
    ));
    assert_eq!(height(&mut e, "a"), 128.0);
    assert_eq!(height(&mut e, "inner"), 128.0, "the nested block ends at the clamp point");
}

#[test]
fn a_block_that_fits_keeps_its_height() {
    let mut e = load(r#"<div id="a" class="t" style="line-clamp:4">Line 1
Line 2</div>"#);
    assert_eq!(height(&mut e, "a"), 64.0);
}

#[test]
fn auto_clamps_at_the_max_height() {
    let mut e = load(&format!(r#"<div id="a" class="t" style="line-clamp:auto;max-height:100px">{FIVE}</div>"#));
    assert_eq!(height(&mut e, "a"), 96.0, "three 32px lines fit in 100px");
}

#[test]
fn lh_is_the_element_line_height() {
    let mut e = load(r#"<div id="a" class="t" style="height:2lh"></div><div id="b" style="font-size:10px;line-height:3;height:1lh"></div><div id="c" style="font:20px/normal serif;height:1lh"></div>"#);
    assert_eq!(height(&mut e, "a"), 64.0);
    assert_eq!(height(&mut e, "b"), 30.0);
    assert_eq!(height(&mut e, "c"), 24.0);
}

#[test]
fn auto_with_lh_max_height() {
    let mut e = load(&format!(r#"<div id="a" class="t" style="line-clamp:auto;max-height:4lh">{FIVE}</div>"#));
    assert_eq!(height(&mut e, "a"), 128.0);
}

#[test]
fn text_after_an_absolute_child_keeps_its_style() {
    // The absolute box takes no part in the flow, so the text is still one block of
    // preformatted lines (it used to collapse into one line in the default font).
    let mut e = load(
        r#"<div id="a" class="t" style="position:relative"><div style="position:absolute;top:0;left:0;width:20px;height:20px"></div>Line 1
Line 2
Line 3</div>"#,
    );
    assert_eq!(height(&mut e, "a"), 96.0);
}
