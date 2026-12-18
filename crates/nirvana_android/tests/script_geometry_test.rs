//! Script geometry (CSSOM View): `offsetTop`/`offsetLeft` are measured from the
//! offsetParent, `clientTop`/`clientLeft` report borders, sticky boxes inside element
//! scrollers are measured where they are drawn as soon as script scrolls, and
//! absolutely positioned children of a table take no room in it.

use nirvana_engine::engine::NirvanaEngine;

fn engine(body: &str) -> NirvanaEngine {
    let html = format!(
        r#"<!DOCTYPE html><style>body {{ margin: 8px }} * {{ box-sizing: content-box }}</style>{body}"#
    );
    let mut e = NirvanaEngine::new(800, 600);
    e.load_html(&html, None);
    e.render();
    e
}

fn js(e: &mut NirvanaEngine, expr: &str) -> String {
    e.evaluate_js(expr).expect("script runs")
}

#[test]
fn offsets_are_relative_to_a_positioned_ancestor() {
    let mut e = engine(
        r#"<div style="position: relative; margin-left: 40px; margin-top: 30px; border: 5px solid black; width: 300px; height: 200px">
             <div id="k" style="margin-left: 20px; margin-top: 10px; width: 10px; height: 10px"></div>
           </div>"#,
    );
    // Measured from the parent's padding edge, inside its 5px border.
    assert_eq!(js(&mut e, "var k = document.getElementById('k'); k.offsetLeft + ',' + k.offsetTop"), "20,10");
    assert_eq!(js(&mut e, "document.getElementById('k').offsetParent.tagName"), "DIV");
}

