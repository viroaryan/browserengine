//! Dedicated DOM interaction subsystem: `#fragment` anchor scrolling, `<form>`
//! submission, `<input type="checkbox|radio">` toggling, `<label for>` forwarding,
//! `<details>/<summary>` toggling, `javascript:` URLs, and JS `location`/`scroll` intents.
#![forbid(unsafe_code)]

use std::collections::HashMap;

use nirvana_dom::{DomTree, FormValue, NodeId, NodeType};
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
    let values: Vec<(String, FormValue)> = pairs.iter().map(|(k, v)| (k.clone(), FormValue::Text(v.clone()))).collect();
    encode_form_values(enctype, &values, boundary_seed)
}

/// [`encode_form_body`] for an entry list that can hold files: multipart sends each file's
/// bytes with its name and type; the other encodings send its name.
pub fn encode_form_values(enctype: &str, pairs: &[(String, FormValue)], boundary_seed: u64) -> (String, Vec<u8>) {
    match enctype.trim().to_ascii_lowercase().as_str() {
        "multipart/form-data" => {
            let boundary = format!("----NirvanaFormBoundary{boundary_seed:016x}");
            let mut body = Vec::new();
            for (k, v) in pairs {
                let esc = |s: &str| s.replace('"', "%22").replace('\r', "%0D").replace('\n', "%0A");
                match v {
                    FormValue::Text(t) => {
                        body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{}\"\r\n\r\n", esc(k)).as_bytes());
                        body.extend_from_slice(t.replace("\r\n", "\n").replace('\n', "\r\n").as_bytes());
                    }
                    FormValue::File(f) => {
                        let mime = if f.mime.is_empty() { "application/octet-stream" } else { f.mime.as_str() };
                        body.extend_from_slice(
                            format!(
                                "--{boundary}\r\nContent-Disposition: form-data; name=\"{}\"; filename=\"{}\"\r\nContent-Type: {mime}\r\n\r\n",
                                esc(k),
                                esc(&f.name)
                            )
                            .as_bytes(),
                        );
                        body.extend_from_slice(&f.bytes);
                    }
                }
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
                body.push_str(v.as_text());
                body.push_str("\r\n");
            }
            ("text/plain".to_string(), body.into_bytes())
        }
        _ => {
            let body = pairs
                .iter()
                .map(|(k, v)| format!("{}={}", form_urlencode(k), form_urlencode(v.as_text())))
                .collect::<Vec<_>>()
                .join("&");
            ("application/x-www-form-urlencoded".to_string(), body.into_bytes())
        }
    }
}

