//! `document.execCommand` and the `queryCommand*` family, run by the DOM crate's
//! [`RichEditor`] on the page's own tree and the document's selection
//! (HTML Editing APIs, "execCommand"). Each call borrows the tree into an editor, runs
//! the command at the current selection, then puts the tree and the moved selection back.

use std::cell::RefCell;
use std::rc::Rc;

use nirvana_dom::{BoundaryPoint, DomTree, EditCommand, NodeId, Range, RichEditor};
use priti12::{Value, Vm};

use crate::dom::DomHandle;
use crate::host::{arg, global_set, host_fn, js_str, to_str};

/// Runs `f` with an editor whose selection is the document's selection. Returns `None`
/// when there is no selection; the tree always goes back into the handle.
fn with_editor<T>(handle: &DomHandle, f: impl FnOnce(&mut RichEditor) -> T) -> Option<T> {
    let mut dom = handle.dom.borrow_mut();
    let sel_id = dom.selection_range()?;
    let range = *dom.live_ranges().get(sel_id)?;
    let tree: DomTree = std::mem::take(&mut *dom);
    let mut editor = RichEditor::from_tree(tree);
    let (s, e) = (range.start(), range.end());
    let placed = editor
        .selection
        .set_base_and_extent(&editor.tree, &mut editor.registry, s.container, s.offset, e.container, e.offset)
        .is_ok();
    let out = placed.then(|| f(&mut editor));
    // Put the moved selection back into the document's live range.
    let moved = editor
        .selection
        .active_range_id()
        .and_then(|id| editor.registry.get(id))
        .map(|r| (r.start(), r.end()));
    *dom = editor.tree;
    if let Some((a, b)) = moved
        && let Some(r) = dom.live_ranges_mut().get_mut(sel_id)
    {
        *r = Range::from_points(BoundaryPoint::new(a.container, a.offset), BoundaryPoint::new(b.container, b.offset));
    }
    out
}

/// The editing host (`contenteditable`, or an editable `<html>` in design mode) the
/// selection starts in, if any.
fn selection_host(handle: &DomHandle) -> Option<NodeId> {
    let dom = handle.dom.borrow();
    let r = dom.selection_range().and_then(|id| dom.live_ranges().get(id))?;
    let mut cur = Some(r.start_container());
    while let Some(n) = cur {
        if let Some(v) = dom.get_attribute(n, "contenteditable") {
            return (!v.trim().eq_ignore_ascii_case("false")).then_some(n);
        }
        cur = dom.parent(n);
    }
    None
}

fn selection_is_editable(handle: &DomHandle) -> bool {
    selection_host(handle).is_some()
}

/// One undoable edit: the editing host and its children from before the edit (kept
/// detached), with the host's markup right after it, to tell whether something else
/// changed the host since (then the history no longer applies and is dropped).
struct Step {
    host: NodeId,
    other: Vec<NodeId>,
    now_html: String,
}

/// The document's undo and redo stacks for `execCommand` edits (HTML Editing APIs,
/// "undo" / "redo"). Undo puts the host's earlier children back and keeps the current
/// ones for redo, so nodes keep their identity across undo and redo.
#[derive(Default)]
struct EditHistory {
    undo: Vec<Step>,
    redo: Vec<Step>,
}

const HISTORY_DEPTH: usize = 100;

impl EditHistory {
    /// Runs one undo (`undo == true`) or redo. Returns whether anything changed.
    fn step(&mut self, dom: &mut DomTree, undo: bool) -> bool {
        let (from, to) = if undo { (&mut self.undo, &mut self.redo) } else { (&mut self.redo, &mut self.undo) };
        let Some(step) = from.pop() else { return false };
        let connected = dom.is_inclusive_ancestor(dom.root_id(), step.host);
        if !connected || crate::dom::helpers::serialize_inner_html(dom, step.host) != step.now_html {
            from.clear();
            to.clear();
            return false;
        }
        let current = dom.light_children(step.host);
        for &c in &current {
            let _ = dom.detach_node(c);
        }
        for &c in &step.other {
            let _ = dom.append_child(step.host, c);
        }
        let now_html = crate::dom::helpers::serialize_inner_html(dom, step.host);
        to.push(Step { host: step.host, other: current, now_html });
        // The caret goes to the end of the restored content.
        let end = dom.light_children(step.host).len();
        if let Some(id) = dom.selection_range()
            && let Some(r) = dom.live_ranges_mut().get_mut(id)
        {
            let p = BoundaryPoint::new(step.host, end);
            *r = Range::from_points(p, p);
        }
        true
    }
}

fn command_value(vm: &mut Vm, args: &[Value], i: usize) -> Result<Option<String>, Value> {
    let v = arg(args, i);
    if v.is_nullish() { Ok(None) } else { to_str(vm, &v).map(Some) }
}

