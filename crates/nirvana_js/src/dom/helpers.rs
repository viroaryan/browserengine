//! Shared DOM text, HTML serialization, innerHTML parsing, and inline style helpers.

use std::collections::HashMap;

use nirvana_dom::{DomTree, NodeData, NodeId};
use nirvana_html::parse_fragment;

pub fn collect_text_content(dom: &DomTree, node_id: NodeId) -> String {
    if let Some(node) = dom.get_node(node_id) {
        match &node.data {
            NodeData::Text(t) | NodeData::Comment(t) => return t.clone(),
            _ => {}
        }
    }
    let mut out = String::new();
    collect_text_recursive(dom, node_id, &mut out);
    out
}

fn collect_text_recursive(dom: &DomTree, node_id: NodeId, out: &mut String) {
    for child in dom.children(node_id) {
        if let Some(node) = dom.get_node(child) {
            match node.data {
                NodeData::Text(ref t) => out.push_str(t),
                NodeData::Element(_) => collect_text_recursive(dom, child, out),
                _ => {}
            }
        }
    }
}

pub fn set_text_content(dom: &mut DomTree, node_id: NodeId, text: &str) {
    // Character data: "replace data" over the whole of it, so live ranges in the node
    // collapse to its start as the standard says.
    if let Some(len) = dom.character_data(node_id).map(|t| t.chars().count()) {
        let _ = dom.replace_data(node_id, 0, len, text);
        return;
    }
    for child in dom.children(node_id) {
        let _ = dom.detach_node(child);
    }
    if !text.is_empty() {
        let text_node = dom.create_text(text);
        let _ = dom.append_child(node_id, text_node);
    }
}

fn is_rawtext_serial_parent(tag: &str) -> bool {
    matches!(
        tag.to_ascii_lowercase().as_str(),
        "style" | "script" | "xmp" | "iframe" | "noembed" | "noframes" | "plaintext" | "noscript"
    )
}

pub fn serialize_inner_html(dom: &DomTree, node_id: NodeId) -> String {
    let mut out = String::new();
    let raw_parent = dom.tag_name(node_id).is_some_and(is_rawtext_serial_parent);
    for child in dom.light_children(node_id) {
        serialize_node_html_inner(dom, child, raw_parent, &mut out);
    }
    out
}

pub(crate) fn serialize_inner_html_with_templates(
    dom: &DomTree,
    template_contents: &HashMap<NodeId, NodeId>,
    node_id: NodeId,
) -> String {
    if dom.tag_name(node_id) == Some("template")
        && let Some(&frag_id) = template_contents.get(&node_id)
        && dom.get_node(node_id).is_some_and(|n| n.first_child.is_none())
    {
        return serialize_inner_html(dom, frag_id);
    }
    serialize_inner_html(dom, node_id)
}

pub fn serialize_outer_html(dom: &DomTree, node_id: NodeId) -> String {
    let mut out = String::new();
    serialize_node_html(dom, node_id, &mut out);
    out
}

fn is_void_element(tag: &str) -> bool {
    matches!(
        tag.to_ascii_lowercase().as_str(),
        "area" | "base" | "br" | "col" | "embed" | "hr" | "img" | "input" | "link" | "meta"
            | "param" | "source" | "track" | "wbr"
    )
}

fn escape_html_text(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            other => out.push(other),
        }
    }
}

fn escape_html_attribute(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            other => out.push(other),
        }
    }
}

fn serialize_node_html(dom: &DomTree, node_id: NodeId, out: &mut String) {
    serialize_node_html_inner(dom, node_id, false, out);
}

fn serialize_node_html_inner(dom: &DomTree, node_id: NodeId, raw_parent: bool, out: &mut String) {
    let Some(node) = dom.get_node(node_id) else {
        return;
    };
    match &node.data {
        NodeData::Element(elem) => {
            out.push('<');
            out.push_str(&elem.tag_name);
            for (k, v) in &elem.attributes {
                out.push(' ');
                out.push_str(k);
                out.push_str("=\"");
                escape_html_attribute(v, out);
                out.push('"');
            }
            out.push('>');
            if !is_void_element(&elem.tag_name) {
                let child_raw = is_rawtext_serial_parent(&elem.tag_name);
                for child in dom.children(node_id) {
                    serialize_node_html_inner(dom, child, child_raw, out);
                }
                out.push_str("</");
                out.push_str(&elem.tag_name);
                out.push('>');
            }
        }
        NodeData::Text(t) => {
            if raw_parent {
                out.push_str(t);
            } else {
                escape_html_text(t, out);
            }
        }
        NodeData::Comment(c) => match dom.char_kind(node_id) {
            Some(nirvana_dom::CharKind::ProcessingInstruction(target)) => {
                out.push_str("<?");
                out.push_str(target);
                out.push(' ');
                out.push_str(c);
                out.push('>');
            }
            _ => {
                out.push_str("<!--");
                out.push_str(c);
                out.push_str("-->");
            }
        },
        NodeData::Document => {}
    }
}

