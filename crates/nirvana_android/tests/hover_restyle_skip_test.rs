//! A tap moves `:hover`. When no selector depends on it for the elements whose state
//! flips, the engine keeps the styles and layout it has (no restyle); otherwise the tap
//! still restyles and the page shows the `:hover` rules.

use nirvana_engine::engine::NirvanaEngine;

const W: u32 = 400;
const H: u32 = 400;

fn px(engine: &NirvanaEngine, x: u32, y: u32) -> [u8; 3] {
    let i = ((y * W + x) * 4) as usize;
    let p = engine.pixels();
    [p[i], p[i + 1], p[i + 2]]
}

fn green(p: [u8; 3]) -> bool {
    p[1] > 150 && p[0] < 80 && p[2] < 80
}

fn red(p: [u8; 3]) -> bool {
    p[0] > 180 && p[1] < 80 && p[2] < 80
}

fn page(css: &str, body: &str) -> NirvanaEngine {
    let mut engine = NirvanaEngine::new(W, H);
    engine.load_html(
        &format!("<!DOCTYPE html><html><head><style>html, body {{ margin: 0; }} div {{ height: 50px; }} {css}</style></head><body>{body}</body></html>"),
        None,
    );
    engine.render();
    engine
}

#[test]
fn tapping_outside_every_hover_rule_keeps_styles_and_layout() {
    let mut e = page(
        "a { display: block; height: 50px; background: rgb(0, 0, 200); } a:hover { background: rgb(0, 200, 0); }",
        r#"<a href="x">link</a><div id="p1">one</div><div id="p2">two</div>"#,
    );
    let version = e.dom().map(|d| d.version());
    e.handle_click(50.0, 75.0);
    e.render();
    e.handle_click(50.0, 125.0);
    e.render();
    let m = e.frame_metrics();
    assert!(m.style_reused && m.layout_reused, "a tap that only moves :hover between plain divs restyled");
    assert_eq!(e.dom().map(|d| d.version()), version, "the :hover move changed the DOM version, which restyles");
    // The link's rule still works.
    e.handle_click(50.0, 25.0);
    assert!(green(px(&e, 200, 25)), "a:hover must apply to the tapped link");
    e.handle_click(50.0, 125.0);
    assert!(!green(px(&e, 200, 25)), "and stop when another element is tapped");
}

#[test]
fn hover_on_an_ancestor_compound_still_restyles_its_descendants() {
    let mut e = page(
        ".card .title { background: rgb(0, 0, 200); } .card:hover .title { background: rgb(0, 200, 0); }",
        r#"<section class="card"><div class="title">t</div><div class="body">b</div></section><div>out</div>"#,
    );
    e.handle_click(50.0, 75.0); // the card's body: the card is hovered
    assert!(green(px(&e, 200, 25)), "hovering the card must restyle its title");
    e.handle_click(50.0, 125.0);
    assert!(!green(px(&e, 200, 25)));
}

#[test]
fn hover_in_a_sibling_compound_still_restyles_the_sibling() {
    let mut e = page(
        ".b { background: rgb(0, 0, 200); } .a:hover + .b { background: rgb(0, 200, 0); }",
        r#"<div class="a">a</div><div class="b">b</div><div>out</div>"#,
    );
    e.handle_click(50.0, 25.0);
    assert!(green(px(&e, 200, 75)), ".a:hover + .b must apply");
    e.handle_click(50.0, 125.0);
    assert!(!green(px(&e, 200, 75)));
}

#[test]
fn hover_inside_not_is_never_skipped() {
    let mut e = page(
        ".x { background: rgb(0, 200, 0); } .x:not(:hover) { background: rgb(220, 20, 20); }",
        r#"<div class="x">x</div><div class="y">y</div>"#,
    );
    assert!(red(px(&e, 200, 25)));
    e.handle_click(50.0, 25.0);
    assert!(green(px(&e, 200, 25)), ":not(:hover) must stop matching once .x is hovered");
    e.handle_click(50.0, 75.0);
    assert!(red(px(&e, 200, 25)));
}

#[test]
fn hover_with_a_pseudo_element_still_restyles() {
    let mut e = page(
        r#".p::before { content: ""; display: block; height: 50px; background: rgb(0, 0, 200); } .p:hover::before { background: rgb(0, 200, 0); }"#,
        r#"<div class="p"></div><div>out</div><div>more</div>"#,
    );
    e.handle_click(50.0, 25.0);
    assert!(green(px(&e, 200, 25)), ":hover::before must apply");
    e.handle_click(50.0, 125.0);
    assert!(!green(px(&e, 200, 25)));
}