/// Whether submitting `form_id` by `submitter_id` uses `method=dialog` (the submitter's
/// `formmethod` wins over the form's `method`).
pub fn form_method_is_dialog(dom: &DomTree, form_id: NodeId, submitter_id: Option<NodeId>) -> bool {
    form_attr(dom, form_id, submitter_id, "method").is_some_and(|m| m.trim().eq_ignore_ascii_case("dialog"))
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
            let (content_type, body) = encode_form_values(enctype, &pairs, seed);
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

    let mut pairs: Vec<(String, FormValue)> = Vec::new();
    collect_form_controls(dom, form_id, submitter_id, input_buffers, &mut pairs);

    let query: String = pairs
        .into_iter()
        .map(|(k, v)| format!("{}={}", form_urlencode(&k), form_urlencode(v.as_text())))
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
    out: &mut Vec<(String, FormValue)>,
) {
    let text = |s: String| FormValue::Text(s);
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
                                out.push((name.to_string(), text(v.to_string())));
                            }
                        }
                        "submit" | "image" => {
                            if submitter_id == Some(child) {
                                let v = dom.get_attribute(child, "value").unwrap_or("");
                                out.push((name.to_string(), text(v.to_string())));
                            }
                        }
                        "button" | "reset" => {}
                        // Each chosen file, or one empty file when none was chosen
                        // (HTML "constructing the entry list").
                        "file" => {
                            let files = dom.input_files(child);
                            if files.is_empty() {
                                out.push((
                                    name.to_string(),
                                    FormValue::File(std::sync::Arc::new(nirvana_dom::FileData {
                                        name: String::new(),
                                        mime: "application/octet-stream".into(),
                                        last_modified: 0.0,
                                        bytes: std::sync::Arc::from(Vec::new()),
                                    })),
                                ));
                            }
                            for f in files {
                                out.push((name.to_string(), FormValue::File(f.clone())));
                            }
                        }
                        _ => {
                            let val = dom
                                .dirty_control_value(child)
                                .map(String::from)
                                .or_else(|| input_buffers.get(&child).map(|b| b.0.clone()))
                                .or_else(|| dom.get_attribute(child, "value").map(String::from))
                                .unwrap_or_default();
                            // Sent as the page reads it: sanitized for the input's type.
                            let val = nirvana_html::sanitized_input_value(dom, child, &val);
                            out.push((name.to_string(), text(val)));
                        }
                    }
                } else if tag.eq_ignore_ascii_case("textarea") {
                    let val = dom
                        .dirty_control_value(child)
                        .map(String::from)
                        .or_else(|| input_buffers.get(&child).map(|b| b.0.clone()))
                        .unwrap_or_else(|| nirvana_js::dom::collect_text_content(dom, child));
                    out.push((name.to_string(), text(val)));
                } else if tag.eq_ignore_ascii_case("select") {
                    // Every selected option (several for `multiple`), disabled ones left out.
                    for opt in dom.selected_options(child) {
                        if !dom.option_disabled(opt) {
                            out.push((name.to_string(), text(option_value(dom, opt))));
                        }
                    }
                } else if tag.eq_ignore_ascii_case("button") && submitter_id == Some(child) {
                    let v = dom.get_attribute(child, "value").unwrap_or("");
                    out.push((name.to_string(), text(v.to_string())));
                }
            }
            collect_form_controls(dom, child, submitter_id, input_buffers, out);
        }
    }
}

/// An option's value: its `value` attribute, or its text.
fn option_value(dom: &DomTree, option: NodeId) -> String {
    dom.get_attribute(option, "value")
        .map(String::from)
        .unwrap_or_else(|| nirvana_js::dom::collect_text_content(dom, option).trim().to_string())
}

/// The picker kind of an enabled, editable date, time or colour input: `date`, `time`,
/// `datetime-local`, `month`, `week` or `color`.
pub fn value_picker_kind(dom: &DomTree, node: NodeId) -> Option<&'static str> {
    if !dom.tag_name(node).is_some_and(|t| t.eq_ignore_ascii_case("input"))
        || dom.get_attribute(node, "disabled").is_some()
        || dom.get_attribute(node, "readonly").is_some()
    {
        return None;
    }
    let kind = match dom.get_attribute(node, "type")?.trim().to_ascii_lowercase().as_str() {
        "date" => "date",
        "time" => "time",
        "datetime-local" => "datetime-local",
        "month" => "month",
        "week" => "week",
        "color" => "color",
        _ => return None,
    };
    let mut up = dom.parent(node);
    while let Some(id) = up {
        if dom.tag_name(id).is_some_and(|t| t.eq_ignore_ascii_case("fieldset")) && dom.get_attribute(id, "disabled").is_some() {
            return None;
        }
        up = dom.parent(id);
    }
    Some(kind)
}

/// What the app's picker needs for a date, time or colour input, as JSON:
/// `{"type","value","min","max","step"}` (the current value, empty when unset).
pub fn value_picker_json(dom: &DomTree, input: NodeId, kind: &str) -> String {
    let attr = |n: &str| dom.get_attribute(input, n).unwrap_or("").trim().to_string();
    let value = nirvana_html::sanitized_input_value(dom, input, &dom.control_value(input).unwrap_or_default());
    let mut out = String::from("{\"type\":");
    push_json_str(&mut out, kind);
    for (k, v) in [("value", value), ("min", attr("min")), ("max", attr("max")), ("step", attr("step"))] {
        out.push_str(&format!(",\"{k}\":"));
        push_json_str(&mut out, &v);
    }
    out.push('}');
    out
}

