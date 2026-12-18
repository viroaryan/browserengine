//! Element, attribute, namespace-prefix and doctype name rules (WHATWG DOM §1.6 "Namespaces",
//! as relaxed by whatwg/dom#1079), and "validate and extract" for the `*NS` methods.
//!
//! These decide which names `createElement`, `createElementNS`, `createAttribute`,
//! `setAttribute`, `setAttributeNS` and `createDocumentType` accept, and which
//! `DOMException` they throw for the rest.

/// The HTML namespace.
pub const HTML_NS: &str = "http://www.w3.org/1999/xhtml";
/// The SVG namespace.
pub const SVG_NS: &str = "http://www.w3.org/2000/svg";
/// The MathML namespace.
pub const MATHML_NS: &str = "http://www.w3.org/1998/Math/MathML";
/// The XML namespace (the `xml` prefix).
pub const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";
/// The XMLNS namespace (the `xmlns` prefix and attribute).
pub const XMLNS_NS: &str = "http://www.w3.org/2000/xmlns/";

/// Why a name was refused: the `DOMException` name the DOM method throws.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameError {
    /// `InvalidCharacterError`: the name has a character it may not have.
    InvalidCharacter,
    /// `NamespaceError`: the prefix and namespace do not fit together.
    Namespace,
}

impl NameError {
    /// The `DOMException` name for this error.
    pub fn exception_name(self) -> &'static str {
        match self {
            NameError::InvalidCharacter => "InvalidCharacterError",
            NameError::Namespace => "NamespaceError",
        }
    }
}

/// A name split by "validate and extract": namespace, prefix and local name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QualifiedName {
    pub namespace: Option<String>,
    pub prefix: Option<String>,
    pub local_name: String,
}

impl QualifiedName {
    /// `prefix:localName`, or the local name when there is no prefix.
    pub fn qualified(&self) -> String {
        match &self.prefix {
            Some(p) => format!("{p}:{}", self.local_name),
            None => self.local_name.clone(),
        }
    }
}

fn is_ascii_whitespace(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\u{0C}' | '\r' | ' ')
}

/// A valid namespace prefix: at least one code point, none of them ASCII whitespace,
/// NULL, `/` or `>`.
pub fn is_valid_namespace_prefix(s: &str) -> bool {
    !s.is_empty() && !s.chars().any(|c| is_ascii_whitespace(c) || matches!(c, '\0' | '/' | '>'))
}

/// A valid attribute local name: at least one code point, none of them ASCII whitespace,
/// NULL, `/`, `=` or `>`.
pub fn is_valid_attribute_local_name(s: &str) -> bool {
    !s.is_empty() && !s.chars().any(|c| is_ascii_whitespace(c) || matches!(c, '\0' | '/' | '=' | '>'))
}

/// A valid element local name. A name that starts with an ASCII letter may hold anything
/// but ASCII whitespace, NULL, `/` and `>` (the HTML parser can make such names). Any other
/// name must start with `:`, `_` or a code point at or above U+0080, and go on with ASCII
/// letters and digits, `-`, `.`, `:`, `_` and code points at or above U+0080.
pub fn is_valid_element_local_name(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else { return false };
    if first.is_ascii_alphabetic() {
        return !chars.any(|c| is_ascii_whitespace(c) || matches!(c, '\0' | '/' | '>'));
    }
    if !(first == ':' || first == '_' || u32::from(first) >= 0x80) {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | ':' | '_') || u32::from(c) >= 0x80)
}

/// A valid doctype name: no ASCII whitespace, NULL or `>` (the empty name is valid).
pub fn is_valid_doctype_name(s: &str) -> bool {
    !s.chars().any(|c| is_ascii_whitespace(c) || matches!(c, '\0' | '>'))
}

/// What "validate and extract" is checking a name for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameContext {
    Element,
    Attribute,
}

