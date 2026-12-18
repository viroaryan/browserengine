//! `getComputedStyle` resolved values (CSSOM §9): sizes, margins, paddings and insets
//! read back as the pixels layout used, and inline style values read back in their
//! CSSOM serialization.

use nirvana_engine::engine::NirvanaEngine;

fn engine(body: &str) -> NirvanaEngine {
    let html = format!(r#"<!DOCTYPE html><style>body {{ margin: 0 }}</style>{body}"#);
    let mut e = NirvanaEngine::new(800, 600);
    e.load_html(&html, None);
    e.render();
    e
}

fn js(e: &mut NirvanaEngine, expr: &str) -> String {
    e.evaluate_js(expr).expect("script runs")
}

#[test]
fn percentage_and_auto_sizes_resolve_to_used_pixels() {
    let mut e = engine(
        r#"<div style="width: 400px"><div id="k" style="width: 50%; padding: 5%; margin: 0 auto; height: 30px"></div></div>"#,
    );
    let got = js(
        &mut e,
        "var cs = getComputedStyle(document.getElementById('k')); \
         [cs.width, cs.height, cs.paddingLeft, cs.marginLeft, cs.marginRight].join(',')",
    );
    assert_eq!(got, "200px,30px,20px,80px,80px");
}

#[test]
fn border_box_sizing_reports_the_border_box() {
    let mut e = engine(
        r#"<div id="k" style="box-sizing: border-box; width: 100px; padding: 10px; border: 2px solid"></div>"#,
    );
    assert_eq!(js(&mut e, "getComputedStyle(document.getElementById('k')).width"), "100px");
}

#[test]
fn hidden_and_inline_boxes_keep_computed_values() {
    let mut e = engine(
        r#"<div id="h" style="display: none; width: 50%"></div><span id="s">x</span>"#,
    );
    assert_eq!(js(&mut e, "getComputedStyle(document.getElementById('h')).width"), "50%");
    assert_eq!(js(&mut e, "getComputedStyle(document.getElementById('s')).width"), "auto");
}

#[test]
fn relative_insets_mirror_the_opposite_side() {
    let mut e = engine(r#"<div id="k" style="position: relative; bottom: 3px; right: 10%"></div>"#);
    let got = js(
        &mut e,
        "var cs = getComputedStyle(document.getElementById('k')); [cs.top, cs.bottom, cs.left, cs.right].join(',')",
    );
    assert_eq!(got, "-3px,3px,-80px,80px");
}

#[test]
fn absolute_auto_insets_come_from_layout() {
    let mut e = engine(
        r#"<div style="position: relative; width: 300px; height: 200px; padding: 10px">
           <div id="k" style="position: absolute; top: 20px; left: 30px; width: 50px; height: 40px"></div></div>"#,
    );
    let got = js(
        &mut e,
        "var cs = getComputedStyle(document.getElementById('k')); [cs.top, cs.left, cs.bottom, cs.right].join(',')",
    );
    // The containing block is the padding box: 320 x 220.
    assert_eq!(got, "20px,30px,160px,240px");
}

#[test]
fn a_style_change_is_seen_by_the_next_resolved_read() {
    let mut e = engine(r#"<div id="k" style="width: 100px"></div>"#);
    let got = js(
        &mut e,
        "var k = document.getElementById('k'); var a = getComputedStyle(k).width; \
         k.style.width = '25%'; a + ',' + getComputedStyle(k).width",
    );
    assert_eq!(got, "100px,200px");
}

#[test]
fn static_calc_insets_keep_their_percentage() {
    let mut e = engine(r#"<div id="k" style="top: calc(10% - 1px)"></div>"#);
    assert_eq!(js(&mut e, "getComputedStyle(document.getElementById('k')).top"), "calc(10% - 1px)");
}

#[test]
fn inline_style_values_serialize_and_invalid_ones_are_ignored() {
    let mut e = engine(r#"<div id="k"></div>"#);
    let got = js(
        &mut e,
        "var s = document.getElementById('k').style; s.backgroundPosition = '5% .5%'; \
         s.width = '10px'; s.width = 'bogus'; s.margin = '1px 2px'; \
         [s.backgroundPosition, s.width, s.marginLeft, s.margin].join('|')",
    );
    assert_eq!(got, "5% 0.5%|10px|2px|1px 2px");
}

#[test]
fn generated_boxes_resolve_against_their_own_layout() {
    let mut e = engine(
        r#"<style>#t { width: 120px } #t::before { content: ""; display: block; width: 50%; height: 4px }</style><div id="t"></div>"#,
    );
    let got = js(
        &mut e,
        "var t = document.getElementById('t'); \
         [getComputedStyle(t, '::before').width, getComputedStyle(t, ':before').height, \
          getComputedStyle(t, '::after').position, getComputedStyle(t, 'before').width].join(',')",
    );
    assert_eq!(got, "60px,4px,static,120px");
}

#[test]
fn computed_declarations_are_read_only_and_list_every_property() {
    let mut e = engine(r#"<div id="t" style="color: rgb(1, 2, 3)"></div>"#);
    let got = js(
        &mut e,
        "var cs = getComputedStyle(document.getElementById('t')); var err = ''; \
         try { cs.color = 'red'; } catch (x) { err = x.name; } \
         [cs.length > 100, cs.item(0) !== '', cs.getPropertyPriority('color'), err, cs.color, \
          cs.cssText, cs.parentRule === null, cs instanceof CSSStyleDeclaration].join(',')",
    );
    assert_eq!(got, "true,true,,NoModificationAllowedError,rgb(1, 2, 3),,true,true");
}

#[test]
fn invalid_pseudo_arguments_and_detached_elements_have_no_style() {
    let mut e = engine(r#"<div id="t"></div>"#);
    let got = js(
        &mut e,
        "var t = document.getElementById('t'); \
         [getComputedStyle(t, '::nope').length, getComputedStyle(t, ':marker').length, \
          getComputedStyle(t, '::before ').width, getComputedStyle(t, '::highlight( n\\\\61me )').length > 0, \
          getComputedStyle(document.createElement('p')).length, getComputedStyle(t, '::picker(div)').length].join(',')",
    );
    assert_eq!(got, "0,0,,true,0,0");
}

#[test]
fn shorthands_are_rebuilt_from_their_longhands() {
    let mut e = engine(r#"<div id="t" style="margin: 1px 2px 3px 4px"></div>"#);
    assert_eq!(js(&mut e, "getComputedStyle(document.getElementById('t')).margin"), "1px 2px 3px 4px");
}
