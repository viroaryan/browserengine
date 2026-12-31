//! Dedicated DOM interaction subsystem: `#fragment` anchor scrolling, `<form>`
//! submission, `<input type="checkbox|radio">` toggling, `<label for>` forwarding,
//! `<details>/<summary>` toggling, `javascript:` URLs, and JS `location`/`scroll` intents.
#![forbid(unsafe_code)]

use std::collections::HashMap;

use nirvana_dom::{DomTree, NodeId, NodeType};
use nirvana_layout::box_type::LayoutBox;
use nirvana_url::Url;

/// Live input buffer entry `(text, cursor_idx, selection)`.
pub type InputBufferEntry = (String, usize, Option<(usize, usize)>);

/// Walks ancestors from `start` looking for the first element matching `predicate`.
pub fn find_ancestor_element<F>(dom: &DomTree, start: NodeId, mut predicate: F) -> Option<NodeId>
where
    F: FnMut(&str, NodeId) -> bool,
{
    let mut cur = Some(start);
    while let Some(nid) = cur {
        if dom.node_type(nid) == Some(NodeType::Element)
            && let Some(tag) = dom.tag_name(nid)
            && predicate(tag, nid)
        {
            return Some(nid);
        }
        cur = dom.parent(nid);
    }
    None
}

/// Extracts a same-document fragment ID if `href` targets an anchor on `current_url`.
/// Handles `"#how"`, `"/#how"`, and `"https://www.arivna.com/#how"` when on `https://www.arivna.com/`.
pub fn extract_same_page_fragment(href: &str, current_url: Option<&str>) -> Option<String> {
    let trimmed = href.trim();
    if let Some(frag) = trimmed.strip_prefix('#') {
        return Some(frag.to_string());
    }
    let cur = current_url?;
    let cur_parsed = Url::parse(cur).ok()?;
    let resolved = cur_parsed.join(trimmed).ok()?;
    let res_str = resolved.as_str();
    let (res_base, frag) = res_str.split_once('#')?;
    let cur_base = cur.split('#').next().unwrap_or(cur);
    if res_base.trim_end_matches('/') == cur_base.trim_end_matches('/') {
        Some(frag.to_string())
    } else {
        None
    }
}

/// Finds the target DOM node for an HTML `#fragment` by `id` attribute (or `<a name="...">`).
pub fn find_fragment_target(dom: &DomTree, fragment: &str) -> Option<NodeId> {
    if fragment.is_empty() {
        return dom
            .nodes()
            .find(|&n| dom.tag_name(n).is_some_and(|t| t.eq_ignore_ascii_case("body")));
    }
    let decoded = percent_decode(fragment);
    for nid in dom.nodes() {
        if dom.node_type(nid) != Some(NodeType::Element) {
            continue;
        }
        if dom.get_attribute(nid, "id").is_some_and(|v| v == fragment || v == decoded) {
            return Some(nid);
        }
    }
    dom.nodes().find(|&nid| dom.tag_name(nid).is_some_and(|t| t.eq_ignore_ascii_case("a"))
            && dom
                .get_attribute(nid, "name")
                .is_some_and(|v| v == fragment || v == decoded))
}

/// Computes the vertical scroll offset (`y` in logical CSS px) for `target_node` inside `root`,
/// subtracting sticky/fixed top-header clearance so the section heading remains visible.
pub fn compute_scroll_y_for_node(root: &LayoutBox, target_node: NodeId, header_clearance: f32) -> Option<f32> {
    let lbox = find_layout_box(root, target_node)?;
    let raw_y = lbox.dimensions.border_box().y();
    Some((raw_y - header_clearance).max(0.0))
}

/// Estimates any top-pinned sticky/fixed header height so anchor scrolling does not hide headings.
pub fn estimate_top_header_clearance(root: &LayoutBox) -> f32 {
    fn walk(b: &LayoutBox, out: &mut f32) {
        if matches!(
            b.position_mode,
            nirvana_style::values::Position::Fixed | nirvana_style::values::Position::Sticky
        ) {
            let bb = b.dimensions.border_box();
            if bb.y() <= 8.0 && bb.height() >= 28.0 && bb.height() <= 96.0 {
                *out = (*out).max(bb.height());
            }
        }
        for c in &b.children {
            walk(c, out);
        }
    }
    let mut h = 0.0f32;
    walk(root, &mut h);
    if h > 0.0 { h + 8.0 } else { 0.0 }
}

