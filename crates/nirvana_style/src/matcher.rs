//! CSS selector matching engine for DOM elements.

use nirvana_core::arena::Id;
use nirvana_css::ast::{AttrOp, Combinator, RelativeSelector, Selector, SimpleSelector};
use nirvana_dom::node::Node;
use nirvana_dom::{DomTree, NodeType};
use std::cell::Cell;

thread_local! {
    static IGNORE_PSEUDO_ELEMENTS: Cell<bool> = const { Cell::new(false) };
}

/// Matches a selector while skipping `::before` / `::after` subject conditions,
/// so generated-content rules can be evaluated against their originating element.
pub fn matches_selector_ignoring_pseudo_elements(
    node_id: Id<Node>,
    selector: &Selector,
    dom: &DomTree,
) -> bool {
    IGNORE_PSEUDO_ELEMENTS.with(|flag| flag.set(true));
    let matched = matches_selector(node_id, selector, dom);
    IGNORE_PSEUDO_ELEMENTS.with(|flag| flag.set(false));
    matched
}

/// Returns true when the selector's subject carries any pseudo element condition.
pub fn selector_has_pseudo_element(selector: &Selector) -> bool {
    selector
        .simple_selectors
        .iter()
        .any(|s| matches!(s, SimpleSelector::PseudoClass(p) if p.starts_with(':')))
}
/// Checks whether a given DOM node matches a CSS selector (including ancestor/sibling combinators).
/// Only `NodeType::Element` nodes can match CSS selectors.
pub fn matches_selector(node_id: Id<Node>, selector: &Selector, dom: &DomTree) -> bool {
    if dom.node_type(node_id) != Some(NodeType::Element) {
        return false;
    }

    if !matches_compound(node_id, &selector.simple_selectors, dom) {
        return false;
    }

    if selector.ancestors.is_empty() {
        return true;
    }

    match_combinator_chain(node_id, &selector.ancestors, 0, dom)
}

fn match_combinator_chain(
    current_id: Id<Node>,
    segments: &[nirvana_css::ast::SelectorSegment],
    idx: usize,
    dom: &DomTree,
) -> bool {
    if idx >= segments.len() {
        return true;
    }
    let seg = &segments[idx];

    match seg.combinator {
        Combinator::Child => {
            if let Some(parent_id) = dom.parent(current_id)
                && dom.node_type(parent_id) == Some(NodeType::Element)
                && matches_compound(parent_id, &seg.simple_selectors, dom)
            {
                return match_combinator_chain(parent_id, segments, idx + 1, dom);
            }
            false
        }
        Combinator::Descendant => {
            let mut cursor = dom.parent(current_id);
            while let Some(anc_id) = cursor {
                if dom.node_type(anc_id) == Some(NodeType::Element)
                    && matches_compound(anc_id, &seg.simple_selectors, dom)
                    && match_combinator_chain(anc_id, segments, idx + 1, dom)
                {
                    return true;
                }
                cursor = dom.parent(anc_id);
            }
            false
        }
        Combinator::NextSibling => {
            if let Some(prev_elem) = prev_element_sibling(dom, current_id)
                && matches_compound(prev_elem, &seg.simple_selectors, dom)
            {
                return match_combinator_chain(prev_elem, segments, idx + 1, dom);
            }
            false
        }
        Combinator::SubsequentSibling => {
            let mut cursor = prev_element_sibling(dom, current_id);
            while let Some(sib_id) = cursor {
                if matches_compound(sib_id, &seg.simple_selectors, dom)
                    && match_combinator_chain(sib_id, segments, idx + 1, dom)
                {
                    return true;
                }
                cursor = prev_element_sibling(dom, sib_id);
            }
            false
        }
    }
}

fn prev_element_sibling(dom: &DomTree, node_id: Id<Node>) -> Option<Id<Node>> {
    let mut cursor = dom.get_node(node_id)?.prev_sibling;
    while let Some(sib) = cursor {
        if dom.node_type(sib) == Some(NodeType::Element) {
            return Some(sib);
        }
        cursor = dom.get_node(sib)?.prev_sibling;
    }
    None
}

fn next_element_sibling(dom: &DomTree, node_id: Id<Node>) -> Option<Id<Node>> {
    let mut cursor = dom.get_node(node_id)?.next_sibling;
    while let Some(sib) = cursor {
        if dom.node_type(sib) == Some(NodeType::Element) {
            return Some(sib);
        }
        cursor = dom.get_node(sib)?.next_sibling;
    }
    None
}

fn matches_compound(node_id: Id<Node>, simple_selectors: &[SimpleSelector], dom: &DomTree) -> bool {
    for simple in simple_selectors {
        if !matches_simple_selector(node_id, simple, dom) {
            return false;
        }
    }
    true
}

