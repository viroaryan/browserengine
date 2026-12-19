//! An XML parser for documents served as XML (`application/xhtml+xml`, `.xht`,
//! `.xhtml`): XML 1.0 well-formed syntax with Namespaces in XML 1.0.
//!
//! The HTML parser reads `<div/>` as an open `<div>` and adds `<tbody>` to tables; an XML
//! document means exactly what it says. The tree is built into the same [`DomTree`] the
//! HTML parser fills, with elements in the namespace their `xmlns` declarations give,
//! CDATA sections and processing instructions kept as their own node kinds, and character
//! and entity references resolved. Named references beyond XML's five resolve through
//! the HTML entity table, as browsers do for XHTML documents with an XHTML DOCTYPE.
//!
//! A document that is not well-formed is an error ([`XmlError`]) so the caller can choose
//! what to show; the engine falls back to the HTML parser, which keeps broken pages
//! readable.

use nirvana_dom::names::{HTML_NS, QualifiedName, XML_NS};
use nirvana_dom::QuirksMode;
use nirvana_dom::{DomTree, NodeId};

/// Why a document is not well-formed XML, with the byte offset where parsing stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XmlError {
    pub offset: usize,
    pub message: String,
}

impl std::fmt::Display for XmlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "XML parse error at byte {}: {}", self.offset, self.message)
    }
}

impl std::error::Error for XmlError {}

/// The `xmlns` namespace, which only declares prefixes.
const XMLNS_NS: &str = "http://www.w3.org/2000/xmlns/";

/// Deepest element nesting the parser accepts before giving up.
const MAX_DEPTH: usize = 4096;

/// Parses `text` as an XML document. `max_nodes` caps the number of nodes created; the
/// second value of the result is true when the cap cut the document short.
pub fn parse_xml_document(text: &str, max_nodes: usize) -> Result<(DomTree, bool), XmlError> {
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let mut p = XmlParser { s: text, pos: 0, dom: DomTree::new(), scopes: Vec::new(), nodes: 0, max_nodes, truncated: false };
    p.dom.set_quirks_mode(QuirksMode::NoQuirks);
    p.document()?;
    Ok((p.dom, p.truncated))
}

/// One element's namespace declarations: `(prefix, uri)`, the default namespace under
/// the empty prefix. An empty URI undeclares.
type Scope = Vec<(String, String)>;

struct XmlParser<'a> {
    s: &'a str,
    pos: usize,
    dom: DomTree,
    scopes: Vec<Scope>,
    nodes: usize,
    max_nodes: usize,
    truncated: bool,
}