fn find_layout_box(lbox: &LayoutBox, target: NodeId) -> Option<&LayoutBox> {
    if lbox.node_id() == Some(target) {
        return Some(lbox);
    }
    for c in &lbox.children {
        if let Some(found) = find_layout_box(c, target) {
            return Some(found);
        }
    }
    None
}

/// Resolves whether a clicked node activates a form submit button and returns `(form_id, submitter_id)`.
pub fn find_submit_form(dom: &DomTree, clicked_id: NodeId) -> Option<(NodeId, NodeId)> {
    let submitter = find_ancestor_element(dom, clicked_id, |tag, nid| {
        if tag.eq_ignore_ascii_case("button") {
            let btype = dom.get_attribute(nid, "type").unwrap_or("submit");
            return btype.eq_ignore_ascii_case("submit") || btype.is_empty();
        }
        if tag.eq_ignore_ascii_case("input") {
            return dom
                .get_attribute(nid, "type")
                .is_some_and(|t| t.eq_ignore_ascii_case("submit") || t.eq_ignore_ascii_case("image"));
        }
        false
    })?;
    let form_id = find_ancestor_element(dom, submitter, |tag, _| tag.eq_ignore_ascii_case("form"))?;
    Some((form_id, submitter))
}

/// Serializes all named form controls inside `form_id` into a GET submission URL.
/// A form submission the engine has to send (HTML §4.10.21.3 "form submission algorithm").
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormSubmission {
    /// `method=get`: navigate to this URL (the entries are its query).
    Get(String),
    /// `method=post`: send `body` as `content_type` to `url`.
    Post { url: String, content_type: String, body: Vec<u8> },
}

/// The submitter's `form*` override of a form attribute, else the form's own.
fn form_attr<'a>(dom: &'a DomTree, form_id: NodeId, submitter: Option<NodeId>, name: &str) -> Option<&'a str> {
    submitter
        .and_then(|s| dom.get_attribute(s, &format!("form{name}")))
        .or_else(|| dom.get_attribute(form_id, name))
}

/// Encodes form entries for `enctype` (HTML "multipart/form-data encoding algorithm",
/// "text/plain encoding algorithm", or urlencoded). Returns (content type, body).
pub fn encode_form_body(enctype: &str, pairs: &[(String, String)], boundary_seed: u64) -> (String, Vec<u8>) {
    match enctype.trim().to_ascii_lowercase().as_str() {
        "multipart/form-data" => {
            let boundary = format!("----NirvanaFormBoundary{boundary_seed:016x}");
            let mut body = Vec::new();
            for (k, v) in pairs {
                let esc = |s: &str| s.replace('"', "%22").replace('\r', "%0D").replace('\n', "%0A");
                body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{}\"\r\n\r\n", esc(k)).as_bytes());
                body.extend_from_slice(v.replace("\r\n", "\n").replace('\n', "\r\n").as_bytes());
                body.extend_from_slice(b"\r\n");
            }
            body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
            (format!("multipart/form-data; boundary={boundary}"), body)
        }
        "text/plain" => {
            let mut body = String::new();
            for (k, v) in pairs {
                body.push_str(k);
                body.push('=');
                body.push_str(v);
                body.push_str("\r\n");
            }
            ("text/plain".to_string(), body.into_bytes())
        }
        _ => {
            let body = pairs
                .iter()
                .map(|(k, v)| format!("{}={}", form_urlencode(k), form_urlencode(v)))
                .collect::<Vec<_>>()
                .join("&");
            ("application/x-www-form-urlencoded".to_string(), body.into_bytes())
        }
    }
}

/// What submitting `form_id` (by `submitter_id`) sends: a GET navigation, or a POST with
/// its encoded body. `None` for `method=dialog` or an action that cannot be resolved.
pub fn build_form_submission(
    dom: &DomTree,
    form_id: NodeId,
    submitter_id: Option<NodeId>,
    input_buffers: &HashMap<NodeId, InputBufferEntry>,
    current_url: Option<&str>,
) -> Option<FormSubmission> {
    let method = form_attr(dom, form_id, submitter_id, "method").unwrap_or("get").trim().to_ascii_lowercase();
    match method.as_str() {
        "dialog" => None,
        "post" => {
            let action = form_attr(dom, form_id, submitter_id, "action").unwrap_or("").trim();
            let url = if action.is_empty() {
                current_url?.split('#').next()?.to_string()
            } else {
                Url::parse(current_url?).ok()?.join(action).ok()?.as_str().to_string()
            };
            let mut pairs = Vec::new();
            collect_form_controls(dom, form_id, submitter_id, input_buffers, &mut pairs);
            let enctype = form_attr(dom, form_id, submitter_id, "enctype").unwrap_or("");
            let seed = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos() as u64)
                ^ 0x9e37_79b9_7f4a_7c15;
            let (content_type, body) = encode_form_body(enctype, &pairs, seed);
            Some(FormSubmission::Post { url, content_type, body })
        }
        _ => build_form_submit_url(dom, form_id, submitter_id, input_buffers, current_url).map(FormSubmission::Get),
    }
}

