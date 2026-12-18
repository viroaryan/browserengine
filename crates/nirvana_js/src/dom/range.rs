//! Natives behind DOM `Range`, `Selection` and `CharacterData` (WHATWG DOM §4.10, §5).
//!
//! Live ranges are stored in the document's `DomTree`, which moves their boundary points
//! on every insertion, removal, text change, split and normalize. The JS side
//! (`range_prelude.js`) keeps only a range id and implements the algorithms that are
//! defined in terms of DOM operations (`deleteContents`, `extractContents`,
//! `cloneContents`, `insertNode`, `surroundContents`) on top of the node methods.
//!
//! Offsets crossing this boundary are in UTF-16 code units, as JS sees strings; the tree
//! counts Unicode scalar values, so text offsets are converted here.

use std::cmp::Ordering;

use nirvana_dom::range_selection::{compare_boundary_points_raw, compare_document_position, node_length, root_of};
use nirvana_dom::{BoundaryPoint, DomTree, NodeId, Range};
use priti12::{Value, Vm};

use crate::dom::element::wrap;
use crate::dom::DomHandle;
use crate::host::{arg, arg_num, arg_str, array, eval_cached_prelude, global_set, host_fn, js_str, node_id};

const RANGE_PRELUDE: &str = include_str!("range_prelude.js");

/// UTF-16 length of `s`.
pub fn utf16_len(s: &str) -> usize {
    s.chars().map(char::len_utf16).sum()
}

/// The scalar-value offset of UTF-16 offset `u` in `s` (an offset inside a surrogate pair
/// rounds down to the pair's start; past the end clamps to the length).
pub fn utf16_to_char(s: &str, u: usize) -> usize {
    let mut units = 0;
    for (i, c) in s.chars().enumerate() {
        let next = units + c.len_utf16();
        if next > u {
            return i;
        }
        units = next;
    }
    s.chars().count()
}

/// The UTF-16 offset of scalar-value offset `c` in `s`.
pub fn char_to_utf16(s: &str, c: usize) -> usize {
    s.chars().take(c).map(char::len_utf16).sum()
}

/// A node's length as JS sees it: UTF-16 units of character data, else its child count.
pub fn js_node_length(dom: &DomTree, node: NodeId) -> usize {
    match dom.character_data(node) {
        Some(s) => utf16_len(s),
        None => node_length(dom, node).unwrap_or(0),
    }
}

/// A JS offset into `node` as a tree offset.
fn to_tree_offset(dom: &DomTree, node: NodeId, js: usize) -> usize {
    match dom.character_data(node) {
        Some(s) => utf16_to_char(s, js),
        None => js,
    }
}

/// A tree offset into `node` as a JS offset.
fn to_js_offset(dom: &DomTree, node: NodeId, tree: usize) -> usize {
    match dom.character_data(node) {
        Some(s) => char_to_utf16(s, tree),
        None => tree,
    }
}

fn offset_arg(vm: &mut Vm, args: &[Value], i: usize) -> usize {
    let n = arg_num(vm, args, i, 0.0);
    if n.is_finite() && n > 0.0 { n as usize } else { 0 }
}

fn range_id(vm: &mut Vm, args: &[Value]) -> u64 {
    arg_num(vm, args, 0, -1.0).max(0.0) as u64
}