impl XmlParser<'_> {
    fn err<T>(&self, message: impl Into<String>) -> Result<T, XmlError> {
        Err(XmlError { offset: self.pos, message: message.into() })
    }

    fn rest(&self) -> &str {
        &self.s[self.pos..]
    }

    fn starts(&self, lit: &str) -> bool {
        self.rest().starts_with(lit)
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn skip_ws(&mut self) -> bool {
        let n = self.rest().len() - self.rest().trim_start_matches(is_xml_space).len();
        self.pos += n;
        n > 0
    }

    fn expect(&mut self, lit: &str) -> Result<(), XmlError> {
        if self.starts(lit) {
            self.pos += lit.len();
            Ok(())
        } else {
            self.err(format!("expected '{lit}'"))
        }
    }

    /// Text up to `end`, which is consumed.
    fn until(&mut self, end: &str, what: &str) -> Result<&str, XmlError> {
        match self.rest().find(end) {
            Some(i) => {
                let start = self.pos;
                self.pos += i + end.len();
                Ok(&self.s[start..start + i])
            }
            None => self.err(format!("unterminated {what}")),
        }
    }

    fn name(&mut self) -> Result<String, XmlError> {
        let rest = self.rest();
        let mut chars = rest.char_indices();
        match chars.next() {
            Some((_, c)) if is_name_start(c) => {}
            _ => return self.err("expected a name"),
        }
        let end = chars.find(|&(_, c)| !is_name_char(c)).map_or(rest.len(), |(i, _)| i);
        let name = rest[..end].to_string();
        self.pos += end;
        Ok(name)
    }

    /// Counts one more node; false once the cap is reached.
    fn room(&mut self) -> bool {
        if self.nodes >= self.max_nodes {
            self.truncated = true;
            return false;
        }
        self.nodes += 1;
        true
    }

    fn document(&mut self) -> Result<(), XmlError> {
        let root = self.dom.root_id();
        if self.starts("<?xml") && self.rest()[5..].starts_with(is_xml_space) {
            self.until("?>", "XML declaration")?;
        }
        let mut seen_root = false;
        loop {
            self.skip_ws();
            if self.pos >= self.s.len() {
                break;
            }
            if self.starts("<!--") {
                self.comment(root)?;
            } else if self.starts("<?") {
                self.processing_instruction(root)?;
            } else if self.starts("<!DOCTYPE") {
                if seen_root {
                    return self.err("DOCTYPE after the root element");
                }
                self.doctype()?;
            } else if self.starts("<") {
                if seen_root {
                    return self.err("more than one root element");
                }
                self.element(root, 0)?;
                seen_root = true;
            } else {
                return self.err("text outside the root element");
            }
            if self.truncated {
                return Ok(());
            }
        }
        if !seen_root {
            return self.err("no root element");
        }
        Ok(())
    }

    /// Skips `<!DOCTYPE ...>`, including an internal subset in brackets.
    fn doctype(&mut self) -> Result<(), XmlError> {
        self.expect("<!DOCTYPE")?;
        let mut quote: Option<char> = None;
        let mut depth = 0usize;
        while let Some(c) = self.peek() {
            self.pos += c.len_utf8();
            match (quote, c) {
                (Some(q), c) if c == q => quote = None,
                (Some(_), _) => {}
                (None, '"' | '\'') => quote = Some(c),
                (None, '[') => depth += 1,
                (None, ']') => depth = depth.saturating_sub(1),
                (None, '>') if depth == 0 => return Ok(()),
                _ => {}
            }
        }
        self.err("unterminated DOCTYPE")
    }

    fn comment(&mut self, parent: NodeId) -> Result<(), XmlError> {
        self.expect("<!--")?;
        let body = self.until("-->", "comment")?.to_string();
        if body.contains("--") || body.ends_with('-') {
            return self.err("'--' inside a comment");
        }
        if self.room() {
            let id = self.dom.create_comment(&body);
            let _ = self.dom.append_child(parent, id);
        }
        Ok(())
    }

    fn processing_instruction(&mut self, parent: NodeId) -> Result<(), XmlError> {
        self.expect("<?")?;
        let target = self.name()?;
        if target.eq_ignore_ascii_case("xml") {
            return self.err("XML declaration not at the start");
        }
        let data = if self.skip_ws() { self.until("?>", "processing instruction")?.to_string() } else {
            self.expect("?>")?;
            String::new()
        };
        if self.room() {
            let id = self.dom.create_processing_instruction(&target, &data);
            let _ = self.dom.append_child(parent, id);
        }
        Ok(())
    }

    /// Resolves `prefix` in the current scopes (the empty prefix is the default
    /// namespace). `None` means no namespace.
    fn lookup(&self, prefix: &str) -> Result<Option<String>, XmlError> {
        if prefix == "xml" {
            return Ok(Some(XML_NS.to_string()));
        }
        if prefix == "xmlns" {
            return Ok(Some(XMLNS_NS.to_string()));
        }
        for scope in self.scopes.iter().rev() {
            if let Some((_, uri)) = scope.iter().rev().find(|(p, _)| p == prefix) {
                return Ok((!uri.is_empty()).then(|| uri.clone()));
            }
        }
        if prefix.is_empty() {
            Ok(None)
        } else {
            self.err(format!("undeclared namespace prefix '{prefix}'"))
        }
    }

    fn element(&mut self, parent: NodeId, depth: usize) -> Result<(), XmlError> {
        if depth > MAX_DEPTH {
            return self.err("elements nested too deeply");
        }
        self.expect("<")?;
        let qname = self.name()?;
        let mut attrs: Vec<(String, String)> = Vec::new();
        loop {
            let had_ws = self.skip_ws();
            if self.starts("/>") || self.starts(">") {
                break;
            }
            if !had_ws {
                return self.err("expected white space between attributes");
            }
            let name = self.name()?;
            self.skip_ws();
            self.expect("=")?;
            self.skip_ws();
            let value = self.attribute_value()?;
            if attrs.iter().any(|(n, _)| n == &name) {
                return self.err(format!("duplicate attribute '{name}'"));
            }
            attrs.push((name, value));
        }
        // This element's own namespace declarations are in scope for its name.
        let scope: Scope = attrs
            .iter()
            .filter_map(|(n, v)| match n.as_str() {
                "xmlns" => Some((String::new(), v.clone())),
                n => n.strip_prefix("xmlns:").map(|p| (p.to_string(), v.clone())),
            })
            .collect();
        if scope.iter().any(|(p, v)| !p.is_empty() && v.is_empty()) {
            return self.err("a prefix cannot be undeclared");
        }
        self.scopes.push(scope);
        let (prefix, local) = split_qname(&qname);
        let namespace = self.lookup(prefix.unwrap_or(""))?;
        let el = if self.room() {
            let name = QualifiedName { namespace, prefix: prefix.map(str::to_string), local_name: local.to_string() };
            let el = self.dom.create_element_qualified(&name);
            for (n, v) in &attrs {
                if let (Some(p), _) = split_qname(n)
                    && p != "xmlns"
                {
                    self.lookup(p)?;
                }
                let _ = self.dom.set_attribute(el, n, v);
            }
            let _ = self.dom.append_child(parent, el);
            Some(el)
        } else {
            None
        };
        if self.starts("/>") {
            self.pos += 2;
            self.scopes.pop();
            return Ok(());
        }
        self.expect(">")?;
        let Some(el) = el else {
            self.scopes.pop();
            return Ok(());
        };
        self.content(el, depth)?;
        if self.truncated {
            return Ok(());
        }
        // The end tag.
        self.expect("</")?;
        let end = self.name()?;
        if end != qname {
            return self.err(format!("end tag '{end}' does not match '{qname}'"));
        }
        self.skip_ws();
        self.expect(">")?;
        self.scopes.pop();
        Ok(())
    }

    fn content(&mut self, el: NodeId, depth: usize) -> Result<(), XmlError> {
        let mut text = String::new();
        loop {
            if self.pos >= self.s.len() {
                return self.err("unclosed element");
            }
            if self.starts("</") {
                break;
            }
            if self.starts("<") {
                self.flush_text(el, &mut text);
                if self.truncated {
                    return Ok(());
                }
                if self.starts("<!--") {
                    self.comment(el)?;
                } else if self.starts("<![CDATA[") {
                    self.pos += "<![CDATA[".len();
                    let body = normalize_newlines(self.until("]]>", "CDATA section")?);
                    if self.room() {
                        let id = self.dom.create_cdata_section(&body);
                        let _ = self.dom.append_child(el, id);
                    }
                } else if self.starts("<?") {
                    self.processing_instruction(el)?;
                } else if self.starts("<!") {
                    return self.err("unexpected markup declaration");
                } else {
                    self.element(el, depth + 1)?;
                }
                if self.truncated {
                    return Ok(());
                }
                continue;
            }
            if self.starts("&") {
                let r = self.reference()?;
                text.push_str(&r);
                continue;
            }
            let rest = self.rest();
            let end = rest.find(['<', '&']).unwrap_or(rest.len());
            let chunk = &rest[..end];
            if chunk.contains("]]>") {
                return self.err("']]>' in text");
            }
            text.push_str(&normalize_newlines(chunk));
            self.pos += end;
        }
        self.flush_text(el, &mut text);
        Ok(())
    }

    fn flush_text(&mut self, parent: NodeId, text: &mut String) {
        if text.is_empty() {
            return;
        }
        if self.room() {
            let id = self.dom.create_text(text);
            let _ = self.dom.append_child(parent, id);
        }
        text.clear();
    }

    fn attribute_value(&mut self) -> Result<String, XmlError> {
        let q = match self.peek() {
            Some(c @ ('"' | '\'')) => c,
            _ => return self.err("attribute value must be quoted"),
        };
        self.pos += 1;
        let mut out = String::new();
        loop {
            match self.peek() {
                None => return self.err("unterminated attribute value"),
                Some(c) if c == q => {
                    self.pos += 1;
                    return Ok(out);
                }
                Some('<') => return self.err("'<' in an attribute value"),
                Some('&') => out.push_str(&self.reference()?),
                // Attribute value normalization (XML 1.0 §3.3.3): white space becomes spaces.
                Some('\r') => {
                    self.pos += 1;
                    if self.peek() == Some('\n') {
                        self.pos += 1;
                    }
                    out.push(' ');
                }
                Some(c @ ('\n' | '\t')) => {
                    self.pos += c.len_utf8();
                    out.push(' ');
                }
                Some(c) => {
                    self.pos += c.len_utf8();
                    out.push(c);
                }
            }
        }
    }

    /// A character or entity reference starting at `&`.
    fn reference(&mut self) -> Result<String, XmlError> {
        self.expect("&")?;
        let body = match self.rest().find(';') {
            Some(i) if i <= 64 => self.rest()[..i].to_string(),
            _ => return self.err("unterminated reference"),
        };
        self.pos += body.len() + 1;
        if let Some(num) = body.strip_prefix('#') {
            let code = match num.strip_prefix('x') {
                Some(hex) => u32::from_str_radix(hex, 16).ok(),
                None => num.parse::<u32>().ok(),
            };
            return match code.and_then(char::from_u32) {
                Some(c) if is_xml_char(c) => Ok(c.to_string()),
                _ => self.err(format!("invalid character reference '&{body};'")),
            };
        }
        let known = match body.as_str() {
            "lt" => Some("<"),
            "gt" => Some(">"),
            "amp" => Some("&"),
            "apos" => Some("'"),
            "quot" => Some("\""),
            _ => crate::entities::lookup_named(&format!("{body};")).or_else(|| crate::entities::lookup_named(&body)),
        };
        match known {
            Some(v) => Ok(v.to_string()),
            None => self.err(format!("undefined entity '&{body};'")),
        }
    }
}

