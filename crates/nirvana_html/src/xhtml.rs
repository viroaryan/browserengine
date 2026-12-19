//! Documents served as XHTML (`application/xhtml+xml`).
//!
//! Such documents are XML, where `<![CDATA[ ... ]]>` inside `<style>` and `<script>` is a
//! wrapper whose content is the real text. The HTML parser keeps the markers as text, which
//! makes the first CSS rule (or the whole script) invalid. Old sites and the CSS 2.1 test
//! references wrap every stylesheet this way, so the markers are removed here.

use nirvana_dom::{DomTree, NodeId, node::NodeData};

/// Whether a response's `Content-Type` (or, with none, the address) names an XHTML document.
pub fn is_xhtml(content_type: Option<&str>, url_path: &str) -> bool {
    match content_type {
        Some(ct) => {
            let mime = ct.split(';').next().unwrap_or("").trim();
            mime.eq_ignore_ascii_case("application/xhtml+xml")
        }
        None => {
            let p = url_path.to_ascii_lowercase();
            p.ends_with(".xht") || p.ends_with(".xhtml")
        }
    }
}

/// Parses a document that was served as XHTML: with the XML parser when it is
/// well-formed, otherwise with the HTML parser (minus the CDATA markers), so a broken
/// page still renders. The second value is true when the node cap cut the tree short.
pub fn parse_xhtml_document(text: &str, options: crate::ParseOptions) -> (DomTree, bool) {
    match crate::xml_parser::parse_xml_document(text, options.max_nodes) {
        Ok(parsed) => parsed,
        Err(_) => {
            let (mut dom, truncated) = crate::parse_html_with_options(text, options);
            unwrap_cdata_sections(&mut dom);
            (dom, truncated)
        }
    }
}

/// Removes XML `CDATA` section markers from the text of `<style>` and `<script>` elements.
/// Returns how many text nodes changed.
pub fn unwrap_cdata_sections(dom: &mut DomTree) -> usize {
    let raw: Vec<NodeId> = dom
        .nodes()
        .filter(|&id| {
            dom.tag_name(id)
                .is_some_and(|t| t.eq_ignore_ascii_case("style") || t.eq_ignore_ascii_case("script"))
        })
        .collect();
    let mut changed = 0;
    for el in raw {
        for child in dom.children(el) {
            let Some(node) = dom.get_node_mut(child) else { continue };
            if let NodeData::Text(text) = &mut node.data
                && let Some(unwrapped) = strip_cdata(text)
            {
                *text = unwrapped;
                changed += 1;
            }
        }
    }
    changed
}

/// The text with each `<![CDATA[ ... ]]>` section replaced by its content, or `None` when
/// the text has no CDATA section.
fn strip_cdata(text: &str) -> Option<String> {
    const OPEN: &str = "<![CDATA[";
    const CLOSE: &str = "]]>";
    if !text.contains(OPEN) {
        return None;
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(OPEN) {
        out.push_str(&rest[..start]);
        let body = &rest[start + OPEN.len()..];
        match body.find(CLOSE) {
            Some(end) => {
                out.push_str(&body[..end]);
                rest = &body[end + CLOSE.len()..];
            }
            None => {
                // An unterminated section runs to the end of the text.
                out.push_str(body);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_xhtml_by_type_then_by_extension() {
        assert!(is_xhtml(Some("application/xhtml+xml; charset=utf-8"), "/a.html"));
        assert!(!is_xhtml(Some("text/html"), "/a.xht"));
        assert!(is_xhtml(None, "/css/reference/ref.XHT"));
        assert!(!is_xhtml(None, "/index.html"));
    }

    #[test]
    fn strips_sections_and_keeps_surrounding_text() {
        assert_eq!(strip_cdata("plain"), None);
        assert_eq!(strip_cdata("<![CDATA[ div { color: red } ]]>").as_deref(), Some(" div { color: red } "));
        assert_eq!(strip_cdata("a<![CDATA[b]]>c<![CDATA[d]]>e").as_deref(), Some("abcde"));
        assert_eq!(strip_cdata("x<![CDATA[open").as_deref(), Some("xopen"));
    }

    #[test]
    fn unwraps_style_and_script_but_not_other_text() {
        let mut dom = crate::parse_html(
            "<html><head><style><![CDATA[ p { color: green } ]]></style>\
             <script><![CDATA[ var a = 1; ]]></script></head><body><p>keep]]></p></body></html>",
        );
        assert_eq!(unwrap_cdata_sections(&mut dom), 2);
        let texts: Vec<String> = dom
            .nodes()
            .filter_map(|id| match dom.get_node(id).map(|n| &n.data) {
                Some(NodeData::Text(t)) => Some(t.clone()),
                _ => None,
            })
            .collect();
        assert!(texts.iter().any(|t| t == " p { color: green } "), "{texts:?}");
        assert!(texts.iter().any(|t| t == " var a = 1; "), "{texts:?}");
        assert!(texts.iter().any(|t| t == "keep]]>"), "{texts:?}");
    }
}