fn is_history_command(name: &str) -> Option<bool> {
    match name.trim().to_ascii_lowercase().as_str() {
        "undo" => Some(true),
        "redo" => Some(false),
        _ => None,
    }
}

fn supported(name: &str) -> bool {
    is_history_command(name).is_some() || EditCommand::from_exec_command_name(name, Some("about:blank")).is_ok()
}

pub(crate) fn install(vm: &mut Vm, handle: &DomHandle) {
    let history = Rc::new(RefCell::new(EditHistory::default()));
    let h = handle.clone();
    let hist = history.clone();
    let exec = host_fn(vm, "__nirvanaExecCommand", 3, move |vm, _this, args, _| {
        let name = to_str(vm, &arg(args, 0))?;
        let value = command_value(vm, args, 2)?;
        if !supported(&name) {
            return Ok(Value::Bool(false));
        }
        if let Some(undo) = is_history_command(&name) {
            let ok = hist.borrow_mut().step(&mut h.dom.borrow_mut(), undo);
            if ok {
                crate::dom::element::mark(&h);
            }
            return Ok(Value::Bool(ok));
        }
        let Some(host) = selection_host(&h) else { return Ok(Value::Bool(false)) };
        // The host's children before the edit, copied aside for undo.
        let (before, before_html) = {
            let mut dom = h.dom.borrow_mut();
            let html = crate::dom::helpers::serialize_inner_html(&dom, host);
            let kids = dom.light_children(host);
            let copies: Vec<NodeId> =
                kids.iter().filter_map(|&c| crate::dom::helpers::clone_node_subtree(&mut dom, c, true)).collect();
            (copies, html)
        };
        let ok = with_editor(&h, |ed| ed.exec_command_by_name(&name, value.as_deref()).is_ok()).unwrap_or(false);
        if ok {
            let now_html = crate::dom::helpers::serialize_inner_html(&h.dom.borrow(), host);
            if now_html != before_html {
                let mut hist = hist.borrow_mut();
                hist.redo.clear();
                hist.undo.push(Step { host, other: before, now_html });
                if hist.undo.len() > HISTORY_DEPTH {
                    hist.undo.remove(0);
                }
            }
            crate::dom::element::mark(&h);
        }
        Ok(Value::Bool(ok))
    });
    global_set(vm, "__nirvanaExecCommand", Value::Object(exec));

    let supported_fn = host_fn(vm, "__nirvanaCommandSupported", 1, move |vm, _this, args, _| {
        Ok(Value::Bool(supported(&to_str(vm, &arg(args, 0))?)))
    });
    global_set(vm, "__nirvanaCommandSupported", Value::Object(supported_fn));

    let h = handle.clone();
    let hist = history.clone();
    let enabled_fn = host_fn(vm, "__nirvanaCommandEnabled", 1, move |vm, _this, args, _| {
        let name = to_str(vm, &arg(args, 0))?;
        Ok(Value::Bool(match is_history_command(&name) {
            Some(true) => !hist.borrow().undo.is_empty(),
            Some(false) => !hist.borrow().redo.is_empty(),
            None => supported(&name) && selection_is_editable(&h),
        }))
    });
    global_set(vm, "__nirvanaCommandEnabled", Value::Object(enabled_fn));

    let h = handle.clone();
    let state_fn = host_fn(vm, "__nirvanaCommandState", 1, move |vm, _this, args, _| {
        let name = to_str(vm, &arg(args, 0))?.to_ascii_lowercase();
        if !selection_is_editable(&h) {
            return Ok(Value::Bool(false));
        }
        let st = with_editor(&h, |ed| ed.query_formatting_state()).unwrap_or_default();
        let on = match name.as_str() {
            "bold" => st.bold,
            "italic" => st.italic,
            "underline" => st.underline,
            "strikethrough" => st.strikethrough,
            "subscript" => st.subscript,
            "superscript" => st.superscript,
            "insertorderedlist" => st.ordered_list,
            "insertunorderedlist" => st.unordered_list,
            _ => false,
        };
        Ok(Value::Bool(on))
    });
    global_set(vm, "__nirvanaCommandState", Value::Object(state_fn));

    let h = handle.clone();
    let value_fn = host_fn(vm, "__nirvanaCommandValue", 1, move |vm, _this, args, _| {
        let name = to_str(vm, &arg(args, 0))?.to_ascii_lowercase();
        if !selection_is_editable(&h) {
            return Ok(js_str(""));
        }
        let st = with_editor(&h, |ed| ed.query_formatting_state()).unwrap_or_default();
        let v = match name.as_str() {
            "formatblock" => st.block_tag.unwrap_or_default(),
            "createlink" => st.link_href.unwrap_or_default(),
            _ => String::new(),
        };
        Ok(js_str(&v))
    });
    global_set(vm, "__nirvanaCommandValue", Value::Object(value_fn));
}
