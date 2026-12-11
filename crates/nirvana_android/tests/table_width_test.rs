//! Auto-width tables shrink to their columns (CSS 2.1 §17.5.2.2) and `position: relative`
//! moves table rows and row groups (CSS Position 3 §3.4).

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

fn rgb(engine: &NirvanaEngine, x: u32, y: u32) -> (u8, u8, u8) {
    let (w, _h) = engine.dimensions();
    let p = engine.pixels();
    let i = ((y as usize) * (w as usize) + (x as usize)) * 4;
    (p[i], p[i + 1], p[i + 2])
}

const GREEN: (u8, u8, u8) = (0, 128, 0);
const WHITE: (u8, u8, u8) = (255, 255, 255);

#[test]
fn an_auto_width_table_is_as_wide_as_its_columns() {
    let mut e = render(
        r#"<table id="t" style="border-spacing:0"><tr>
             <td style="padding:0"><div style="width:60px;height:10px"></div></td>
             <td style="padding:0"><div style="width:40px;height:10px"></div></td>
           </tr></table>"#,
    );
    let w = num(&mut e, "document.getElementById('t').getBoundingClientRect().width");
    assert!((w - 100.0).abs() < 1.5, "table should be 100px wide, got {w}");
}

#[test]
fn a_centred_auto_width_table_sits_in_the_middle() {
    let mut e = render(
        r#"<table id="t" style="margin:0 auto; border-spacing:0"><tr>
             <td style="padding:0"><div style="width:100px;height:10px"></div></td>
           </tr></table>"#,
    );
    let x = num(&mut e, "document.getElementById('t').getBoundingClientRect().left");
    assert!((x - 150.0).abs() < 1.5, "table should start at 150, got {x}");
}

#[test]
fn a_cell_width_counts_its_padding_and_border() {
    let mut e = render(
        r#"<table id="t" style="border-spacing:0"><tr>
             <td style="width:50px; padding:15px; border:10px solid green"></td>
           </tr></table>"#,
    );
    let w = num(&mut e, "document.getElementById('t').getBoundingClientRect().width");
    assert!((w - 100.0).abs() < 1.5, "table should be 100px wide, got {w}");
}

#[test]
fn a_table_never_gets_narrower_than_a_wide_cell_wants_to_fit() {
    let mut e = render(
        r#"<div style="width:200px"><table id="t" style="border-spacing:0"><tr>
             <td style="padding:0">some words that would like to sit on one long line</td>
           </tr></table></div>"#,
    );
    let w = num(&mut e, "document.getElementById('t').getBoundingClientRect().width");
    assert!(w <= 200.5 && w > 100.0, "table should fill the 200px it has, got {w}");
}

#[test]
fn a_relative_table_row_moves_with_its_cells() {
    let e = render(
        r#"<table style="border-spacing:0"><tbody>
             <tr style="position:relative; top:100px; background:green"><td style="padding:0"><div style="width:50px;height:50px"></div></td></tr>
             <tr><td style="padding:0"><div style="width:50px;height:50px"></div></td></tr>
           </tbody></table>"#,
    );
    assert_eq!(rgb(&e, 20, 20), WHITE, "the row left its place");
    assert_eq!(rgb(&e, 20, 120), GREEN, "the row now paints 100px lower");
}

#[test]
fn a_relative_row_group_moves_sideways() {
    let e = render(
        r#"<table style="border-spacing:0"><tbody style="position:relative; left:100px">
             <tr><td style="padding:0; background:green"><div style="width:50px;height:50px"></div></td></tr>
           </tbody></table>"#,
    );
    assert_eq!(rgb(&e, 20, 20), WHITE);
    assert_eq!(rgb(&e, 120, 20), GREEN);
}