pub fn set_inner_html(dom: &mut DomTree, node_id: NodeId, html: &str) {
    set_inner_html_target(dom, node_id, node_id, html);
}

/// The fragment holding a `<template>`'s contents (HTMLTemplateElement.content), made
/// the first time it is needed by moving the parsed children into it: a template has no
/// children of its own as scripts see it.
pub(crate) fn ensure_template_content(dom: &mut DomTree, template_contents: &mut HashMap<NodeId, NodeId>, id: NodeId) -> NodeId {
    if let Some(&frag_id) = template_contents.get(&id) {
        return frag_id;
    }
    let frag = dom.create_element("__fragment__");
    for child in dom.children(id) {
        let _ = dom.append_child(frag, child);
    }
    template_contents.insert(id, frag);
    frag
}

pub(crate) fn set_inner_html_with_templates(
    dom: &mut DomTree,
    template_contents: &mut HashMap<NodeId, NodeId>,
    node_id: NodeId,
    html: &str,
) {
    if dom.tag_name(node_id) == Some("template") {
        let target = if let Some(&frag_id) = template_contents.get(&node_id) {
            for child in dom.children(node_id) {
                let _ = dom.detach_node(child);
            }
            frag_id
        } else {
            let frag = dom.create_element("__fragment__");
            template_contents.insert(node_id, frag);
            for child in dom.children(node_id) {
                let _ = dom.detach_node(child);
            }
            frag
        };
        set_inner_html_target(dom, target, node_id, html);
        return;
    }
    set_inner_html_target(dom, node_id, node_id, html);
}

fn set_inner_html_target(dom: &mut DomTree, target_id: NodeId, context_id: NodeId, html: &str) {
    for child in dom.light_children(target_id) {
        let _ = dom.detach_node(child);
    }
    // WHATWG fragment parsing in the context of the target element, so `<tr>`/`<td>`
    // markup assigned to table parts and `<li>` assigned to lists parse correctly.
    let context_tag = dom.tag_name(context_id).unwrap_or("body").to_string();
    let (parsed, fragment_root) = parse_fragment(html, &context_tag);
    let fragment_children = parsed.children(fragment_root);
    for child in fragment_children {
        clone_and_append_subtree(&parsed, child, dom, target_id);
    }
}

pub fn clone_node_subtree(dom: &mut DomTree, src_node: NodeId, deep: bool) -> Option<NodeId> {
    clone_node_inner(dom, None, src_node, deep)
}

pub(crate) fn clone_node_with_templates(
    dom: &mut DomTree,
    template_contents: &mut HashMap<NodeId, NodeId>,
    src_node: NodeId,
    deep: bool,
) -> Option<NodeId> {
    clone_node_inner(dom, Some(template_contents), src_node, deep)
}

fn clone_node_inner(
    dom: &mut DomTree,
    mut template_contents: Option<&mut HashMap<NodeId, NodeId>>,
    src_node: NodeId,
    deep: bool,
) -> Option<NodeId> {
    let data_clone = dom.get_node(src_node)?.data.clone();
    let new_id = match data_clone {
        NodeData::Element(elem) => {
            let nid = dom.create_element_ns(&elem.tag_name, elem.namespace);
            for (k, v) in &elem.attributes {
                let _ = dom.set_attribute(nid, k, v);
            }
            nid
        }
        NodeData::Text(t) => dom.create_text(&t),
        NodeData::Comment(c) => dom.create_comment(&c),
        NodeData::Document => return None,
    };
    dom.copy_char_kind(src_node, new_id);
    dom.copy_element_name(src_node, new_id);
    if deep {
        for child in dom.children(src_node) {
            if let Some(cloned_child) =
                clone_node_inner(dom, template_contents.as_deref_mut(), child, true)
            {
                let _ = dom.append_child(new_id, cloned_child);
            }
        }
        if let Some(map) = template_contents
            && let Some(&src_frag) = map.get(&src_node)
            && let Some(cloned_frag) = clone_node_inner(dom, Some(map), src_frag, true)
        {
            map.insert(new_id, cloned_frag);
        }
    }
    Some(new_id)
}

