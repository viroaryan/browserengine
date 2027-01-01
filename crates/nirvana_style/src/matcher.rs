//! CSS selector matching engine for DOM elements.

use nirvana_core::arena::Id;
use nirvana_css::ast::{AttrOp, Combinator, RelativeSelector, Selector, SimpleSelector};
use nirvana_dom::node::Node;
use nirvana_dom::{DomTree, NodeType};
use std::cell::Cell;

thread_local! {
    static IGNORE_PSEUDO_ELEMENTS: Cell<bool> = const { Cell::new(false) };
    /// The `@scope` root `:scope` (and a bare `&` in a scoped rule) stands for while a
    /// scoped rule is matched; outside one, `:scope` is the document element.
    static SCOPE_ROOT: Cell<Option<Id<Node>>> = const { Cell::new(None) };
}

/// Runs `f` with `:scope` bound to `root` (CSS Cascade 6 §2.5, Selectors 4 §14.2).
pub fn with_scope_root<R>(root: Option<Id<Node>>, f: impl FnOnce() -> R) -> R {
    let outer = SCOPE_ROOT.with(|c| c.replace(root));
    let r = f();
    SCOPE_ROOT.with(|c| c.set(outer));
    r
}

fn is_scope_element(node_id: Id<Node>, dom: &DomTree) -> bool {
    match SCOPE_ROOT.with(|c| c.get()) {
        Some(root) => root == node_id,
        None => dom.tag_name(node_id).is_some_and(|t| t.eq_ignore_ascii_case("html")),
    }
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

    match_combinator_chain(node_id, &selector.ancestors, 0, dom) == Chain::Matched
}

/// Outcome of matching the rest of a selector from one element, so a failure can tell the
/// callers further right how far back it is worth retrying (the scheme Servo and Blink
/// use). Without it, `div div div … span` on a deep page retries every ancestor
/// combination and runs in time exponential in the number of descendant combinators.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Chain {
    Matched,
    /// The compound didn't match here: try the next candidate for the nearest `~` or ` `.
    RestartFromClosestLaterSibling,
    /// Retrying siblings can't help: try the next candidate for the nearest ` `.
    RestartFromClosestDescendant,
    /// No candidate further up can match either: give up on the whole selector.
    NotMatchedGlobally,
}

/// The element `combinator` moves to from `current`: its parent element for `>`, its
/// closest element ancestor for ` `, its previous element sibling for `+` and `~`.
#[inline]
fn next_for_combinator(dom: &DomTree, current: Id<Node>, combinator: Combinator) -> Option<Id<Node>> {
    match combinator {
        Combinator::Child => dom
            .parent(current)
            .filter(|p| dom.node_type(*p) == Some(NodeType::Element)),
        Combinator::Descendant => {
            let mut cursor = dom.parent(current);
            while let Some(anc) = cursor {
                if dom.node_type(anc) == Some(NodeType::Element) {
                    return Some(anc);
                }
                cursor = dom.parent(anc);
            }
            None
        }
        Combinator::NextSibling | Combinator::SubsequentSibling => prev_element_sibling(dom, current),
    }
}

fn match_combinator_chain(
    current_id: Id<Node>,
    segments: &[nirvana_css::ast::SelectorSegment],
    idx: usize,
    dom: &DomTree,
) -> Chain {
    let Some(seg) = segments.get(idx) else {
        return Chain::Matched;
    };
    let combinator = seg.combinator;
    let not_found = match combinator {
        Combinator::NextSibling | Combinator::SubsequentSibling => Chain::RestartFromClosestDescendant,
        Combinator::Child | Combinator::Descendant => Chain::NotMatchedGlobally,
    };
    let mut next = next_for_combinator(dom, current_id, combinator);
    loop {
        let Some(element) = next else {
            return not_found;
        };
        let result = if matches_compound(element, &seg.simple_selectors, dom) {
            match_combinator_chain(element, segments, idx + 1, dom)
        } else {
            Chain::RestartFromClosestLaterSibling
        };
        match (result, combinator) {
            (Chain::Matched, _) | (Chain::NotMatchedGlobally, _) | (_, Combinator::NextSibling) => return result,
            (_, Combinator::Child) => return Chain::RestartFromClosestDescendant,
            (Chain::RestartFromClosestDescendant, Combinator::SubsequentSibling) => return result,
            _ => {}
        }
        next = next_for_combinator(dom, element, combinator);
    }
}

#[inline]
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