/// Installs the range natives; call before evaluating the range prelude.
pub fn install_natives(vm: &mut Vm, handle: &DomHandle) {
    // `__nirvanaRangeNew()`: a new live range at (document, 0); returns its id.
    let h = handle.clone();
    let f = host_fn(vm, "__nirvanaRangeNew", 0, move |_vm, _this, _args, _| {
        let mut dom = h.dom.borrow_mut();
        let root = dom.root_id();
        Ok(Value::Number(dom.live_ranges_mut().create(root) as f64))
    });
    global_set(vm, "__nirvanaRangeNew", Value::Object(f));

    // `__nirvanaRangeDrop(id)`: the JS range was collected; stop tracking it.
    let h = handle.clone();
    let f = host_fn(vm, "__nirvanaRangeDrop", 1, move |vm, _this, args, _| {
        let id = range_id(vm, args);
        if let Ok(mut dom) = h.dom.try_borrow_mut() {
            dom.live_ranges_mut().remove(id);
        } else {
            // A drop can arrive while the tree is borrowed: retry on the next drop.
            h.pending_range_drops.borrow_mut().push(id);
        }
        Ok(Value::Undefined)
    });
    global_set(vm, "__nirvanaRangeDrop", Value::Object(f));

    // `__nirvanaRangeGet(id)`: `[startNode, startOffset, endNode, endOffset]`.
    let h = handle.clone();
    let f = host_fn(vm, "__nirvanaRangeGet", 1, move |vm, _this, args, _| {
        let id = range_id(vm, args);
        let points = {
            let mut dom = h.dom.borrow_mut();
            let drops: Vec<u64> = std::mem::take(&mut *h.pending_range_drops.borrow_mut());
            for d in drops {
                dom.live_ranges_mut().remove(d);
            }
            dom.live_ranges().get(id).map(|r| {
                let (s, e) = (r.start(), r.end());
                (
                    s.container,
                    to_js_offset(&dom, s.container, s.offset),
                    e.container,
                    to_js_offset(&dom, e.container, e.offset),
                )
            })
        };
        let Some((sc, so, ec, eo)) = points else { return Ok(Value::Null) };
        let sv = wrap_node(vm, &h, sc)?;
        let ev = wrap_node(vm, &h, ec)?;
        Ok(array(vm, vec![sv, Value::Number(so as f64), ev, Value::Number(eo as f64)]))
    });
    global_set(vm, "__nirvanaRangeGet", Value::Object(f));

    // `__nirvanaRangeSet(id, startNode, startOffset, endNode, endOffset)`: sets both
    // points, already validated by the caller.
    let h = handle.clone();
    let f = host_fn(vm, "__nirvanaRangeSet", 5, move |vm, _this, args, _| {
        let id = range_id(vm, args);
        let (Some(sc), Some(ec)) = (node_of(vm, &h, &arg(args, 1)), node_of(vm, &h, &arg(args, 3))) else {
            return Ok(Value::Bool(false));
        };
        let (so, eo) = (offset_arg(vm, args, 2), offset_arg(vm, args, 4));
        let mut dom = h.dom.borrow_mut();
        let start = BoundaryPoint::new(sc, to_tree_offset(&dom, sc, so));
        let end = BoundaryPoint::new(ec, to_tree_offset(&dom, ec, eo));
        let Some(r) = dom.live_ranges_mut().get_mut(id) else { return Ok(Value::Bool(false)) };
        *r = Range::from_points(start, end);
        if dom.selection_range() == Some(id) {
            dom.selection_moved();
            drop(dom);
            mark_changed(&h);
        }
        Ok(Value::Bool(true))
    });
    global_set(vm, "__nirvanaRangeSet", Value::Object(f));

    // `__nirvanaSetSelection(id | null)`: the live range the document's selection holds,
    // which the page paints as a highlight.
    let h = handle.clone();
    let f = host_fn(vm, "__nirvanaSetSelection", 1, move |vm, _this, args, _| {
        let v = arg(args, 0);
        let id = if v.is_nullish() { None } else { Some(range_id(vm, args)) };
        let changed = {
            let mut dom = h.dom.borrow_mut();
            let before = dom.version();
            dom.set_selection_range(id);
            dom.version() != before
        };
        if changed {
            mark_changed(&h);
        }
        Ok(Value::Undefined)
    });
    global_set(vm, "__nirvanaSetSelection", Value::Object(f));

    // `__nirvanaDocChildren()`: the document node's children (comments and the document
    // element) as wrappers, in tree order.
    let h = handle.clone();
    let f = host_fn(vm, "__nirvanaDocChildren", 0, move |vm, _this, _args, _| {
        let kids = {
            let dom = h.dom.borrow();
            dom.children(dom.root_id())
        };
        let mut items = Vec::with_capacity(kids.len());
        for k in kids {
            items.push(wrap(vm, &h, Some(k))?);
        }
        Ok(array(vm, items))
    });
    global_set(vm, "__nirvanaDocChildren", Value::Object(f));

    // `__nirvanaElementName(el)`: `[namespaceURI, prefix, localName]` of an element, or
    // `null` for anything else.
    let h = handle.clone();
    let f = host_fn(vm, "__nirvanaElementName", 1, move |vm, _this, args, _| {
        let Some(n) = node_of(vm, &h, &arg(args, 0)) else { return Ok(Value::Null) };
        let name = h.dom.borrow().element_name(n);
        let Some(name) = name else { return Ok(Value::Null) };
        let opt = |s: Option<String>| s.map(|v| js_str(&v)).unwrap_or(Value::Null);
        Ok(array(vm, vec![opt(name.namespace), opt(name.prefix), js_str(&name.local_name)]))
    });
    global_set(vm, "__nirvanaElementName", Value::Object(f));

    // `__nirvanaComparePosition(reference, other)`: the `compareDocumentPosition` bitmask
    // for two tree nodes, or `null` when either argument is not a tree node.
    let h = handle.clone();
    let f = host_fn(vm, "__nirvanaComparePosition", 2, move |vm, _this, args, _| {
        let (Some(a), Some(b)) = (node_of(vm, &h, &arg(args, 0)), node_of(vm, &h, &arg(args, 1))) else {
            return Ok(Value::Null);
        };
        let dom = h.dom.borrow();
        Ok(Value::Number(f64::from(compare_document_position(&dom, a, b))))
    });
    global_set(vm, "__nirvanaComparePosition", Value::Object(f));

    // `__nirvanaBoundaryCompare(a, aOffset, b, bOffset)`: -1, 0 or 1 in tree order, or
    // `null` when the nodes are in different trees.
    let h = handle.clone();
    let f = host_fn(vm, "__nirvanaBoundaryCompare", 4, move |vm, _this, args, _| {
        let (Some(a), Some(b)) = (node_of(vm, &h, &arg(args, 0)), node_of(vm, &h, &arg(args, 2))) else {
            return Ok(Value::Null);
        };
        let (ao, bo) = (offset_arg(vm, args, 1), offset_arg(vm, args, 3));
        let dom = h.dom.borrow();
        let pa = BoundaryPoint::new(a, to_tree_offset(&dom, a, ao));
        let pb = BoundaryPoint::new(b, to_tree_offset(&dom, b, bo));
        Ok(match compare_boundary_points_raw(&dom, pa, pb) {
            Ok(Ordering::Less) => Value::Number(-1.0),
            Ok(Ordering::Equal) => Value::Number(0.0),
            Ok(Ordering::Greater) => Value::Number(1.0),
            Err(_) => Value::Null,
        })
    });
    global_set(vm, "__nirvanaBoundaryCompare", Value::Object(f));

    // `__nirvanaNodeLength(node)`: the DOM length (UTF-16 units of text, else children).
    let h = handle.clone();
    let f = host_fn(vm, "__nirvanaNodeLength", 1, move |vm, _this, args, _| {
        let Some(n) = node_of(vm, &h, &arg(args, 0)) else { return Ok(Value::Number(0.0)) };
        Ok(Value::Number(js_node_length(&h.dom.borrow(), n) as f64))
    });
    global_set(vm, "__nirvanaNodeLength", Value::Object(f));

    // `__nirvanaNodeIndex(node)`: its index among its parent's children.
    let h = handle.clone();
    let f = host_fn(vm, "__nirvanaNodeIndex", 1, move |vm, _this, args, _| {
        let Some(n) = node_of(vm, &h, &arg(args, 0)) else { return Ok(Value::Number(0.0)) };
        Ok(Value::Number(h.dom.borrow().index_in_parent(n) as f64))
    });
    global_set(vm, "__nirvanaNodeIndex", Value::Object(f));

    // `__nirvanaTreeRoot(node)`: the root of the tree holding `node` (shadow boundaries
    // are not crossed, as the tree stores shadow nodes under their host).
    let h = handle.clone();
    let f = host_fn(vm, "__nirvanaTreeRoot", 1, move |vm, _this, args, _| {
        let Some(n) = node_of(vm, &h, &arg(args, 0)) else { return Ok(Value::Null) };
        let root = root_of(&h.dom.borrow(), n);
        wrap_node(vm, &h, root)
    });
    global_set(vm, "__nirvanaTreeRoot", Value::Object(f));

    // `__nirvanaReplaceData(node, offset, count, data)`: WHATWG "replace data"; returns
    // `null`, or the name of the exception to throw.
    let h = handle.clone();
    let f = host_fn(vm, "__nirvanaReplaceData", 4, move |vm, _this, args, _| {
        let Some(n) = node_of(vm, &h, &arg(args, 0)) else { return Ok(js_str("InvalidNodeTypeError")) };
        let (off, count) = (offset_arg(vm, args, 1), offset_arg(vm, args, 2));
        let data = arg_str(vm, args, 3)?;
        let mut dom = h.dom.borrow_mut();
        let Some(text) = dom.character_data(n) else { return Ok(js_str("InvalidNodeTypeError")) };
        if off > utf16_len(text) {
            return Ok(js_str("IndexSizeError"));
        }
        let start = utf16_to_char(text, off);
        let end = utf16_to_char(text, off.saturating_add(count));
        let result = dom.replace_data(n, start, end - start, &data);
        drop(dom);
        mark_changed(&h);
        Ok(match result {
            Ok(()) => Value::Null,
            Err(_) => js_str("IndexSizeError"),
        })
    });
    global_set(vm, "__nirvanaReplaceData", Value::Object(f));

    // `__nirvanaSplitText(node, offset)`: the new tail node, or the name of the exception.
    let h = handle.clone();
    let f = host_fn(vm, "__nirvanaSplitText", 2, move |vm, _this, args, _| {
        let Some(n) = node_of(vm, &h, &arg(args, 0)) else { return Ok(js_str("InvalidNodeTypeError")) };
        let off = offset_arg(vm, args, 1);
        let result = {
            let mut dom = h.dom.borrow_mut();
            let Some(text) = dom.character_data(n) else { return Ok(js_str("InvalidNodeTypeError")) };
            if off > utf16_len(text) {
                return Ok(js_str("IndexSizeError"));
            }
            let at = utf16_to_char(text, off);
            dom.split_text(n, at)
        };
        mark_changed(&h);
        match result {
            Ok(tail) => wrap_node(vm, &h, tail),
            Err(_) => Ok(js_str("IndexSizeError")),
        }
    });
    global_set(vm, "__nirvanaSplitText", Value::Object(f));

    // `__nirvanaNormalize(node)`: `Node.normalize()`.
    let h = handle.clone();
    let f = host_fn(vm, "__nirvanaNormalize", 1, move |vm, _this, args, _| {
        if let Some(n) = node_of(vm, &h, &arg(args, 0)) {
            h.dom.borrow_mut().normalize(n);
            mark_changed(&h);
        }
        Ok(Value::Undefined)
    });
    global_set(vm, "__nirvanaNormalize", Value::Object(f));

    install_geometry_natives(vm, handle);
    install_xml_node_natives(vm, handle);
}

