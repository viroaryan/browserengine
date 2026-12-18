//! DOM Range, StaticRange, Selection and CharacterData (WHATWG DOM §4.10, §5 and the
//! Selection API). Ranges are live: boundary points kept in the document tree move with
//! every insertion, removal, text edit, split and normalize.

use nirvana_engine::engine::NirvanaEngine;

fn engine(body: &str) -> NirvanaEngine {
    let html = format!("<!DOCTYPE html><body>{body}</body>");
    let mut e = NirvanaEngine::new(800, 600);
    e.load_html(&html, None);
    e.render();
    e
}

fn js(e: &mut NirvanaEngine, expr: &str) -> String {
    e.evaluate_js(expr).expect("script runs")
}

/// Runs `body` and returns the name of the DOMException (or error type) it throws.
fn throws(e: &mut NirvanaEngine, body: &str) -> String {
    js(e, &format!("(function () {{ try {{ {body}; return 'no throw'; }} catch (x) {{ return x.name; }} }})()"))
}

const PTS: &str = "function pts(r) { function n(x) { return x.id || x.nodeName + (x.nodeType === 3 ? ':' + x.data : ''); } return n(r.startContainer) + ',' + r.startOffset + ',' + n(r.endContainer) + ',' + r.endOffset; }";

fn pts(e: &mut NirvanaEngine, range: &str) -> String {
    js(e, &format!("{PTS}; pts({range})"))
}

#[test]
fn a_new_range_is_collapsed_at_the_document_start() {
    let mut e = engine("<p id=p>hi</p>");
    assert_eq!(js(&mut e, "var r = document.createRange(); [r.startContainer === document, r.startOffset, r.collapsed, r instanceof Range, r instanceof AbstractRange].join()"), "true,0,true,true,true");
    assert_eq!(js(&mut e, "new Range().endContainer === document"), "true");
    assert_eq!(js(&mut e, "[Range.START_TO_START, Range.START_TO_END, Range.END_TO_END, Range.END_TO_START].join()"), "0,1,2,3");
}

#[test]
fn set_start_and_end_validate_offsets_and_node_types() {
    let mut e = engine("<p id=p>hello</p>");
    js(&mut e, "var r = document.createRange(), t = document.getElementById('p').firstChild");
    assert_eq!(throws(&mut e, "r.setStart(t, 6)"), "IndexSizeError");
    assert_eq!(throws(&mut e, "r.setStart(document.doctype, 0)"), "InvalidNodeTypeError");
    assert_eq!(throws(&mut e, "r.setStart(t)"), "TypeError");
    assert_eq!(throws(&mut e, "r.setStart({}, 0)"), "TypeError");
    assert_eq!(throws(&mut e, "r.setStartBefore(document)"), "InvalidNodeTypeError");
    assert_eq!(throws(&mut e, "r.setStart(t, 5)"), "no throw");
}

#[test]
fn a_start_after_the_end_collapses_the_range() {
    let mut e = engine("<p id=p>hello</p><p id=q>world</p>");
    js(&mut e, "var r = document.createRange(), p = document.getElementById('p'), q = document.getElementById('q'); r.setStart(p, 0); r.setEnd(q, 1)");
    assert_eq!(pts(&mut e, "r"), "p,0,q,1");
    js(&mut e, "r.setStart(q.firstChild, 2)");
    assert_eq!(pts(&mut e, "r"), "#text:world,2,q,1");
    js(&mut e, "r.setEnd(p, 0)");
    assert_eq!(pts(&mut e, "r"), "p,0,p,0");
}

#[test]
fn a_boundary_in_another_tree_collapses_to_it() {
    let mut e = engine("<p id=p>x</p>");
    js(&mut e, "var r = document.createRange(); r.selectNodeContents(document.getElementById('p')); var d = document.createElement('div'); d.id = 'd'; r.setEnd(d, 0)");
    assert_eq!(pts(&mut e, "r"), "d,0,d,0");
}

#[test]
fn select_node_and_select_node_contents() {
    let mut e = engine("<div id=d><b id=b>bold</b><i id=i>it</i></div>");
    js(&mut e, "var r = document.createRange(); r.selectNode(document.getElementById('i'))");
    assert_eq!(pts(&mut e, "r"), "d,1,d,2");
    js(&mut e, "r.selectNodeContents(document.getElementById('b').firstChild)");
    assert_eq!(pts(&mut e, "r"), "#text:bold,0,#text:bold,4");
    assert_eq!(js(&mut e, "r.toString()"), "bold");
    js(&mut e, "r.selectNodeContents(document.getElementById('d'))");
    assert_eq!(pts(&mut e, "r"), "d,0,d,2");
    assert_eq!(js(&mut e, "r.toString()"), "boldit");
}