fn clone_and_append_subtree(
    src_tree: &DomTree,
    src_node: NodeId,
    dst_tree: &mut DomTree,
    dst_parent: NodeId,
) {
    let Some(node) = src_tree.get_node(src_node) else {
        return;
    };
    let new_node_id = match &node.data {
        NodeData::Element(elem) => {
            let nid = dst_tree.create_element_ns(&elem.tag_name, elem.namespace);
            for (k, v) in &elem.attributes {
                let _ = dst_tree.set_attribute(nid, k, v);
            }
            // Scripts from the fragment parser are inert: inserting them never runs them.
            if elem.tag_name.eq_ignore_ascii_case("script") {
                dst_tree.mark_script_already_started(nid);
            }
            nid
        }
        NodeData::Text(text) => dst_tree.create_text(text),
        NodeData::Comment(comm) => dst_tree.create_comment(comm),
        NodeData::Document => return,
    };
    let _ = dst_tree.append_child(dst_parent, new_node_id);
    for child in src_tree.children(src_node) {
        clone_and_append_subtree(src_tree, child, dst_tree, new_node_id);
    }
}

/// Splits a declaration block on the `;` that end declarations, not those inside
/// quotes or brackets (`url(data:image/png;base64,…)`).
fn split_declarations(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut depth, mut quote, mut start) = (0i32, None::<char>, 0usize);
    let mut escaped = false;
    for (i, c) in text.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match (quote, c) {
            (_, '\\') => escaped = true,
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(c),
            (None, '(' | '[') => depth += 1,
            (None, ')' | ']') => depth = (depth - 1).max(0),
            (None, ';') if depth == 0 => {
                out.push(&text[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&text[start..]);
    out
}

/// The inline style as `cssText` gives it: `name: value;` declarations, one space apart.
fn style_css_text(dom: &DomTree, node_id: NodeId) -> String {
    let current = dom.get_attribute(node_id, "style").unwrap_or("");
    let mut out = String::new();
    for decl in split_declarations(current) {
        if let Some((k, v)) = decl.split_once(':') {
            let (k, v) = (k.trim(), v.trim());
            if k.is_empty() || v.is_empty() {
                continue;
            }
            if !out.is_empty() {
                out.push(' ');
            }
            let k = if k.starts_with("--") { k.to_string() } else { k.to_ascii_lowercase() };
            let v = match inline_value(&k, v) {
                InlineValue::Canonical(c) => c,
                InlineValue::Invalid => continue,
                InlineValue::Verbatim => super::css_serialize::normalize_style_value(&k, v),
            };
            out.push_str(&format!("{k}: {v};"));
        }
    }
    out
}

/// What the CSSOM core makes of an inline style value.
#[derive(Debug, PartialEq)]
enum InlineValue {
    /// A valid value, in its CSSOM serialization (`.5%` reads `0.5%`, `url(a)` reads
    /// `url("a")`).
    Canonical(String),
    /// A property the CSSOM core knows, with a value it does not accept: setting it
    /// changes nothing (CSSOM §6.7.3 `setProperty` step 6).
    Invalid,
    /// A custom property, a property the core does not model, or a value that waits on
    /// `var()` substitution: kept as written.
    Verbatim,
}

fn inline_value(prop: &str, value: &str) -> InlineValue {
    use nirvana_css::cssom::{declarations::DeclarationBlock, properties::canonical_name};
    if prop.starts_with("--") || canonical_name(prop).is_none() {
        return InlineValue::Verbatim;
    }
    // A declaration from `cssText` or the attribute may carry `!important`: check the
    // value and keep the flag.
    if let Some(rest) = strip_important(value) {
        return match inline_value(prop, rest) {
            InlineValue::Canonical(v) => InlineValue::Canonical(format!("{v} !important")),
            other => other,
        };
    }
    let lower = value.to_ascii_lowercase();
    if lower.contains("var(") || lower.contains("env(") || lower.contains("attr(") {
        return InlineValue::Verbatim;
    }
    let mut block = DeclarationBlock::new();
    if !block.set_property(prop, value, "") {
        return InlineValue::Invalid;
    }
    match block.get_property_value(prop) {
        v if v.is_empty() => InlineValue::Verbatim,
        v => InlineValue::Canonical(v),
    }
}

/// The value before a trailing `!important` (any case, spaces allowed after `!`).
fn strip_important(value: &str) -> Option<&str> {
    let t = value.trim_end();
    let bang = t.rfind('!')?;
    t[bang + 1..].trim().eq_ignore_ascii_case("important").then(|| t[..bang].trim_end())
}

/// `prop` of the inline style `text` as the CSSOM core reads it: the property's own
/// declaration, or a shorthand rebuilt from its longhands. Empty when the core has
/// nothing to say.
fn inline_cssom_value(text: &str, prop: &str) -> String {
    use nirvana_css::cssom::{declarations::DeclarationBlock, properties::canonical_name};
    if text.is_empty() || prop.starts_with("--") || canonical_name(prop).is_none() {
        return String::new();
    }
    // Values that wait on substitution keep their text exactly as written.
    let lower = text.to_ascii_lowercase();
    if lower.contains("var(") || lower.contains("env(") || lower.contains("attr(") {
        return String::new();
    }
    DeclarationBlock::parse(text).get_property_value(prop)
}

pub fn get_style_property(dom: &DomTree, node_id: NodeId, prop: &str) -> String {
    if prop == "cssText" {
        return style_css_text(dom, node_id);
    }
    let prop_kebab = camel_to_kebab(prop);
    let current_style = dom.get_attribute(node_id, "style").unwrap_or("");
    let read = inline_cssom_value(current_style, &prop_kebab);
    if !read.is_empty() {
        return read;
    }
    for decl in split_declarations(current_style) {
        let decl = decl.trim();
        if let Some((k, v)) = decl.split_once(':')
            && k.trim().eq_ignore_ascii_case(&prop_kebab)
        {
            // A style attribute from the HTML reads back serialized, as a set value does.
            // The priority is not part of the value.
            let v = v.trim();
            let v = strip_important(v).unwrap_or(v);
            return super::css_serialize::normalize_style_value(&prop_kebab, v);
        }
    }
    String::new()
}

pub fn set_style_property(dom: &mut DomTree, node_id: NodeId, prop: &str, val: &str) {
    if prop == "cssText" {
        // Replaces the whole inline style.
        let mut text = String::new();
        for decl in split_declarations(val) {
            if let Some((k, v)) = decl.split_once(':') {
                let k = k.trim();
                if k.is_empty() {
                    continue;
                }
                let key = if k.starts_with("--") { k.to_string() } else { k.to_ascii_lowercase() };
                let v = close_open_blocks(v.trim());
                let v = match inline_value(&key, &v) {
                    InlineValue::Canonical(c) => c,
                    InlineValue::Invalid => continue,
                    InlineValue::Verbatim => super::css_serialize::normalize_style_value(&key, &v),
                };
                text.push_str(&format!("{key}: {v}; "));
            }
        }
        let text = text.trim();
        if text.is_empty() {
            let _ = dom.remove_attribute(node_id, "style");
        } else {
            let _ = dom.set_attribute(node_id, "style", text);
        }
        return;
    }
    let prop_kebab = camel_to_kebab(prop);
    let current_style = dom.get_attribute(node_id, "style").unwrap_or("").to_string();
    let mut props: Vec<(String, String)> = Vec::new();
    for decl in split_declarations(&current_style) {
        let decl = decl.trim();
        if decl.is_empty() {
            continue;
        }
        if let Some((k, v)) = decl.split_once(':') {
            props.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
        }
    }
    let closed = close_open_blocks(val.trim());
    let normalized = if closed.is_empty() {
        closed
    } else {
        match inline_value(&prop_kebab, &closed) {
            InlineValue::Canonical(v) => v,
            InlineValue::Invalid => return,
            InlineValue::Verbatim => super::css_serialize::normalize_style_value(&prop_kebab, &closed),
        }
    };
    let val_trimmed = normalized.as_str();
    if val_trimmed.is_empty() {
        props.retain(|(k, _)| k != &prop_kebab);
    } else if let Some(existing) = props.iter_mut().find(|(k, _)| k == &prop_kebab) {
        existing.1 = val_trimmed.to_string();
    } else {
        props.push((prop_kebab, val_trimmed.to_string()));
    }
    if props.is_empty() {
        let _ = dom.remove_attribute(node_id, "style");
    } else {
        let mut new_style = String::new();
        for (k, v) in props {
            new_style.push_str(&format!("{k}: {v}; "));
        }
        let _ = dom.set_attribute(node_id, "style", new_style.trim());
    }
}

/// CSS Syntax 3 §5.4: the end of the input closes any function, block or string still
/// open, so `style.transform = "translateX(10px"` sets `translateX(10px)` in every
/// browser. Text with a closer that matches nothing is returned as it is (it is invalid).
pub fn close_open_blocks(val: &str) -> String {
    let mut open: Vec<char> = Vec::new();
    let mut quote: Option<char> = None;
    let mut chars = val.chars();
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            if c == '\\' {
                chars.next();
            } else if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '\\' => {
                chars.next();
            }
            '"' | '\'' => quote = Some(c),
            '(' => open.push(')'),
            '[' => open.push(']'),
            '{' => open.push('}'),
            ')' | ']' | '}' if open.pop() != Some(c) => return val.to_string(),
            _ => {}
        }
    }
    if quote.is_none() && open.is_empty() {
        return val.to_string();
    }
    let mut out = val.to_string();
    if let Some(q) = quote {
        out.push(q);
    }
    out.extend(open.iter().rev());
    out
}

