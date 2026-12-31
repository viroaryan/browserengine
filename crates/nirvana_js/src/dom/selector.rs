//! CSS selector matching helpers for `querySelector`, `querySelectorAll`, `matches`, and `closest`.

use nirvana_dom::{DomTree, Namespace, NodeId, NodeType};

/// Visits every descendant of `root_id` in pre-order document order without per-node allocations.
/// Stops early if `visit` returns `false`.
pub(crate) fn visit_descendants(
    dom: &DomTree,
    root_id: NodeId,
    mut visit: impl FnMut(NodeId) -> bool,
) {
    let mut stack = Vec::with_capacity(16);
    if let Some(first) = dom.get_node(root_id).and_then(|n| n.first_child) {
        stack.push(first);
    }
    while let Some(nid) = stack.pop() {
        if let Some(next) = dom.get_node(nid).and_then(|n| n.next_sibling) {
            stack.push(next);
        }
        if !visit(nid) {
            return;
        }
        if let Some(first) = dom.get_node(nid).and_then(|n| n.first_child) {
            stack.push(first);
        }
    }
}

/// Returns the first descendant of `root_id` matching `pred` in pre-order document order.
pub(crate) fn find_descendant(
    dom: &DomTree,
    root_id: NodeId,
    mut pred: impl FnMut(NodeId) -> bool,
) -> Option<NodeId> {
    let mut hit = None;
    visit_descendants(dom, root_id, |nid| {
        if pred(nid) {
            hit = Some(nid);
            false
        } else {
            true
        }
    });
    hit
}

/// Collects all descendants of `root_id` matching `pred` in pre-order document order.
pub(crate) fn collect_matching_descendants(
    dom: &DomTree,
    root_id: NodeId,
    mut pred: impl FnMut(NodeId) -> bool,
) -> Vec<NodeId> {
    let mut out = Vec::new();
    visit_descendants(dom, root_id, |nid| {
        if pred(nid) {
            out.push(nid);
        }
        true
    });
    out
}

/// Pre-parsed CSS selector list evaluated without re-allocating per DOM node.
pub(crate) struct CompiledSelector<'a> {
    branches: Vec<Vec<(&'a str, bool)>>,
}

impl<'a> CompiledSelector<'a> {
    pub(crate) fn parse(sel: &'a str) -> Self {
        let mut branches = Vec::new();
        for part in split_top_level_commas(sel) {
            let p = part.trim();
            if p.is_empty() {
                continue;
            }
            let parts = parse_complex_parts(p);
            if !parts.is_empty() {
                branches.push(parts);
            }
        }
        Self { branches }
    }

    pub(crate) fn matches(&self, dom: &DomTree, node_id: NodeId) -> bool {
        if dom.node_type(node_id) != Some(NodeType::Element) {
            return false;
        }
        self.branches
            .iter()
            .any(|parts| matches_parsed_parts(dom, node_id, parts))
    }
}