/// A value the picker gave, checked against the input type's format (HTML value
/// sanitization): `None` when it does not fit. Colours come back in lower case.
pub fn sanitize_picked_value(kind: &str, v: &str) -> Option<String> {
    let v = v.trim();
    let digits = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_digit());
    let num = |s: &str| s.parse::<u32>().ok();
    let date_ok = |s: &str| {
        let p: Vec<&str> = s.split('-').collect();
        p.len() == 3 && p[0].len() >= 4 && p[0].bytes().all(|b| b.is_ascii_digit()) && digits(p[1], 2) && digits(p[2], 2)
            && (1..=12).contains(&num(p[1]).unwrap_or(0)) && (1..=31).contains(&num(p[2]).unwrap_or(0))
    };
    let time_ok = |s: &str| {
        let p: Vec<&str> = s.split(':').collect();
        (p.len() == 2 || p.len() == 3) && digits(p[0], 2) && digits(p[1], 2) && num(p[0]).unwrap_or(99) < 24 && num(p[1]).unwrap_or(99) < 60
            && (p.len() == 2 || {
                let (sec, frac) = p[2].split_once('.').unwrap_or((p[2], "0"));
                digits(sec, 2) && num(sec).unwrap_or(99) < 60 && frac.bytes().all(|b| b.is_ascii_digit())
            })
    };
    let ok = match kind {
        "date" => date_ok(v),
        "time" => time_ok(v),
        "datetime-local" => v.split_once('T').is_some_and(|(d, t)| date_ok(d) && time_ok(t)),
        "month" => v.split_once('-').is_some_and(|(y, m)| y.len() >= 4 && y.bytes().all(|b| b.is_ascii_digit()) && digits(m, 2) && (1..=12).contains(&num(m).unwrap_or(0))),
        "week" => v.split_once("-W").is_some_and(|(y, w)| y.len() >= 4 && y.bytes().all(|b| b.is_ascii_digit()) && digits(w, 2) && (1..=53).contains(&num(w).unwrap_or(0))),
        "color" => v.len() == 7 && v.starts_with('#') && v[1..].bytes().all(|b| b.is_ascii_hexdigit()),
        _ => false,
    };
    ok.then(|| if kind == "color" { v.to_ascii_lowercase() } else { v.to_string() })
}

/// An enabled `<input type=range>` (not disabled, also through a fieldset).
pub fn is_enabled_range(dom: &DomTree, node: NodeId) -> bool {
    if !dom.tag_name(node).is_some_and(|t| t.eq_ignore_ascii_case("input"))
        || !dom.get_attribute(node, "type").is_some_and(|t| t.trim().eq_ignore_ascii_case("range"))
        || dom.get_attribute(node, "disabled").is_some()
    {
        return false;
    }
    let mut up = dom.parent(node);
    while let Some(id) = up {
        if dom.tag_name(id).is_some_and(|t| t.eq_ignore_ascii_case("fieldset")) && dom.get_attribute(id, "disabled").is_some() {
            return false;
        }
        up = dom.parent(id);
    }
    true
}

/// The value a slider takes when the finger is at `frac` (0 = left end, 1 = right end)
/// of its track: min + frac × (max − min), aligned to its step and clamped.
pub fn slider_value_at(dom: &DomTree, input: NodeId, frac: f32) -> String {
    let num = |n: &str| dom.get_attribute(input, n).and_then(|v| v.trim().parse::<f64>().ok()).filter(|v| v.is_finite());
    let min = num("min").unwrap_or(0.0);
    let max = num("max").filter(|m| *m >= min).unwrap_or(min.max(100.0));
    let raw = min + f64::from(frac.clamp(0.0, 1.0)) * (max - min);
    nirvana_html::sanitized_input_value(dom, input, &format!("{raw}"))
}

