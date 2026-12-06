//! CSS selector matching helpers for `querySelector`, `querySelectorAll`, `matches`, and `closest`.

use nirvana_dom::{DomTree, NodeId, NodeType};

/// Collects all descendant nodes of `root_id` in pre-order document order.
pub(crate) fn collect_descendants(dom: &DomTree, root_id: NodeId) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut stack = dom.children(root_id);
    stack.reverse();
    while let Some(nid) = stack.pop() {
        out.push(nid);
        let mut kids = dom.children(nid);
        kids.reverse();
        stack.extend(kids);
    }
    out
}

/// Evaluates a comma-separated CSS selector list (including descendant & `>` combinators,
/// compound tag/id/class/attribute selectors) against `node_id`.
pub(crate) fn selector_matches_node(dom: &DomTree, node_id: NodeId, sel: &str) -> bool {
    if dom.node_type(node_id) != Some(NodeType::Element) {
        return false;
    }
    for part in sel.split(',') {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        if matches_complex_selector(dom, node_id, p) {
            return true;
        }
    }
    false
}

fn matches_complex_selector(dom: &DomTree, node_id: NodeId, selector: &str) -> bool {
    let mut parts: Vec<(&str, bool)> = Vec::new(); // (compound, direct_child_from_prev)
    let mut direct_next = false;
    for raw in selector.split_whitespace() {
        if raw == ">" {
            direct_next = true;
            continue;
        }
        if let Some((left, right)) = raw.split_once('>') {
            if !left.is_empty() {
                parts.push((left, direct_next));
                direct_next = false;
            }
            if !right.is_empty() {
                parts.push((right, true));
            } else {
                direct_next = true;
            }
            continue;
        }
        parts.push((raw, direct_next));
        direct_next = false;
    }
    let Some((subject, mut require_direct)) = parts.pop() else {
        return false;
    };
    if !matches_compound(dom, node_id, subject) {
        return false;
    }
    let mut cur = dom.parent(node_id);
    while let Some((anc_sel, next_direct)) = parts.pop() {
        if require_direct {
            let Some(pid) = cur else {
                return false;
            };
            if !matches_compound(dom, pid, anc_sel) {
                return false;
            }
            cur = dom.parent(pid);
        } else {
            let mut matched = None;
            while let Some(pid) = cur {
                if matches_compound(dom, pid, anc_sel) {
                    matched = Some(pid);
                    break;
                }
                cur = dom.parent(pid);
            }
            let Some(found) = matched else {
                return false;
            };
            cur = dom.parent(found);
        }
        require_direct = next_direct;
    }
    true
}

fn matches_compound(dom: &DomTree, node_id: NodeId, compound: &str) -> bool {
    if dom.node_type(node_id) != Some(NodeType::Element) {
        return false;
    }
    if compound == "*" {
        return true;
    }
    let bytes = compound.as_bytes();
    let mut i = 0;
    let mut matched_any = false;

    while i < bytes.len() {
        match bytes[i] {
            b'#' => {
                i += 1;
                let start = i;
                while i < bytes.len() && !matches!(bytes[i], b'.' | b'#' | b'[' | b':') {
                    i += 1;
                }
                let id = &compound[start..i];
                if dom.get_attribute(node_id, "id") != Some(id) {
                    return false;
                }
                matched_any = true;
            }
            b'.' => {
                i += 1;
                let start = i;
                while i < bytes.len() && !matches!(bytes[i], b'.' | b'#' | b'[' | b':') {
                    i += 1;
                }
                let cls = &compound[start..i];
                let ok = dom
                    .get_attribute(node_id, "class")
                    .is_some_and(|c| c.split_whitespace().any(|w| w == cls));
                if !ok {
                    return false;
                }
                matched_any = true;
            }
            b'[' => {
                i += 1;
                let start = i;
                while i < bytes.len() && bytes[i] != b']' {
                    i += 1;
                }
                let inner = &compound[start..i];
                if i < bytes.len() {
                    i += 1;
                }
                if !matches_attr_selector(dom, node_id, inner) {
                    return false;
                }
                matched_any = true;
            }
            b':' => {
                // Skip pseudo-class suffix gracefully (e.g. :first-child)
                i += 1;
                let start = i;
                while i < bytes.len() && !matches!(bytes[i], b'.' | b'#' | b'[' | b':') {
                    i += 1;
                }
                let pseudo = &compound[start..i];
                if pseudo.eq_ignore_ascii_case("checked")
                    && dom.get_attribute(node_id, "checked").is_none()
                {
                    return false;
                }
                if pseudo.eq_ignore_ascii_case("disabled")
                    && dom.get_attribute(node_id, "disabled").is_none()
                {
                    return false;
                }
                matched_any = true;
            }
            _ => {
                let start = i;
                while i < bytes.len() && !matches!(bytes[i], b'.' | b'#' | b'[' | b':') {
                    i += 1;
                }
                let tag = &compound[start..i];
                if tag != "*"
                    && !dom
                        .tag_name(node_id)
                        .is_some_and(|t| t.eq_ignore_ascii_case(tag))
                {
                    return false;
                }
                matched_any = true;
            }
        }
    }
    matched_any
}

fn matches_attr_selector(dom: &DomTree, node_id: NodeId, inner: &str) -> bool {
    if let Some((attr, raw_val)) = inner.split_once('=') {
        let val = raw_val.trim().trim_matches(['"', '\'']);
        if let Some(name) = attr.strip_suffix('^') {
            return dom
                .get_attribute(node_id, name.trim())
                .is_some_and(|v| v.starts_with(val));
        }
        if let Some(name) = attr.strip_suffix('$') {
            return dom
                .get_attribute(node_id, name.trim())
                .is_some_and(|v| v.ends_with(val));
        }
        if let Some(name) = attr.strip_suffix('*') {
            return dom
                .get_attribute(node_id, name.trim())
                .is_some_and(|v| v.contains(val));
        }
        if let Some(name) = attr.strip_suffix('~') {
            return dom
                .get_attribute(node_id, name.trim())
                .is_some_and(|v| v.split_whitespace().any(|w| w == val));
        }
        dom.get_attribute(node_id, attr.trim()) == Some(val)
    } else {
        dom.get_attribute(node_id, inner.trim()).is_some()
    }
}
