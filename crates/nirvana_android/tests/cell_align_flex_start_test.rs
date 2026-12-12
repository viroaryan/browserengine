//! `vertical-align: middle | bottom` in table cells, `align-items: flex-start` (and
//! `start` / `baseline`) keeping flex items at their own height, and the legacy
//! `display: -webkit-box` properties.

use nirvana_engine::engine::NirvanaEngine;

fn rect(html: &str, id: &str) -> (f32, f32, f32, f32) {
    let mut e = NirvanaEngine::new(400, 300);
    e.load_html(html, None);
    e.render();
    let r = e
        .evaluate_js(&format!(
            "var r=document.getElementById('{id}').getBoundingClientRect(); r.left+' '+r.top+' '+r.width+' '+r.height"
        ))
        .expect("script runs");
    let v: Vec<f32> = r.split(' ').map(|p| p.parse().unwrap()).collect();
    (v[0], v[1], v[2], v[3])
}

const CELL: &str = "<style>body{margin:0} td{height:100px;padding:0} #t{border-spacing:0} #i{height:20px;width:20px;background:green}</style>";

#[test]
fn middle_cell_centres_its_content() {
    let (_, top, _, _) = rect(&format!("{CELL}<table id=t><tr><td style='vertical-align:middle'><div id=i></div></td></tr></table>"), "i");
    assert!((top - 40.0).abs() < 1.5, "top {top}");
}

#[test]
fn bottom_cell_puts_content_at_the_bottom() {
    let (_, top, _, _) = rect(&format!("{CELL}<table id=t><tr><td style='vertical-align:bottom'><div id=i></div></td></tr></table>"), "i");
    assert!((top - 80.0).abs() < 1.5, "top {top}");
}

#[test]
fn top_cell_and_default_keep_content_at_the_top() {
    let (_, top, _, _) = rect(&format!("{CELL}<table id=t><tr><td style='vertical-align:top'><div id=i></div></td></tr></table>"), "i");
    assert!(top.abs() < 1.5, "top {top}");
}

#[test]
fn short_cell_in_a_tall_row_is_centred() {
    // The row is as tall as the tallest cell; the short one centres in it.
    let (_, top, _, _) = rect(
        "<style>body{margin:0} table{border-spacing:0} td{padding:0}</style><table><tr>\
         <td style='vertical-align:middle'><div id=i style='height:20px;width:20px'></div></td>\
         <td><div style='height:120px;width:20px'></div></td></tr></table>",
        "i",
    );
    assert!((top - 50.0).abs() < 1.5, "top {top}");
}

#[test]
fn display_table_cell_centring_trick() {
    // The classic centring pattern: `display: table-cell; vertical-align: middle`.
    let (_, top, _, _) = rect(
        "<style>body{margin:0} .c{display:table-cell;vertical-align:middle;height:200px;width:300px}</style>\
         <div class=c><span id=i style='display:inline-block;height:40px;width:40px'></span></div>",
        "i",
    );
    assert!(top > 70.0 && top < 90.0, "top {top}");
}

#[test]
fn middle_cell_moves_a_static_position_box_but_not_an_offset_one() {
    let html = "<style>body{margin:0} .c{display:table-cell;vertical-align:middle;position:relative;height:100px;width:100px}\
                .a{position:absolute;width:10px;height:10px}</style>\
                <div class=c><div class=a id=s></div><div class=a id=o style='top:0'></div></div>";
    let (_, s_top, _, _) = rect(html, "s");
    let (_, o_top, _, _) = rect(html, "o");
    assert!((s_top - 50.0).abs() < 1.5, "static {s_top}");
    assert!(o_top.abs() < 1.5, "offset {o_top}");
}

const FLEX: &str = "<style>body{margin:0} #c{display:flex;height:100px} #i{width:50px}</style>";

#[test]
fn align_items_flex_start_does_not_stretch() {
    for v in ["flex-start", "start", "self-start", "baseline", "last baseline"] {
        let (_, top, _, h) = rect(&format!("{FLEX}<div id=c style='align-items:{v}'><div id=i>x</div></div>"), "i");
        assert!(top.abs() < 0.5 && h < 40.0, "{v}: top {top} height {h}");
    }
}

#[test]
fn align_items_default_still_stretches() {
    for v in ["normal", "stretch"] {
        let (_, _, _, h) = rect(&format!("{FLEX}<div id=c style='align-items:{v}'><div id=i>x</div></div>"), "i");
        assert!((h - 100.0).abs() < 0.5, "{v}: height {h}");
    }
    let (_, _, _, h) = rect(&format!("{FLEX}<div id=c><div id=i>x</div></div>"), "i");
    assert!((h - 100.0).abs() < 0.5, "default height {h}");
}

#[test]
fn align_self_stretch_overrides_flex_start() {
    let (_, _, _, h) = rect(
        &format!("{FLEX}<div id=c style='align-items:flex-start'><div id=i style='align-self:stretch'>x</div></div>"),
        "i",
    );
    assert!((h - 100.0).abs() < 0.5, "height {h}");
}

