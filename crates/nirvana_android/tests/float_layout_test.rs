//! Floats (CSS 2.1 §9.5): line boxes shorten beside them, they stack, `clear` and
//! `<br clear>` move below them, new formatting contexts avoid them, and they paint above
//! the backgrounds of the blocks they overlap. Also the page fixes found next to them:
//! `<body onload>`, a line holding only `<br>`, and two-value `overflow`.

use nirvana_engine::engine::NirvanaEngine;

fn rgb(engine: &NirvanaEngine, x: u32, y: u32) -> (u8, u8, u8) {
    let (w, _h) = engine.dimensions();
    let p = engine.pixels();
    let i = ((y as usize) * (w as usize) + (x as usize)) * 4;
    (p[i], p[i + 1], p[i + 2])
}

fn render(body: &str) -> NirvanaEngine {
    let html = format!(r#"<html><body style="margin:0">{body}</body></html>"#);
    let mut engine = NirvanaEngine::new(400, 300);
    engine.load_html(&html, None);
    engine.render();
    engine
}

fn num(engine: &mut NirvanaEngine, js: &str) -> f64 {
    let v = engine.evaluate_js(js).expect("script runs");
    v.trim_matches('"').parse::<f64>().unwrap_or_else(|_| panic!("{js} gave {v}"))
}

const GREEN: (u8, u8, u8) = (0, 128, 0);
const BLUE: (u8, u8, u8) = (0, 0, 255);

#[test]
fn floats_with_margins_sit_side_by_side() {
    // Each float takes 20px plus a 16px right margin: the second starts at x = 36.
    let e = render(
        r#"<div style="width:200px">
             <div style="float:left; width:20px; height:20px; margin-right:16px; background:green"></div>
             <div style="float:left; width:20px; height:20px; margin-right:16px; background:blue"></div>
           </div>"#,
    );
    assert_eq!(rgb(&e, 10, 10), GREEN);
    assert_eq!(rgb(&e, 30, 10), (255, 255, 255), "the margin gap stays empty");
    assert_eq!(rgb(&e, 45, 10), BLUE);
}

#[test]
fn floats_that_do_not_fit_drop_to_the_next_free_row() {
    let e = render(
        r#"<div style="width:100px">
             <div style="float:left; width:60px; height:20px; background:green"></div>
             <div style="float:left; width:60px; height:20px; background:blue"></div>
           </div>"#,
    );
    assert_eq!(rgb(&e, 10, 10), GREEN);
    assert_eq!(rgb(&e, 10, 30), BLUE, "the second float moves below the first");
}

#[test]
fn text_lines_wrap_around_a_float_line_by_line() {
    let e = render(
        r#"<div style="width:200px; font-size:20px; line-height:20px">
             <div style="float:left; width:100px; height:40px; background:green"></div>
             <span style="background:blue">aaaa bbbb cccc dddd eeee ffff gggg hhhh iiii jjjj</span>
           </div>"#,
    );
    let row_has_blue = |y: u32, x0: u32, x1: u32| (x0..x1).any(|x| rgb(&e, x, y) == BLUE);
    // Beside the float the text only uses x 100..200; below it, the full width.
    assert_eq!(rgb(&e, 50, 10), GREEN, "text does not paint over the float");
    assert_eq!(rgb(&e, 50, 30), GREEN);
    assert!(row_has_blue(10, 100, 200), "the first line sits beside the float");
    assert!(row_has_blue(50, 0, 60), "a line below the float starts at the left edge");
}

#[test]
fn clear_both_moves_a_block_below_the_floats() {
    let mut e = render(
        r#"<div style="float:left; width:50px; height:70px; background:green"></div>
           <div id="c" style="clear:both; height:10px; background:blue"></div>"#,
    );
    assert_eq!(num(&mut e, "document.getElementById('c').getBoundingClientRect().top"), 70.0);
}

#[test]
fn br_clear_all_moves_the_next_line_below_the_floats() {
    let mut e = render(
        r#"<div style="font-size:10px; line-height:10px">
             <div style="float:left; width:50px; height:60px; background:green"></div>
             first<br clear="all"><span id="s">second</span>
           </div>"#,
    );
    let top = num(&mut e, "document.getElementById('s').getBoundingClientRect().top");
    assert!(top >= 60.0, "the line after the break starts below the float, got {top}");
}

#[test]
fn a_new_formatting_context_sits_beside_a_float() {
    // `overflow:hidden` and `display:flow-root` boxes do not run under the float.
    let mut e = render(
        r#"<div style="width:300px">
             <div style="float:left; width:100px; height:50px; background:green"></div>
             <div id="o" style="overflow:hidden; height:20px; background:blue"></div>
             <div id="f" style="display:flow-root; height:20px; background:blue"></div>
           </div>"#,
    );
    assert_eq!(num(&mut e, "document.getElementById('o').getBoundingClientRect().left"), 100.0);
    assert_eq!(num(&mut e, "document.getElementById('o').getBoundingClientRect().width"), 200.0);
    assert_eq!(num(&mut e, "document.getElementById('f').getBoundingClientRect().left"), 100.0);
}

#[test]
fn a_formatting_context_root_grows_to_hold_its_floats() {
    let mut e = render(
        r#"<div id="r" style="display:flow-root">
             <div style="float:left; width:10px; height:80px"></div>
           </div>"#,
    );
    assert_eq!(num(&mut e, "document.getElementById('r').getBoundingClientRect().height"), 80.0);
}

#[test]
fn a_block_that_runs_under_a_float_does_not_cover_it() {
    let e = render(
        r#"<div style="float:left; width:50px; height:50px; background:green"></div>
           <div style="height:100px; background:red"></div>"#,
    );
    assert_eq!(rgb(&e, 25, 25), GREEN);
}

#[test]
fn a_float_inside_a_positioned_box_paints_above_its_background() {
    let e = render(
        r#"<div style="position:relative; width:200px; height:100px; background:red">
             <div style="float:right; width:50px; height:50px; background:green"></div>
           </div>"#,
    );
    assert_eq!(rgb(&e, 175, 25), GREEN);
}

#[test]
fn absolute_box_with_auto_margins_and_one_inset_uses_zero_margins() {
    // Only `left` is set, so the auto margins resolve to 0 (CSS 2.1 §10.3.7).
    let mut e = render(
        r#"<div style="position:relative; width:300px; height:100px">
             <div id="a" style="position:absolute; left:10px; margin:auto; width:50px; height:50px"></div>
           </div>"#,
    );
    assert_eq!(num(&mut e, "document.getElementById('a').getBoundingClientRect().left"), 10.0);
    assert_eq!(num(&mut e, "document.getElementById('a').getBoundingClientRect().top"), 0.0);
}

#[test]
fn a_line_holding_only_a_br_has_a_line_height() {
    let mut e = render(r#"<div id="d" style="font-size:20px; line-height:30px"><br></div>"#);
    assert_eq!(num(&mut e, "document.getElementById('d').getBoundingClientRect().height"), 30.0);
}

#[test]
fn body_onload_attribute_runs() {
    let mut e = NirvanaEngine::new(400, 300);
    e.load_html(
        r#"<html><body onload="document.getElementById('x').textContent = 'loaded'"><div id="x">no</div></body></html>"#,
        None,
    );
    e.render();
    let v = e.evaluate_js("document.getElementById('x').textContent").unwrap();
    assert!(v.contains("loaded"), "body onload ran: {v}");
}

#[test]
fn setting_document_title_without_a_title_element_creates_one() {
    let mut e = NirvanaEngine::new(400, 300);
    e.load_html("<html><head></head><body></body></html>", None);
    e.render();
    let v = e.evaluate_js("document.title = '  Hello   world '; document.title").unwrap();
    assert!(v.contains("Hello world"), "title reads back collapsed: {v}");
}

#[test]
fn two_value_overflow_keeps_both_axes() {
    // `overflow: clip auto` scrolls vertically, so the box is a formatting context root
    // and holds its float.
    let mut e = render(
        r#"<div id="o" style="overflow: clip auto; width:100px">
             <div style="float:left; width:10px; height:40px"></div>
           </div>"#,
    );
    assert_eq!(num(&mut e, "document.getElementById('o').getBoundingClientRect().height"), 40.0);
    let v = e.evaluate_js("getComputedStyle(document.getElementById('o')).overflowY").unwrap();
    assert!(v.contains("auto"), "overflow-y is auto: {v}");
}

#[test]
fn css_float_set_from_script_floats_the_box() {
    let mut e = render(
        r#"<div style="width:200px"><div id="f" style="width:50px; height:20px"></div><div id="n" style="overflow:hidden; height:20px"></div></div>"#,
    );
    e.evaluate_js("document.getElementById('f').style.cssFloat = 'right'").unwrap();
    e.render();
    assert_eq!(num(&mut e, "document.getElementById('f').getBoundingClientRect().left"), 150.0);
    assert_eq!(num(&mut e, "document.getElementById('n').getBoundingClientRect().top"), 0.0);
    let v = e.evaluate_js("document.getElementById('f').style.cssFloat").unwrap();
    assert!(v.contains("right"), "cssFloat reads back: {v}");
}

#[test]
fn a_float_inside_an_inline_block_stays_inside_it() {
    // The float belongs to the inline-block; the text after the inline-block must not
    // wrap around it, and the inline-block grows to hold it.
    let mut e = render(
        r#"<div style="width:300px; font-size:10px; line-height:10px">
             <span id="ib" style="display:inline-block; width:40px">
               <span style="float:left; width:40px; height:50px"></span>
             </span>
           </div>
           <div id="after" style="height:10px"></div>"#,
    );
    assert!(num(&mut e, "document.getElementById('ib').getBoundingClientRect().height") >= 50.0);
    assert!(num(&mut e, "document.getElementById('after').getBoundingClientRect().top") >= 50.0);
}

#[test]
fn an_rtl_flex_row_starts_at_the_right() {
    let mut e = render(
        r#"<div style="display:flex; direction:rtl; width:300px">
             <div id="a" style="width:50px; height:10px"></div>
             <div id="b" style="width:50px; height:10px"></div>
           </div>"#,
    );
    assert_eq!(num(&mut e, "document.getElementById('a').getBoundingClientRect().left"), 250.0);
    assert_eq!(num(&mut e, "document.getElementById('b').getBoundingClientRect().left"), 200.0);
}

#[test]
fn a_wrapping_row_reverse_fills_lines_in_document_order() {
    // Items 1 and 2 fit on the first line (placed right to left); item 3 wraps.
    let mut e = render(
        r#"<div style="display:flex; flex-flow:row-reverse wrap; width:100px">
             <div id="a" style="width:40px; height:10px"></div>
             <div id="b" style="width:40px; height:10px"></div>
             <div id="c" style="width:40px; height:10px"></div>
           </div>"#,
    );
    assert_eq!(num(&mut e, "document.getElementById('a').getBoundingClientRect().left"), 60.0);
    assert_eq!(num(&mut e, "document.getElementById('b').getBoundingClientRect().left"), 20.0);
    assert_eq!(num(&mut e, "document.getElementById('c').getBoundingClientRect().top"), 10.0);
    assert_eq!(num(&mut e, "document.getElementById('c').getBoundingClientRect().left"), 60.0);
}

#[test]
fn margin_inline_start_follows_direction() {
    let mut e = render(
        r#"<div style="width:200px"><div id="l" style="margin-inline-start:30px; height:5px"></div></div>
           <div style="width:200px; direction:rtl"><div id="r" style="margin-inline-start:30px; height:5px"></div></div>"#,
    );
    assert_eq!(num(&mut e, "document.getElementById('l').getBoundingClientRect().left"), 30.0);
    assert_eq!(num(&mut e, "document.getElementById('r').getBoundingClientRect().left"), 0.0);
    assert_eq!(num(&mut e, "document.getElementById('r').getBoundingClientRect().width"), 170.0);
}

#[test]
fn wrap_reverse_stacks_lines_from_the_bottom_without_reversing_the_row() {
    // `wrap-reverse` alone must not flip the main axis; the first line goes to the cross end.
    let mut e = render(
        r#"<div style="display:flex; flex-flow:row wrap-reverse; width:100px; height:100px">
             <div id="a" style="width:50px; height:50px"></div>
             <div id="b" style="width:50px; height:50px"></div>
             <div id="c" style="width:50px; height:50px"></div>
           </div>"#,
    );
    assert_eq!(num(&mut e, "document.getElementById('a').getBoundingClientRect().left"), 0.0);
    assert_eq!(num(&mut e, "document.getElementById('a').getBoundingClientRect().top"), 50.0);
    assert_eq!(num(&mut e, "document.getElementById('b').getBoundingClientRect().left"), 50.0);
    assert_eq!(num(&mut e, "document.getElementById('c').getBoundingClientRect().top"), 0.0);
}

#[test]
fn class_list_iterates_and_toggle_takes_force() {
    let mut e = render(r#"<div id="d" class="a b c"></div>"#);
    let out = e.evaluate_js(
        "var cl = document.getElementById('d').classList;
         var seen = []; for (var c of cl) seen.push(c);
         cl.toggle('a', true); cl.toggle('z', false); cl.toggle('b', false);
         [seen.join(''), [...cl].join(''), Array.from(cl.entries()).length, cl.value, String(cl),
          cl instanceof DOMTokenList].join('|')",
    ).unwrap();
    assert!(out.contains("abc|ac|2|a c|a c|true"), "classList: {out}");
}
