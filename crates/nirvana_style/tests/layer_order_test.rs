//! Cascade layer order (CSS Cascade 5 §6.4.2): a layer's own rules beat the layers
//! nested in it, sibling layers rank by first appearance, unlayered rules beat all.

use nirvana_css::parser::parse_css;
use nirvana_style::compute::compute_styles;

fn color(css: &str) -> String {
    let dom = nirvana_html::parse_html("<p id=t>x</p>");
    let sheet = parse_css(css);
    let tree = compute_styles(&dom, &[&sheet]);
    let n = dom.nodes().find(|&n| dom.get_attribute(n, "id") == Some("t")).unwrap();
    let c = tree.get_style(n).unwrap().color;
    format!("{},{},{}", c.r, c.g, c.b)
}

const GREEN: &str = "0,128,0";

#[test]
fn a_layers_own_rules_beat_its_sub_layers() {
    assert_eq!(color("@layer { p { color: green } @layer { p { color: red } } }"), GREEN);
    assert_eq!(color("@layer A { p { color: green } @layer A { p { color: red } } }"), GREEN);
    assert_eq!(color("@layer A { @layer B { p { color: red } } p { color: green } }"), GREEN);
}

#[test]
fn statements_fix_the_order_before_the_blocks() {
    let css = "@layer A.B, B, A.A; @layer A { @layer A { p { color: red } } @layer B { p { color: red } } } @layer B { p { color: green } }";
    assert_eq!(color(css), GREEN);
    assert_eq!(color("@layer B, A; @layer A { p { color: green } } @layer B { p { color: red } }"), GREEN);
}

#[test]
fn unlayered_rules_beat_layers_and_important_flips_it() {
    assert_eq!(color("p { color: green } @layer A { p { color: red } }"), GREEN);
    assert_eq!(color("p { color: red !important } @layer A { p { color: green !important } }"), GREEN);
    assert_eq!(
        color("@layer A { p { color: green !important } @layer B { p { color: red !important } } }"),
        "255,0,0",
        "an important rule in a sub-layer beats its parent's"
    );
}

#[test]
fn revert_rolls_back_to_the_user_agent_style() {
    let dom = nirvana_html::parse_html("<h1 id=h>x</h1>");
    let sheet = parse_css("h1 { display: inline; font-weight: 100 } #h { display: revert; font-weight: revert }");
    let tree = compute_styles(&dom, &[&sheet]);
    let n = dom.nodes().find(|&n| dom.get_attribute(n, "id") == Some("h")).unwrap();
    let st = tree.get_style(n).unwrap();
    assert_eq!(st.display, nirvana_style::values::Display::Block);
    assert_eq!(st.font_weight, 700);
}

#[test]
fn revert_layer_and_revert_rule_roll_back_one_step() {
    assert_eq!(color("@layer A { p { color: green } } @layer B { p { color: red } p { color: revert-layer } }"), GREEN);
    assert_eq!(color("p { color: green } p { color: revert-rule }"), GREEN);
    // Each `revert-rule` steps back one declaration: the second lands on the first,
    // which steps back to red.
    assert_eq!(color("p { color: green } p { color: red } p { color: revert-rule } p { color: revert-rule }"), "255,0,0");
}