#[test]
fn common_ancestor_and_collapse() {
    let mut e = engine("<div id=d><b id=b>bold</b><i id=i>it</i></div>");
    js(&mut e, "var r = document.createRange(); r.setStart(document.getElementById('b').firstChild, 1); r.setEnd(document.getElementById('i').firstChild, 1)");
    assert_eq!(js(&mut e, "r.commonAncestorContainer.id"), "d");
    assert_eq!(js(&mut e, "r.toString()"), "oldi");
    js(&mut e, "r.collapse(true)");
    assert_eq!(pts(&mut e, "r"), "#text:bold,1,#text:bold,1");
    assert_eq!(js(&mut e, "r.collapsed"), "true");
}

#[test]
fn compare_boundary_points_and_compare_point() {
    let mut e = engine("<div id=d><b id=b>bold</b><i id=i>it</i></div>");
    js(&mut e, "var d = document.getElementById('d'); var a = document.createRange(); a.setStart(d, 0); a.setEnd(d, 1); var b = document.createRange(); b.setStart(d, 1); b.setEnd(d, 2)");
    assert_eq!(js(&mut e, "[a.compareBoundaryPoints(Range.START_TO_START, b), a.compareBoundaryPoints(Range.END_TO_START, b), a.compareBoundaryPoints(Range.START_TO_END, b), b.compareBoundaryPoints(Range.END_TO_END, a)].join()"), "-1,-1,0,1");
    assert_eq!(throws(&mut e, "a.compareBoundaryPoints(4, b)"), "NotSupportedError");
    assert_eq!(js(&mut e, "a.compareBoundaryPoints(65536, b)"), "-1");
    assert_eq!(js(&mut e, "[a.comparePoint(d, 0), a.comparePoint(d, 2), a.comparePoint(document.body, 0)].join()"), "0,1,-1");
    assert_eq!(throws(&mut e, "a.comparePoint(document.createElement('x'), 0)"), "WrongDocumentError");
    assert_eq!(throws(&mut e, "a.comparePoint(d, 5)"), "IndexSizeError");
    assert_eq!(js(&mut e, "[a.isPointInRange(d, 1), a.isPointInRange(d, 2), a.isPointInRange(document.createElement('x'), 0)].join()"), "true,false,false");
    assert_eq!(js(&mut e, "[a.intersectsNode(document.getElementById('b')), a.intersectsNode(document.getElementById('i')), a.intersectsNode(d), a.intersectsNode(document)].join()"), "true,false,true,true");
}

#[test]
fn ranges_follow_insertions_and_removals() {
    let mut e = engine("<div id=d><b id=b>b</b><i id=i>i</i><u id=u>u</u></div>");
    js(&mut e, "var d = document.getElementById('d'); var r = document.createRange(); r.setStart(d, 1); r.setEnd(d, 3)");
    js(&mut e, "d.insertBefore(document.createElement('s'), d.firstChild)");
    assert_eq!(pts(&mut e, "r"), "d,2,d,4");
    js(&mut e, "d.removeChild(document.getElementById('i'))");
    assert_eq!(pts(&mut e, "r"), "d,2,d,3");
    js(&mut e, "r.selectNodeContents(document.getElementById('u'))");
    js(&mut e, "d.removeChild(document.getElementById('u'))");
    assert_eq!(pts(&mut e, "r"), "d,2,d,2");
}

#[test]
fn ranges_follow_text_edits() {
    let mut e = engine("<p id=p>hello world</p>");
    js(&mut e, "var t = document.getElementById('p').firstChild; var r = document.createRange(); r.setStart(t, 6); r.setEnd(t, 11)");
    assert_eq!(js(&mut e, "r.toString()"), "world");
    js(&mut e, "t.insertData(0, '>> ')");
    assert_eq!(js(&mut e, "r.startOffset + ',' + r.endOffset + ',' + r.toString()"), "9,14,world");
    js(&mut e, "t.deleteData(0, 3)");
    assert_eq!(js(&mut e, "r.toString()"), "world");
    js(&mut e, "t.replaceData(6, 5, 'there')");
    assert_eq!(js(&mut e, "r.startOffset + ',' + r.endOffset"), "6,6");
    js(&mut e, "t.data = 'reset'");
    assert_eq!(js(&mut e, "r.startOffset + ',' + r.endOffset"), "0,0");
}