/// Natives for the XML-only node kinds: `ProcessingInstruction` and `CDATASection`.
fn install_xml_node_natives(vm: &mut Vm, handle: &DomHandle) {
    // `__nirvanaCreatePI(target, data)`, validated by the prelude.
    let h = handle.clone();
    let f = host_fn(vm, "__nirvanaCreatePI", 2, move |vm, _this, args, _| {
        let target = arg_str(vm, args, 0)?;
        let data = arg_str(vm, args, 1)?;
        let id = h.dom.borrow_mut().create_processing_instruction(&target, &data);
        wrap_node(vm, &h, id)
    });
    global_set(vm, "__nirvanaCreatePI", Value::Object(f));

    // `__nirvanaCreateCData(data)`, validated by the prelude.
    let h = handle.clone();
    let f = host_fn(vm, "__nirvanaCreateCData", 1, move |vm, _this, args, _| {
        let data = arg_str(vm, args, 0)?;
        let id = h.dom.borrow_mut().create_cdata_section(&data);
        wrap_node(vm, &h, id)
    });
    global_set(vm, "__nirvanaCreateCData", Value::Object(f));

    // `__nirvanaPITarget(node)`: a processing instruction's target, or null.
    let h = handle.clone();
    let f = host_fn(vm, "__nirvanaPITarget", 1, move |vm, _this, args, _| {
        let Some(n) = node_of(vm, &h, &arg(args, 0)) else { return Ok(Value::Null) };
        match h.dom.borrow().char_kind(n) {
            Some(nirvana_dom::CharKind::ProcessingInstruction(t)) => Ok(js_str(t)),
            _ => Ok(Value::Null),
        }
    });
    global_set(vm, "__nirvanaPITarget", Value::Object(f));
}

