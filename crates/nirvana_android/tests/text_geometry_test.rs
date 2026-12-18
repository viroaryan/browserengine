//! Where text was painted, as scripts see it: `Range.getClientRects()` and
//! `getBoundingClientRect()` (CSSOM View §6.2), per-line `Element.getClientRects()` for
//! inline boxes (§6.1), and `caretPositionFromPoint` / `caretRangeFromPoint` (§5.1).

use nirvana_engine::engine::NirvanaEngine;

fn engine(body: &str) -> NirvanaEngine {
    let html = format!(
        "<!DOCTYPE html><style>body {{ margin: 0; font: 20px/30px sans-serif }} p {{ margin: 0 }}</style><body>{body}</body>"
    );
    let mut e = NirvanaEngine::new(800, 600);
    e.load_html(&html, None);
    e.render();
    e
}

fn js(e: &mut NirvanaEngine, expr: &str) -> String {
    e.evaluate_js(expr).expect("script runs")
}

fn num(e: &mut NirvanaEngine, expr: &str) -> f64 {
    let s = js(e, expr);
    s.parse().unwrap_or_else(|_| panic!("{expr} gave {s}"))
}

#[test]
fn a_text_range_has_one_box_on_its_line() {
    let mut e = engine("<p id=p>hello world</p>");
    js(&mut e, "var t = document.getElementById('p').firstChild; var r = document.createRange(); r.setStart(t, 0); r.setEnd(t, 5); var rs = r.getClientRects()");
    assert_eq!(js(&mut e, "rs.length"), "1");
    assert_eq!(num(&mut e, "rs[0].left"), 0.0);
    assert_eq!(num(&mut e, "rs[0].top"), 0.0);
    assert_eq!(num(&mut e, "rs[0].height"), 30.0);
    let hello = num(&mut e, "rs[0].width");
    assert!(hello > 20.0 && hello < 80.0, "hello is {hello}px wide");
    // "hello world" is wider than "hello", and "world" starts after "hello ".
    js(&mut e, "r.setEnd(t, 11)");
    let all = num(&mut e, "r.getBoundingClientRect().width");
    assert!(all > hello * 1.8, "{all} vs {hello}");
    js(&mut e, "r.setStart(t, 6)");
    assert!(num(&mut e, "r.getBoundingClientRect().left") > hello);
    assert_eq!(js(&mut e, "r.getClientRects().item(0) === null"), "false");
}

#[test]
fn widths_add_up_along_a_line() {
    let mut e = engine("<p id=p>abcdefgh</p>");
    js(&mut e, "var t = document.getElementById('p').firstChild; function w(a, b) { var r = document.createRange(); r.setStart(t, a); r.setEnd(t, b); return r.getBoundingClientRect().width; }");
    let whole = num(&mut e, "w(0, 8)");
    let parts = num(&mut e, "w(0, 3) + w(3, 8)");
    assert!((whole - parts).abs() < 1.0, "{whole} vs {parts}");
    let right = num(&mut e, "(function () { var r = document.createRange(); r.setStart(t, 0); r.setEnd(t, 3); return r.getBoundingClientRect().right; })()");
    let left = num(&mut e, "(function () { var r = document.createRange(); r.setStart(t, 3); r.setEnd(t, 8); return r.getBoundingClientRect().left; })()");
    assert!((right - left).abs() < 0.5, "{right} vs {left}");
}

#[test]
fn a_wrapped_range_has_a_box_per_line() {
    let mut e = engine("<p id=p style='width: 120px'>one two three four five six</p>");
    js(&mut e, "var r = document.createRange(); r.selectNodeContents(document.getElementById('p').firstChild); var rs = r.getClientRects()");
    let lines = num(&mut e, "rs.length");
    assert!(lines >= 2.0, "{lines} lines");
    assert_eq!(num(&mut e, "rs[1].top"), 30.0);
    assert!(num(&mut e, "r.getBoundingClientRect().height") >= 60.0);
}