fn split_qname(name: &str) -> (Option<&str>, &str) {
    match name.split_once(':') {
        Some((p, l)) if !p.is_empty() && !l.is_empty() => (Some(p), l),
        _ => (None, name),
    }
}

fn normalize_newlines(s: &str) -> String {
    if s.contains('\r') { s.replace("\r\n", "\n").replace('\r', "\n") } else { s.to_string() }
}

fn is_xml_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r')
}

fn is_xml_char(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r' | '\u{20}'..='\u{D7FF}' | '\u{E000}'..='\u{FFFD}' | '\u{10000}'..='\u{10FFFF}')
}

fn is_name_start(c: char) -> bool {
    c == ':'
        || c == '_'
        || c.is_ascii_alphabetic()
        || matches!(c, '\u{C0}'..='\u{D6}' | '\u{D8}'..='\u{F6}' | '\u{F8}'..='\u{2FF}' | '\u{370}'..='\u{37D}'
            | '\u{37F}'..='\u{1FFF}' | '\u{200C}'..='\u{200D}' | '\u{2070}'..='\u{218F}' | '\u{2C00}'..='\u{2FEF}'
            | '\u{3001}'..='\u{D7FF}' | '\u{F900}'..='\u{FDCF}' | '\u{FDF0}'..='\u{FFFD}' | '\u{10000}'..='\u{EFFFF}')
}