#[test]
fn split_text_moves_boundaries_into_the_new_node() {
    let mut e = engine("<p id=p>abcdef</p>");
    js(&mut e, "var t = document.getElementById('p').firstChild; var r = document.createRange(); r.setStart(t, 2); r.setEnd(t, 5)");
    js(&mut e, "var n = t.splitText(3)");
    assert_eq!(js(&mut e, "[t.data, n.data, document.getElementById('p').childNodes.length].join()"), "abc,def,2");
    assert_eq!(pts(&mut e, "r"), "#text:abc,2,#text:def,2");
    assert_eq!(js(&mut e, "r.toString()"), "cde");
    assert_eq!(js(&mut e, "n.wholeText + '|' + t.wholeText"), "abcdef|abcdef");
    assert_eq!(throws(&mut e, "t.splitText(9)"), "IndexSizeError");
}

#[test]
fn normalize_merges_text_and_keeps_ranges() {
    let mut e = engine("<p id=p>ab</p>");
    js(&mut e, "var p = document.getElementById('p'); p.appendChild(document.createTextNode('cd')); p.appendChild(document.createTextNode('')); p.appendChild(document.createTextNode('ef'))");
    js(&mut e, "var r = document.createRange(); r.setStart(p.childNodes[1], 1); r.setEnd(p.childNodes[3], 1)");
    assert_eq!(js(&mut e, "r.toString()"), "de");
    js(&mut e, "p.normalize()");
    assert_eq!(js(&mut e, "p.childNodes.length + ',' + p.firstChild.data"), "1,abcdef");
    assert_eq!(pts(&mut e, "r"), "#text:abcdef,3,#text:abcdef,5");
}

#[test]
fn character_data_methods_check_offsets() {
    let mut e = engine("<p id=p>hello</p>");
    js(&mut e, "var t = document.getElementById('p').firstChild");
    assert_eq!(js(&mut e, "t.substringData(1, 3)"), "ell");
    assert_eq!(js(&mut e, "t.substringData(1, 100)"), "ello");
    assert_eq!(throws(&mut e, "t.substringData(6, 1)"), "IndexSizeError");
    assert_eq!(throws(&mut e, "t.insertData(6, 'x')"), "IndexSizeError");
    assert_eq!(throws(&mut e, "t.deleteData(6, 1)"), "IndexSizeError");
    js(&mut e, "t.appendData('!'); t.insertData(0, '¿'); t.deleteData(1, 1); t.replaceData(0, 1, '')");
    assert_eq!(js(&mut e, "t.data"), "ello!");
    js(&mut e, "t.insertData(2, '😀')");
    assert_eq!(js(&mut e, "t.data + '|' + t.length"), "el😀lo!|7");
}

#[test]
fn delete_contents_across_elements() {
    let mut e = engine("<div id=d><b id=b>bold</b>mid<i id=i>ital</i></div>");
    js(&mut e, "var d = document.getElementById('d'); var r = document.createRange(); r.setStart(document.getElementById('b').firstChild, 2); r.setEnd(document.getElementById('i').firstChild, 2)");
    js(&mut e, "r.deleteContents()");
    assert_eq!(js(&mut e, "d.innerHTML"), "<b id=\"b\">bo</b><i id=\"i\">al</i>");
    assert_eq!(pts(&mut e, "r"), "d,1,d,1");
}

#[test]
fn delete_contents_within_one_text_node() {
    let mut e = engine("<p id=p>hello world</p>");
    js(&mut e, "var t = document.getElementById('p').firstChild; var r = document.createRange(); r.setStart(t, 5); r.setEnd(t, 11); r.deleteContents()");
    assert_eq!(js(&mut e, "t.data + ',' + r.collapsed + ',' + r.startOffset"), "hello,true,5");
}

#[test]
fn extract_contents_moves_nodes_into_a_fragment() {
    let mut e = engine("<div id=d><b id=b>bold</b>mid<i id=i>ital</i></div>");
    js(&mut e, "var d = document.getElementById('d'); var r = document.createRange(); r.setStart(document.getElementById('b').firstChild, 2); r.setEnd(document.getElementById('i').firstChild, 2); var f = r.extractContents(); var w = document.createElement('div'); w.appendChild(f)");
    assert_eq!(js(&mut e, "w.innerHTML"), "<b id=\"b\">ld</b>mid<i id=\"i\">it</i>");
    assert_eq!(js(&mut e, "d.innerHTML"), "<b id=\"b\">bo</b><i id=\"i\">al</i>");
}