#[test]
fn a_collapsed_range_is_a_caret_box() {
    let mut e = engine("<p id=p>hello</p>");
    js(&mut e, "var r = document.createRange(); r.setStart(document.getElementById('p').firstChild, 2); r.collapse(true); var rs = r.getClientRects()");
    assert_eq!(js(&mut e, "rs.length + ',' + rs[0].width + ',' + rs[0].height"), "1,0,30");
    assert!(num(&mut e, "rs[0].left") > 5.0);
}

#[test]
fn a_range_over_elements_lists_their_boxes() {
    let mut e = engine("<div id=d><div id=a style='height: 40px'></div><div id=b style='height: 50px'></div></div>");
    js(&mut e, "var r = document.createRange(); r.selectNodeContents(document.getElementById('d')); var rs = r.getClientRects()");
    assert_eq!(js(&mut e, "rs.length"), "2");
    assert_eq!(js(&mut e, "[rs[0].height, rs[1].top, rs[1].height].join()"), "40,40,50");
    assert_eq!(js(&mut e, "var b = r.getBoundingClientRect(); [b.top, b.height, b.width].join()"), "0,90,800");
}

#[test]
fn an_inline_element_has_one_box_per_line() {
    let mut e = engine("<p style='width: 150px'><span id=s>alpha beta gamma delta epsilon</span></p>");
    let n = num(&mut e, "document.getElementById('s').getClientRects().length");
    assert!(n >= 2.0, "{n} boxes");
    assert_eq!(num(&mut e, "document.getElementById('s').getClientRects()[1].top"), 30.0);
    // A DOMRectList (CSSOM View), not an Array.
    assert_eq!(js(&mut e, "document.getElementById('s').getClientRects() instanceof DOMRectList"), "true");
}

#[test]
fn block_and_hidden_elements() {
    let mut e = engine("<div id=b style='height: 20px'></div><div id=n style='display: none'>x</div>");
    assert_eq!(js(&mut e, "var r = document.getElementById('b').getClientRects(); r.length + ',' + r[0].height"), "1,20");
    assert_eq!(js(&mut e, "document.getElementById('n').getClientRects().length"), "0");
    assert_eq!(js(&mut e, "document.createElement('div').getClientRects().length"), "0");
}

#[test]
fn caret_position_from_point_finds_the_character() {
    let mut e = engine("<p id=p>hello world</p>");
    js(&mut e, "var t = document.getElementById('p').firstChild");
    // The caret before "w": just left of the middle of "w".
    js(&mut e, "var r = document.createRange(); r.setStart(t, 6); r.setEnd(t, 7); var w = r.getBoundingClientRect()");
    js(&mut e, "var cp = document.caretPositionFromPoint(w.left + 1, 15)");
    assert_eq!(js(&mut e, "[cp.offsetNode === t, cp.offset, cp instanceof CaretPosition].join()"), "true,6,true");
    js(&mut e, "cp = document.caretPositionFromPoint(w.right - 1, 15)");
    assert_eq!(js(&mut e, "cp.offset"), "7");
    assert_eq!(js(&mut e, "var c = cp.getClientRect(); c.width + ',' + c.height"), "0,30");
    js(&mut e, "cp = document.caretPositionFromPoint(1, 15)");
    assert_eq!(js(&mut e, "cp.offset"), "0");
}

#[test]
fn caret_range_from_point_is_a_collapsed_range() {
    let mut e = engine("<p id=p>hello world</p>");
    js(&mut e, "var r = document.caretRangeFromPoint(1, 15)");
    assert_eq!(js(&mut e, "[r instanceof Range, r.collapsed, r.startContainer === document.getElementById('p').firstChild, r.startOffset].join()"), "true,true,true,0");
    assert_eq!(js(&mut e, "document.caretRangeFromPoint(-5, 10)"), "null");
    assert_eq!(js(&mut e, "document.caretPositionFromPoint(10, 9000)"), "null");
}

#[test]
fn caret_after_the_text_lands_at_its_end() {
    let mut e = engine("<p id=p style='width: 400px'>hi</p>");
    assert_eq!(js(&mut e, "var cp = document.caretPositionFromPoint(300, 15); cp.offsetNode.nodeName + ',' + cp.offset"), "#text,2");
}