fn is_name_char(c: char) -> bool {
    is_name_start(c) || c == '-' || c == '.' || c.is_ascii_digit() || matches!(c, '\u{B7}' | '\u{300}'..='\u{36F}' | '\u{203F}'..='\u{2040}')
}

/// Whether the document's root element is in the XHTML namespace.
pub fn is_html_root(dom: &DomTree) -> bool {
    let root = dom.root_id();
    dom.children(root)
        .into_iter()
        .find(|&c| dom.tag_name(c).is_some())
        .and_then(|c| dom.element_name(c))
        .is_some_and(|n| n.namespace.as_deref() == Some(HTML_NS))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nirvana_dom::node::NodeData;

    fn parse(s: &str) -> DomTree {
        parse_xml_document(s, usize::MAX).expect("well-formed").0
    }

    fn element_children(dom: &DomTree, id: NodeId) -> Vec<NodeId> {
        dom.children(id).into_iter().filter(|&c| dom.tag_name(c).is_some()).collect()
    }

    #[test]
    fn empty_element_tags_close_themselves() {
        let dom = parse(r#"<html xmlns="http://www.w3.org/1999/xhtml"><body><div class="a"/><div class="b"></div></body></html>"#);
        let html = element_children(&dom, dom.root_id())[0];
        let body = element_children(&dom, html)[0];
        let divs = element_children(&dom, body);
        assert_eq!(divs.len(), 2, "the self-closed div does not swallow its sibling");
        assert_eq!(dom.get_attribute(divs[1], "class"), Some("b"));
        assert!(is_html_root(&dom));
    }

    #[test]
    fn tables_get_no_implied_tbody() {
        let dom = parse(r#"<table xmlns="http://www.w3.org/1999/xhtml"><tr><td>x</td></tr></table>"#);
        let table = element_children(&dom, dom.root_id())[0];
        assert_eq!(dom.tag_name(element_children(&dom, table)[0]), Some("tr"));
    }

    #[test]
    fn namespaces_cdata_and_references() {
        let dom = parse(
            "<?xml version=\"1.0\"?>\n<!DOCTYPE html PUBLIC \"-//W3C//DTD XHTML 1.1//EN\" \"x.dtd\" [ <!ENTITY e \"x\"> ]>\n\
             <html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns:s=\"http://www.w3.org/2000/svg\">\
             <style><![CDATA[p > a { color: red }]]></style><p>a&amp;b&#x41;&nbsp;</p><s:svg/></html>",
        );
        let html = element_children(&dom, dom.root_id())[0];
        let kids = element_children(&dom, html);
        let style_text = dom.children(kids[0])[0];
        assert!(matches!(&dom.get_node(style_text).unwrap().data, NodeData::Text(t) if t == "p > a { color: red }"));
        let p_text = dom.children(kids[1])[0];
        assert!(matches!(&dom.get_node(p_text).unwrap().data, NodeData::Text(t) if t == "a&bA\u{a0}"));
        let svg = dom.element_name(kids[2]).unwrap();
        assert_eq!(svg.namespace.as_deref(), Some("http://www.w3.org/2000/svg"));
        assert_eq!(svg.local_name, "svg");
    }

    #[test]
    fn malformed_documents_are_errors() {
        for bad in [
            "<a><b></a></b>",
            "<a>",
            "<a b=c/>",
            "<a b='1' b='2'/>",
            "<a/><b/>",
            "<p:a/>",
            "<a>&bogus;</a>",
            "text<a/>",
            "",
        ] {
            assert!(parse_xml_document(bad, usize::MAX).is_err(), "{bad} should be rejected");
        }
    }

    #[test]
    fn node_cap_truncates() {
        let (dom, truncated) = parse_xml_document("<a><b/><b/><b/><b/></a>", 3).unwrap();
        assert!(truncated);
        assert!(dom.node_count() <= 4);
    }
}