fn matches_simple_selector(node_id: Id<Node>, simple: &SimpleSelector, dom: &DomTree) -> bool {
    match simple {
        SimpleSelector::Universal => true,
        SimpleSelector::Tag(target_tag) => dom
            .tag_name(node_id)
            .is_some_and(|tag_name| tag_name.eq_ignore_ascii_case(target_tag)),
        SimpleSelector::Id(target_id) => dom
            .get_attribute(node_id, "id")
            .is_some_and(|id_val| id_val == target_id),
        SimpleSelector::Class(target_class) => dom.get_attribute(node_id, "class").is_some_and(|cls| {
            cls.split_ascii_whitespace().any(|c| c == target_class)
        }),
        SimpleSelector::Attribute { name, op, value } => {
            let Some(attr_val) = dom.get_attribute(node_id, name) else {
                return false;
            };
            match op {
                AttrOp::Exists => true,
                AttrOp::Exact => value.as_deref() == Some(attr_val),
                AttrOp::Includes => value
                    .as_deref()
                    .is_some_and(|v| !v.is_empty() && attr_val.split_ascii_whitespace().any(|w| w == v)),
                AttrOp::DashMatch => value.as_deref().is_some_and(|v| {
                    attr_val == v || attr_val.starts_with(&format!("{v}-"))
                }),
                AttrOp::Prefix => value
                    .as_deref()
                    .is_some_and(|v| !v.is_empty() && attr_val.starts_with(v)),
                AttrOp::Suffix => value
                    .as_deref()
                    .is_some_and(|v| !v.is_empty() && attr_val.ends_with(v)),
                AttrOp::Contains => value
                    .as_deref()
                    .is_some_and(|v| !v.is_empty() && attr_val.contains(v)),
            }
        }
        SimpleSelector::Is(list) | SimpleSelector::Where(list) => {
            list.iter().any(|sel| matches_selector(node_id, sel, dom))
        }
        SimpleSelector::Not(list) => !list.iter().any(|sel| matches_selector(node_id, sel, dom)),
        SimpleSelector::Has(rels) => rels
            .iter()
            .any(|rel| matches_relative_selector(node_id, rel, dom)),
        SimpleSelector::Nesting => false,
        SimpleSelector::PseudoClass(pseudo) => match pseudo.as_str() {
            p if p.starts_with(':') => {
                // `::before`, `::after`, `::marker`, ... match on the host element
                // unless the caller explicitly ignores pseudo elements.
                IGNORE_PSEUDO_ELEMENTS.with(|flag| flag.get())
            }
            "defined" => dom.tag_name(node_id).is_some_and(|tag| {
                !tag.contains('-')
                    || dom
                        .namespace(node_id)
                        .is_some_and(|ns| ns != nirvana_dom::Namespace::Html)
                    || dom.is_custom_element_defined(tag)
            }),
            "host" => is_shadow_host_node(dom, node_id),
            "link" => {
                dom.tag_name(node_id).is_some_and(|t| t.eq_ignore_ascii_case("a"))
                    && dom.get_attribute(node_id, "href").is_some()
            }
            "first-child" => prev_element_sibling(dom, node_id).is_none(),
            "last-child" => next_element_sibling(dom, node_id).is_none(),
            "only-child" => {
                prev_element_sibling(dom, node_id).is_none()
                    && next_element_sibling(dom, node_id).is_none()
            }
            "root" => dom
                .tag_name(node_id)
                .is_some_and(|t| t.eq_ignore_ascii_case("html")),
            "empty" => dom.get_node(node_id).is_none_or(|n| n.first_child.is_none()),
            "disabled" => dom.get_attribute(node_id, "disabled").is_some(),
            "enabled" => dom.get_attribute(node_id, "disabled").is_none(),
            "checked" => dom.get_attribute(node_id, "checked").is_some(),
            "first-of-type" => {
                let Some(my_tag) = dom.tag_name(node_id) else {
                    return false;
                };
                let mut prev = prev_element_sibling(dom, node_id);
                while let Some(p) = prev {
                    if dom.tag_name(p).is_some_and(|t| t.eq_ignore_ascii_case(my_tag)) {
                        return false;
                    }
                    prev = prev_element_sibling(dom, p);
                }
                true
            }
            "last-of-type" => {
                let Some(my_tag) = dom.tag_name(node_id) else {
                    return false;
                };
                let mut next = next_element_sibling(dom, node_id);
                while let Some(n) = next {
                    if dom.tag_name(n).is_some_and(|t| t.eq_ignore_ascii_case(my_tag)) {
                        return false;
                    }
                    next = next_element_sibling(dom, n);
                }
                true
            }
            _ => {
                if let Some(arg) = pseudo
                    .strip_prefix("nth-child(")
                    .and_then(|s| s.strip_suffix(')'))
                {
                    let pos = element_index_from_start(dom, node_id);
                    matches_an_plus_b(arg, pos)
                } else if let Some(arg) = pseudo
                    .strip_prefix("nth-last-child(")
                    .and_then(|s| s.strip_suffix(')'))
                {
                    let pos = element_index_from_end(dom, node_id);
                    matches_an_plus_b(arg, pos)
                } else if let Some(arg) = pseudo
                    .strip_prefix("host(")
                    .and_then(|s| s.strip_suffix(')'))
                {
                    is_shadow_host_node(dom, node_id)
                        && nirvana_css::parser::parse_selector_list(arg)
                            .iter()
                            .any(|sel| matches_selector(node_id, sel, dom))
                } else {
                    false
                }
            }
        },
    }
}