#[test]
fn place_items_start_does_not_stretch() {
    let (_, _, _, h) = rect(&format!("{FLEX}<div id=c style='place-items:start'><div id=i>x</div></div>"), "i");
    assert!(h < 40.0, "height {h}");
}

const WBOX: &str = "<style>body{margin:0} #c{display:-webkit-box;width:300px;height:100px} #c>div{width:50px}</style>";

#[test]
fn webkit_box_align_and_pack() {
    let (l, t, _, h) = rect(
        &format!("{WBOX}<div id=c style='-webkit-box-align:center;-webkit-box-pack:end'><div id=i>x</div></div>"),
        "i",
    );
    assert!((l - 250.0).abs() < 1.0, "pack end: left {l}");
    assert!(h < 40.0 && (t - (100.0 - h) / 2.0).abs() < 1.0, "align center: top {t} height {h}");
}

#[test]
fn webkit_box_align_end_overflows_and_ignores_align_self() {
    let (_, t, _, _) = rect(
        "<style>body{margin:0} #c{display:-webkit-box;-webkit-box-align:end;width:90px;height:90px}\
         #i{min-width:100px;min-height:100px;align-self:safe center}</style><div id=c><div id=i></div></div>",
        "i",
    );
    assert!((t + 10.0).abs() < 1.0, "top {t}");
}

#[test]
fn webkit_box_flex_shares_the_space() {
    let html = format!(
        "{WBOX}<div id=c><div id=a style='-webkit-box-flex:1'>x</div><div id=b style='-webkit-box-flex:2'>y</div></div>"
    );
    let (_, _, wa, _) = rect(&html, "a");
    let (_, _, wb, _) = rect(&html, "b");
    // 200px of free space split 1:2 on top of the 50px each.
    assert!((wa - 116.7).abs() < 1.5 && (wb - 183.3).abs() < 1.5, "a {wa} b {wb}");
}

#[test]
fn webkit_box_children_ignore_modern_flex() {
    let (_, _, w, _) = rect(&format!("{WBOX}<div id=c><div id=i style='flex:1'>x</div></div>"), "i");
    assert!((w - 50.0).abs() < 0.5, "width {w}");
}

#[test]
fn webkit_box_ordinal_group_and_direction() {
    let html = format!(
        "{WBOX}<div id=c><div id=a style='-webkit-box-ordinal-group:2'>a</div><div id=b>b</div></div>"
    );
    let (la, ..) = rect(&html, "a");
    let (lb, ..) = rect(&html, "b");
    assert!(lb < la, "ordinal group reorders: a {la} b {lb}");
    let html = format!("{WBOX}<div id=c style='-webkit-box-direction:reverse'><div id=a>a</div><div id=b>b</div></div>");
    let (la, ..) = rect(&html, "a");
    assert!((la - 250.0).abs() < 1.0, "reverse starts from the right: a {la}");
}

#[test]
fn two_word_alignment_values_are_read_whole() {
    // `safe center` used to be read as just `safe` and dropped.
    let (l, t, _, h) = rect(
        &format!("{FLEX}<div id=c style='width:300px;justify-content:safe center;align-items:safe center'><div id=i>x</div></div>"),
        "i",
    );
    assert!((l - 125.0).abs() < 1.0, "justify safe center: left {l}");
    assert!((t - (100.0 - h) / 2.0).abs() < 1.0 && h < 40.0, "align safe center: top {t} height {h}");
}

#[test]
fn place_content_and_place_items_take_two_values() {
    let (l, t, _, h) = rect(
        &format!("{FLEX}<div id=c style='width:300px;place-content:center flex-end;align-items:center'><div id=i>x</div></div>"),
        "i",
    );
    assert!((l - 250.0).abs() < 1.0, "place-content second value is justify-content: left {l}");
    assert!((t - (100.0 - h) / 2.0).abs() < 1.0, "top {t}");
    let (_, t, _, h) = rect(&format!("{FLEX}<div id=c style='place-items:end start'><div id=i>x</div></div>"), "i");
    assert!((t + h - 100.0).abs() < 1.0, "place-items first value is align-items: top {t} height {h}");
}

#[test]
fn safe_alignment_keeps_an_overflowing_item_at_the_start() {
    let big = "<style>body{margin:0} #c{display:flex;width:100px;height:100px} #i{flex:none;width:150px;height:150px}</style>";
    let (l, t, ..) = rect(&format!("{big}<div id=c style='justify-content:safe center;align-items:safe center'><div id=i></div></div>"), "i");
    assert!(l.abs() < 0.5 && t.abs() < 0.5, "safe: {l} {t}");
    let (l, t, ..) = rect(&format!("{big}<div id=c style='justify-content:center;align-items:center'><div id=i></div></div>"), "i");
    assert!((l + 25.0).abs() < 0.5 && (t + 25.0).abs() < 0.5, "unsafe overflows both sides: {l} {t}");
    let (_, t, ..) = rect(&format!("{big}<div id=c style='align-items:center'><div id=i style='align-self:safe end'></div></div>"), "i");
    assert!(t.abs() < 0.5, "align-self safe end: {t}");
}
