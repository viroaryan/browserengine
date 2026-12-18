//! Which element's background colours the page (CSS Backgrounds 3 §2.11.2), and inline
//! style set from scripts as a whole (`el.style = …`, `el.style.cssText`).

use nirvana_core::color::Rgba;
use nirvana_engine::NirvanaEngine;

fn page(html: &str) -> NirvanaEngine {
    let mut e = NirvanaEngine::new(800, 600);
    e.load_html(html, None);
    e.render();
    e
}

fn canvas(html: &str) -> Rgba {
    page(html).canvas_background()
}

#[test]
fn the_body_colours_the_page() {
    assert_eq!(canvas("<style>body{background:rgb(0,128,0)}</style><body></body>"), Rgba::new(0, 128, 0, 255));
}

#[test]
fn a_body_or_page_with_no_box_colours_nothing() {
    assert_eq!(canvas("<style>body{background:red;display:none}</style><body></body>"), Rgba::WHITE);
    assert_eq!(canvas("<style>body{background:red;display:contents}</style><body></body>"), Rgba::WHITE);
    assert_eq!(canvas("<style>html{display:none} body{background:red}</style><body></body>"), Rgba::WHITE);
    assert_eq!(canvas("<style>html{display:none;background:red}</style><body></body>"), Rgba::WHITE);
}

#[test]
fn paint_containment_keeps_the_body_colour_on_the_body() {
    assert_eq!(canvas("<style>html{contain:paint} body{background:red}</style><body>x</body>"), Rgba::WHITE);
    assert_eq!(canvas("<style>body{contain:paint;background:red}</style><body>x</body>"), Rgba::WHITE);
}

#[test]
fn setting_style_to_a_string_sets_the_inline_style() {
    let e = page(r#"<body style="margin:0"><script>document.body.style = "background: rgb(0, 128, 0)";</script></body>"#);
    assert_eq!(e.canvas_background(), Rgba::new(0, 128, 0, 255));
}

#[test]
fn css_text_reads_and_replaces_the_whole_inline_style() {
    let mut e = page(r#"<p id="a" style="color: red">x</p>"#);
    let v = e
        .evaluate_js(
            "var s=document.getElementById('a').style; var before=s.cssText; \
             s.cssText='background: url(data:image/png;base64,AAA); width: 5px'; s.height='3px'; \
             before + ' | ' + s.cssText + ' | ' + s.width + ' | ' + s.color",
        )
        .expect("script runs");
    assert_eq!(
        v.trim_matches('"'),
        "color: red; | background: url(\"data:image/png;base64,AAA\"); width: 5px; height: 3px; | 5px | "
    );
}