fn is_shadow_host_node(dom: &DomTree, node_id: Id<Node>) -> bool {
    dom.is_shadow_host(node_id)
        || dom.get_attribute(node_id, "shadowrootmode").is_some()
        || dom.get_attribute(node_id, "shadowroot").is_some()
}

fn element_index_from_start(dom: &DomTree, node_id: Id<Node>) -> i32 {
    let mut idx = 1i32;
    let mut prev = prev_element_sibling(dom, node_id);
    while let Some(p) = prev {
        idx += 1;
        prev = prev_element_sibling(dom, p);
    }
    idx
}

fn element_index_from_end(dom: &DomTree, node_id: Id<Node>) -> i32 {
    let mut idx = 1i32;
    let mut next = next_element_sibling(dom, node_id);
    while let Some(n) = next {
        idx += 1;
        next = next_element_sibling(dom, n);
    }
    idx
}

fn matches_an_plus_b(expr: &str, index_1based: i32) -> bool {
    let clean: String = expr
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    // Ignore optional `of <selector>` clause for now by slicing before "of"
    let s = clean.as_str();
    if s == "odd" {
        return index_1based % 2 == 1;
    }
    if s == "even" {
        return index_1based % 2 == 0;
    }
    if let Ok(b) = s.parse::<i32>() {
        return index_1based == b;
    }
    let Some(n_pos) = s.find('n') else {
        return false;
    };
    let a_str = &s[..n_pos];
    let b_str = &s[n_pos + 1..];
    let a: i32 = match a_str {
        "" | "+" => 1,
        "-" => -1,
        other => match other.parse::<i32>() {
            Ok(v) => v,
            Err(_) => return false,
        },
    };
    let b: i32 = if b_str.is_empty() {
        0
    } else {
        match b_str.parse::<i32>() {
            Ok(v) => v,
            Err(_) => return false,
        }
    };
    if a == 0 {
        return index_1based == b;
    }
    let diff = index_1based - b;
    (diff % a == 0) && (diff / a >= 0)
}

fn matches_relative_selector(
    anchor: Id<Node>,
    rel: &RelativeSelector,
    dom: &DomTree,
) -> bool {
    const MAX_HAS_VISIT: usize = 512;

    // Fast paths for single-segment relative selectors
    if rel.selector.ancestors.is_empty() {
        match rel.combinator {
            Combinator::Child => {
                let mut child = dom.get_node(anchor).and_then(|n| n.first_child);
                while let Some(cid) = child {
                    if dom.node_type(cid) == Some(NodeType::Element)
                        && matches_compound(cid, &rel.selector.simple_selectors, dom)
                    {
                        return true;
                    }
                    child = dom.get_node(cid).and_then(|n| n.next_sibling);
                }
                return false;
            }
            Combinator::NextSibling => {
                return next_element_sibling(dom, anchor).is_some_and(|sib| {
                    matches_compound(sib, &rel.selector.simple_selectors, dom)
                });
            }
            Combinator::SubsequentSibling => {
                let mut sib = next_element_sibling(dom, anchor);
                while let Some(sid) = sib {
                    if matches_compound(sid, &rel.selector.simple_selectors, dom) {
                        return true;
                    }
                    sib = next_element_sibling(dom, sid);
                }
                return false;
            }
            Combinator::Descendant => {
                let mut stack = Vec::new();
                push_element_children(dom, anchor, &mut stack);
                let mut visited = 0usize;
                while let Some(cid) = stack.pop() {
                    visited += 1;
                    if visited > MAX_HAS_VISIT {
                        break;
                    }
                    if matches_compound(cid, &rel.selector.simple_selectors, dom) {
                        return true;
                    }
                    push_element_children(dom, cid, &mut stack);
                }
                return false;
            }
        }
    }

    // General multi-segment relative selector path
    let mut stack = Vec::new();
    match rel.combinator {
        Combinator::Descendant | Combinator::Child => {
            push_element_children(dom, anchor, &mut stack);
        }
        Combinator::NextSibling => {
            if let Some(sib) = next_element_sibling(dom, anchor) {
                stack.push(sib);
            }
        }
        Combinator::SubsequentSibling => {
            let mut sib = next_element_sibling(dom, anchor);
            while let Some(sid) = sib {
                stack.push(sid);
                sib = next_element_sibling(dom, sid);
            }
        }
    }

    let mut visited = 0usize;
    while let Some(cand) = stack.pop() {
        visited += 1;
        if visited > MAX_HAS_VISIT {
            break;
        }
        if matches_compound(cand, &rel.selector.simple_selectors, dom)
            && match_relative_chain_to_anchor(
                cand,
                &rel.selector.ancestors,
                0,
                rel.combinator,
                anchor,
                dom,
            )
        {
            return true;
        }
        push_element_children(dom, cand, &mut stack);
    }
    false
}