/// Natives for where text was painted, in viewport (client) coordinates.
fn install_geometry_natives(vm: &mut Vm, handle: &DomHandle) {
    // `__nirvanaTextRects(text, from, to)` -> [x, y, w, h, ...]: the line pieces of UTF-16
    // offsets `[from, to)` of a Text node.
    let h = handle.clone();
    let f = host_fn(vm, "__nirvanaTextRects", 3, move |vm, _this, args, _| {
        let Some(n) = node_of(vm, &h, &arg(args, 0)) else { return Ok(array(vm, Vec::new())) };
        let (from, to) = (offset_arg(vm, args, 1), offset_arg(vm, args, 2));
        h.flush_layout(super::FlushKind::Layout);
        let Some(text) = h.text_layout.borrow().clone() else { return Ok(array(vm, Vec::new())) };
        let rects = {
            let dom = h.dom.borrow();
            let (a, b) = (to_tree_offset(&dom, n, from), to_tree_offset(&dom, n, to));
            text.text_rects(&dom, n, a, b.max(a))
        };
        Ok(rect_array(vm, &h, n, &rects))
    });
    global_set(vm, "__nirvanaTextRects", Value::Object(f));

    // `__nirvanaLineRects(element)` -> [x, y, w, h, ...]: the line boxes of its text.
    let h = handle.clone();
    let f = host_fn(vm, "__nirvanaLineRects", 1, move |vm, _this, args, _| {
        let Some(n) = node_of(vm, &h, &arg(args, 0)) else { return Ok(array(vm, Vec::new())) };
        h.flush_layout(super::FlushKind::Layout);
        let Some(text) = h.text_layout.borrow().clone() else { return Ok(array(vm, Vec::new())) };
        let rects = text.line_rects(&h.dom.borrow(), n);
        Ok(rect_array(vm, &h, n, &rects))
    });
    global_set(vm, "__nirvanaLineRects", Value::Object(f));

    // `__nirvanaCaretAt(x, y)` -> [node, offset] or null: the caret at a viewport point,
    // in the text of the topmost thing painted there (CSSOM View 5.1).
    let h = handle.clone();
    let f = host_fn(vm, "__nirvanaCaretAt", 2, move |vm, _this, args, _| {
        let (x, y) = (arg_num(vm, args, 0, f64::NAN) as f32, arg_num(vm, args, 1, f64::NAN) as f32);
        if !x.is_finite() || !y.is_finite() {
            return Ok(Value::Null);
        }
        h.flush_layout(super::FlushKind::Layout);
        let (vw, vh) = h.viewport.get();
        if x < 0.0 || y < 0.0 || x > vw || y > vh {
            return Ok(Value::Null);
        }
        let Some(tester) = h.hit_tester.borrow().clone() else { return Ok(Value::Null) };
        let (sx, sy) = *h.scroll_offset.borrow();
        let Some(&hit) = tester(x, y, sx, sy).first() else { return Ok(Value::Null) };
        let (dx, dy) = client_shift(&h, hit);
        let text = h.text_layout.borrow().clone();
        let caret = text.and_then(|t| t.caret_at(&h.dom.borrow(), Some(hit), x + dx, y + dy));
        let (node, offset) = match caret {
            Some((node, at)) => (node, to_js_offset(&h.dom.borrow(), node, at)),
            None => (hit, 0),
        };
        let nv = wrap_node(vm, &h, node)?;
        Ok(array(vm, vec![nv, Value::Number(offset as f64)]))
    });
    global_set(vm, "__nirvanaCaretAt", Value::Object(f));
}

