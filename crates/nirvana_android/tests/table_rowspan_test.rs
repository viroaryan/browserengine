//! `rowspan` (HTML §4.9.12 table model, CSS 2.1 §17.5.3): spanning cells cover the
//! columns below them, fill the rows they span, and make the last spanned row grow when
//! their content needs more room. Before, `rowspan` was ignored: later rows' cells slid
//! left into the covered column and the spanning cell stayed one row tall.

use nirvana_engine::engine::NirvanaEngine;

fn render(body: &str) -> NirvanaEngine {
    let html = format!(
        r#"<html><head><style>td {{ padding: 0; }} table {{ border-spacing: 0; }}</style></head>
           <body style="margin:0">{body}</body></html>"#
    );
    let mut engine = NirvanaEngine::new(400, 300);
    engine.load_html(&html, None);
    engine.render();
    engine
}

fn rect(engine: &mut NirvanaEngine, id: &str, side: &str) -> f64 {
    let js = format!("document.getElementById('{id}').getBoundingClientRect().{side}");
    let v = engine.evaluate_js(&js).expect("script runs");
    v.trim_matches('"').parse::<f64>().unwrap_or_else(|_| panic!("{js} gave {v}"))
}

#[test]
fn cells_below_a_rowspan_skip_its_column() {
    let mut e = render(
        r#"<table>
             <tr><td id="a" rowspan="2" style="width:50px;height:20px"></td>
                 <td id="b" style="width:60px;height:20px"></td></tr>
             <tr><td id="c" style="width:60px;height:20px"></td></tr>
           </table>"#,
    );
    let bx = rect(&mut e, "b", "left");
    let cx = rect(&mut e, "c", "left");
    assert!((cx - bx).abs() < 0.5, "c sits under b, not under a: b {bx}, c {cx}");
    assert!((bx - 50.0).abs() < 1.5, "b follows a: {bx}");
    let ah = rect(&mut e, "a", "height");
    assert!((ah - 40.0).abs() < 1.5, "a spans both rows: {ah}");
    let ct = rect(&mut e, "c", "top");
    assert!((ct - 20.0).abs() < 1.5, "second row starts after the first: {ct}");
}

#[test]
fn a_tall_spanning_cell_grows_the_last_row() {
    let mut e = render(
        r#"<table>
             <tr><td id="a" rowspan="2"><div style="width:30px;height:100px"></div></td>
                 <td id="b" style="height:20px">x</td></tr>
             <tr><td id="c" style="height:20px">y</td></tr>
             <tr><td id="d" colspan="2" style="height:10px"></td></tr>
           </table>"#,
    );
    let ah = rect(&mut e, "a", "height");
    assert!((ah - 100.0).abs() < 1.5, "a keeps its 100px content: {ah}");
    let bh = rect(&mut e, "b", "height");
    assert!(bh < 30.0, "the first row stays short: {bh}");
    let ch = rect(&mut e, "c", "height");
    assert!((bh + ch - 100.0).abs() < 1.5, "the two rows add up to a's height: {bh} + {ch}");
    let dt = rect(&mut e, "d", "top");
    assert!((dt - 100.0).abs() < 1.5, "the row after the span moves below it: {dt}");
}

#[test]
fn rowspan_zero_spans_the_rest_of_the_group_and_stops_there() {
    let mut e = render(
        r#"<table>
             <tbody>
               <tr><td id="a" rowspan="0" style="width:40px"></td><td style="height:10px"></td></tr>
               <tr><td id="b" style="height:10px"></td></tr>
               <tr><td style="height:10px"></td></tr>
             </tbody>
             <tbody>
               <tr><td id="c" style="width:40px;height:10px"></td><td id="d"></td></tr>
             </tbody>
           </table>"#,
    );
    let ah = rect(&mut e, "a", "height");
    assert!((ah - 30.0).abs() < 1.5, "a covers the three rows of its group: {ah}");
    let bx = rect(&mut e, "b", "left");
    assert!((bx - 40.0).abs() < 1.5, "b skips a's column: {bx}");
    let cx = rect(&mut e, "c", "left");
    assert!(cx.abs() < 0.5, "the next group starts at column 0 again: {cx}");
}

#[test]
fn overlapping_spans_and_colspans_fill_the_grid() {
    // a: rows 1-3 col 0; b: row 1 cols 1-2; c: rows 2-3 col 1; d: row 2 col 2; e: row 3 col 2.
    let mut e = render(
        r#"<table>
             <tr><td id="a" rowspan="3" style="width:30px"></td><td id="b" colspan="2" style="height:10px"></td></tr>
             <tr><td id="c" rowspan="2" style="width:30px"></td><td id="d" style="width:30px;height:10px"></td></tr>
             <tr><td id="e" style="height:10px"></td></tr>
           </table>"#,
    );
    let cx = rect(&mut e, "c", "left");
    let dx = rect(&mut e, "d", "left");
    let ex = rect(&mut e, "e", "left");
    assert!((cx - 30.0).abs() < 1.5, "c in column 1: {cx}");
    assert!((dx - 60.0).abs() < 1.5, "d in column 2: {dx}");
    assert!((ex - dx).abs() < 0.5, "e under d: {ex} vs {dx}");
    let bw = rect(&mut e, "b", "width");
    assert!((bw - 60.0).abs() < 1.5, "b spans two columns: {bw}");
    let ah = rect(&mut e, "a", "height");
    let ch = rect(&mut e, "c", "height");
    assert!((ah - 30.0).abs() < 1.5 && (ch - 20.0).abs() < 1.5, "a {ah}, c {ch}");
}

#[test]
fn spanning_cells_center_their_content_in_the_whole_span() {
    let mut e = render(
        r#"<table>
             <tr><td rowspan="2" style="vertical-align:middle;width:40px"><div id="m" style="height:10px"></div></td>
                 <td style="height:40px"></td></tr>
             <tr><td style="height:40px"></td></tr>
           </table>"#,
    );
    let mt = rect(&mut e, "m", "top");
    assert!((mt - 35.0).abs() < 1.5, "content centred in 80px: top {mt}");
}
