//! Table parts outside a table get an anonymous table (CSS 2.1 §17.2.1), HTML table
//! attributes map to CSS (HTML §15.3.8), and `style.disabled` turns a sheet off.

use nirvana_engine::engine::NirvanaEngine;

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

fn rect(engine: &mut NirvanaEngine, id: &str, side: &str) -> f64 {
    num(engine, &format!("document.getElementById('{id}').getBoundingClientRect().{side}"))
}

#[test]
fn loose_table_cells_sit_side_by_side() {
    let mut e = render(
        r#"<div>
             <span id="a" style="display:table-cell;width:50px;height:20px"></span>
             <span id="b" style="display:table-cell;width:50px;height:20px"></span>
           </div>"#,
    );
    let ay = rect(&mut e, "a", "top");
    let by = rect(&mut e, "b", "top");
    let ax = rect(&mut e, "a", "left");
    let bx = rect(&mut e, "b", "left");
    assert!((ay - by).abs() < 0.5, "cells should share a row: {ay} vs {by}");
    assert!((bx - ax - 50.0).abs() < 1.5, "second cell should follow the first: {ax} then {bx}");
}

#[test]
fn a_disabled_style_sheet_stops_applying() {
    let mut e = render(
        r#"<style id="s">#box { width: 300px }</style>
           <div id="box" style="height:10px"></div>
           <script>document.getElementById('s').disabled = true;</script>"#,
    );
    e.render();
    let w = rect(&mut e, "box", "width");
    assert!((w - 400.0).abs() < 1.5, "box should fill the page once the sheet is off, got {w}");
    let flag = e.evaluate_js("String(document.getElementById('s').disabled)").expect("runs");
    assert!(flag.contains("true"), "disabled should read back true, got {flag}");
}

#[test]
fn the_table_width_attribute_sets_its_width() {
    let mut e = render(r#"<table id="t" width="200"><tr><td>x</td></tr></table>"#);
    let w = rect(&mut e, "t", "width");
    assert!((w - 200.0).abs() < 1.5, "table should be 200px wide, got {w}");
}

#[test]
fn a_percent_width_attribute_uses_the_container() {
    let mut e = render(r#"<table id="t" width="50%"><tr><td>x</td></tr></table>"#);
    let w = rect(&mut e, "t", "width");
    assert!((w - 200.0).abs() < 1.5, "table should be half of 400px, got {w}");
}

#[test]
fn align_center_centres_the_table() {
    let mut e = render(r#"<table id="t" width="100" align="center"><tr><td>x</td></tr></table>"#);
    let x = rect(&mut e, "t", "left");
    assert!((x - 150.0).abs() < 1.5, "table should start at 150, got {x}");
}

#[test]
fn cellpadding_pads_every_cell() {
    let mut e = render(
        r#"<table cellpadding="10" cellspacing="0" style="border-spacing:0">
             <tr><td id="c"><div style="width:30px;height:30px"></div></td></tr>
           </table>"#,
    );
    let w = rect(&mut e, "c", "width");
    assert!((w - 50.0).abs() < 1.5, "cell should be 30 + 2 x 10 wide, got {w}");
}

#[test]
fn an_inline_table_row_fills_its_box() {
    let mut e = render(
        r#"<div id="t" style="display:inline-table;width:120px">
             <div style="display:table-row"><div id="c" style="display:table-cell;height:10px"></div></div>
           </div>"#,
    );
    let w = rect(&mut e, "c", "width");
    assert!((w - 120.0).abs() < 1.5, "cell should fill the 120px inline-table, got {w}");
}

#[test]
fn a_floated_inline_block_floats() {
    let mut e = render(
        r#"<div id="f" style="display:inline-block;float:right;width:50px;height:20px"></div>
           <div id="g" style="display:inline-block;float:left;width:50px;height:20px"></div>text"#,
    );
    let fx = rect(&mut e, "f", "left");
    let gx = rect(&mut e, "g", "left");
    assert!((fx - 350.0).abs() < 1.5, "right float should sit at the right edge, got {fx}");
    assert!(gx.abs() < 1.5, "left float should sit at the left edge, got {gx}");
}

#[test]
fn max_width_limits_an_inline_block() {
    let mut e = render(r#"<div id="b" style="display:inline-block;width:300px;max-width:100px;height:5px"></div>"#);
    let w = rect(&mut e, "b", "width");
    assert!((w - 100.0).abs() < 1.5, "inline-block should stop at 100px, got {w}");
}

#[test]
fn an_inline_table_with_empty_cells_is_only_its_border() {
    let mut e = render(
        r#"<div style="float:left"><div id="t" style="display:inline-table;border-right:10px solid blue;margin-right:50px">
             <div style="display:table-row"><div style="display:table-cell;height:20px"></div></div>
           </div></div>"#,
    );
    let w = rect(&mut e, "t", "width");
    assert!((w - 10.0).abs() < 1.5, "inline-table should be just its 10px border, got {w}");
}
