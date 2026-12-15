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

#[test]
fn table_cells_are_two_pixels_apart_by_default() {
    let mut e = render(
        r#"<table id="t"><tr>
             <td id="a" style="padding:0"><div style="width:40px;height:10px"></div></td>
             <td id="b" style="padding:0"><div style="width:40px;height:10px"></div></td>
           </tr></table>"#,
    );
    let w = rect(&mut e, "t", "width");
    let gap = rect(&mut e, "b", "left") - rect(&mut e, "a", "right");
    assert!((w - 86.0).abs() < 1.5, "two 40px cells and three 2px gaps make 86px, got {w}");
    assert!((gap - 2.0).abs() < 0.5, "cells should be 2px apart, got {gap}");
}

#[test]
fn cellspacing_and_border_spacing_set_the_gaps() {
    let mut e = render(
        r#"<table id="t" cellspacing="10"><tr><td id="a" style="padding:0"><div style="width:40px;height:10px"></div></td></tr></table>
           <table id="u" style="border-spacing:4px 6px"><tr><td style="padding:0"><div style="width:40px;height:10px"></div></td></tr></table>
           <table id="v" style="border-collapse:collapse"><tr><td style="padding:0"><div style="width:40px;height:10px"></div></td></tr></table>"#,
    );
    let t = rect(&mut e, "t", "width");
    let th = rect(&mut e, "t", "height");
    let u = rect(&mut e, "u", "width");
    let uh = rect(&mut e, "u", "height");
    let v = rect(&mut e, "v", "width");
    assert!((t - 60.0).abs() < 1.5 && (th - 30.0).abs() < 1.5, "cellspacing=10 gives 60x30, got {t}x{th}");
    assert!((u - 48.0).abs() < 1.5 && (uh - 22.0).abs() < 1.5, "4px 6px spacing gives 48x22, got {u}x{uh}");
    assert!((v - 40.0).abs() < 1.5, "collapsed borders have no spacing, got {v}");
}

#[test]
fn col_elements_set_column_widths() {
    let mut e = render(
        r#"<table style="border-spacing:0">
             <colgroup><col style="width:120px"><col width="60"></colgroup>
             <tr><td id="a" style="padding:0">x</td><td id="b" style="padding:0">y</td></tr>
           </table>
           <table style="border-spacing:0"><colgroup span="2" style="width:50px"></colgroup>
             <tr><td id="c" style="padding:0">x</td><td id="d" style="padding:0">y</td></tr>
           </table>"#,
    );
    let a = rect(&mut e, "a", "width");
    let b = rect(&mut e, "b", "width");
    let c = rect(&mut e, "c", "width");
    let d = rect(&mut e, "d", "width");
    assert!((a - 120.0).abs() < 1.5 && (b - 60.0).abs() < 1.5, "cols should give 120 and 60, got {a} and {b}");
    assert!((c - 50.0).abs() < 1.5 && (d - 50.0).abs() < 1.5, "colgroup span=2 should give 50 each, got {c} and {d}");
}

#[test]
fn the_table_border_attribute_draws_borders() {
    let mut e = render(
        r#"<table id="t" border="3" cellspacing="0" style="border-spacing:0">
             <tr><td id="c" style="padding:0"><div style="width:40px;height:10px"></div></td></tr>
           </table>
           <table id="u" border="2" style="border:none"><tr><td id="d">x</td></tr></table>"#,
    );
    let t = rect(&mut e, "t", "width");
    let c = rect(&mut e, "c", "width");
    let u_cell = num(&mut e, "parseFloat(getComputedStyle(document.getElementById('d')).borderTopWidth)");
    assert!((c - 42.0).abs() < 1.5, "the cell gets a 1px border on each side, got {c}");
    assert!((t - 48.0).abs() < 1.5, "the table adds a 3px border on each side, got {t}");
    assert!((u_cell - 1.0).abs() < 0.1, "cells still get the attribute border, got {u_cell}");
}

#[test]
fn a_text_cell_fits_its_line_exactly() {
    let mut e = render(
        r#"<div id="d" style="position:absolute"><table id="t" style="border-spacing:0"><tr>
             <td id="c" style="padding:0">Test passes if there is <strong>no red</strong>.</td>
           </tr></table></div>
           <span id="x">Test passes if there is <strong>no red</strong>.</span>"#,
    );
    let line = rect(&mut e, "x", "width");
    let cell = rect(&mut e, "c", "width");
    let h = rect(&mut e, "c", "height");
    let d = rect(&mut e, "d", "width");
    assert!((cell - line).abs() < 0.5, "cell should be the line's width {line}, got {cell}");
    assert!((d - cell).abs() < 0.5, "the absolute box should wrap the table exactly, got {d} vs {cell}");
    assert!(h < 25.0, "the text should stay on one line, got height {h}");
}