fn split_top_level_commas(sel: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut quote: Option<u8> = None;
    let bytes = sel.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if let Some(q) = quote {
            if b == b'\\' {
                continue;
            }
            if b == q {
                quote = None;
            }
            continue;
        }
        match b {
            b'"' | b'\'' => quote = Some(b),
            b'(' => paren += 1,
            b')' => paren = paren.saturating_sub(1),
            b'[' => bracket += 1,
            b']' => bracket = bracket.saturating_sub(1),
            b',' if paren == 0 && bracket == 0 => {
                out.push(&sel[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&sel[start..]);
    out
}

fn parse_complex_parts(selector: &str) -> Vec<(&str, bool)> {
    let mut parts: Vec<(&str, bool)> = Vec::new();
    let mut direct_next = false;
    let bytes = selector.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if bytes[i] == b'>' {
            direct_next = true;
            i += 1;
            continue;
        }
        let start = i;
        let mut paren = 0usize;
        let mut bracket = 0usize;
        let mut quote: Option<u8> = None;
        while i < bytes.len() {
            let b = bytes[i];
            if let Some(q) = quote {
                if b == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if b == q {
                    quote = None;
                }
                i += 1;
                continue;
            }
            match b {
                b'"' | b'\'' => quote = Some(b),
                b'(' => paren += 1,
                b')' => paren = paren.saturating_sub(1),
                b'[' => bracket += 1,
                b']' => bracket = bracket.saturating_sub(1),
                b'>' | b' ' | b'\t' | b'\n' | b'\r' if paren == 0 && bracket == 0 => break,
                _ => {}
            }
            i += 1;
        }
        if i > start {
            parts.push((&selector[start..i], direct_next));
            direct_next = false;
        }
        if i < bytes.len() && bytes[i] == b'>' {
            direct_next = true;
            i += 1;
        }
    }
    parts
}

fn matches_parsed_parts(dom: &DomTree, node_id: NodeId, parts: &[(&str, bool)]) -> bool {
    let Some(&(subject, mut require_direct)) = parts.last() else {
        return false;
    };
    if !matches_compound(dom, node_id, subject) {
        return false;
    }
    let mut cur = dom.parent(node_id);
    for &(anc_sel, next_direct) in parts[..parts.len() - 1].iter().rev() {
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

fn prev_elem_sibling(dom: &DomTree, node_id: NodeId) -> Option<NodeId> {
    let mut cur = dom.get_node(node_id)?.prev_sibling;
    while let Some(s) = cur {
        if dom.node_type(s) == Some(NodeType::Element) {
            return Some(s);
        }
        cur = dom.get_node(s)?.prev_sibling;
    }
    None
}

fn next_elem_sibling(dom: &DomTree, node_id: NodeId) -> Option<NodeId> {
    let mut cur = dom.get_node(node_id)?.next_sibling;
    while let Some(s) = cur {
        if dom.node_type(s) == Some(NodeType::Element) {
            return Some(s);
        }
        cur = dom.get_node(s)?.next_sibling;
    }
    None
}

// One `else if` per pseudo-class keeps each rule readable even where two rejections look alike.
#[allow(clippy::if_same_then_else)]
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
                i += 1;
                if i < bytes.len() && bytes[i] == b':' {
                    i += 1;
                }
                let start = i;
                while i < bytes.len() && !matches!(bytes[i], b'.' | b'#' | b'[' | b':' | b'(') {
                    i += 1;
                }
                let pseudo = &compound[start..i];
                let mut arg = None;
                if i < bytes.len() && bytes[i] == b'(' {
                    i += 1;
                    let arg_start = i;
                    let mut depth = 1usize;
                    while i < bytes.len() && depth > 0 {
                        match bytes[i] {
                            b'(' => depth += 1,
                            b')' => depth -= 1,
                            _ => {}
                        }
                        if depth > 0 {
                            i += 1;
                        }
                    }
                    arg = Some(&compound[arg_start..i]);
                    if i < bytes.len() && bytes[i] == b')' {
                        i += 1;
                    }
                }
                let is_option = dom.tag_name(node_id).is_some_and(|t| t.eq_ignore_ascii_case("option"));
                if pseudo.eq_ignore_ascii_case("checked") && !(if is_option { dom.option_is_selected(node_id) } else { dom.checkedness(node_id) }) {
                    return false;
                } else if pseudo.eq_ignore_ascii_case("modal") && !dom.is_modal(node_id) {
                    return false;
                } else if pseudo.eq_ignore_ascii_case("fullscreen") && !dom.is_fullscreen(node_id) {
                    return false;
                } else if pseudo.eq_ignore_ascii_case("popover-open") && !dom.is_popover_open(node_id) {
                    return false;
                } else if pseudo.eq_ignore_ascii_case("disabled") && dom.get_attribute(node_id, "disabled").is_none() {
                    return false;
                } else if pseudo.eq_ignore_ascii_case("enabled") && dom.get_attribute(node_id, "disabled").is_some() {
                    return false;
                } else if pseudo.eq_ignore_ascii_case("defined") {
                    let is_def = dom.tag_name(node_id).is_some_and(|t| {
                        !t.contains('-')
                            || dom.namespace(node_id).is_some_and(|ns| ns != Namespace::Html)
                            || dom.is_custom_element_defined(t)
                    });
                    if !is_def {
                        return false;
                    }
                } else if pseudo.eq_ignore_ascii_case("first-child") && prev_elem_sibling(dom, node_id).is_some() {
                    return false;
                } else if pseudo.eq_ignore_ascii_case("last-child") && next_elem_sibling(dom, node_id).is_some() {
                    return false;
                } else if pseudo.eq_ignore_ascii_case("empty")
                    // Comments don't count: only element and text children make it non-empty.
                    && dom.children(node_id).into_iter().any(|c| matches!(dom.node_type(c), Some(NodeType::Element | NodeType::Text))) {
                    return false;
                } else if pseudo.eq_ignore_ascii_case("root") && !dom.tag_name(node_id).is_some_and(|t| t.eq_ignore_ascii_case("html")) {
                    return false;
                } else if pseudo.eq_ignore_ascii_case("not")
                    && let Some(inner) = arg
                    && CompiledSelector::parse(inner).matches(dom, node_id)
                {
                    return false;
                } else if (pseudo.eq_ignore_ascii_case("is") || pseudo.eq_ignore_ascii_case("where"))
                    && let Some(inner) = arg
                    && !CompiledSelector::parse(inner).matches(dom, node_id)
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
        let trimmed = raw_val.trim();
        let val = trimmed.trim_matches(['"', '\'']);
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
