//! WHATWG DOM §4.2.3: appendChild, insertBefore, replaceChild and removeChild check the
//! tree they would build and throw the named DOMException instead of quietly doing nothing.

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

fn throws(e: &mut NirvanaEngine, body: &str) -> String {
    js(e, &format!("(function () {{ try {{ {body}; return 'no throw'; }} catch (x) {{ return x.name + (x.code ? ':' + x.code : ''); }} }})()"))
}

#[test]
fn a_node_cannot_be_inserted_into_itself_or_a_descendant() {
    let mut e = engine("<div id=a><div id=b></div></div>");
    assert_eq!(throws(&mut e, "a.appendChild(a)"), "HierarchyRequestError:3");
    assert_eq!(throws(&mut e, "b.appendChild(a)"), "HierarchyRequestError:3");
    assert_eq!(throws(&mut e, "b.insertBefore(a, null)"), "HierarchyRequestError:3");
    assert_eq!(js(&mut e, "a.firstChild === b && b.parentNode === a"), "true");
}

#[test]
fn text_and_comments_hold_no_children() {
    let mut e = engine("<p id=p>hi<!--c--></p>");
    assert_eq!(throws(&mut e, "p.firstChild.appendChild(document.createElement('i'))"), "HierarchyRequestError:3");
    assert_eq!(throws(&mut e, "p.lastChild.appendChild(document.createTextNode('x'))"), "HierarchyRequestError:3");
}

#[test]
fn reference_and_old_children_must_belong_to_the_parent() {
    let mut e = engine("<div id=a><i id=i></i></div><div id=b><u id=u></u></div>");
    assert_eq!(throws(&mut e, "a.insertBefore(document.createElement('s'), u)"), "NotFoundError:8");
    assert_eq!(throws(&mut e, "a.replaceChild(document.createElement('s'), u)"), "NotFoundError:8");
    assert_eq!(throws(&mut e, "a.removeChild(u)"), "NotFoundError:8");
    assert_eq!(js(&mut e, "u.parentNode === b && a.children.length"), "1");
}

#[test]
fn non_nodes_are_type_errors() {
    let mut e = engine("<div id=a></div>");
    assert_eq!(throws(&mut e, "a.appendChild(null)"), "TypeError");
    assert_eq!(throws(&mut e, "a.appendChild('text')"), "TypeError");
    assert_eq!(throws(&mut e, "a.insertBefore(document.createElement('i'), 5)"), "TypeError");
    assert_eq!(throws(&mut e, "a.removeChild(undefined)"), "TypeError");
    assert_eq!(throws(&mut e, "a.insertBefore(document.createElement('i'), null)"), "no throw");
}

#[test]
fn a_document_keeps_one_element_and_no_text() {
    let mut e = engine("<p>x</p>");
    assert_eq!(throws(&mut e, "document.appendChild(document.createElement('x'))"), "HierarchyRequestError:3");
    assert_eq!(throws(&mut e, "document.appendChild(document.createTextNode('t'))"), "HierarchyRequestError:3");
    assert_eq!(throws(&mut e, "var f = document.createDocumentFragment(); f.appendChild(document.createElement('a')); document.appendChild(f)"), "HierarchyRequestError:3");
    assert_eq!(js(&mut e, "var c = document.createComment('end'); document.appendChild(c) === c && document.lastChild === c"), "true");
    // With the document element gone, one element may come back, and it is the new root.
    assert_eq!(
        js(&mut e, "var old = document.documentElement; document.removeChild(old); var n = document.createElement('html'); document.insertBefore(n, document.firstChild); document.documentElement === n"),
        "true"
    );
    assert_eq!(throws(&mut e, "document.replaceChild(document.createElement('y'), document.documentElement)"), "no throw");
}

#[test]
fn insert_before_itself_and_replace_with_itself_are_no_ops() {
    let mut e = engine("<div id=a><i id=i></i><b id=b></b></div>");
    assert_eq!(js(&mut e, "a.insertBefore(i, i) === i && [].map.call(a.childNodes, function (n) { return n.id; }).join()"), "i,b");
    assert_eq!(js(&mut e, "a.replaceChild(b, b) === b && [].map.call(a.childNodes, function (n) { return n.id; }).join()"), "i,b");
    assert_eq!(js(&mut e, "a.replaceChild(b, i) === i && [].map.call(a.childNodes, function (n) { return n.id; }).join() + ':' + (i.parentNode === null)"), "b:true");
}

#[test]
fn replace_child_moves_live_ranges_as_a_remove_then_an_insert() {
    let mut e = engine("<p id=p><i id=i>x</i></p><p id=q></p>");
    // DOM §4.2.3: replacing removes the old child (collapsing a range around it) before
    // inserting the new one.
    assert_eq!(
        js(&mut e, "var r = document.createRange(); r.setStart(p, 0); r.setEnd(p, 1); p.replaceChild(q, i); [r.startContainer === p, r.startOffset, r.endOffset].join()"),
        "true,0,0"
    );
}

#[test]
fn replace_child_reports_both_records_to_mutation_observers() {
    let mut e = engine("<div id=a><i id=i></i></div>");
    js(&mut e, "window.recs = []; new MutationObserver(function (l) { l.forEach(function (m) { recs.push(m.addedNodes.length + '/' + m.removedNodes.length); }); }).observe(a, { childList: true }); a.replaceChild(document.createElement('b'), i);");
    e.render();
    assert_eq!(js(&mut e, "recs.length > 0 && recs.join()"), "1/1");
}
