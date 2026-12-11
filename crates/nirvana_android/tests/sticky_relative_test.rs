//! `position: sticky` inside scrolling elements and `position: relative` on boxes inside a
//! line (CSS Positioned Layout 3 §3.4, CSS 2.1 §9.4.3).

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

fn scroll(engine: &mut NirvanaEngine, id: &str, top: f32) {
    engine.evaluate_js(&format!("document.getElementById('{id}').scrollTop = {top}")).unwrap();
    engine.render();
}

const GREEN: (u8, u8, u8) = (0, 128, 0);
const WHITE: (u8, u8, u8) = (255, 255, 255);

const SCROLLER: &str = r#"<div id="s" style="width:200px; height:100px; overflow:hidden">
    <div style="height:100px"></div>
    <div style="height:300px">
      <div style="position:sticky; top:0; height:40px; background:green"></div>
    </div>
    <div style="height:600px"></div>
  </div>"#;

#[test]
fn a_sticky_box_sticks_to_the_top_of_its_scrolling_element() {
    let mut e = render(SCROLLER);
    assert_eq!(rgb(&e, 10, 10), WHITE, "not scrolled yet: the box is 100px down");
    scroll(&mut e, "s", 150.0);
    assert_eq!(rgb(&e, 10, 5), GREEN, "stuck at the top of the scroller");
    assert_eq!(rgb(&e, 10, 35), GREEN);
    assert_eq!(rgb(&e, 10, 45), WHITE);
}

#[test]
fn a_sticky_box_stops_at_the_end_of_its_containing_block() {
    let mut e = render(SCROLLER);
    // The parent ends at 400; the 40px box can go no lower than 360, so at scroll 380
    // it shows from -20 to 20.
    scroll(&mut e, "s", 380.0);
    assert_eq!(rgb(&e, 10, 10), GREEN);
    assert_eq!(rgb(&e, 10, 30), WHITE);
}

#[test]
fn a_sticky_box_with_bottom_stays_inside_the_bottom_of_its_scroller() {
    let e = render(
        r#"<div style="width:200px; height:100px; overflow:hidden">
             <div style="height:300px">
               <div style="height:200px"></div>
               <div style="position:sticky; bottom:10px; height:20px; background:green"></div>
             </div>
           </div>"#,
    );
    // Its place is 200px down; bottom:10px pulls it up to 70..90 in the 100px scroller.
    assert_eq!(rgb(&e, 10, 80), GREEN);
    assert_eq!(rgb(&e, 10, 95), WHITE);
}

#[test]
fn a_sticky_box_under_an_escaping_absolute_box_ignores_the_scroller() {
    let mut e = render(
        r#"<div id="s" style="width:200px; height:100px; overflow:hidden">
             <div style="height:100px"></div>
             <div style="position:absolute; top:0; height:400px; width:200px">
               <div style="position:sticky; top:0; height:50px; background:green"></div>
             </div>
             <div style="height:600px"></div>
           </div>"#,
    );
    scroll(&mut e, "s", 200.0);
    // The absolute box's containing block is the page, so scrolling the element does
    // not move it and nothing sticks: the box stays at the top of the page.
    assert_eq!(rgb(&e, 10, 10), GREEN);
    assert_eq!(rgb(&e, 10, 60), WHITE);
}

#[test]
fn relative_offsets_move_a_link_inside_a_line() {
    let mut e = render(
        r#"<div id="p">aaa <a id="a" href="x" style="position:relative; top:50px; left:20px">link</a> bbb</div>
           <div id="b">ccc <a id="c" href="x">link</a> ddd</div>"#,
    );
    let moved = num(&mut e, "document.getElementById('a').getBoundingClientRect().top");
    let plain_top = num(&mut e, "document.getElementById('c').getBoundingClientRect().top")
        - num(&mut e, "document.getElementById('b').getBoundingClientRect().top");
    assert!((moved - (plain_top + 50.0)).abs() < 0.5, "moved down by top: {moved} vs {plain_top}");
    let moved_x = num(&mut e, "document.getElementById('a').getBoundingClientRect().left");
    let plain_x = num(&mut e, "document.getElementById('c').getBoundingClientRect().left");
    assert!((moved_x - (plain_x + 20.0)).abs() < 0.5, "moved right by left: {moved_x} vs {plain_x}");
    // The line keeps its height: the moved link takes no extra room.
    let h1 = num(&mut e, "document.getElementById('p').getBoundingClientRect().height");
    let h2 = num(&mut e, "document.getElementById('b').getBoundingClientRect().height");
    assert_eq!(h1, h2);
}

#[test]
fn a_relatively_moved_link_inside_a_scrolled_element_scrolls_with_it() {
    let mut e = render(
        r#"<div id="s" style="width:200px; height:100px; overflow:hidden">
             <span style="position:relative; top:60px; display:inline-block; width:50px; height:20px; background:green"></span>
             <div style="height:600px"></div>
           </div>"#,
    );
    assert_eq!(rgb(&e, 10, 70), GREEN);
    scroll(&mut e, "s", 40.0);
    assert_eq!(rgb(&e, 10, 30), GREEN);
    assert_eq!(rgb(&e, 10, 70), WHITE);
}

#[test]
fn a_float_shrinks_to_a_narrow_child() {
    // CSS 2.1 §10.3.5: no minimum width; 8px child + 2px padding + 2px border = 12px.
    let mut e = render(r#"<div id="o" style="float:left; border:1px dashed gray; padding:1px"><div style="width:8px;height:8px"></div></div>"#);
    let w = num(&mut e, "document.getElementById('o').getBoundingClientRect().width");
    assert_eq!(w, 12.0);
}
