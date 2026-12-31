//! `document.execCommand` and the `queryCommand*` family, run by the DOM crate's
//! [`RichEditor`] on the page's own tree and the document's selection
//! (HTML Editing APIs, "execCommand"). Each call borrows the tree into an editor, runs
//! the command at the current selection, then puts the tree and the moved selection back.

use nirvana_dom::{BoundaryPoint, DomTree, EditCommand, Range, RichEditor};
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

/// Whether the selection starts inside an editing host (`contenteditable`) or the
/// document is in design mode (an editable `<html>`).
fn selection_is_editable(handle: &DomHandle) -> bool {
    let dom = handle.dom.borrow();
    let Some(r) = dom.selection_range().and_then(|id| dom.live_ranges().get(id)) else { return false };
    let mut cur = Some(r.start_container());
    while let Some(n) = cur {
        if let Some(v) = dom.get_attribute(n, "contenteditable") {
            return !v.trim().eq_ignore_ascii_case("false");
        }
        cur = dom.parent(n);
    }
    false
}

fn command_value(vm: &mut Vm, args: &[Value], i: usize) -> Result<Option<String>, Value> {
    let v = arg(args, i);
    if v.is_nullish() { Ok(None) } else { to_str(vm, &v).map(Some) }
}

fn supported(name: &str) -> bool {
    !matches!(name.trim().to_ascii_lowercase().as_str(), "undo" | "redo")
        && EditCommand::from_exec_command_name(name, Some("about:blank")).is_ok()
}

pub(crate) fn install(vm: &mut Vm, handle: &DomHandle) {
    let h = handle.clone();
    let exec = host_fn(vm, "__nirvanaExecCommand", 3, move |vm, _this, args, _| {
        let name = to_str(vm, &arg(args, 0))?;
        let value = command_value(vm, args, 2)?;
        // Undo needs a history that survives between calls, which a per-call editor lacks.
        if !supported(&name) || !selection_is_editable(&h) {
            return Ok(Value::Bool(false));
        }
        let ok = with_editor(&h, |ed| ed.exec_command_by_name(&name, value.as_deref()).is_ok()).unwrap_or(false);
        if ok {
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
    let enabled_fn = host_fn(vm, "__nirvanaCommandEnabled", 1, move |vm, _this, args, _| {
        Ok(Value::Bool(supported(&to_str(vm, &arg(args, 0))?) && selection_is_editable(&h)))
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