#[test]
fn offsets_from_body_are_page_relative() {
    let mut e = engine(r#"<div id="k" style="margin-left: 12px; margin-top: 20px; width: 10px; height: 10px"></div>"#);
    assert_eq!(js(&mut e, "var k = document.getElementById('k'); k.offsetLeft + ',' + k.offsetTop"), "20,20");
}

#[test]
fn client_top_and_left_are_the_border_widths() {
    let mut e = engine(r#"<div id="k" style="border-left: 7px solid red; border-top: 3px solid red; width: 10px; height: 10px"></div><span id="s" style="border: 4px solid red">x</span>"#);
    assert_eq!(js(&mut e, "var k = document.getElementById('k'); k.clientLeft + ',' + k.clientTop"), "7,3");
    // Inline boxes report 0.
    assert_eq!(js(&mut e, "document.getElementById('s').clientLeft"), "0");
}

#[test]
fn an_offset_parent_s_own_scroll_does_not_move_offsets() {
    let mut e = engine(
        r#"<div id="sc" style="position: relative; overflow: auto; width: 100px; height: 100px">
             <div style="height: 150px"></div><div id="k" style="height: 20px"></div><div style="height: 300px"></div>
           </div>"#,
    );
    assert_eq!(js(&mut e, "document.getElementById('k').offsetTop"), "150");
    assert_eq!(js(&mut e, "document.getElementById('sc').scrollTop = 60; document.getElementById('k').offsetTop"), "150");
    // The client rect does move with the scroll.
    assert_eq!(js(&mut e, "Math.round(document.getElementById('k').getBoundingClientRect().top)"), "98");
}

fn sticky_page() -> NirvanaEngine {
    engine(
        r#"<div id="sc" style="overflow: scroll; width: 350px; height: 100px">
             <div style="position: relative; display: flex; width: 600px">
               <div style="width: 100px; height: 85px; flex: none"></div>
               <div id="k" style="position: sticky; left: 50px; width: 100px; height: 85px; flex: none"></div>
               <div style="width: 100px; height: 85px; flex: none"></div>
             </div>
           </div>"#,
    )
}

#[test]
fn a_sticky_box_is_measured_where_it_sticks_right_after_scrolling() {
    let mut e = sticky_page();
    assert_eq!(js(&mut e, "document.getElementById('k').offsetLeft"), "100");
    // No frame in between: the read follows the scroll at once.
    assert_eq!(
        js(&mut e, "var sc = document.getElementById('sc'); sc.scrollLeft = 150; var k = document.getElementById('k'); k.offsetLeft + ',' + Math.round(k.getBoundingClientRect().left)"),
        "200,58"
    );
    assert_eq!(js(&mut e, "document.getElementById('sc').scrollLeft = 250; document.getElementById('k').offsetLeft"), "300");
}

#[test]
fn a_sticky_box_stays_in_its_containing_block() {
    let mut e = engine(
        r#"<div id="sc" style="overflow: scroll; width: 350px; height: 100px">
             <div style="width: 1000px">
               <div style="position: relative; display: flex; width: 250px">
                 <div style="width: 100px; height: 85px; flex: none"></div>
                 <div id="k" style="position: sticky; left: 50px; width: 100px; height: 85px; flex: none"></div>
               </div>
             </div>
           </div>"#,
    );
    // The 250px flex container ends at 250, so the box stops at 150.
    assert_eq!(js(&mut e, "document.getElementById('sc').scrollLeft = 500; document.getElementById('k').offsetLeft"), "150");
}

#[test]
fn a_sticky_box_reads_the_same_after_the_next_frame() {
    let mut e = sticky_page();
    js(&mut e, "document.getElementById('sc').scrollLeft = 150");
    e.render();
    assert_eq!(js(&mut e, "document.getElementById('k').offsetLeft"), "200");
}

#[test]
fn an_absolute_child_of_a_table_takes_no_room() {
    let mut e = engine(
        r#"<table id="t" style="border-collapse: collapse; position: relative">
             <div id="abs" style="position: absolute; top: 0; left: 0; width: 50px; height: 50px"></div>
             <thead id="h"><tr><th style="padding: 0"><div style="width: 50px; height: 50px"></div></th></tr></thead>
             <tbody><tr><td style="padding: 0"><div style="width: 50px; height: 50px"></div></td></tr></tbody>
           </table>"#,
    );
    assert_eq!(js(&mut e, "document.getElementById('h').offsetTop"), "0");
    assert_eq!(js(&mut e, "document.getElementById('t').offsetHeight"), "100");
}

#[test]
fn script_inserted_absolute_box_in_a_table_does_not_push_rows() {
    let mut e = engine(
        r#"<table id="t" style="border-collapse: collapse"><thead id="h"><tr><th style="padding: 0"><div style="width: 50px; height: 50px"></div></th></tr></thead></table>"#,
    );
    js(
        &mut e,
        "var d = document.createElement('div'); d.style.position = 'absolute'; d.style.width = '50px'; d.style.height = '50px';
         var h = document.getElementById('h'); h.parentNode.insertBefore(d, h)",
    );
    e.render();
    assert_eq!(js(&mut e, "document.getElementById('t').offsetHeight"), "50");
}

#[test]
fn a_positioned_box_in_a_table_skips_the_table_as_offset_parent() {
    let mut e = engine(
        r#"<div id="sc" style="position: relative; padding-top: 40px">
             <table style="border-collapse: collapse"><tbody id="b"><tr><td style="padding: 0"><div id="d" style="width: 20px; height: 20px"></div></td></tr></tbody>
             <tfoot id="f" style="position: sticky; bottom: 0"><tr><td style="padding: 0"><div style="width: 20px; height: 20px"></div></td></tr></tfoot></table>
           </div>"#,
    );
    assert_eq!(js(&mut e, "document.getElementById('f').offsetParent.id"), "sc");
    assert_eq!(js(&mut e, "document.getElementById('d').offsetParent.tagName"), "TD");
}

#[test]
fn lines_hidden_by_line_clamp_are_not_scrollable() {
    let mut e = engine(
        r#"<div id="sc" style="overflow: scroll; height: 96px; font: 16px/32px serif">
             <div style="line-clamp: 4; padding: 4px"><div style="white-space: pre">Line 1
Line 2
Line 3
Line 4
Line 5
Line 6</div><div>Another div</div></div>
           </div>"#,
    );
    // Four 32px lines and 8px of padding: the two hidden lines and the div add nothing.
    assert_eq!(js(&mut e, "document.getElementById('sc').scrollHeight"), "136");
}