pub fn build_form_submit_url(
    dom: &DomTree,
    form_id: NodeId,
    submitter_id: Option<NodeId>,
    input_buffers: &HashMap<NodeId, InputBufferEntry>,
    current_url: Option<&str>,
) -> Option<String> {
    let action_attr = form_attr(dom, form_id, submitter_id, "action").unwrap_or("").trim();
    let base_url = current_url.and_then(|u| Url::parse(u).ok());
    let resolved_action = if action_attr.is_empty() {
        current_url.map(|s| s.split('#').next().unwrap_or(s).to_string())?
    } else if let Some(ref base) = base_url {
        base.join(action_attr).ok()?.as_str().to_string()
    } else {
        action_attr.to_string()
    };

    let mut pairs: Vec<(String, String)> = Vec::new();
    collect_form_controls(dom, form_id, submitter_id, input_buffers, &mut pairs);

    let query: String = pairs
        .into_iter()
        .map(|(k, v)| format!("{}={}", form_urlencode(&k), form_urlencode(&v)))
        .collect::<Vec<_>>()
        .join("&");

    let (base_part, frag_part) = match resolved_action.split_once('#') {
        Some((b, f)) => (b, Some(f)),
        None => (resolved_action.as_str(), None),
    };
    let clean_base = base_part.split('?').next().unwrap_or(base_part);
    let mut final_url = if query.is_empty() {
        clean_base.to_string()
    } else {
        format!("{clean_base}?{query}")
    };
    if let Some(frag) = frag_part {
        final_url.push('#');
        final_url.push_str(frag);
    }
    Some(final_url)
}

fn collect_form_controls(
    dom: &DomTree,
    node_id: NodeId,
    submitter_id: Option<NodeId>,
    input_buffers: &HashMap<NodeId, InputBufferEntry>,
    out: &mut Vec<(String, String)>,
) {
    for child in dom.children(node_id) {
        if dom.node_type(child) == Some(NodeType::Element)
            && let Some(tag) = dom.tag_name(child)
        {
            if dom.get_attribute(child, "disabled").is_some() {
                continue;
            }
            let name = dom.get_attribute(child, "name").unwrap_or("").trim();
            if !name.is_empty() {
                if tag.eq_ignore_ascii_case("input") {
                    let itype = dom
                        .get_attribute(child, "type")
                        .unwrap_or("text")
                        .to_ascii_lowercase();
                    match itype.as_str() {
                        "checkbox" | "radio" => {
                            if dom.checkedness(child) {
                                let v = dom.get_attribute(child, "value").unwrap_or("on");
                                out.push((name.to_string(), v.to_string()));
                            }
                        }
                        "submit" | "image" => {
                            if submitter_id == Some(child) {
                                let v = dom.get_attribute(child, "value").unwrap_or("");
                                out.push((name.to_string(), v.to_string()));
                            }
                        }
                        "button" | "reset" | "file" => {}
                        _ => {
                            let val = dom
                                .dirty_control_value(child)
                                .map(String::from)
                                .or_else(|| input_buffers.get(&child).map(|b| b.0.clone()))
                                .or_else(|| dom.get_attribute(child, "value").map(String::from))
                                .unwrap_or_default();
                            out.push((name.to_string(), val));
                        }
                    }
                } else if tag.eq_ignore_ascii_case("textarea") {
                    let val = dom
                        .dirty_control_value(child)
                        .map(String::from)
                        .or_else(|| input_buffers.get(&child).map(|b| b.0.clone()))
                        .unwrap_or_else(|| nirvana_js::dom::collect_text_content(dom, child));
                    out.push((name.to_string(), val));
                } else if tag.eq_ignore_ascii_case("select") {
                    if let Some(v) = find_selected_option_value(dom, child) {
                        out.push((name.to_string(), v));
                    }
                } else if tag.eq_ignore_ascii_case("button") && submitter_id == Some(child) {
                    let v = dom.get_attribute(child, "value").unwrap_or("");
                    out.push((name.to_string(), v.to_string()));
                }
            }
            collect_form_controls(dom, child, submitter_id, input_buffers, out);
        }
    }
}