/// An `<input type=file>` that can take files (not disabled, also through a fieldset).
pub fn is_enabled_file_input(dom: &DomTree, node: NodeId) -> bool {
    if !dom.tag_name(node).is_some_and(|t| t.eq_ignore_ascii_case("input"))
        || !dom.get_attribute(node, "type").is_some_and(|t| t.trim().eq_ignore_ascii_case("file"))
        || dom.get_attribute(node, "disabled").is_some()
    {
        return false;
    }
    let mut up = dom.parent(node);
    while let Some(id) = up {
        if dom.tag_name(id).is_some_and(|t| t.eq_ignore_ascii_case("fieldset")) && dom.get_attribute(id, "disabled").is_some() {
            return false;
        }
        up = dom.parent(id);
    }
    true
}

/// What the app's file chooser should offer for an `<input type=file>`, as JSON:
/// `{"accept":["image/*",".pdf"],"multiple":bool,"capture":""}` (the `accept` tokens
/// lower-cased, empty for any file).
pub fn file_chooser_json(dom: &DomTree, input: NodeId) -> String {
    let accept: Vec<String> = dom
        .get_attribute(input, "accept")
        .unwrap_or("")
        .split(',')
        .map(|t| t.trim().to_ascii_lowercase())
        .filter(|t| !t.is_empty() && (t.starts_with('.') || t.contains('/')))
        .collect();
    let mut out = String::from("{\"accept\":[");
    for (i, a) in accept.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        push_json_str(&mut out, a);
    }
    out.push_str("],\"multiple\":");
    out.push_str(if dom.get_attribute(input, "multiple").is_some() { "true" } else { "false" });
    let capture = match dom.get_attribute(input, "capture").map(|c| c.trim().to_ascii_lowercase()) {
        Some(c) if c == "user" => "user",
        Some(_) => "environment",
        None => "",
    };
    out.push_str(",\"capture\":");
    push_json_str(&mut out, capture);
    out.push('}');
    out
}

/// The `<select>` a tap on `node` opens: the select itself, or the one around a tapped
/// option or optgroup. None when there is none or it is disabled (its own `disabled`
/// attribute, or a disabled `<fieldset>` around it).
pub fn tapped_select(dom: &DomTree, node: NodeId) -> Option<NodeId> {
    let mut cur = Some(node);
    let mut select = None;
    while let Some(id) = cur {
        if dom.tag_name(id).is_some_and(|t| t.eq_ignore_ascii_case("select")) {
            select = Some(id);
            break;
        }
        cur = dom.parent(id);
    }
    let select = select?;
    if dom.get_attribute(select, "disabled").is_some() {
        return None;
    }
    let mut up = dom.parent(select);
    while let Some(id) = up {
        if dom.tag_name(id).is_some_and(|t| t.eq_ignore_ascii_case("fieldset")) && dom.get_attribute(id, "disabled").is_some() {
            return None;
        }
        up = dom.parent(id);
    }
    Some(select)
}

/// What the app's picker shows for a select, as JSON:
/// `{"multiple":bool,"options":[{"label","group","disabled","selected"}]}`, options in
/// list order (optgroup children included), labels from `label` or the collapsed text.
pub fn select_picker_json(dom: &DomTree, select: NodeId) -> String {
    let options = dom.select_options(select);
    let chosen = dom.selected_options(select);
    let mut out = String::from("{\"multiple\":");
    out.push_str(if dom.get_attribute(select, "multiple").is_some() { "true" } else { "false" });
    out.push_str(",\"options\":[");
    for (i, &o) in options.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let label = match dom.get_attribute(o, "label") {
            Some(l) if !l.is_empty() => l.to_string(),
            _ => nirvana_js::dom::collect_text_content(dom, o).split_ascii_whitespace().collect::<Vec<_>>().join(" "),
        };
        let group = dom
            .parent(o)
            .filter(|&p| dom.tag_name(p).is_some_and(|t| t.eq_ignore_ascii_case("optgroup")))
            .and_then(|p| dom.get_attribute(p, "label"))
            .unwrap_or("");
        out.push_str("{\"label\":");
        push_json_str(&mut out, &label);
        out.push_str(",\"group\":");
        push_json_str(&mut out, group);
        out.push_str(if dom.option_disabled(o) { ",\"disabled\":true" } else { ",\"disabled\":false" });
        out.push_str(if chosen.contains(&o) { ",\"selected\":true}" } else { ",\"selected\":false}" });
    }
    out.push_str("]}");
    out
}