#[test]
fn text_moved_by_a_script_reports_its_new_place() {
    let mut e = engine("<p id=p>hello</p>");
    js(&mut e, "var p = document.getElementById('p'); p.style.paddingTop = '100px'; var r = document.createRange(); r.selectNodeContents(p.firstChild)");
    assert_eq!(num(&mut e, "r.getBoundingClientRect().top"), 100.0);
}

#[test]
fn scrolling_moves_text_boxes_up() {
    let mut e = engine("<div style='height: 3000px'><p id=p style='margin-top: 500px'>hello</p></div>");
    js(&mut e, "window.scrollTo(0, 200); var r = document.createRange(); r.selectNodeContents(document.getElementById('p').firstChild)");
    assert_eq!(num(&mut e, "r.getBoundingClientRect().top"), 300.0);
}

fn rgb(e: &NirvanaEngine, x: u32, y: u32) -> (u8, u8, u8) {
    let (w, _h) = e.dimensions();
    let p = e.pixels();
    let i = ((y as usize) * (w as usize) + (x as usize)) * 4;
    (p[i], p[i + 1], p[i + 2])
}

/// A pixel tinted by the selection highlight (the `Highlight` system colour): blue clearly
/// above red on a white page.
fn highlighted(c: (u8, u8, u8)) -> bool {
    c.2 > 200 && (c.0 as i32) < (c.2 as i32) - 40
}

#[test]
fn the_document_selection_is_painted() {
    let mut e = engine("<p id=p style='color: transparent'>xxxxxxxxxxxxxxxxxxxx</p>");
    // Invisible text: only the highlight shows.
    assert!(!highlighted(rgb(&e, 5, 15)));
    js(&mut e, "var t = document.getElementById('p').firstChild; getSelection().setBaseAndExtent(t, 0, t, 3)");
    e.render();
    assert!(highlighted(rgb(&e, 5, 15)), "{:?}", rgb(&e, 5, 15));
    // Past the third character, and below the line, nothing is painted.
    assert!(!highlighted(rgb(&e, 150, 15)));
    assert!(!highlighted(rgb(&e, 5, 45)));
    js(&mut e, "getSelection().removeAllRanges()");
    e.render();
    assert!(!highlighted(rgb(&e, 5, 15)));
}

#[test]
fn a_selection_moved_by_its_range_is_repainted() {
    let mut e = engine("<p id=p style='color: transparent'>xxxxxxxxxxxxxxxxxxxx</p>");
    js(&mut e, "var t = document.getElementById('p').firstChild, s = getSelection(); s.setBaseAndExtent(t, 0, t, 2); var r = s.getRangeAt(0)");
    e.render();
    assert!(highlighted(rgb(&e, 3, 15)));
    js(&mut e, "r.setStart(t, 10); r.setEnd(t, 12)");
    e.render();
    assert!(!highlighted(rgb(&e, 3, 15)));
    let x = num(&mut e, "Math.round((r.getBoundingClientRect().left + r.getBoundingClientRect().right) / 2)") as u32;
    assert!(highlighted(rgb(&e, x, 15)));
}

#[test]
fn a_caret_selection_paints_nothing() {
    let mut e = engine("<p id=p style='color: white'>xxxxxxxx</p>");
    js(&mut e, "getSelection().collapse(document.getElementById('p').firstChild, 2)");
    e.render();
    for x in [2, 10, 20, 30] {
        assert!(!highlighted(rgb(&e, x, 15)));
    }
}

#[test]
fn the_selection_is_painted_behind_the_text_in_the_highlight_colour() {
    // A span with `background: Highlight` and a selected span paint the same pixels.
    let mut e = engine("<div style='font-size: 40px; line-height: 1'><span id=s>MMMM</span></div>");
    let probe = |e: &NirvanaEngine| (0..60u32).map(|x| rgb(e, x, 20)).collect::<Vec<_>>();
    js(&mut e, "s.style.background = 'Highlight'");
    e.render();
    let styled = probe(&e);
    assert!(styled.contains(&(181, 213, 255)), "Highlight is the selection blue");
    assert!(styled.iter().any(|c| c.0 < 60), "the glyphs stay on top");
    js(&mut e, "s.style.background = ''; getSelection().selectAllChildren(s)");
    e.render();
    assert_eq!(probe(&e), styled);
}
