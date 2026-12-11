//! Painting order (CSS 2.1 Appendix E) and which overflow clips apply to positioned boxes.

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

const GREEN: (u8, u8, u8) = (0, 128, 0);

#[test]
fn a_positioned_box_paints_above_later_in_flow_content() {
    // A dropdown with no z-index still covers the block that follows it.
    let e = render(
        r#"<div style="position:relative; height:20px">
             <div style="position:absolute; top:20px; width:100px; height:60px; background:green"></div>
           </div>
           <div style="height:100px; background:red"></div>"#,
    );
    assert_eq!(rgb(&e, 50, 50), GREEN);
}

#[test]
fn a_negative_z_index_child_of_a_relative_box_stays_under_its_border() {
    // The relative box is not a stacking context: its z-index:-1 child paints below it.
    let e = render(
        r#"<div style="position:relative; width:100px; height:100px; border:20px solid green">
             <div style="position:absolute; top:-20px; left:-20px; width:140px; height:140px; background:red; z-index:-1"></div>
           </div>"#,
    );
    assert_eq!(rgb(&e, 5, 5), GREEN, "the border is on top");
}

#[test]
fn an_unpositioned_overflow_box_does_not_clip_an_abspos_descendant() {
    // The absolute box's containing block is the outer relative box, above the clip.
    let e = render(
        r#"<div style="position:relative">
             <div style="overflow:hidden; width:50px; height:50px">
               <div style="position:absolute; top:0; left:0; width:150px; height:150px; background:green"></div>
             </div>
           </div>"#,
    );
    assert_eq!(rgb(&e, 120, 120), GREEN);
}

#[test]
fn a_positioned_overflow_box_does_clip_its_abspos_descendant() {
    let e = render(
        r#"<div style="position:relative; overflow:hidden; width:50px; height:50px">
             <div style="position:absolute; top:0; left:0; width:150px; height:150px; background:red"></div>
           </div>"#,
    );
    assert_ne!(rgb(&e, 120, 120), (255, 0, 0));
}

#[test]
fn a_relative_box_inside_a_scroller_is_still_clipped() {
    let e = render(
        r#"<div style="overflow:hidden; width:50px; height:50px">
             <div style="position:relative; width:150px; height:150px; background:red"></div>
           </div>"#,
    );
    assert_ne!(rgb(&e, 120, 120), (255, 0, 0));
}

#[test]
fn dotted_outlines_leave_gaps_and_solid_ones_do_not() {
    let e = render(
        r#"<div style="margin:20px; width:200px; height:100px; outline:6px dotted green"></div>"#,
    );
    let row: Vec<bool> = (20..220).map(|x| rgb(&e, x, 16) == GREEN).collect();
    assert!(row.iter().any(|g| *g) && row.iter().any(|g| !*g), "dots with gaps");
    let e = render(r#"<div style="margin:20px; width:200px; height:100px; outline:6px solid green"></div>"#);
    assert!((20..220).all(|x| rgb(&e, x, 16) == GREEN));
}

#[test]
fn outline_width_alone_paints_nothing() {
    let e = render(r#"<div style="margin:20px; width:200px; height:100px; outline-width:6px; outline-color:red"></div>"#);
    assert_eq!(rgb(&e, 50, 16), (255, 255, 255));
}