/// Whether the element matches every simple selector of one compound (no combinators).
pub fn matches_compound_pub(node_id: Id<Node>, simple_selectors: &[SimpleSelector], dom: &DomTree) -> bool {
    matches_compound(node_id, simple_selectors, dom)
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
        SimpleSelector::Attribute { name, op, value, case_insensitive } => {
            let Some(attr_val) = dom.get_attribute(node_id, name) else {
                return false;
            };
            if *case_insensitive && let Some(v) = value.as_deref() {
                return attr_matches(*op, &attr_val.to_ascii_lowercase(), &v.to_ascii_lowercase());
            }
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
        // A `&` left in a selector (a top-level rule inside `@scope`) is the scope root.
        SimpleSelector::Nesting => is_scope_element(node_id, dom),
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
            // Internal: what scoped `::slotted(...)` compiles to. A light-DOM child of a
            // shadow host, not one of the host's own shadow children.
            "-nirvana-slotted" => {
                !dom.is_shadow_node(node_id) && dom.parent(node_id).is_some_and(|p| dom.is_shadow_host(p))
            }
            "link" | "any-link" => is_hyperlink(dom, node_id),
            // Visited history is never exposed to style, so `:visited` never matches.
            "visited" => false,
            "focus" => dom.element_state().focused == Some(node_id),
            "focus-visible" => {
                dom.element_state().focused == Some(node_id) && shows_focus_ring(dom, node_id)
            }
            "focus-within" => dom
                .element_state()
                .focused
                .is_some_and(|f| dom.is_inclusive_ancestor(node_id, f)),
            "hover" => dom
                .element_state()
                .hovered
                .is_some_and(|h| dom.is_inclusive_ancestor(node_id, h)),
            "active" => dom
                .element_state()
                .active
                .is_some_and(|a| dom.is_inclusive_ancestor(node_id, a)),
            "target" => dom.element_state().target == Some(node_id),
            "scope" => is_scope_element(node_id, dom),
            "open" => {
                dom.get_attribute(node_id, "open").is_some()
                    && dom.tag_name(node_id).is_some_and(|t| {
                        t.eq_ignore_ascii_case("details") || t.eq_ignore_ascii_case("dialog")
                    })
            }
            "popover-open" => dom.is_popover_open(node_id),
            "modal" => dom.is_modal(node_id),
            "fullscreen" => dom.is_fullscreen(node_id),
            // Constraint validation (HTML §4.10.20, Selectors 4 §13): a control by its own
            // validity; a form or fieldset is invalid when a control in it is.
            "valid" => validity_state(dom, node_id).is_some_and(|v| v),
            "invalid" => validity_state(dom, node_id).is_some_and(|v| !v),
            "user-valid" => nirvana_html::element_validation(dom, node_id).is_some_and(|r| r.pseudo_states.user_valid),
            "user-invalid" => nirvana_html::element_validation(dom, node_id).is_some_and(|r| r.pseudo_states.user_invalid),
            "in-range" => nirvana_html::element_validation(dom, node_id).is_some_and(|r| r.pseudo_states.in_range),
            "out-of-range" => nirvana_html::element_validation(dom, node_id).is_some_and(|r| r.pseudo_states.out_of_range),
            "required" => is_required_capable(dom, node_id) && dom.get_attribute(node_id, "required").is_some(),
            "optional" => is_required_capable(dom, node_id) && dom.get_attribute(node_id, "required").is_none(),
            "read-write" => is_read_write(dom, node_id),
            "read-only" => !is_read_write(dom, node_id),
            "placeholder-shown" => {
                is_text_entry(dom, node_id)
                    && dom.get_attribute(node_id, "placeholder").is_some_and(|p| !p.is_empty())
                    && current_value_is_empty(dom, node_id)
            }
            "default" => {
                (is_checkable(dom, node_id) && dom.get_attribute(node_id, "checked").is_some())
                    || (dom.tag_name(node_id).is_some_and(|t| t.eq_ignore_ascii_case("option"))
                        && dom.get_attribute(node_id, "selected").is_some())
            }
            "indeterminate" => {
                dom.tag_name(node_id).is_some_and(|t| t.eq_ignore_ascii_case("progress"))
                    && dom.get_attribute(node_id, "value").is_none()
            }
            "only-of-type" => {
                same_type_sibling(dom, node_id, false).is_none()
                    && same_type_sibling(dom, node_id, true).is_none()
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
            "disabled" => is_disabled(dom, node_id),
            "enabled" => is_form_control(dom, node_id) && !is_disabled(dom, node_id),
            "checked" => {
                if is_checkable(dom, node_id) {
                    dom.checkedness(node_id)
                } else if dom.tag_name(node_id).is_some_and(|t| t.eq_ignore_ascii_case("option")) {
                    dom.option_is_selected(node_id)
                } else {
                    false
                }
            }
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
                    match_nth(dom, node_id, arg, false)
                } else if let Some(arg) = pseudo
                    .strip_prefix("nth-last-child(")
                    .and_then(|s| s.strip_suffix(')'))
                {
                    match_nth(dom, node_id, arg, true)
                } else if let Some(arg) = pseudo
                    .strip_prefix("nth-of-type(")
                    .and_then(|s| s.strip_suffix(')'))
                {
                    let pos = type_index(dom, node_id, false);
                    pos > 0 && matches_an_plus_b(arg, pos)
                } else if let Some(arg) = pseudo
                    .strip_prefix("nth-last-of-type(")
                    .and_then(|s| s.strip_suffix(')'))
                {
                    let pos = type_index(dom, node_id, true);
                    pos > 0 && matches_an_plus_b(arg, pos)
                } else if let Some(arg) = pseudo
                    .strip_prefix("lang(")
                    .and_then(|s| s.strip_suffix(')'))
                {
                    matches_lang(dom, node_id, arg)
                } else if let Some(arg) = pseudo
                    .strip_prefix("dir(")
                    .and_then(|s| s.strip_suffix(')'))
                {
                    let want_rtl = arg.trim().eq_ignore_ascii_case("rtl");
                    let want_ltr = arg.trim().eq_ignore_ascii_case("ltr");
                    (want_rtl || want_ltr) && element_is_rtl(dom, node_id) == want_rtl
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

/// Parses `An+B` (also `odd`, `even`, plain integers) without allocating.
fn parse_an_plus_b(expr: &str) -> Option<(i32, i32)> {
    let mut buf = [0u8; 32];
    let mut len = 0usize;
    for b in expr.bytes() {
        if b.is_ascii_whitespace() {
            continue;
        }
        if len == buf.len() {
            return None;
        }
        buf[len] = b.to_ascii_lowercase();
        len += 1;
    }
    let s = std::str::from_utf8(&buf[..len]).ok()?;
    match s {
        "odd" => return Some((2, 1)),
        "even" => return Some((2, 0)),
        _ => {}
    }
    if let Ok(b) = s.parse::<i32>() {
        return Some((0, b));
    }
    let n_pos = s.find('n')?;
    let a = match &s[..n_pos] {
        "" | "+" => 1,
        "-" => -1,
        other => other.parse::<i32>().ok()?,
    };
    let b_str = &s[n_pos + 1..];
    let b = if b_str.is_empty() {
        0
    } else {
        b_str.strip_prefix('+').unwrap_or(b_str).parse::<i32>().ok()?
    };
    Some((a, b))
}

fn matches_an_plus_b(expr: &str, index_1based: i32) -> bool {
    let Some((a, b)) = parse_an_plus_b(expr) else {
        return false;
    };
    if a == 0 {
        return index_1based == b;
    }
    let diff = index_1based - b;
    (diff % a == 0) && (diff / a >= 0)
}

/// `:nth-child(An+B [of S])` and `:nth-last-child(...)`.
fn match_nth(dom: &DomTree, node_id: Id<Node>, arg: &str, from_end: bool) -> bool {
    let (expr, filter) = split_of_clause(arg);
    let Some(filter) = filter else {
        let pos = if from_end {
            element_index_from_end(dom, node_id)
        } else {
            element_index_from_start(dom, node_id)
        };
        return matches_an_plus_b(expr, pos);
    };
    let selectors = nirvana_css::parser::parse_selector_list(filter);
    if selectors.is_empty() || !selectors.iter().any(|sel| matches_selector(node_id, sel, dom)) {
        return false;
    }
    let mut pos = 1i32;
    let mut cur = if from_end {
        next_element_sibling(dom, node_id)
    } else {
        prev_element_sibling(dom, node_id)
    };
    while let Some(id) = cur {
        if selectors.iter().any(|sel| matches_selector(id, sel, dom)) {
            pos += 1;
        }
        cur = if from_end {
            next_element_sibling(dom, id)
        } else {
            prev_element_sibling(dom, id)
        };
    }
    matches_an_plus_b(expr, pos)
}

/// Splits `2n+1 of .item` into the formula and the selector after the `of` keyword.
fn split_of_clause(arg: &str) -> (&str, Option<&str>) {
    let bytes = arg.as_bytes();
    let mut i = 0;
    while i + 2 <= bytes.len() {
        if bytes[i..i + 2].eq_ignore_ascii_case(b"of")
            && (i == 0 || bytes[i - 1].is_ascii_whitespace())
            && bytes.get(i + 2).is_some_and(|c| c.is_ascii_whitespace())
        {
            let rest = arg[i + 2..].trim();
            return (arg[..i].trim(), (!rest.is_empty()).then_some(rest));
        }
        i += 1;
    }
    (arg, None)
}

/// 1-based position among siblings with the same tag, or 0 when the node has no tag.
fn type_index(dom: &DomTree, node_id: Id<Node>, from_end: bool) -> i32 {
    let Some(tag) = dom.tag_name(node_id) else {
        return 0;
    };
    let mut pos = 1i32;
    let mut cur = node_id;
    while let Some(sib) = if from_end {
        next_element_sibling(dom, cur)
    } else {
        prev_element_sibling(dom, cur)
    } {
        if dom.tag_name(sib).is_some_and(|t| t.eq_ignore_ascii_case(tag)) {
            pos += 1;
        }
        cur = sib;
    }
    pos
}

fn same_type_sibling(dom: &DomTree, node_id: Id<Node>, forward: bool) -> Option<Id<Node>> {
    let tag = dom.tag_name(node_id)?;
    let mut cur = node_id;
    loop {
        let sib = if forward {
            next_element_sibling(dom, cur)
        } else {
            prev_element_sibling(dom, cur)
        }?;
        if dom.tag_name(sib).is_some_and(|t| t.eq_ignore_ascii_case(tag)) {
            return Some(sib);
        }
        cur = sib;
    }
}

fn tag_is(dom: &DomTree, node_id: Id<Node>, names: &[&str]) -> bool {
    dom.tag_name(node_id)
        .is_some_and(|t| names.iter().any(|n| t.eq_ignore_ascii_case(n)))
}

fn input_type(dom: &DomTree, node_id: Id<Node>) -> Option<String> {
    if !tag_is(dom, node_id, &["input"]) {
        return None;
    }
    Some(
        dom.get_attribute(node_id, "type")
            .unwrap_or("text")
            .trim()
            .to_ascii_lowercase(),
    )
}

fn is_hyperlink(dom: &DomTree, node_id: Id<Node>) -> bool {
    tag_is(dom, node_id, &["a", "area"]) && dom.get_attribute(node_id, "href").is_some()
}

fn is_form_control(dom: &DomTree, node_id: Id<Node>) -> bool {
    tag_is(
        dom,
        node_id,
        &["button", "input", "select", "textarea", "optgroup", "option", "fieldset"],
    )
}

fn is_checkable(dom: &DomTree, node_id: Id<Node>) -> bool {
    input_type(dom, node_id).is_some_and(|t| t == "checkbox" || t == "radio")
}

/// Text-entry controls: textareas and inputs that take typed text.
fn is_text_entry(dom: &DomTree, node_id: Id<Node>) -> bool {
    if tag_is(dom, node_id, &["textarea"]) {
        return true;
    }
    input_type(dom, node_id).is_some_and(|t| {
        matches!(
            t.as_str(),
            "text" | "search" | "url" | "tel" | "email" | "password" | "number" | "date"
                | "datetime-local" | "month" | "week" | "time"
        ) || t.is_empty()
    })
}

fn is_required_capable(dom: &DomTree, node_id: Id<Node>) -> bool {
    tag_is(dom, node_id, &["select", "textarea"])
        || input_type(dom, node_id).is_some_and(|t| {
            !matches!(
                t.as_str(),
                "hidden" | "range" | "color" | "submit" | "reset" | "button" | "image"
            )
        })
}

/// `disabled` on the element itself, or inside a disabled `<fieldset>` (but not in its legend).
fn is_disabled(dom: &DomTree, node_id: Id<Node>) -> bool {
    if !is_form_control(dom, node_id) {
        return false;
    }
    if dom.get_attribute(node_id, "disabled").is_some() {
        return true;
    }
    let mut child = node_id;
    let mut cur = dom.parent(node_id);
    while let Some(anc) = cur {
        if tag_is(dom, anc, &["fieldset"]) && dom.get_attribute(anc, "disabled").is_some() {
            let in_first_legend = tag_is(dom, child, &["legend"])
                && same_type_sibling(dom, child, false).is_none();
            if !in_first_legend {
                return true;
            }
        }
        child = anc;
        cur = dom.parent(anc);
    }
    false
}

fn is_read_write(dom: &DomTree, node_id: Id<Node>) -> bool {
    if is_text_entry(dom, node_id) {
        return dom.get_attribute(node_id, "readonly").is_none() && !is_disabled(dom, node_id);
    }
    let mut cur = Some(node_id);
    while let Some(id) = cur {
        if let Some(v) = dom.get_attribute(id, "contenteditable") {
            let v = v.trim();
            return v.is_empty()
                || v.eq_ignore_ascii_case("true")
                || v.eq_ignore_ascii_case("plaintext-only");
        }
        cur = dom.parent(id);
    }
    false
}

/// `Some(valid)` for an element that `:valid` / `:invalid` apply to: a control that is
/// a candidate for constraint validation, or a `<form>` / `<fieldset>` (invalid when
/// any candidate control in it, or associated with the form, is invalid). `None` for
/// other elements, which match neither.
fn validity_state(dom: &DomTree, node_id: Id<Node>) -> Option<bool> {
    if tag_is(dom, node_id, &["form", "fieldset"]) {
        let is_form = tag_is(dom, node_id, &["form"]);
        let form_id = if is_form { dom.get_attribute(node_id, "id") } else { None };
        let mut invalid = false;
        let mut stack = if is_form && form_id.is_some() { vec![dom.root_id()] } else { dom.children(node_id) };
        while let Some(n) = stack.pop() {
            if n != node_id && tag_is(dom, n, &["input", "select", "textarea", "button"]) {
                // A form's controls: those inside it with no other `form` owner, and those
                // elsewhere whose `form` attribute names it.
                let owned = if is_form {
                    match dom.get_attribute(n, "form") {
                        Some(f) => Some(f) == form_id,
                        None => dom.is_inclusive_ancestor(node_id, n),
                    }
                } else {
                    true
                };
                if owned
                    && let Some(r) = nirvana_html::element_validation(dom, n)
                    && r.will_validate
                    && !r.validity.valid()
                {
                    invalid = true;
                    break;
                }
            }
            stack.extend(dom.children(n));
        }
        return Some(!invalid);
    }
    let r = nirvana_html::element_validation(dom, node_id)?;
    r.will_validate.then(|| r.validity.valid())
}

fn current_value_is_empty(dom: &DomTree, node_id: Id<Node>) -> bool {
    // The control's current value (its dirty value, else the attribute / textarea text).
    dom.control_value(node_id).is_none_or(|v| v.is_empty())
}

/// Only text-entry controls (and editable regions) show a focus ring after a tap or click.
fn shows_focus_ring(dom: &DomTree, node_id: Id<Node>) -> bool {
    is_text_entry(dom, node_id) || tag_is(dom, node_id, &["select"]) || is_read_write(dom, node_id)
}

fn matches_lang(dom: &DomTree, node_id: Id<Node>, arg: &str) -> bool {
    let mut cur = Some(node_id);
    let mut lang: Option<&str> = None;
    while let Some(id) = cur {
        if let Some(l) = dom.get_attribute(id, "lang").or_else(|| dom.get_attribute(id, "xml:lang")) {
            lang = Some(l);
            break;
        }
        cur = dom.parent(id);
    }
    let Some(lang) = lang.map(str::trim) else {
        return false;
    };
    arg.split(',').any(|want| {
        let want = want.trim().trim_matches(['"', '\'']);
        if want == "*" {
            return !lang.is_empty();
        }
        !want.is_empty()
            && (lang.eq_ignore_ascii_case(want)
                || (lang.len() > want.len()
                    && lang.as_bytes()[want.len()] == b'-'
                    && lang[..want.len()].eq_ignore_ascii_case(want)))
    })
}

fn element_is_rtl(dom: &DomTree, node_id: Id<Node>) -> bool {
    let mut cur = Some(node_id);
    while let Some(id) = cur {
        if let Some(d) = dom.get_attribute(id, "dir") {
            let d = d.trim();
            if d.eq_ignore_ascii_case("rtl") {
                return true;
            }
            if d.eq_ignore_ascii_case("ltr") {
                return false;
            }
        }
        cur = dom.parent(id);
    }
    false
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

/// An attribute selector's comparison of `attr` against `value` (both already folded when
/// the selector has the `i` flag).
fn attr_matches(op: AttrOp, attr: &str, value: &str) -> bool {
    match op {
        AttrOp::Exists => true,
        AttrOp::Exact => attr == value,
        AttrOp::Includes => !value.is_empty() && attr.split_ascii_whitespace().any(|w| w == value),
        AttrOp::DashMatch => attr == value || attr.strip_prefix(value).is_some_and(|r| r.starts_with('-')),
        AttrOp::Prefix => !value.is_empty() && attr.starts_with(value),
        AttrOp::Suffix => !value.is_empty() && attr.ends_with(value),
        AttrOp::Contains => !value.is_empty() && attr.contains(value),
    }
}