/// The page-to-viewport shift of the boxes of `id`: the page scroll (none inside a
/// fixed box) plus the scroll of every scrolled ancestor.
fn client_shift(h: &DomHandle, id: NodeId) -> (f32, f32) {
    let (ex, ey) = super::element::scrolled_shift(h, id);
    let fixed = {
        let rects = h.layout_rects.borrow();
        let dom = h.dom.borrow();
        let mut cur = Some(id);
        let mut fixed = false;
        while let Some(n) = cur {
            if rects.get(&n).is_some_and(|r| r[4] != 0.0) {
                fixed = true;
                break;
            }
            cur = dom.parent(n);
        }
        fixed
    };
    let (sx, sy) = if fixed { (0.0, 0.0) } else { *h.scroll_offset.borrow() };
    (ex + sx, ey + sy)
}

/// Page rects of `node`'s boxes as a flat JS array of viewport rects.
fn rect_array(vm: &mut Vm, h: &DomHandle, node: NodeId, rects: &[[f32; 4]]) -> Value {
    let (dx, dy) = client_shift(h, node);
    let mut items = Vec::with_capacity(rects.len() * 4);
    for r in rects {
        items.extend([r[0] - dx, r[1] - dy, r[2], r[3]].map(|v| Value::Number(v as f64)));
    }
    array(vm, items)
}

