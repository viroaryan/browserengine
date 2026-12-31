//! `background-position` per CSS Backgrounds 3: one to four values, edge offsets in any
//! unit, math functions, and invalid values dropped.

use nirvana_css::parser::parse_css;
use nirvana_html::parse_html;
use nirvana_style::compute::compute_styles;
use nirvana_style::values::BackgroundPosition;

fn position(decl: &str) -> BackgroundPosition {
    let dom = parse_html("<div id=t></div>");
    let sheet = parse_css(&format!("#t {{ background-position: 7px 9px; }} #t {{ {decl} }}"));
    let tree = compute_styles(&dom, &[&sheet]);
    let id = dom.nodes().find(|&n| dom.tag_name(n) == Some("div")).unwrap();
    let style = tree.get_style(id).unwrap();
    style.bg.as_ref().map(|b| b.positions[0]).unwrap_or_default()
}

/// (x, y) for a 200 x 100 box and a 20 x 10 image.
fn at(decl: &str) -> (f32, f32) {
    let p = position(decl);
    (p.x.resolve(200.0, 20.0), p.y.resolve(100.0, 10.0))
}

#[test]
fn keywords_and_lengths() {
    assert_eq!(at("background-position: center"), (90.0, 45.0));
    assert_eq!(at("background-position: top"), (90.0, 0.0));
    assert_eq!(at("background-position: right"), (180.0, 45.0));
    assert_eq!(at("background-position: bottom left"), (0.0, 90.0));
    assert_eq!(at("background-position: 10px 50%"), (10.0, 45.0));
    assert_eq!(at("background-position: left 25%"), (0.0, 22.5));
}

#[test]
fn edge_offsets_take_percentages_and_lengths() {
    assert_eq!(at("background-position: right 25% bottom 25%"), (135.0, 67.5));
    assert_eq!(at("background-position: bottom 10px right 20px"), (160.0, 80.0));
    assert_eq!(at("background-position: right 10px top"), (170.0, 0.0));
    assert_eq!(at("background-position: center bottom 5px"), (90.0, 85.0));
}

#[test]
fn math_functions() {
    assert_eq!(at("background-position: calc(50% + 10px) 0"), (100.0, 0.0));
    // min(0%, 100%) depends on the sign of (box - image): bigger image flips it.
    let p = position("background-position: min(0%, 100%) max(0%, 100%)");
    assert_eq!((p.x.resolve(200.0, 20.0), p.y.resolve(100.0, 10.0)), (0.0, 90.0));
    assert_eq!((p.x.resolve(20.0, 200.0), p.y.resolve(10.0, 100.0)), (-180.0, 0.0));
    let r = position("background-position: right min(0%, 10px) top");
    assert_eq!(r.x.resolve(200.0, 20.0), 180.0);
}

#[test]
fn invalid_values_keep_the_earlier_declaration() {
    for bad in [
        "background-position: left right",
        "background-position: top 10px left 5px bottom",
        "background-position: center 10px top",
        "background-position: 10px left",
        "background-position: nonsense",
        "background-position: 1px 2px 3px",
    ] {
        assert_eq!(at(bad), (7.0, 9.0), "{bad}");
    }
}