fn find_selected_option_value(dom: &DomTree, select_id: NodeId) -> Option<String> {
    let mut first_opt = None;
    for child in dom.children(select_id) {
        if dom.tag_name(child).is_some_and(|t| t.eq_ignore_ascii_case("option")) {
            let val = dom
                .get_attribute(child, "value")
                .map(String::from)
                .unwrap_or_else(|| nirvana_js::dom::collect_text_content(dom, child).trim().to_string());
            if first_opt.is_none() {
                first_opt = Some(val.clone());
            }
            if dom.get_attribute(child, "selected").is_some() {
                return Some(val);
            }
        }
    }
    first_opt
}

/// Toggles an `<input type="checkbox">` or `<input type="radio">` in-place. Returns `true` if toggled.
pub fn toggle_checkable_input(dom: &mut DomTree, input_id: NodeId) -> bool {
    if !dom.tag_name(input_id).is_some_and(|t| t.eq_ignore_ascii_case("input")) {
        return false;
    }
    let itype = dom
        .get_attribute(input_id, "type")
        .unwrap_or("")
        .to_ascii_lowercase();
    if itype == "checkbox" {
        // Checkedness, not the `checked` attribute (which stays the default).
        let on = !dom.checkedness(input_id);
        dom.set_checkedness(input_id, on);
        return true;
    }
    if itype == "radio" {
        let group = dom.get_attribute(input_id, "name").map(String::from);
        if let Some(ref group_name) = group {
            let peers: Vec<NodeId> = dom
                .nodes()
                .filter(|&n| {
                    dom.tag_name(n).is_some_and(|t| t.eq_ignore_ascii_case("input"))
                        && dom
                            .get_attribute(n, "type")
                            .is_some_and(|t| t.eq_ignore_ascii_case("radio"))
                        && dom.get_attribute(n, "name") == Some(group_name.as_str())
                })
                .collect();
            for p in peers {
                dom.set_checkedness(p, false);
            }
        }
        dom.set_checkedness(input_id, true);
        return true;
    }
    false
}

/// Toggles an enclosing `<details>` element when `<summary>` is clicked. Returns `true` if toggled.
pub fn toggle_details_if_summary(dom: &mut DomTree, clicked_id: NodeId) -> bool {
    let Some(summary_id) =
        find_ancestor_element(dom, clicked_id, |tag, _| tag.eq_ignore_ascii_case("summary"))
    else {
        return false;
    };
    let Some(details_id) =
        find_ancestor_element(dom, summary_id, |tag, _| tag.eq_ignore_ascii_case("details"))
    else {
        return false;
    };
    if dom.get_attribute(details_id, "open").is_some() {
        let _ = dom.remove_attribute(details_id, "open");
    } else {
        let _ = dom.set_attribute(details_id, "open", "");
    }
    true
}

/// Finds the control referenced by `<label for="id">` if `clicked_id` is inside a `<label>`.
pub fn resolve_label_target(dom: &DomTree, clicked_id: NodeId) -> Option<NodeId> {
    let label_id = find_ancestor_element(dom, clicked_id, |tag, _| tag.eq_ignore_ascii_case("label"))?;
    if let Some(for_id) = dom.get_attribute(label_id, "for").map(str::trim).filter(|s| !s.is_empty()) {
        return dom.nodes().find(|&n| {
            dom.node_type(n) == Some(NodeType::Element) && dom.get_attribute(n, "id") == Some(for_id)
        });
    }
    None
}

fn form_urlencode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'*' => {
                out.push(b as char);
            }
            b' ' => out.push('+'),
            other => {
                out.push('%');
                let hi = other >> 4;
                let lo = other & 0x0F;
                out.push(hex_digit(hi));
                out.push(hex_digit(lo));
            }
        }
    }
    out
}

fn hex_digit(v: u8) -> char {
    match v {
        0..=9 => (b'0' + v) as char,
        10..=15 => (b'A' + (v - 10)) as char,
        _ => '0',
    }
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(h), Some(l)) = (from_hex(bytes[i + 1]), from_hex(bytes[i + 2]))
        {
            out.push((h << 4) | l);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn from_hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}