#[test]
fn clone_contents_leaves_the_document_alone() {
    let mut e = engine("<div id=d><b id=b>bold</b>mid<i id=i>ital</i></div>");
    js(&mut e, "var d = document.getElementById('d'); var r = document.createRange(); r.setStart(document.getElementById('b').firstChild, 2); r.setEnd(d, 2); var w = document.createElement('div'); w.appendChild(r.cloneContents())");
    assert_eq!(js(&mut e, "w.innerHTML"), "<b id=\"b\">ld</b>mid");
    assert_eq!(js(&mut e, "d.innerHTML"), "<b id=\"b\">bold</b>mid<i id=\"i\">ital</i>");
    assert_eq!(js(&mut e, "document.createRange().cloneContents().childNodes.length"), "0");
}

#[test]
fn insert_node_splits_text_and_extends_a_collapsed_range() {
    let mut e = engine("<p id=p>helloworld</p>");
    js(&mut e, "var p = document.getElementById('p'); var r = document.createRange(); r.setStart(p.firstChild, 5); r.collapse(true); var s = document.createElement('span'); s.textContent = ' '; r.insertNode(s)");
    assert_eq!(js(&mut e, "p.innerHTML"), "hello<span> </span>world");
    assert_eq!(pts(&mut e, "r"), "#text:hello,5,p,2");
    assert_eq!(js(&mut e, "r.toString()"), " ");
    assert_eq!(throws(&mut e, "r.insertNode(p)"), "HierarchyRequestError");
}

#[test]
fn surround_contents_wraps_the_selection() {
    let mut e = engine("<p id=p>hello world</p>");
    js(&mut e, "var p = document.getElementById('p'); var r = document.createRange(); r.setStart(p.firstChild, 6); r.setEnd(p.firstChild, 11); var b = document.createElement('b'); r.surroundContents(b)");
    assert_eq!(js(&mut e, "p.innerHTML"), "hello <b>world</b>");
    assert_eq!(pts(&mut e, "r"), "p,1,p,2");
}

#[test]
fn surround_contents_refuses_a_partly_selected_element() {
    let mut e = engine("<div id=d><b id=b>bold</b>mid</div>");
    js(&mut e, "var r = document.createRange(); r.setStart(document.getElementById('b').firstChild, 1); r.setEnd(document.getElementById('d'), 2)");
    assert_eq!(throws(&mut e, "r.surroundContents(document.createElement('i'))"), "InvalidStateError");
    assert_eq!(throws(&mut e, "document.createRange().surroundContents(document.createDocumentFragment())"), "InvalidNodeTypeError");
}

#[test]
fn clone_range_is_independent() {
    let mut e = engine("<p id=p>abc</p>");
    js(&mut e, "var r = document.createRange(); r.selectNodeContents(document.getElementById('p')); var c = r.cloneRange(); c.collapse(false)");
    assert_eq!(pts(&mut e, "r"), "p,0,p,1");
    assert_eq!(pts(&mut e, "c"), "p,1,p,1");
}

#[test]
fn static_range_does_not_move() {
    let mut e = engine("<p id=p>abc</p>");
    js(&mut e, "var p = document.getElementById('p'); var s = new StaticRange({startContainer: p.firstChild, startOffset: 1, endContainer: p.firstChild, endOffset: 9})");
    assert_eq!(js(&mut e, "[s.startOffset, s.endOffset, s.collapsed, s instanceof AbstractRange].join()"), "1,9,false,true");
    js(&mut e, "p.firstChild.data = ''");
    assert_eq!(js(&mut e, "s.endOffset"), "9");
    assert_eq!(throws(&mut e, "new StaticRange({startContainer: document.doctype, startOffset: 0, endContainer: p, endOffset: 0})"), "InvalidNodeTypeError");
    assert_eq!(throws(&mut e, "new StaticRange({})"), "TypeError");
}