pub fn camel_to_kebab(s: &str) -> String {
    // CSSOM: `cssFloat` is the `float` property; `webkitFoo` is `-webkit-foo`.
    if s == "cssFloat" {
        return "float".to_string();
    }
    if let Some(rest) = s.strip_prefix("webkit")
        && rest.starts_with(|c: char| c.is_ascii_uppercase())
    {
        return format!("-webkit{}", camel_to_kebab(rest));
    }
    let mut out = String::new();
    for c in s.chars() {
        if c.is_ascii_uppercase() {
            out.push('-');
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod close_blocks_tests {
    use super::close_open_blocks;

    #[test]
    fn closes_what_the_end_of_input_leaves_open() {
        assert_eq!(close_open_blocks("translateX(100px"), "translateX(100px)");
        assert_eq!(close_open_blocks("calc(1px + min(2px, 3px"), "calc(1px + min(2px, 3px))");
        assert_eq!(close_open_blocks("url(\"a.png"), "url(\"a.png\")");
        assert_eq!(close_open_blocks("red"), "red");
        assert_eq!(close_open_blocks("a)"), "a)");
        assert_eq!(close_open_blocks("\"(\" b"), "\"(\" b");
    }
}

#[cfg(test)]
mod inline_style_tests {
    use super::*;

    #[test]
    fn values_serialize_through_the_cssom_core() {
        assert_eq!(inline_value("background-position", "5% .5%"), InlineValue::Canonical("5% 0.5%".into()));
        assert_eq!(inline_value("width", "-0px"), InlineValue::Canonical("0px".into()));
        assert_eq!(inline_value("background-image", "url(http://localhost/)"), InlineValue::Canonical("url(\"http://localhost/\")".into()));
        assert_eq!(inline_value("width", "bogus"), InlineValue::Invalid);
        assert_eq!(inline_value("--x", " a  b "), InlineValue::Verbatim);
        assert_eq!(inline_value("width", "var(--w)"), InlineValue::Verbatim);
        assert_eq!(inline_value("-x-made-up", "1"), InlineValue::Verbatim);
        assert_eq!(inline_value("color", "red ! IMPORTANT"), InlineValue::Canonical("red !important".into()));
        assert_eq!(strip_important("a !important"), Some("a"));
        assert_eq!(strip_important("a"), None);
    }

    #[test]
    fn shorthands_and_longhands_read_each_other() {
        assert_eq!(inline_cssom_value("margin: 1px 2px", "margin-left"), "2px");
        assert_eq!(inline_cssom_value("margin-top: 1px; margin-right: 1px; margin-bottom: 1px; margin-left: 1px", "margin"), "1px");
        assert_eq!(inline_cssom_value("", "margin"), "");
        assert_eq!(inline_cssom_value("--a: 1", "--a"), "");
    }
}
