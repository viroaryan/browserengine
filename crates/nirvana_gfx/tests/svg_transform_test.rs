//! SVG transforms (attribute syntax, CSS `transform`, `transform-origin`,
//! `transform-box`), `<pattern>` fills, dashed strokes and `preserveAspectRatio`.

use nirvana_gfx::decode_image;
use nirvana_gfx::image::DecodedImage;

fn img(body: &str) -> DecodedImage {
    let svg = format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="200">{body}</svg>"#);
    decode_image(svg.as_bytes()).expect("svg decodes")
}

fn px(img: &DecodedImage, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * img.width + x) * 4) as usize;
    [img.rgba_pixels[i], img.rgba_pixels[i + 1], img.rgba_pixels[i + 2], img.rgba_pixels[i + 3]]
}

fn green(c: [u8; 4]) -> bool {
    c[3] > 200 && c[0] < 40 && c[1] > 100 && c[2] < 40
}

fn empty(c: [u8; 4]) -> bool {
    c[3] < 20
}

#[test]
fn comma_separated_transform_list() {
    let i = img(r#"<rect width="50" height="50" fill="green" transform="translate(100 0),translate(0 100)"/>"#);
    assert!(green(px(&i, 125, 125)), "{:?}", px(&i, 125, 125));
    assert!(empty(px(&i, 25, 25)));
}

#[test]
fn skew_x_and_skew_y() {
    // skewX(45) moves a point right by its y.
    let i = img(r#"<rect y="100" width="20" height="20" fill="green" transform="skewX(45)"/>"#);
    assert!(green(px(&i, 112, 110)), "{:?}", px(&i, 112, 110));
    assert!(empty(px(&i, 10, 110)));
    let j = img(r#"<rect x="100" width="20" height="20" fill="green" transform="skewY(45)"/>"#);
    assert!(green(px(&j, 110, 112)), "{:?}", px(&j, 110, 112));
}

#[test]
fn invalid_transform_lists_are_ignored_whole() {
    for t in ["rotate(90 20)", "rotate(90,)", "skewX(45deg)", "translate(10px)", "scale(2) bogus(1)", "rotate(90,30%,20%,40%)"] {
        let i = img(&format!(r#"<rect width="50" height="50" fill="green" transform="{t}"/>"#));
        assert!(green(px(&i, 25, 25)), "{t} should leave the rect in place: {:?}", px(&i, 25, 25));
    }
}

#[test]
fn numbers_with_exponents_and_packed_signs() {
    let i = img(r#"<rect width="50" height="50" fill="green" transform="translate(5.0e1-5e-1)"/>"#);
    // 50, -0.5
    assert!(green(px(&i, 75, 25)), "{:?}", px(&i, 75, 25));
}

#[test]
fn transform_origin_attribute() {
    // A 100x100 square turned 90deg about (100, 0) lands at x 0..100... about its corner.
    let i = img(r#"<rect x="100" width="100" height="100" fill="green" transform="rotate(90)" transform-origin="100px 0"/>"#);
    assert!(green(px(&i, 50, 50)), "{:?}", px(&i, 50, 50));
    assert!(empty(px(&i, 150, 50)), "{:?}", px(&i, 150, 50));
}

#[test]
fn invalid_transform_origin_falls_back_to_zero() {
    let i = img(r#"<rect y="-100" width="100" height="100" fill="green" transform="rotate(90)" transform-origin="top 100%"/>"#);
    // About (0, 0): the square above the origin swings to x -100..0? No: (0,-100)..(100,0)
    // turned a quarter clockwise covers x 0..100, y 0..100.
    assert!(green(px(&i, 50, 50)), "{:?}", px(&i, 50, 50));
}

#[test]
fn css_transform_in_style_sheet_beats_the_attribute() {
    let i = img(r#"<style>rect.t { transform: rotate(90deg) }</style>
        <rect class="t" y="-100" width="100" height="100" fill="green" transform="translate(150 150)"/>"#);
    assert!(green(px(&i, 50, 50)), "{:?}", px(&i, 50, 50));
    assert!(empty(px(&i, 175, 175)));
}

#[test]
fn style_attribute_transform_with_fill_box_origin() {
    let i = img(r#"<rect x="50" y="50" width="100" height="40" fill="green"
        style="transform: rotate(90deg); transform-box: fill-box; transform-origin: 50% 50%"/>"#);
    // Turned about its own centre (100, 70): now x 80..120, y 20..120.
    assert!(green(px(&i, 100, 30)), "{:?}", px(&i, 100, 30));
    assert!(empty(px(&i, 60, 70)), "{:?}", px(&i, 60, 70));
}

#[test]
fn group_fill_box_unions_its_children() {
    let i = img(r#"<g style="transform: scale(0.5); transform-box: fill-box; transform-origin: center">
        <rect x="0" y="0" width="100" height="100" fill="green"/>
        <rect x="100" y="100" width="100" height="100" fill="green"/></g>"#);
    // The group's box is 0..200; halved about (100, 100): 50..150.
    assert!(green(px(&i, 60, 60)), "{:?}", px(&i, 60, 60));
    assert!(empty(px(&i, 20, 20)), "{:?}", px(&i, 20, 20));
}

#[test]
fn pattern_fill_tiles_its_content() {
    let i = img(r#"<defs><pattern id="p" patternUnits="userSpaceOnUse" width="20" height="20">
        <rect width="10" height="20" fill="green"/></pattern></defs>
        <rect width="200" height="200" fill="url(#p)"/>"#);
    assert!(green(px(&i, 5, 5)), "{:?}", px(&i, 5, 5));
    assert!(empty(px(&i, 15, 5)), "{:?}", px(&i, 15, 5));
    assert!(green(px(&i, 125, 105)), "tiles repeat: {:?}", px(&i, 125, 105));
    assert!(empty(px(&i, 135, 105)));
}

#[test]
fn pattern_in_object_bounding_box_units_with_transform() {
    let i = img(r#"<defs><pattern id="p" width="0.5" height="1">
        <rect width="12.5" height="100" fill="green"/></pattern></defs>
        <rect width="50" height="100" fill="url(#p)" transform="matrix(2 0 0 1 0 0)"/>"#);
    // Tile 25x100 user units (half of the 50-wide box), half of it green,
    // stretched x2: green 0..25, clear 25..50, green 50..75, clear 75..100.
    assert!(green(px(&i, 12, 50)), "{:?}", px(&i, 12, 50));
    assert!(empty(px(&i, 37, 50)), "{:?}", px(&i, 37, 50));
    assert!(green(px(&i, 62, 50)), "{:?}", px(&i, 62, 50));
    assert!(empty(px(&i, 87, 50)), "{:?}", px(&i, 87, 50));
    assert!(empty(px(&i, 125, 50)), "outside the rect");
}

#[test]
fn zero_sized_pattern_paints_nothing() {
    let i = img(r#"<defs><pattern id="p" width="0" height="1"><rect width="1" height="1" fill="red"/></pattern></defs>
        <rect width="100" height="100" fill="url(#p)"/>"#);
    assert!(empty(px(&i, 50, 50)));
}

#[test]
fn stroke_dasharray_leaves_gaps() {
    let i = img(r#"<line x1="0" y1="10" x2="200" y2="10" stroke="green" stroke-width="10" stroke-dasharray="20 20"/>"#);
    assert!(green(px(&i, 10, 10)), "{:?}", px(&i, 10, 10));
    assert!(empty(px(&i, 30, 10)), "{:?}", px(&i, 30, 10));
    assert!(green(px(&i, 50, 10)));
    // An odd list repeats; a negative entry makes the whole list invalid (solid).
    let j = img(r#"<line x1="0" y1="10" x2="200" y2="10" stroke="green" stroke-width="10" stroke-dasharray="20 -5"/>"#);
    assert!(green(px(&j, 30, 10)));
}

#[test]
fn stroke_dashoffset_shifts_the_dashes() {
    let i = img(r#"<line x1="0" y1="10" x2="200" y2="10" stroke="green" stroke-width="10" stroke-dasharray="20 20" stroke-dashoffset="20"/>"#);
    assert!(empty(px(&i, 10, 10)), "{:?}", px(&i, 10, 10));
    assert!(green(px(&i, 30, 10)), "{:?}", px(&i, 30, 10));
}

#[test]
fn preserve_aspect_ratio_alignment_and_slice() {
    let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="100" viewBox="0 0 100 100" preserveAspectRatio="xMinYMin meet">
        <rect width="100" height="100" fill="green"/></svg>"#;
    let i = decode_image(svg.as_bytes()).unwrap();
    assert!(green(px(&i, 50, 50)));
    assert!(empty(px(&i, 150, 50)), "xMin keeps it on the left: {:?}", px(&i, 150, 50));
    let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="100" viewBox="0 0 100 100" preserveAspectRatio="xMidYMid slice">
        <rect width="100" height="100" fill="green"/></svg>"#;
    let i = decode_image(svg.as_bytes()).unwrap();
    assert!(green(px(&i, 190, 50)), "slice covers the viewport: {:?}", px(&i, 190, 50));
}