#[test]
fn selection_tracks_anchor_focus_and_direction() {
    let mut e = engine("<p id=p>hello world</p>");
    js(&mut e, "var s = getSelection(), t = document.getElementById('p').firstChild");
    assert_eq!(js(&mut e, "[s.rangeCount, s.type, s.isCollapsed, s.anchorNode, s === document.getSelection()].join()"), "0,None,true,,true");
    js(&mut e, "s.setBaseAndExtent(t, 8, t, 2)");
    assert_eq!(js(&mut e, "[s.anchorOffset, s.focusOffset, s.direction, s.type, s.toString()].join()"), "8,2,backward,Range,llo wo");
    assert_eq!(js(&mut e, "var r = s.getRangeAt(0); r.startOffset + ',' + r.endOffset"), "2,8");
    js(&mut e, "s.collapse(t, 3)");
    assert_eq!(js(&mut e, "[s.type, s.isCollapsed, s.direction, s.anchorOffset].join()"), "Caret,true,none,3");
    js(&mut e, "s.extend(t, 5)");
    assert_eq!(js(&mut e, "[s.direction, s.toString()].join()"), "forward,lo");
    js(&mut e, "s.extend(t, 1)");
    assert_eq!(js(&mut e, "[s.direction, s.anchorOffset, s.focusOffset, s.toString()].join()"), "backward,3,1,el");
    js(&mut e, "s.removeAllRanges()");
    assert_eq!(js(&mut e, "s.rangeCount"), "0");
    assert_eq!(throws(&mut e, "s.getRangeAt(0)"), "IndexSizeError");
    assert_eq!(throws(&mut e, "s.extend(t, 1)"), "InvalidStateError");
    assert_eq!(throws(&mut e, "new Selection()"), "TypeError");
}

#[test]
fn selection_add_range_shares_the_live_range() {
    let mut e = engine("<p id=p>hello</p>");
    js(&mut e, "var s = getSelection(), r = document.createRange(); r.selectNodeContents(document.getElementById('p')); s.addRange(r)");
    assert_eq!(js(&mut e, "[s.rangeCount, s.getRangeAt(0) === r, s.toString()].join()"), "1,true,hello");
    js(&mut e, "var r2 = document.createRange(); s.addRange(r2)");
    assert_eq!(js(&mut e, "s.getRangeAt(0) === r"), "true");
    js(&mut e, "r.collapse(true)");
    assert_eq!(js(&mut e, "s.type"), "Caret");
    assert_eq!(throws(&mut e, "s.removeRange(r2)"), "NotFoundError");
    js(&mut e, "s.removeRange(r)");
    assert_eq!(js(&mut e, "s.rangeCount"), "0");
}

#[test]
fn selection_select_all_children_contains_node_and_delete() {
    let mut e = engine("<div id=d><b id=b>bold</b><i id=i>it</i></div><p id=p>out</p>");
    js(&mut e, "var s = getSelection(); s.selectAllChildren(document.getElementById('d'))");
    assert_eq!(js(&mut e, "s.toString()"), "boldit");
    assert_eq!(js(&mut e, "[s.containsNode(document.getElementById('b')), s.containsNode(document.getElementById('p')), s.containsNode(document.getElementById('d')), s.containsNode(document.getElementById('d'), true)].join()"), "true,false,true,true");
    js(&mut e, "s.deleteFromDocument()");
    assert_eq!(js(&mut e, "document.getElementById('d').childNodes.length + ',' + s.isCollapsed"), "0,true");
    js(&mut e, "s.collapseToEnd()");
    assert_eq!(js(&mut e, "s.getComposedRanges().length"), "1");
    js(&mut e, "s.collapse(null)");
    assert_eq!(throws(&mut e, "s.collapseToStart()"), "InvalidStateError");
}

#[test]
fn utf16_offsets_count_surrogate_pairs() {
    let mut e = engine("<p id=p>a😀b</p>");
    js(&mut e, "var t = document.getElementById('p').firstChild; var r = document.createRange(); r.setStart(t, 3); r.setEnd(t, 4)");
    assert_eq!(js(&mut e, "t.length + ',' + r.toString()"), "4,b");
    js(&mut e, "t.insertData(0, '😀')");
    assert_eq!(js(&mut e, "r.startOffset + ',' + r.endOffset + ',' + r.toString()"), "5,6,b");
}


#[test]
fn dom_exceptions_carry_their_legacy_code_and_constants() {
    let mut e = engine("<p id=p>hi</p>");
    assert_eq!(js(&mut e, "var x = new DOMException('m', 'IndexSizeError'); [x.name, x.message, x.code, x instanceof DOMException, x instanceof Error, String(x)].join('|')"), "IndexSizeError|m|1|true|true|IndexSizeError: m");
    assert_eq!(js(&mut e, "[DOMException.INVALID_NODE_TYPE_ERR, DOMException.prototype.NOT_FOUND_ERR, new DOMException().name, new DOMException().code, new DOMException('a', 'Custom').code].join()"), "24,8,Error,0,0");
    assert_eq!(js(&mut e, "(function () { try { document.createRange().selectNode(document); } catch (x) { return x.name + ':' + x.code; } })()"), "InvalidNodeTypeError:24");
    assert_eq!(js(&mut e, "Object.prototype.hasOwnProperty.call(new DOMException('m','X'), 'message')"), "false");
}