/// "Validate and extract" (DOM §1.6): splits `qualified_name` at its first `:`, checks the
/// prefix and local name, and checks that prefix and namespace agree. An empty namespace
/// is the null namespace.
pub fn validate_and_extract(
    namespace: Option<&str>,
    qualified_name: &str,
    context: NameContext,
) -> Result<QualifiedName, NameError> {
    let namespace = namespace.filter(|n| !n.is_empty());
    let (prefix, local) = match qualified_name.split_once(':') {
        Some((p, l)) => (Some(p), l),
        None => (None, qualified_name),
    };
    if let Some(p) = prefix
        && !is_valid_namespace_prefix(p)
    {
        return Err(NameError::InvalidCharacter);
    }
    let local_ok = match context {
        NameContext::Attribute => is_valid_attribute_local_name(local),
        NameContext::Element => is_valid_element_local_name(local),
    };
    if !local_ok {
        return Err(NameError::InvalidCharacter);
    }
    if prefix.is_some() && namespace.is_none() {
        return Err(NameError::Namespace);
    }
    if prefix == Some("xml") && namespace != Some(XML_NS) {
        return Err(NameError::Namespace);
    }
    let is_xmlns = qualified_name == "xmlns" || prefix == Some("xmlns");
    if is_xmlns != (namespace == Some(XMLNS_NS)) {
        return Err(NameError::Namespace);
    }
    Ok(QualifiedName {
        namespace: namespace.map(str::to_string),
        prefix: prefix.map(str::to_string),
        local_name: local.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn element_local_names_follow_the_relaxed_rules() {
        for ok in ["foo", "f<oo", "f}oo", ":", ":foo", "_x", "\u{0300}", "\u{0300}foo", "mar\u{212a}", "foo:", "a-b.c"] {
            assert!(is_valid_element_local_name(ok), "{ok:?} should be valid");
        }
        for bad in ["", "1foo", "1:foo", "fo o", "}foo", "<foo", "foo>", "-foo", ".foo", "a/b", "a\0", "\u{0300}}"] {
            assert!(!is_valid_element_local_name(bad), "{bad:?} should be invalid");
        }
    }

    #[test]
    fn attribute_names_refuse_equals_but_prefixes_allow_it() {
        assert!(is_valid_attribute_local_name("data-x"));
        assert!(is_valid_attribute_local_name(":"));
        assert!(!is_valid_attribute_local_name("a=b"));
        assert!(!is_valid_attribute_local_name(""));
        assert!(is_valid_namespace_prefix("="));
        assert!(!is_valid_namespace_prefix("a b"));
        assert!(is_valid_doctype_name(""));
        assert!(!is_valid_doctype_name("a>"));
    }

    #[test]
    fn validate_and_extract_checks_prefix_and_namespace_together() {
        let q = validate_and_extract(Some(SVG_NS), "svg:rect", NameContext::Element).unwrap();
        assert_eq!((q.prefix.as_deref(), q.local_name.as_str(), q.qualified()), (Some("svg"), "rect", "svg:rect".to_string()));
        assert_eq!(validate_and_extract(Some(""), "foo", NameContext::Element).unwrap().namespace, None);
        assert_eq!(validate_and_extract(None, "a:b", NameContext::Element), Err(NameError::Namespace));
        assert_eq!(validate_and_extract(Some("urn:x"), "xml:b", NameContext::Element), Err(NameError::Namespace));
        assert!(validate_and_extract(Some(XML_NS), "xml:b", NameContext::Element).is_ok());
        assert_eq!(validate_and_extract(Some("urn:x"), "xmlns", NameContext::Attribute), Err(NameError::Namespace));
        assert_eq!(validate_and_extract(Some(XMLNS_NS), "foo", NameContext::Attribute), Err(NameError::Namespace));
        assert!(validate_and_extract(Some(XMLNS_NS), "xmlns:foo", NameContext::Attribute).is_ok());
        assert_eq!(validate_and_extract(Some("urn:x"), ":foo", NameContext::Element), Err(NameError::InvalidCharacter));
        assert_eq!(validate_and_extract(Some("urn:x"), "a:1b", NameContext::Element), Err(NameError::InvalidCharacter));
        // Only the first colon splits; the rest belongs to the local name.
        assert_eq!(validate_and_extract(Some("urn:x"), "a:b:c", NameContext::Element).unwrap().local_name, "b:c");
    }
}