fn push_element_children(dom: &DomTree, parent: Id<Node>, stack: &mut Vec<Id<Node>>) {
    let mut child = dom.get_node(parent).and_then(|n| n.last_child);
    while let Some(cid) = child {
        if dom.node_type(cid) == Some(NodeType::Element) {
            stack.push(cid);
        }
        child = dom.get_node(cid).and_then(|n| n.prev_sibling);
    }
}

fn match_relative_chain_to_anchor(
    current_id: Id<Node>,
    segments: &[nirvana_css::ast::SelectorSegment],
    idx: usize,
    anchor_comb: Combinator,
    anchor: Id<Node>,
    dom: &DomTree,
) -> bool {
    if idx >= segments.len() {
        return match anchor_comb {
            Combinator::Child => dom.parent(current_id) == Some(anchor),
            Combinator::Descendant => {
                let mut cur = dom.parent(current_id);
                while let Some(p) = cur {
                    if p == anchor {
                        return true;
                    }
                    cur = dom.parent(p);
                }
                false
            }
            Combinator::NextSibling => prev_element_sibling(dom, current_id) == Some(anchor),
            Combinator::SubsequentSibling => {
                let mut cur = prev_element_sibling(dom, current_id);
                while let Some(p) = cur {
                    if p == anchor {
                        return true;
                    }
                    cur = prev_element_sibling(dom, p);
                }
                false
            }
        };
    }

    let seg = &segments[idx];
    match seg.combinator {
        Combinator::Child => {
            if let Some(parent_id) = dom.parent(current_id)
                && dom.node_type(parent_id) == Some(NodeType::Element)
                && matches_compound(parent_id, &seg.simple_selectors, dom)
            {
                return match_relative_chain_to_anchor(
                    parent_id,
                    segments,
                    idx + 1,
                    anchor_comb,
                    anchor,
                    dom,
                );
            }
            false
        }
        Combinator::Descendant => {
            let mut cursor = dom.parent(current_id);
            while let Some(anc_id) = cursor {
                if anc_id == anchor {
                    break;
                }
                if dom.node_type(anc_id) == Some(NodeType::Element)
                    && matches_compound(anc_id, &seg.simple_selectors, dom)
                    && match_relative_chain_to_anchor(
                        anc_id,
                        segments,
                        idx + 1,
                        anchor_comb,
                        anchor,
                        dom,
                    )
                {
                    return true;
                }
                cursor = dom.parent(anc_id);
            }
            false
        }
        Combinator::NextSibling => {
            if let Some(prev_elem) = prev_element_sibling(dom, current_id)
                && matches_compound(prev_elem, &seg.simple_selectors, dom)
            {
                return match_relative_chain_to_anchor(
                    prev_elem,
                    segments,
                    idx + 1,
                    anchor_comb,
                    anchor,
                    dom,
                );
            }
            false
        }
        Combinator::SubsequentSibling => {
            let mut cursor = prev_element_sibling(dom, current_id);
            while let Some(sib_id) = cursor {
                if sib_id == anchor {
                    break;
                }
                if matches_compound(sib_id, &seg.simple_selectors, dom)
                    && match_relative_chain_to_anchor(
                        sib_id,
                        segments,
                        idx + 1,
                        anchor_comb,
                        anchor,
                        dom,
                    )
                {
                    return true;
                }
                cursor = prev_element_sibling(dom, sib_id);
            }
            false
        }
    }
}
