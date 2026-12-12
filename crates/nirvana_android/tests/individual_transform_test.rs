//! CSS Transforms 2 individual properties (`translate`, `rotate`, `scale`), the page's
//! CSS transforms on elements inside inline `<svg>`, and `getComputedStyle` for them.

use nirvana_engine::engine::NirvanaEngine;

fn render(html: &str) -> NirvanaEngine {
    let mut engine = NirvanaEngine::new(400, 300);
    engine.load_html(html, None);
    engine.render();
    engine
}

fn px(engine: &NirvanaEngine, x: usize, y: usize) -> [u8; 3] {
    let p = engine.pixels();
    let i = (y * 400 + x) * 4;
    [p[i], p[i + 1], p[i + 2]]
}

fn is_green(c: [u8; 3]) -> bool {
    c[0] < 40 && c[1] > 100 && c[2] < 40
}

fn is_white(c: [u8; 3]) -> bool {
    c.iter().all(|v| *v > 230)
}

const BASE: &str = "<style>body{margin:0} #b{width:100px;height:100px;background:green}</style>";

#[test]
fn translate_property_moves_the_box() {
    let e = render(&format!("{BASE}<div id=b style='translate: 150px 50px'></div>"));
    assert!(is_white(px(&e, 50, 50)), "the box left its place");
    assert!(is_green(px(&e, 200, 100)), "the box is drawn moved: {:?}", px(&e, 200, 100));
}

#[test]
fn translate_property_percentages_use_the_box() {
    // Tailwind v4's `-translate-x-1/2` centring: `left: 50%; translate: -50% 0`.
    let e = render(&format!(
        "{BASE}<div id=b style='position:absolute; left:200px; top:0; translate: -50% 0'></div>"
    ));
    assert!(is_green(px(&e, 155, 50)), "{:?}", px(&e, 155, 50));
    assert!(is_white(px(&e, 255, 50)), "{:?}", px(&e, 255, 50));
}

#[test]
fn scale_property_scales_about_the_centre() {
    let e = render(&format!("{BASE}<div id=b style='margin:100px; scale: 0.5'></div>"));
    // 100x100 at (100,100) scaled to 50x50 about its centre: (125..175).
    assert!(is_green(px(&e, 150, 150)));
    assert!(is_white(px(&e, 110, 110)), "{:?}", px(&e, 110, 110));
}

#[test]
fn rotate_property_turns_the_box() {
    let e = render(
        "<style>body{margin:0}</style><div style='margin:100px;width:200px;height:20px;background:green;rotate:90deg'></div>",
    );
    // A 200x20 bar turned a quarter about its centre (200,110) stands upright.
    assert!(is_green(px(&e, 200, 30)), "{:?}", px(&e, 200, 30));
    assert!(is_white(px(&e, 120, 110)), "{:?}", px(&e, 120, 110));
}

#[test]
fn individual_properties_come_before_transform() {
    // `scale: 2` composes before `transform: translateX(25px)`, so the 25px slide is
    // doubled: the 50x50 box at (50, 50) covers x 75..175 (not 50..150).
    let e = render(&format!(
        "{BASE}<div id=b style='scale: 2; transform: translateX(25px); width:50px; height:50px; margin:50px'></div>"
    ));
    assert!(is_green(px(&e, 165, 75)), "{:?}", px(&e, 165, 75));
    assert!(is_white(px(&e, 60, 75)), "{:?}", px(&e, 60, 75));
}

#[test]
fn rotate_none_and_scale_none_are_identity() {
    let e = render(&format!("{BASE}<div id=b style='rotate: none; scale: none; translate: none'></div>"));
    assert!(is_green(px(&e, 50, 50)));
    assert!(is_white(px(&e, 150, 50)));
}

#[test]
fn computed_style_reports_transform_and_individual_properties() {
    let mut e = render(&format!(
        "{BASE}<div id=b style='transform: translate(10px, 20px); rotate: 45deg; scale: 2 3; translate: 5px'></div>"
    ));
    let t = e.evaluate_js("getComputedStyle(document.getElementById('b')).transform").unwrap();
    assert!(t.starts_with("matrix("), "{t}");
    let r = e.evaluate_js("getComputedStyle(document.getElementById('b')).rotate").unwrap();
    assert_eq!(r, "45deg");
    let s = e.evaluate_js("getComputedStyle(document.getElementById('b')).scale").unwrap();
    assert_eq!(s, "2 3");
    let tr = e.evaluate_js("getComputedStyle(document.getElementById('b')).translate").unwrap();
    assert_eq!(tr, "5px");
    let none = e.evaluate_js("getComputedStyle(document.body).transform").unwrap();
    assert_eq!(none, "none");
}