#[test]
fn header_and_footer_groups_go_first_and_last() {
    let mut e = render(
        r#"<table style="border-spacing:0">
             <tfoot><tr><td id="f" style="padding:0;height:10px">f</td></tr></tfoot>
             <tbody><tr><td id="b" style="padding:0;height:10px">b</td></tr></tbody>
             <thead><tr><td id="h" style="padding:0;height:10px">h</td></tr></thead>
           </table>
           <div><span style="display:table-row-group"><span style="display:table-row"><span id="b2" style="display:table-cell;height:10px">b</span></span></span><span style="display:table-header-group"><span style="display:table-row"><span id="h2" style="display:table-cell;height:10px">h</span></span></span></div>"#,
    );
    let h = rect(&mut e, "h", "top");
    let b = rect(&mut e, "b", "top");
    let f = rect(&mut e, "f", "top");
    assert!(h < b && b < f, "header, body, footer order expected, got tops {h} {b} {f}");
    let h2 = rect(&mut e, "h2", "top");
    let b2 = rect(&mut e, "b2", "top");
    assert!(h2 < b2, "anonymous table header should be first too, got {h2} {b2}");
}

#[test]
fn fixed_layout_columns_come_from_the_first_row() {
    let mut e = render(
        r#"<table style="table-layout:fixed;width:400px;border-spacing:0">
             <tr><td id="a" style="width:100px;padding:0"></td><td id="b" style="padding:0"></td><td id="c" style="padding:0"></td></tr>
             <tr><td style="padding:0"><div style="width:380px">wide content</div></td><td></td><td></td></tr>
           </table>"#,
    );
    let a = rect(&mut e, "a", "width");
    let b = rect(&mut e, "b", "width");
    let c = rect(&mut e, "c", "width");
    assert!((a - 100.0).abs() < 1.0, "the first row's width sets column 1, got {a}");
    assert!((b - 150.0).abs() < 1.0 && (c - 150.0).abs() < 1.0, "the rest share 300px, got {b} and {c}");
}

#[test]
fn fixed_layout_col_percentages_and_growth() {
    let mut e = render(
        r#"<table id="t" style="table-layout:fixed;width:200px;border-spacing:0">
             <col style="width:25%"><col>
             <tr><td id="a" style="padding:0">x</td><td id="b" style="padding:0">y</td></tr>
           </table>
           <table id="u" style="table-layout:fixed;width:100px;border-spacing:0">
             <tr><td style="width:80px;padding:0"></td><td style="width:80px;padding:0"></td></tr>
           </table>"#,
    );
    let a = rect(&mut e, "a", "width");
    let b = rect(&mut e, "b", "width");
    let u = rect(&mut e, "u", "width");
    assert!((a - 50.0).abs() < 1.0 && (b - 150.0).abs() < 1.0, "25% col gives 50 and 150, got {a} and {b}");
    assert!((u - 160.0).abs() < 1.0, "columns wider than the table make it grow, got {u}");
}

#[test]
fn fixed_layout_percent_column_gives_way_to_a_fixed_one() {
    // GitHub's file list: the name cell spans two columns at `width:100%`, the date column
    // is `136px`, and the table must stay as wide as its container.
    let mut e = render(
        r#"<div style="width:360px"><table id="t" style="table-layout:fixed;width:100%;border-spacing:0">
             <tr><th id="name" colspan="2" style="width:100%;padding:0">Name</th><th style="display:none;width:40%">x</th><th id="date" style="width:136px;padding:0">Last commit date</th></tr>
             <tr><td colspan="2" style="padding:0">.github</td><td style="display:none">x</td><td style="padding:0">4 days ago</td></tr>
           </table></div>"#,
    );
    let t = rect(&mut e, "t", "width");
    let name = rect(&mut e, "name", "width");
    let date = rect(&mut e, "date", "width");
    assert!((t - 360.0).abs() < 1.0, "the table keeps its container's width, got {t}");
    assert!((date - 136.0).abs() < 1.0, "the fixed column keeps 136px, got {date}");
    assert!((name - 224.0).abs() < 1.0, "the 100% column takes what is left, got {name}");
}

#[test]
fn a_cell_fills_its_column_and_honours_max_width() {
    let mut e = render(
        r#"<table style="width:300px;border-spacing:0"><tr>
             <td id="a" style="width:50px;padding:0">x</td><td id="b" style="width:50px;padding:0">y</td>
           </tr></table>
           <div style="display:table"><div style="display:table-row"><div id="c" style="display:table-cell;width:300px;max-width:100px;height:10px"></div></div></div>"#,
    );
    let a = rect(&mut e, "a", "width");
    let b = rect(&mut e, "b", "width");
    let c = rect(&mut e, "c", "width");
    assert!((a + b - 300.0).abs() < 1.0 && (a - b).abs() < 1.0, "cells stretch to fill the table, got {a} and {b}");
    assert!((c - 100.0).abs() < 1.0, "max-width limits the cell, got {c}");
}