pub(crate) fn push_json_str(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Applies the user's pick from the app's picker: `chosen` are option indices in list
/// order. Disabled options and out-of-range indices are ignored, and a single select
/// takes only the first index. Returns true when the selection changed (the caller then
/// fires `input` and `change`, as HTML says for a user pick).
pub fn apply_select_choice(dom: &mut DomTree, select: NodeId, chosen: &[usize]) -> bool {
    let options = dom.select_options(select);
    let multiple = dom.get_attribute(select, "multiple").is_some();
    let mut want: Vec<NodeId> = chosen
        .iter()
        .filter_map(|&i| options.get(i).copied())
        .filter(|&o| !dom.option_disabled(o))
        .collect();
    if !multiple {
        want.truncate(1);
        if want.is_empty() {
            return false;
        }
    }
    let before = dom.selected_options(select);
    for &o in &options {
        dom.set_option_selected(o, want.contains(&o));
    }
    dom.selected_options(select) != before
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

/// Finds the control a tap inside a `<label>` activates (HTML §4.10.4): the element named
/// by `for`, or else the first labelable element inside the label, so tapping the text of
/// `<label><input type=checkbox> Remember me</label>` ticks the box. A tap on a link,
/// button or other control inside the label acts on that element instead.
pub fn resolve_label_target(dom: &DomTree, clicked_id: NodeId) -> Option<NodeId> {
    let label_id = find_ancestor_element(dom, clicked_id, |tag, _| tag.eq_ignore_ascii_case("label"))?;
    if let Some(for_id) = dom.get_attribute(label_id, "for").map(str::trim).filter(|s| !s.is_empty()) {
        return dom.nodes().find(|&n| {
            dom.node_type(n) == Some(NodeType::Element) && dom.get_attribute(n, "id") == Some(for_id)
        });
    }
    if dom.get_attribute(label_id, "for").is_some() {
        // `for=""` names no control (§4.10.4).
        return None;
    }
    let labelable = |n: NodeId| -> bool {
        let Some(tag) = dom.tag_name(n) else { return false };
        match tag.to_ascii_lowercase().as_str() {
            "input" => !dom.get_attribute(n, "type").is_some_and(|t| t.trim().eq_ignore_ascii_case("hidden")),
            "button" | "select" | "textarea" | "meter" | "output" | "progress" => true,
            _ => false,
        }
    };
    let mut stack: Vec<NodeId> = dom.children(label_id).into_iter().rev().collect();
    let mut control = None;
    while let Some(n) = stack.pop() {
        if dom.node_type(n) == Some(NodeType::Element) && labelable(n) {
            control = Some(n);
            break;
        }
        stack.extend(dom.children(n).into_iter().rev());
    }
    let control = control?;
    // Interactive content between the tap and the label keeps the tap for itself.
    let mut cur = Some(clicked_id);
    while let Some(n) = cur {
        if n == label_id {
            break;
        }
        if n != control
            && let Some(tag) = dom.tag_name(n)
            && (labelable(n) || (tag.eq_ignore_ascii_case("a") && dom.get_attribute(n, "href").is_some()))
        {
            return None;
        }
        cur = dom.parent(n);
    }
    Some(control)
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