#[test]
fn computed_transform_of_a_plain_translate_is_a_matrix() {
    let mut e = render(&format!("{BASE}<div id=b style='transform: translate3d(-120px, 0, 0)'></div>"));
    let t = e.evaluate_js("getComputedStyle(document.getElementById('b')).transform").unwrap();
    assert_eq!(t, "matrix(1, 0, 0, 1, -120, 0)");
}

#[test]
fn css_transform_rotates_an_inline_svg_element_about_its_fill_box() {
    // An accordion chevron flipped with `transform: rotate(180deg)` about its own centre.
    let html = r#"<style>body{margin:0}
      .open rect { transform: rotate(180deg); transform-box: fill-box; transform-origin: center; }
    </style>
    <svg class=open width=200 height=200>
      <rect x=0 y=0 width=200 height=100 fill=green />
    </svg>"#;
    let e = render(html);
    // The top half flips about its own centre: it stays in the top half.
    assert!(is_green(px(&e, 100, 50)), "{:?}", px(&e, 100, 50));
    assert!(is_white(px(&e, 100, 150)), "{:?}", px(&e, 100, 150));
}

#[test]
fn css_transform_on_svg_defaults_to_the_view_box_origin() {
    // Without transform-box / transform-origin, SVG elements turn about (0, 0).
    let html = r#"<style>body{margin:0} rect.t { transform: rotate(90deg) }</style>
    <svg width=200 height=200><rect class=t x=0 y=-100 width=100 height=100 fill=green /></svg>"#;
    let e = render(html);
    assert!(is_green(px(&e, 50, 50)), "{:?}", px(&e, 50, 50));
}

#[test]
fn css_transform_beats_the_transform_attribute() {
    let html = r#"<style>body{margin:0} rect { transform: translate(100px, 0) }</style>
    <svg width=200 height=200><rect width=50 height=50 fill=green transform="translate(0 120)" /></svg>"#;
    let e = render(html);
    assert!(is_green(px(&e, 125, 25)), "{:?}", px(&e, 125, 25));
    assert!(is_white(px(&e, 25, 145)), "{:?}", px(&e, 25, 145));
}

#[test]
fn page_css_stroke_width_reaches_inline_svg() {
    let html = r#"<style>body{margin:0} line { stroke: green; stroke-width: 20 }</style>
    <svg width=200 height=200><line x1=0 y1=100 x2=200 y2=100 stroke=red stroke-width=1 /></svg>"#;
    let e = render(html);
    assert!(is_green(px(&e, 100, 92)), "{:?}", px(&e, 100, 92));
    assert!(is_green(px(&e, 100, 108)), "{:?}", px(&e, 100, 108));
}

#[test]
fn computed_transform_box_and_origin_for_svg_elements() {
    let mut e = render(r#"<svg width=100 height=100><rect id=r width=10 height=10 /></svg>"#);
    assert_eq!(e.evaluate_js("getComputedStyle(document.getElementById('r')).transformBox").unwrap(), "view-box");
    assert_eq!(e.evaluate_js("getComputedStyle(document.getElementById('r')).transformOrigin").unwrap(), "0px 0px");
    assert_eq!(e.evaluate_js("getComputedStyle(document.body).transformBox").unwrap(), "border-box");
}

#[test]
fn tailwind_v4_translate_with_variables_and_calc() {
    // Tailwind v4: `-translate-x-1/2` sets a variable to a calc() of a percentage and
    // `translate: var(--tw-translate-x) var(--tw-translate-y)`.
    let html = r#"<style>body{margin:0}
      @property --tw-translate-y { syntax: "*"; inherits: false; initial-value: 0; }
      .center { position:absolute; left:200px; top:0; width:100px; height:100px; background:green;
        --tw-translate-x: calc(calc(1/2 * 100%) * -1);
        translate: var(--tw-translate-x) var(--tw-translate-y); }
    </style><div class=center></div>"#;
    let e = render(html);
    assert!(is_green(px(&e, 155, 50)), "{:?}", px(&e, 155, 50));
    assert!(is_white(px(&e, 260, 50)), "{:?}", px(&e, 260, 50));
}