/// The JS object for `node`: the global `document` for the document node, which has no
/// cached element wrapper of its own.
fn wrap_node(vm: &mut Vm, h: &DomHandle, node: NodeId) -> crate::host::R {
    if h.dom.borrow().node_type(node) == Some(nirvana_dom::NodeType::Document) {
        return Ok(crate::host::global_get(vm, "document"));
    }
    wrap(vm, h, Some(node))
}

/// The tree node behind a JS node object; the global `document` stands for the
/// document node.
fn node_of(vm: &mut Vm, h: &DomHandle, v: &Value) -> Option<NodeId> {
    if let Some(id) = node_id(vm, v) {
        return Some(id);
    }
    let doc = crate::host::global_get(vm, "document");
    if v.as_object().is_some() && v.as_object() == doc.as_object() {
        return Some(h.dom.borrow().root_id());
    }
    None
}

fn mark_changed(h: &DomHandle) {
    *h.mutated.borrow_mut() = true;
    h.dom_version.set(h.dom_version.get().wrapping_add(1));
}

/// Evaluates the range prelude; call after the DOM prelude.
pub fn eval_prelude(vm: &mut Vm) {
    if let Err(e) = eval_cached_prelude!(vm, RANGE_PRELUDE, "nirvana:range_prelude") {
        eprintln!("nirvana_js: range prelude failed: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_offsets_round_trip() {
        let s = "a\u{1F600}b";
        assert_eq!(utf16_len(s), 4);
        assert_eq!(utf16_to_char(s, 0), 0);
        assert_eq!(utf16_to_char(s, 1), 1);
        // Inside the surrogate pair rounds down to its start.
        assert_eq!(utf16_to_char(s, 2), 1);
        assert_eq!(utf16_to_char(s, 3), 2);
        assert_eq!(utf16_to_char(s, 4), 3);
        assert_eq!(utf16_to_char(s, 99), 3);
        assert_eq!(char_to_utf16(s, 2), 3);
    }
}
