//! WHATWG HTML tree construction (HTML Living Standard §13.2.6).
//!
//! Implements every insertion mode, the stack of open elements with all scope
//! variants, the list of active formatting elements (Noah's Ark clause and
//! reconstruction), the adoption agency algorithm, foster parenting, foreign content
//! (SVG / MathML with integration points), templates, framesets, quirks-mode detection
//! and the HTML fragment parsing algorithm.

use nirvana_dom::node::NodeData;
use nirvana_dom::{DomTree, Namespace, NodeId, QuirksMode};

use crate::token::{DoctypeData, TagData, Token};
use crate::tokenizer::{State, Tokenizer};

/// Maximum depth of nested elements actually materialised in the DOM. Deeper elements
/// are attached as siblings at this depth (like Blink), which keeps layout and paint
/// recursion bounded on adversarial documents.
pub const MAX_TREE_DEPTH: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Initial,
    BeforeHtml,
    BeforeHead,
    InHead,
    InHeadNoscript,
    AfterHead,
    InBody,
    Text,
    InTable,
    InTableText,
    InCaption,
    InColumnGroup,
    InTableBody,
    InRow,
    InCell,
    InTemplate,
    AfterBody,
    InFrameset,
    AfterFrameset,
    AfterAfterBody,
    AfterAfterFrameset,
}

#[derive(Debug, Clone)]
enum Formatting {
    Marker,
    /// Node, the token that created it, and a fingerprint of (name, attributes) used
    /// by the Noah's Ark clause.
    Element(NodeId, TagData, u64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scope {
    Default,
    ListItem,
    Button,
    Table,
}

enum InsertLoc {
    Append(NodeId),
    Before(NodeId, NodeId),
}

/// Options controlling a parse.
#[derive(Debug, Clone, Copy)]
pub struct ParseOptions {
    /// The scripting flag: when set, `<noscript>` content is raw text.
    pub scripting: bool,
    /// Stop building after roughly this many DOM nodes.
    pub max_nodes: usize,
}

impl Default for ParseOptions {
    fn default() -> Self {
        Self {
            scripting: false,
            max_nodes: usize::MAX,
        }
    }
}

const IMPLIED_END: &[&str] = &[
    "dd", "dt", "li", "optgroup", "option", "p", "rb", "rp", "rt", "rtc",
];
const IMPLIED_END_THOROUGH: &[&str] = &[
    "caption", "colgroup", "dd", "dt", "li", "optgroup", "option", "p", "rb", "rp", "rt",
    "rtc", "tbody", "td", "tfoot", "th", "thead", "tr",
];
const HEADINGS: &[&str] = &["h1", "h2", "h3", "h4", "h5", "h6"];
const FORMATTING: &[&str] = &[
    "a", "b", "big", "code", "em", "font", "i", "nobr", "s", "small", "strike", "strong",
    "tt", "u",
];

fn is_special_html(name: &str) -> bool {
    matches!(
        name,
        "address" | "applet" | "area" | "article" | "aside" | "base" | "basefont"
            | "bgsound" | "blockquote" | "body" | "br" | "button" | "caption" | "center"
            | "col" | "colgroup" | "dd" | "details" | "dir" | "div" | "dl" | "dt" | "embed"
            | "fieldset" | "figcaption" | "figure" | "footer" | "form" | "frame"
            | "frameset" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "head" | "header"
            | "hgroup" | "hr" | "html" | "iframe" | "img" | "input" | "keygen" | "li"
            | "link" | "listing" | "main" | "marquee" | "menu" | "meta" | "nav"
            | "noembed" | "noframes" | "noscript" | "object" | "ol" | "p" | "param"
            | "plaintext" | "pre" | "script" | "search" | "section" | "select" | "source"
            | "style" | "summary" | "table" | "tbody" | "td" | "template" | "textarea"
            | "tfoot" | "th" | "thead" | "title" | "tr" | "track" | "ul" | "wbr" | "xmp"
    )
}

#[inline]
fn is_ws(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\u{0C}' | '\r' | ' ')
}

fn start_named(t: &Token) -> Option<&str> {
    match t {
        Token::StartTag(tag) => Some(tag.name.as_str()),
        _ => None,
    }
}

fn end_named(t: &Token) -> Option<&str> {
    match t {
        Token::EndTag(tag) => Some(tag.name.as_str()),
        _ => None,
    }
}

fn is_start(t: &Token, names: &[&str]) -> bool {
    start_named(t).is_some_and(|n| names.contains(&n))
}

fn is_end(t: &Token, names: &[&str]) -> bool {
    end_named(t).is_some_and(|n| names.contains(&n))
}

fn is_ws_token(t: &Token) -> bool {
    matches!(t, Token::Character(c) if is_ws(*c))
}

fn synth_tag(name: &str) -> TagData {
    TagData {
        name: name.to_string(),
        self_closing: false,
        attributes: Vec::new(),
    }
}

pub struct TreeBuilder {
    tok: Tokenizer,
    dom: DomTree,
    mode: Mode,
    original_mode: Mode,
    template_modes: Vec<Mode>,
    open: Vec<NodeId>,
    /// Number of open HTML elements per tag name: makes scope checks for absent
    /// elements O(1) instead of a full stack scan (hostile deep nesting).
    open_counts: std::collections::HashMap<String, u32>,
    afe: Vec<Formatting>,
    head: Option<NodeId>,
    form: Option<NodeId>,
    frameset_ok: bool,
    foster: bool,
    scripting: bool,
    pending_table_text: Vec<char>,
    /// Set once a `<selectedcontent>` element exists, enabling the option-cloning hook.
    saw_selectedcontent: bool,
    context: Option<NodeId>,
    ignore_lf: bool,
    stopped: bool,
    max_nodes: usize,
    nodes_created: usize,
    truncated: bool,
    /// Whether plain text runs are inserted in one step (see `take_text_run`).
    text_runs: bool,
}

impl TreeBuilder {
    /// Creates a builder for a full document.
    pub fn new(input: &str, options: ParseOptions) -> Self {
        Self {
            tok: Tokenizer::new(input),
            dom: DomTree::new(),
            mode: Mode::Initial,
            original_mode: Mode::Initial,
            template_modes: Vec::new(),
            open: Vec::new(),
            open_counts: std::collections::HashMap::new(),
            afe: Vec::new(),
            head: None,
            form: None,
            frameset_ok: true,
            foster: false,
            scripting: options.scripting,
            pending_table_text: Vec::new(),
            saw_selectedcontent: false,
            context: None,
            ignore_lf: false,
            stopped: false,
            max_nodes: options.max_nodes.max(1),
            nodes_created: 0,
            truncated: false,
            text_runs: true,
        }
    }

    /// Parses the document and returns the tree plus whether the node budget truncated it.
    pub fn build(mut self) -> (DomTree, bool) {
        self.run();
        (self.dom, self.truncated)
    }

    /// Like [`TreeBuilder::build`], but feeds every character through the token path
    /// one at a time. Only for tests that compare it against the text-run fast path.
    #[doc(hidden)]
    pub fn build_char_by_char(mut self) -> (DomTree, bool) {
        self.text_runs = false;
        self.run();
        (self.dom, self.truncated)
    }

    /// HTML fragment parsing algorithm (§13.4). Returns the tree and the synthetic
    /// `html` root whose children are the parsed fragment.
    pub fn build_fragment(
        input: &str,
        context_tag: &str,
        options: ParseOptions,
    ) -> (DomTree, NodeId) {
        Self::build_fragment_ns(input, context_tag, Namespace::Html, options)
    }

    /// Fragment parsing with a context element in any namespace (e.g. `innerHTML` on
    /// an SVG `<g>`).
    pub fn build_fragment_ns(
        input: &str,
        context_tag: &str,
        context_ns: Namespace,
        options: ParseOptions,
    ) -> (DomTree, NodeId) {
        let mut b = Self::new(input, options);
        let context_tag = context_tag.to_ascii_lowercase();
        let ctx = b.dom.create_element_ns(&context_tag, context_ns);
        b.context = Some(ctx);
        let html_name = if context_ns == Namespace::Html { context_tag.as_str() } else { "" };
        let state = match html_name {
            "title" | "textarea" => State::Rcdata,
            "style" | "xmp" | "iframe" | "noembed" | "noframes" => State::Rawtext,
            "script" => State::ScriptData,
            "noscript" if b.scripting => State::Rawtext,
            "plaintext" => State::Plaintext,
            _ => State::Data,
        };
        b.tok.set_state(state);
        b.tok.allow_cdata = context_ns != Namespace::Html;
        let root = b.dom.create_element("html");
        let doc = b.dom.root_id();
        let _ = b.dom.append_child(doc, root);
        b.open_push(root);
        if context_ns == Namespace::Html && context_tag == "template" {
            b.template_modes.push(Mode::InTemplate);
        }
        b.reset_insertion_mode();
        b.run();
        (b.dom, root)
    }

    fn run(&mut self) {
        while !self.stopped {
            if self.take_text_run() {
                continue;
            }
            let token = self.tok.next_token();
            let eof = token == Token::Eof;
            self.dispatch(token);
            let allow = self
                .adjusted_current_node()
                .is_some_and(|n| self.ns(n) != Namespace::Html);
            self.tok.allow_cdata = allow;
            if eof {
                break;
            }
        }
    }

    // ---------------------------------------------------------------------------------
    // Node helpers
    // ---------------------------------------------------------------------------------

    fn name(&self, id: NodeId) -> &str {
        self.dom.tag_name(id).unwrap_or("")
    }

    fn ns(&self, id: NodeId) -> Namespace {
        self.dom.namespace(id).unwrap_or(Namespace::Html)
    }

    fn is_html(&self, id: NodeId, name: &str) -> bool {
        self.ns(id) == Namespace::Html && self.name(id) == name
    }

    fn is_html_in(&self, id: NodeId, names: &[&str]) -> bool {
        self.ns(id) == Namespace::Html && names.contains(&self.name(id))
    }

    fn is_special(&self, id: NodeId) -> bool {
        let n = self.name(id);
        match self.ns(id) {
            Namespace::Html => is_special_html(n),
            Namespace::MathMl => {
                matches!(n, "mi" | "mo" | "mn" | "ms" | "mtext" | "annotation-xml")
            }
            Namespace::Svg => matches!(n, "foreignobject" | "desc" | "title"),
        }
    }

    fn current_node(&self) -> Option<NodeId> {
        self.open.last().copied()
    }

    fn current_is(&self, name: &str) -> bool {
        self.current_node().is_some_and(|n| self.is_html(n, name))
    }

    fn current_is_in(&self, names: &[&str]) -> bool {
        self.current_node().is_some_and(|n| self.is_html_in(n, names))
    }

    fn adjusted_current_node(&self) -> Option<NodeId> {
        if self.open.len() == 1 && self.context.is_some() {
            self.context
        } else {
            self.current_node()
        }
    }

    fn is_mathml_text_integration_point(&self, id: NodeId) -> bool {
        self.ns(id) == Namespace::MathMl
            && matches!(self.name(id), "mi" | "mo" | "mn" | "ms" | "mtext")
    }

    fn is_html_integration_point(&self, id: NodeId) -> bool {
        match self.ns(id) {
            Namespace::MathMl => {
                self.name(id) == "annotation-xml"
                    && self.dom.get_attribute(id, "encoding").is_some_and(|e| {
                        e.eq_ignore_ascii_case("text/html")
                            || e.eq_ignore_ascii_case("application/xhtml+xml")
                    })
            }
            Namespace::Svg => matches!(self.name(id), "foreignobject" | "desc" | "title"),
            Namespace::Html => false,
        }
    }

    fn fragment_context_is(&self, name: &str) -> bool {
        self.context.is_some_and(|c| self.is_html(c, name))
    }

    fn has_template_open(&self) -> bool {
        self.open_count("template") > 0
    }

    fn count_node(&mut self) {
        self.nodes_created += 1;
        if self.nodes_created > self.max_nodes {
            self.truncated = true;
            self.stopped = true;
        }
    }

    // ---------------------------------------------------------------------------------
    // Scopes
    // ---------------------------------------------------------------------------------

    fn is_scope_boundary(&self, id: NodeId, scope: Scope) -> bool {
        let n = self.name(id);
        let ns = self.ns(id);
        match scope {
            Scope::Table => ns == Namespace::Html && matches!(n, "html" | "table" | "template"),
            _ => {
                let base = match ns {
                    Namespace::Html => matches!(
                        n,
                        "applet" | "caption" | "html" | "table" | "td" | "th" | "marquee"
                            | "object" | "select" | "template"
                    ),
                    Namespace::MathMl => {
                        matches!(n, "mi" | "mo" | "mn" | "ms" | "mtext" | "annotation-xml")
                    }
                    Namespace::Svg => matches!(n, "foreignobject" | "desc" | "title"),
                };
                base || (scope == Scope::ListItem
                    && ns == Namespace::Html
                    && matches!(n, "ol" | "ul"))
                    || (scope == Scope::Button && ns == Namespace::Html && n == "button")
            }
        }
    }

    fn in_scope(&self, name: &str, scope: Scope) -> bool {
        self.any_in_scope(&[name], scope)
    }

    fn any_in_scope(&self, names: &[&str], scope: Scope) -> bool {
        if names.iter().all(|n| self.open_count(n) == 0) {
            return false;
        }
        for &id in self.open.iter().rev() {
            if self.is_html_in(id, names) {
                return true;
            }
            if self.is_scope_boundary(id, scope) {
                return false;
            }
        }
        false
    }

    fn node_in_scope(&self, node: NodeId, scope: Scope) -> bool {
        for &id in self.open.iter().rev() {
            if id == node {
                return true;
            }
            if self.is_scope_boundary(id, scope) {
                return false;
            }
        }
        false
    }

    // ---------------------------------------------------------------------------------
    // Stack manipulation
    // ---------------------------------------------------------------------------------

    fn count_key(&self, id: NodeId) -> Option<String> {
        (self.ns(id) == Namespace::Html).then(|| self.name(id).to_string())
    }

    fn open_push(&mut self, id: NodeId) {
        if let Some(k) = self.count_key(id) {
            *self.open_counts.entry(k).or_insert(0) += 1;
        }
        self.open.push(id);
    }

    fn uncount(&mut self, id: NodeId) {
        if let Some(k) = self.count_key(id)
            && let Some(c) = self.open_counts.get_mut(&k)
        {
            *c = c.saturating_sub(1);
        }
    }

    fn open_pop(&mut self) -> Option<NodeId> {
        let id = self.open.pop()?;
        self.uncount(id);
        self.after_pop(id);
        Some(id)
    }

    fn open_remove(&mut self, i: usize) {
        let id = self.open.remove(i);
        self.uncount(id);
        self.after_pop(id);
    }

    /// "Maybe clone an option into selectedcontent" (customizable select): when the
    /// selected option of a select finishes parsing, its content is mirrored into the
    /// select's <selectedcontent> element.
    fn after_pop(&mut self, id: NodeId) {
        if !self.saw_selectedcontent || !self.is_html(id, "option") {
            return;
        }
        let mut select = self.dom.parent(id);
        while let Some(s) = select {
            if self.is_html(s, "select") {
                break;
            }
            select = self.dom.parent(s);
        }
        let Some(select) = select else { return };
        let mut selected = None;
        let mut first = None;
        let mut target = None;
        let mut stack = vec![select];
        while let Some(n) = stack.pop() {
            if n != select && self.is_html(n, "option") {
                first.get_or_insert(n);
                if self.dom.get_attribute(n, "selected").is_some() {
                    selected = Some(n);
                }
            }
            if target.is_none() && self.is_html(n, "selectedcontent") {
                target = Some(n);
            }
            let mut kids = self.dom.children(n);
            kids.reverse();
            stack.extend(kids);
        }
        let (Some(target), Some(chosen)) = (target, selected.or(first)) else {
            return;
        };
        if chosen != id {
            return;
        }
        for child in self.dom.children(target) {
            let _ = self.dom.detach_node(child);
        }
        for child in self.dom.children(id) {
            self.clone_subtree(child, target);
        }
    }

    fn clone_subtree(&mut self, src: NodeId, parent: NodeId) {
        let Some(data) = self.dom.get_node(src).map(|n| n.data.clone()) else {
            return;
        };
        let copy = match data {
            NodeData::Element(el) => {
                let c = self.dom.create_element_ns(&el.tag_name, el.namespace);
                if let Some(node) = self.dom.get_node_mut(c)
                    && let NodeData::Element(d) = &mut node.data
                {
                    d.attributes = el.attributes;
                }
                c
            }
            NodeData::Text(t) => self.dom.create_text(&t),
            NodeData::Comment(t) => self.dom.create_comment(&t),
            NodeData::Document => return,
        };
        self.count_node();
        let _ = self.dom.append_child(parent, copy);
        for child in self.dom.children(src) {
            self.clone_subtree(child, copy);
        }
    }

    fn open_insert(&mut self, i: usize, id: NodeId) {
        if let Some(k) = self.count_key(id) {
            *self.open_counts.entry(k).or_insert(0) += 1;
        }
        self.open.insert(i, id);
    }

    fn open_truncate(&mut self, len: usize) {
        while self.open.len() > len {
            self.open_pop();
        }
    }

    fn open_count(&self, name: &str) -> u32 {
        self.open_counts.get(name).copied().unwrap_or(0)
    }

    fn pop(&mut self) -> Option<NodeId> {
        self.open_pop()
    }

    /// Pops until an HTML element with one of `names` has been popped.
    fn pop_until(&mut self, names: &[&str]) {
        while let Some(n) = self.open_pop() {
            if self.is_html_in(n, names) {
                break;
            }
        }
    }

    fn pop_until_node(&mut self, node: NodeId) {
        while let Some(n) = self.open_pop() {
            if n == node {
                break;
            }
        }
    }

    fn remove_from_open(&mut self, node: NodeId) {
        if let Some(i) = self.open.iter().rposition(|&n| n == node) {
            self.open_remove(i);
        }
    }

    fn generate_implied_end_tags(&mut self, except: Option<&str>) {
        while let Some(n) = self.current_node() {
            if self.is_html_in(n, IMPLIED_END) && except.is_none_or(|e| self.name(n) != e) {
                self.open_pop();
            } else {
                break;
            }
        }
    }

    fn generate_all_implied_end_tags_thoroughly(&mut self) {
        while let Some(n) = self.current_node() {
            if self.is_html_in(n, IMPLIED_END_THOROUGH) {
                self.open_pop();
            } else {
                break;
            }
        }
    }

    fn close_p_element(&mut self) {
        self.generate_implied_end_tags(Some("p"));
        self.pop_until(&["p"]);
    }

    fn close_p_if_in_button_scope(&mut self) {
        if self.in_scope("p", Scope::Button) {
            self.close_p_element();
        }
    }

    fn clear_stack_back_to(&mut self, names: &[&str]) {
        while let Some(n) = self.current_node() {
            if self.is_html_in(n, names) {
                break;
            }
            self.open_pop();
        }
    }

    fn clear_to_table_context(&mut self) {
        self.clear_stack_back_to(&["table", "template", "html"]);
    }

    fn clear_to_table_body_context(&mut self) {
        self.clear_stack_back_to(&["tbody", "tfoot", "thead", "template", "html"]);
    }

    fn clear_to_table_row_context(&mut self) {
        self.clear_stack_back_to(&["tr", "template", "html"]);
    }

    // ---------------------------------------------------------------------------------
    // Insertion
    // ---------------------------------------------------------------------------------

    fn appropriate_place(&self, override_target: Option<NodeId>) -> InsertLoc {
        let target = match override_target {
            Some(t) => t,
            None => {
                if self.open.is_empty() {
                    return InsertLoc::Append(self.dom.root_id());
                }
                let depth = self.open.len().min(MAX_TREE_DEPTH);
                self.open[depth - 1]
            }
        };
        if self.foster && self.is_html_in(target, &["table", "tbody", "tfoot", "thead", "tr"]) {
            let last_template = self.open.iter().rposition(|&n| self.is_html(n, "template"));
            let last_table = self.open.iter().rposition(|&n| self.is_html(n, "table"));
            if let Some(tp) = last_template
                && last_table.is_none_or(|tb| tp > tb)
            {
                return InsertLoc::Append(self.open[tp]);
            }
            let Some(tb) = last_table else {
                return InsertLoc::Append(self.open[0]);
            };
            let table = self.open[tb];
            if let Some(parent) = self.dom.parent(table) {
                return InsertLoc::Before(parent, table);
            }
            return InsertLoc::Append(self.open[tb.saturating_sub(1)]);
        }
        InsertLoc::Append(target)
    }

    fn insert_node_at(&mut self, loc: InsertLoc, node: NodeId) {
        match loc {
            InsertLoc::Append(p) => {
                let _ = self.dom.append_child(p, node);
            }
            InsertLoc::Before(p, r) => {
                let _ = self.dom.insert_before(p, node, Some(r));
            }
        }
    }

    fn create_element(&mut self, tag: &TagData, ns: Namespace) -> NodeId {
        if ns == Namespace::Html && tag.name == "selectedcontent" {
            self.saw_selectedcontent = true;
        }
        let id = self.dom.create_element_ns(&tag.name, ns);
        if !tag.attributes.is_empty()
            && let Some(node) = self.dom.get_node_mut(id)
            && let NodeData::Element(data) = &mut node.data
        {
            data.attributes = tag.attributes.clone();
            if ns != Namespace::Html {
                for (k, _) in &mut data.attributes {
                    if let Some(adjusted) = adjust_foreign_attribute(k, ns) {
                        *k = adjusted.to_string();
                    }
                }
            }
        }
        self.count_node();
        id
    }

    fn insert_element(&mut self, tag: &TagData, ns: Namespace) -> NodeId {
        let loc = self.appropriate_place(None);
        let el = self.create_element(tag, ns);
        self.insert_node_at(loc, el);
        self.open_push(el);
        el
    }

    fn insert_html_element(&mut self, tag: &TagData) -> NodeId {
        self.insert_element(tag, Namespace::Html)
    }

    fn insert_synth(&mut self, name: &str) -> NodeId {
        self.insert_html_element(&synth_tag(name))
    }

    fn insert_char(&mut self, c: char) {
        let loc = self.appropriate_place(None);
        let (parent, before) = match loc {
            InsertLoc::Append(p) => (p, None),
            InsertLoc::Before(p, r) => (p, Some(r)),
        };
        if parent == self.dom.root_id() {
            return;
        }
        let prev = match before {
            None => self.dom.get_node(parent).and_then(|n| n.last_child),
            Some(r) => self.dom.get_node(r).and_then(|n| n.prev_sibling),
        };
        if let Some(prev) = prev
            && let Some(node) = self.dom.get_node_mut(prev)
            && let NodeData::Text(text) = &mut node.data
        {
            text.push(c);
            return;
        }
        let mut buf = [0u8; 4];
        let text = self.dom.create_text(c.encode_utf8(&mut buf));
        self.count_node();
        match before {
            None => {
                let _ = self.dom.append_child(parent, text);
            }
            Some(r) => {
                let _ = self.dom.insert_before(parent, text, Some(r));
            }
        }
    }

    /// Handles a whole run of plain text in one step where the tokenizer would otherwise
    /// hand it over one `Character` token at a time. Only in "in body" and "text" with an
    /// HTML current node and no foster parenting, where every one of those characters would
    /// be inserted into the same text node; any other case goes through the token path.
    fn take_text_run(&mut self) -> bool {
        if !self.text_runs || self.ignore_lf || self.foster {
            return false;
        }
        let in_body = match self.mode {
            Mode::InBody => true,
            Mode::Text => false,
            _ => return false,
        };
        match self.adjusted_current_node() {
            Some(n) if self.ns(n) == Namespace::Html => {}
            _ => return false,
        }
        let Some(range) = self.tok.take_text_run() else {
            return false;
        };
        if in_body {
            // Reconstructing once covers the whole run: after it every active formatting
            // element is open, and inserting text changes neither list.
            self.reconstruct_formatting();
            if self.tok.input_slice(range.clone()).chars().any(|c| !is_ws(c)) {
                self.frameset_ok = false;
            }
        }
        self.insert_text_range(range);
        true
    }

    /// `insert_char` for a run of input text, appended to the adjacent text node if any.
    fn insert_text_range(&mut self, range: std::ops::Range<usize>) {
        let loc = self.appropriate_place(None);
        let (parent, before) = match loc {
            InsertLoc::Append(p) => (p, None),
            InsertLoc::Before(p, r) => (p, Some(r)),
        };
        if parent == self.dom.root_id() {
            return;
        }
        let prev = match before {
            None => self.dom.get_node(parent).and_then(|n| n.last_child),
            Some(r) => self.dom.get_node(r).and_then(|n| n.prev_sibling),
        };
        if let Some(prev) = prev
            && let Some(node) = self.dom.get_node_mut(prev)
            && let NodeData::Text(text) = &mut node.data
        {
            text.push_str(self.tok.input_slice(range));
            return;
        }
        self.count_node();
        // As in the one-character path: the text node that goes over the node budget is
        // the last thing inserted, holding only the character that created it.
        let run = self.tok.input_slice(range);
        let run = if self.stopped {
            run.chars().next().map_or("", |c| &run[..c.len_utf8()])
        } else {
            run
        };
        let text = self.dom.create_text(run);
        match before {
            None => {
                let _ = self.dom.append_child(parent, text);
            }
            Some(r) => {
                let _ = self.dom.insert_before(parent, text, Some(r));
            }
        }
    }

    fn insert_comment(&mut self, text: &str, parent: Option<NodeId>) {
        let loc = match parent {
            Some(p) => InsertLoc::Append(p),
            None => self.appropriate_place(None),
        };
        let c = self.dom.create_comment(text);
        self.count_node();
        self.insert_node_at(loc, c);
    }

    fn add_missing_attributes(&mut self, target: NodeId, tag: &TagData) {
        for (k, v) in &tag.attributes {
            if self.dom.get_attribute(target, k).is_none() {
                let _ = self.dom.set_attribute(target, k, v);
            }
        }
    }

    fn generic_raw_text(&mut self, tag: &TagData, state: State) {
        self.insert_html_element(tag);
        self.tok.set_state(state);
        self.original_mode = self.mode;
        self.mode = Mode::Text;
    }

    // ---------------------------------------------------------------------------------
    // Active formatting elements
    // ---------------------------------------------------------------------------------

    fn push_formatting(&mut self, node: NodeId, tag: TagData) {
        // Noah's Ark clause: at most three identical entries after the last marker.
        let fp = fingerprint(&tag);
        let mut same = 0usize;
        let mut earliest = None;
        for (i, entry) in self.afe.iter().enumerate().rev() {
            match entry {
                Formatting::Marker => break,
                Formatting::Element(_, t, efp) => {
                    if *efp == fp && t.name == tag.name && attrs_equal(&t.attributes, &tag.attributes)
                    {
                        same += 1;
                        earliest = Some(i);
                    }
                }
            }
        }
        if same >= 3
            && let Some(earliest) = earliest
        {
            self.afe.remove(earliest);
        }
        self.afe.push(Formatting::Element(node, tag, fp));
    }

    fn reconstruct_formatting(&mut self) {
        let Some(last) = self.afe.last() else {
            return;
        };
        match last {
            Formatting::Marker => return,
            Formatting::Element(n, _, _) if self.open.contains(n) => return,
            _ => {}
        }
        let mut i = self.afe.len() - 1;
        while i > 0 {
            let prev_open = match &self.afe[i - 1] {
                Formatting::Marker => true,
                Formatting::Element(n, _, _) => self.open.contains(n),
            };
            if prev_open {
                break;
            }
            i -= 1;
        }
        for j in i..self.afe.len() {
            let tag = match &self.afe[j] {
                Formatting::Element(_, t, _) => t.clone(),
                Formatting::Marker => continue,
            };
            let el = self.insert_html_element(&tag);
            let fp = fingerprint(&tag);
            self.afe[j] = Formatting::Element(el, tag, fp);
        }
    }

    fn clear_formatting_to_marker(&mut self) {
        while let Some(e) = self.afe.pop() {
            if matches!(e, Formatting::Marker) {
                break;
            }
        }
    }

    fn afe_index_of(&self, node: NodeId) -> Option<usize> {
        self.afe
            .iter()
            .position(|e| matches!(e, Formatting::Element(n, _, _) if *n == node))
    }

    /// Adoption agency algorithm (§13.2.6.4.7). Returns false when the caller must act
    /// as described for "any other end tag".
    fn adoption_agency(&mut self, subject: &str) -> bool {
        if let Some(cur) = self.current_node()
            && self.is_html(cur, subject)
            && self.afe_index_of(cur).is_none()
        {
            self.pop();
            return true;
        }
        for _ in 0..8 {
            // Formatting element: last entry after the last marker named `subject`.
            let mut fe_afe = None;
            for (i, e) in self.afe.iter().enumerate().rev() {
                match e {
                    Formatting::Marker => break,
                    Formatting::Element(_, t, _) if t.name == subject => {
                        fe_afe = Some(i);
                        break;
                    }
                    _ => {}
                }
            }
            let Some(fe_afe) = fe_afe else {
                return false;
            };
            let (fe, fe_tag) = match &self.afe[fe_afe] {
                Formatting::Element(n, t, _) => (*n, t.clone()),
                Formatting::Marker => return true,
            };
            let Some(fe_idx) = self.open.iter().position(|&n| n == fe) else {
                self.afe.remove(fe_afe);
                return true;
            };
            if !self.node_in_scope(fe, Scope::Default) {
                return true;
            }
            let fb_idx = (fe_idx + 1..self.open.len()).find(|&i| self.is_special(self.open[i]));
            let Some(fb_idx) = fb_idx else {
                self.open_truncate(fe_idx);
                self.afe.remove(fe_afe);
                return true;
            };
            let furthest_block = self.open[fb_idx];
            let common_ancestor = self.open[fe_idx.saturating_sub(1)];
            let mut bookmark = fe_afe;
            let mut node_idx = fb_idx;
            let mut last_node = furthest_block;
            let mut inner = 0;
            loop {
                inner += 1;
                node_idx -= 1;
                let node = self.open[node_idx];
                if node == fe {
                    break;
                }
                let mut node_afe = self.afe_index_of(node);
                if inner > 3
                    && let Some(k) = node_afe
                {
                    self.afe.remove(k);
                    if k < bookmark {
                        bookmark -= 1;
                    }
                    node_afe = None;
                }
                let Some(k) = node_afe else {
                    self.open_remove(node_idx);
                    continue;
                };
                let tag = match &self.afe[k] {
                    Formatting::Element(_, t, _) => t.clone(),
                    Formatting::Marker => break,
                };
                let new_el = self.create_element(&tag, Namespace::Html);
                let fp = fingerprint(&tag);
                self.afe[k] = Formatting::Element(new_el, tag, fp);
                self.open[node_idx] = new_el;
                if last_node == furthest_block {
                    bookmark = k + 1;
                }
                let _ = self.dom.detach_node(last_node);
                let _ = self.dom.append_child(new_el, last_node);
                last_node = new_el;
            }
            let _ = self.dom.detach_node(last_node);
            let loc = self.appropriate_place(Some(common_ancestor));
            self.insert_node_at(loc, last_node);

            let new_el = self.create_element(&fe_tag, Namespace::Html);
            for child in self.dom.children(furthest_block) {
                let _ = self.dom.append_child(new_el, child);
            }
            let _ = self.dom.append_child(furthest_block, new_el);

            if let Some(pos) = self.afe_index_of(fe) {
                self.afe.remove(pos);
                if pos < bookmark {
                    bookmark -= 1;
                }
            }
            let bookmark = bookmark.min(self.afe.len());
            let fp = fingerprint(&fe_tag);
            self.afe.insert(bookmark, Formatting::Element(new_el, fe_tag, fp));

            self.remove_from_open(fe);
            if let Some(fb) = self.open.iter().position(|&n| n == furthest_block) {
                self.open_insert(fb + 1, new_el);
            }
        }
        true
    }

    // ---------------------------------------------------------------------------------
    // Insertion mode reset
    // ---------------------------------------------------------------------------------

    fn reset_insertion_mode(&mut self) {
        for idx in (0..self.open.len()).rev() {
            let last = idx == 0;
            let node = if last {
                self.context.unwrap_or(self.open[0])
            } else {
                self.open[idx]
            };
            if self.ns(node) != Namespace::Html {
                if last {
                    self.mode = Mode::InBody;
                    return;
                }
                continue;
            }
            let mode = match self.name(node) {
                "td" | "th" if !last => Some(Mode::InCell),
                "tr" => Some(Mode::InRow),
                "tbody" | "thead" | "tfoot" => Some(Mode::InTableBody),
                "caption" => Some(Mode::InCaption),
                "colgroup" => Some(Mode::InColumnGroup),
                "table" => Some(Mode::InTable),
                "template" => Some(*self.template_modes.last().unwrap_or(&Mode::InBody)),
                "head" if !last => Some(Mode::InHead),
                "body" => Some(Mode::InBody),
                "frameset" => Some(Mode::InFrameset),
                "html" => Some(if self.head.is_none() {
                    Mode::BeforeHead
                } else {
                    Mode::AfterHead
                }),
                _ => None,
            };
            if let Some(m) = mode {
                self.mode = m;
                return;
            }
            if last {
                self.mode = Mode::InBody;
                return;
            }
        }
        self.mode = Mode::InBody;
    }

    // ---------------------------------------------------------------------------------
    // Dispatch
    // ---------------------------------------------------------------------------------

    fn dispatch(&mut self, token: Token) {
        if self.ignore_lf {
            self.ignore_lf = false;
            if token == Token::Character('\n') {
                return;
            }
        }
        let use_html_rules = match self.adjusted_current_node() {
            None => true,
            Some(acn) => {
                self.ns(acn) == Namespace::Html
                    || (self.is_mathml_text_integration_point(acn)
                        && match &token {
                            Token::StartTag(t) => t.name != "mglyph" && t.name != "malignmark",
                            Token::Character(_) => true,
                            _ => false,
                        })
                    || (self.ns(acn) == Namespace::MathMl
                        && self.name(acn) == "annotation-xml"
                        && is_start(&token, &["svg"]))
                    || (self.is_html_integration_point(acn)
                        && matches!(token, Token::StartTag(_) | Token::Character(_)))
                    || token == Token::Eof
            }
        };
        if use_html_rules {
            self.process(self.mode, token);
        } else {
            self.foreign_content(token);
        }
    }

    fn process(&mut self, mode: Mode, t: Token) {
        if self.stopped {
            return;
        }
        match mode {
            Mode::Initial => self.initial(t),
            Mode::BeforeHtml => self.before_html(t),
            Mode::BeforeHead => self.before_head(t),
            Mode::InHead => self.in_head(t),
            Mode::InHeadNoscript => self.in_head_noscript(t),
            Mode::AfterHead => self.after_head(t),
            Mode::InBody => self.in_body(t),
            Mode::Text => self.text(t),
            Mode::InTable => self.in_table(t),
            Mode::InTableText => self.in_table_text(t),
            Mode::InCaption => self.in_caption(t),
            Mode::InColumnGroup => self.in_column_group(t),
            Mode::InTableBody => self.in_table_body(t),
            Mode::InRow => self.in_row(t),
            Mode::InCell => self.in_cell(t),
            Mode::InTemplate => self.in_template(t),
            Mode::AfterBody => self.after_body(t),
            Mode::InFrameset => self.in_frameset(t),
            Mode::AfterFrameset => self.after_frameset(t),
            Mode::AfterAfterBody => self.after_after_body(t),
            Mode::AfterAfterFrameset => self.after_after_frameset(t),
        }
    }

    fn reprocess(&mut self, t: Token) {
        let mode = self.mode;
        self.process(mode, t);
    }

    fn stop(&mut self) {
        self.open_truncate(0);
        self.stopped = true;
    }

    // ---------------------------------------------------------------------------------
    // Insertion modes
    // ---------------------------------------------------------------------------------

    fn initial(&mut self, t: Token) {
        match t {
            ref c if is_ws_token(c) => {}
            Token::Comment(ref c) => {
                let doc = self.dom.root_id();
                self.insert_comment(c, Some(doc));
            }
            Token::Doctype(ref d) => {
                self.dom.set_quirks_mode(quirks_mode_for(d));
                self.mode = Mode::BeforeHtml;
            }
            _ => {
                self.dom.set_quirks_mode(QuirksMode::Quirks);
                self.mode = Mode::BeforeHtml;
                self.reprocess(t);
            }
        }
    }

    fn before_html(&mut self, t: Token) {
        match t {
            Token::Doctype(_) => {}
            Token::Comment(ref c) => {
                let doc = self.dom.root_id();
                self.insert_comment(c, Some(doc));
            }
            ref c if is_ws_token(c) => {}
            Token::StartTag(ref tag) if tag.name == "html" => {
                let el = self.create_element(tag, Namespace::Html);
                let doc = self.dom.root_id();
                let _ = self.dom.append_child(doc, el);
                self.open_push(el);
                self.mode = Mode::BeforeHead;
            }
            Token::EndTag(ref tag)
                if !matches!(tag.name.as_str(), "head" | "body" | "html" | "br") => {}
            _ => {
                let el = self.create_element(&synth_tag("html"), Namespace::Html);
                let doc = self.dom.root_id();
                let _ = self.dom.append_child(doc, el);
                self.open_push(el);
                self.mode = Mode::BeforeHead;
                self.reprocess(t);
            }
        }
    }

    fn before_head(&mut self, t: Token) {
        match t {
            ref c if is_ws_token(c) => {}
            Token::Comment(ref c) => self.insert_comment(c, None),
            Token::Doctype(_) => {}
            Token::StartTag(ref tag) if tag.name == "html" => self.in_body(t),
            Token::StartTag(ref tag) if tag.name == "head" => {
                let h = self.insert_html_element(tag);
                self.head = Some(h);
                self.mode = Mode::InHead;
            }
            Token::EndTag(ref tag)
                if !matches!(tag.name.as_str(), "head" | "body" | "html" | "br") => {}
            _ => {
                let h = self.insert_synth("head");
                self.head = Some(h);
                self.mode = Mode::InHead;
                self.reprocess(t);
            }
        }
    }

    fn in_head(&mut self, t: Token) {
        match t {
            Token::Character(c) if is_ws(c) => self.insert_char(c),
            Token::Comment(ref c) => self.insert_comment(c, None),
            Token::Doctype(_) => {}
            Token::StartTag(ref tag) => match tag.name.as_str() {
                "html" => self.in_body(t),
                "base" | "basefont" | "bgsound" | "link" | "meta" => {
                    self.insert_html_element(tag);
                    self.pop();
                }
                "title" => self.generic_raw_text(tag, State::Rcdata),
                "noscript" if self.scripting => self.generic_raw_text(tag, State::Rawtext),
                "noframes" | "style" => self.generic_raw_text(tag, State::Rawtext),
                "noscript" => {
                    self.insert_html_element(tag);
                    self.mode = Mode::InHeadNoscript;
                }
                "script" => self.generic_raw_text(tag, State::ScriptData),
                "template" => {
                    self.insert_html_element(tag);
                    self.afe.push(Formatting::Marker);
                    self.frameset_ok = false;
                    self.mode = Mode::InTemplate;
                    self.template_modes.push(Mode::InTemplate);
                }
                "head" => {}
                _ => self.in_head_anything_else(t),
            },
            Token::EndTag(ref tag) => match tag.name.as_str() {
                "head" => {
                    self.pop();
                    self.mode = Mode::AfterHead;
                }
                "body" | "html" | "br" => self.in_head_anything_else(t),
                "template" => self.end_template(),
                _ => {}
            },
            _ => self.in_head_anything_else(t),
        }
    }

    fn in_head_anything_else(&mut self, t: Token) {
        self.pop();
        self.mode = Mode::AfterHead;
        self.reprocess(t);
    }

    fn end_template(&mut self) {
        if !self.has_template_open() {
            return;
        }
        self.generate_all_implied_end_tags_thoroughly();
        self.pop_until(&["template"]);
        self.clear_formatting_to_marker();
        self.template_modes.pop();
        self.reset_insertion_mode();
    }

    fn in_head_noscript(&mut self, t: Token) {
        match t {
            Token::Doctype(_) => {}
            Token::StartTag(ref tag) if tag.name == "html" => self.in_body(t),
            Token::EndTag(ref tag) if tag.name == "noscript" => {
                self.pop();
                self.mode = Mode::InHead;
            }
            ref c if is_ws_token(c) => self.in_head(t),
            Token::Comment(_) => self.in_head(t),
            Token::StartTag(ref tag)
                if matches!(
                    tag.name.as_str(),
                    "basefont" | "bgsound" | "link" | "meta" | "noframes" | "style"
                ) =>
            {
                self.in_head(t)
            }
            Token::StartTag(ref tag) if matches!(tag.name.as_str(), "head" | "noscript") => {}
            Token::EndTag(ref tag) if tag.name != "br" => {}
            _ => {
                self.pop();
                self.mode = Mode::InHead;
                self.reprocess(t);
            }
        }
    }

    fn after_head(&mut self, t: Token) {
        match t {
            Token::Character(c) if is_ws(c) => self.insert_char(c),
            Token::Comment(ref c) => self.insert_comment(c, None),
            Token::Doctype(_) => {}
            Token::StartTag(ref tag) => match tag.name.as_str() {
                "html" => self.in_body(t),
                "body" => {
                    self.insert_html_element(tag);
                    self.frameset_ok = false;
                    self.mode = Mode::InBody;
                }
                "frameset" => {
                    self.insert_html_element(tag);
                    self.mode = Mode::InFrameset;
                }
                "base" | "basefont" | "bgsound" | "link" | "meta" | "noframes" | "script"
                | "style" | "template" | "title" => {
                    if let Some(h) = self.head {
                        self.open_push(h);
                        self.in_head(t);
                        self.remove_from_open(h);
                    } else {
                        self.in_head(t);
                    }
                }
                "head" => {}
                _ => self.after_head_anything_else(t),
            },
            Token::EndTag(ref tag) => match tag.name.as_str() {
                "template" => self.in_head(t),
                "body" | "html" | "br" => self.after_head_anything_else(t),
                _ => {}
            },
            _ => self.after_head_anything_else(t),
        }
    }

    fn after_head_anything_else(&mut self, t: Token) {
        self.insert_synth("body");
        self.mode = Mode::InBody;
        self.reprocess(t);
    }

    fn in_body(&mut self, t: Token) {
        match t {
            Token::Character('\0') => {}
            Token::Character(c) if is_ws(c) => {
                self.reconstruct_formatting();
                self.insert_char(c);
            }
            Token::Character(c) => {
                self.reconstruct_formatting();
                self.insert_char(c);
                self.frameset_ok = false;
            }
            Token::Comment(ref c) => self.insert_comment(c, None),
            Token::Doctype(_) => {}
            Token::Eof => {
                if !self.template_modes.is_empty() {
                    self.in_template(t);
                } else {
                    self.stop();
                }
            }
            Token::StartTag(tag) => self.in_body_start(tag),
            Token::EndTag(tag) => self.in_body_end(tag),
        }
    }

    fn in_body_start(&mut self, tag: TagData) {
        let name = tag.name.clone();
        match name.as_str() {
            "html" => {
                if !self.has_template_open()
                    && let Some(&root) = self.open.first()
                {
                    self.add_missing_attributes(root, &tag);
                }
            }
            "base" | "basefont" | "bgsound" | "link" | "meta" | "noframes" | "script"
            | "style" | "template" | "title" => self.in_head(Token::StartTag(tag)),
            "body" => {
                if self.open.len() < 2
                    || !self.is_html(self.open[1], "body")
                    || self.has_template_open()
                {
                    return;
                }
                self.frameset_ok = false;
                let body = self.open[1];
                self.add_missing_attributes(body, &tag);
            }
            "frameset" => {
                if self.open.len() < 2 || !self.is_html(self.open[1], "body") || !self.frameset_ok
                {
                    return;
                }
                let body = self.open[1];
                let _ = self.dom.detach_node(body);
                self.open_truncate(1);
                self.insert_html_element(&tag);
                self.mode = Mode::InFrameset;
            }
            "address" | "article" | "aside" | "blockquote" | "center" | "details" | "dialog"
            | "dir" | "div" | "dl" | "fieldset" | "figcaption" | "figure" | "footer"
            | "header" | "hgroup" | "main" | "menu" | "nav" | "ol" | "p" | "search"
            | "section" | "summary" | "ul" => {
                self.close_p_if_in_button_scope();
                self.insert_html_element(&tag);
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                self.close_p_if_in_button_scope();
                if self.current_is_in(HEADINGS) {
                    self.pop();
                }
                self.insert_html_element(&tag);
            }
            "pre" | "listing" => {
                self.close_p_if_in_button_scope();
                self.insert_html_element(&tag);
                self.ignore_lf = true;
                self.frameset_ok = false;
            }
            "form" => {
                let has_template = self.has_template_open();
                if self.form.is_some() && !has_template {
                    return;
                }
                self.close_p_if_in_button_scope();
                let f = self.insert_html_element(&tag);
                if !has_template {
                    self.form = Some(f);
                }
            }
            "li" | "dd" | "dt" => {
                self.frameset_ok = false;
                let closes: &[&str] = if name == "li" { &["li"] } else { &["dd", "dt"] };
                for idx in (0..self.open.len()).rev() {
                    let node = self.open[idx];
                    if self.is_html_in(node, closes) {
                        let node_name = self.name(node).to_string();
                        self.generate_implied_end_tags(Some(&node_name));
                        self.pop_until(&[node_name.as_str()]);
                        break;
                    }
                    if self.is_special(node) && !self.is_html_in(node, &["address", "div", "p"]) {
                        break;
                    }
                }
                self.close_p_if_in_button_scope();
                self.insert_html_element(&tag);
            }
            "plaintext" => {
                self.close_p_if_in_button_scope();
                self.insert_html_element(&tag);
                self.tok.set_state(State::Plaintext);
            }
            "button" => {
                if self.in_scope("button", Scope::Default) {
                    self.generate_implied_end_tags(None);
                    self.pop_until(&["button"]);
                }
                self.reconstruct_formatting();
                self.insert_html_element(&tag);
                self.frameset_ok = false;
            }
            "a" => {
                let existing = self.afe.iter().rev().find_map(|e| match e {
                    Formatting::Marker => Some(None),
                    Formatting::Element(n, t, _) if t.name == "a" => Some(Some(*n)),
                    _ => None,
                });
                if let Some(Some(a)) = existing {
                    if !self.adoption_agency("a") {
                        self.any_other_end_tag("a");
                    }
                    if let Some(i) = self.afe_index_of(a) {
                        self.afe.remove(i);
                    }
                    self.remove_from_open(a);
                }
                self.reconstruct_formatting();
                let el = self.insert_html_element(&tag);
                self.push_formatting(el, tag);
            }
            "b" | "big" | "code" | "em" | "font" | "i" | "s" | "small" | "strike" | "strong"
            | "tt" | "u" => {
                self.reconstruct_formatting();
                let el = self.insert_html_element(&tag);
                self.push_formatting(el, tag);
            }
            "nobr" => {
                self.reconstruct_formatting();
                if self.in_scope("nobr", Scope::Default) {
                    if !self.adoption_agency("nobr") {
                        self.any_other_end_tag("nobr");
                    }
                    self.reconstruct_formatting();
                }
                let el = self.insert_html_element(&tag);
                self.push_formatting(el, tag);
            }
            "applet" | "marquee" | "object" => {
                self.reconstruct_formatting();
                self.insert_html_element(&tag);
                self.afe.push(Formatting::Marker);
                self.frameset_ok = false;
            }
            "table" => {
                if self.dom.quirks_mode() != QuirksMode::Quirks {
                    self.close_p_if_in_button_scope();
                }
                self.insert_html_element(&tag);
                self.frameset_ok = false;
                self.mode = Mode::InTable;
            }
            "area" | "br" | "embed" | "img" | "keygen" | "wbr" => {
                self.reconstruct_formatting();
                self.insert_html_element(&tag);
                self.pop();
                self.frameset_ok = false;
            }
            "input" => {
                if self.fragment_context_is("select") {
                    return;
                }
                if self.in_scope("select", Scope::Default) {
                    self.pop_until(&["select"]);
                }
                self.reconstruct_formatting();
                self.insert_html_element(&tag);
                self.pop();
                let hidden = tag
                    .get_attribute("type")
                    .is_some_and(|v| v.eq_ignore_ascii_case("hidden"));
                if !hidden {
                    self.frameset_ok = false;
                }
            }
            "param" | "source" | "track" => {
                self.insert_html_element(&tag);
                self.pop();
            }
            "hr" => {
                self.close_p_if_in_button_scope();
                if self.in_scope("select", Scope::Default) {
                    self.generate_implied_end_tags(None);
                }
                self.insert_html_element(&tag);
                self.pop();
                self.frameset_ok = false;
            }
            "image" => {
                let mut tag = tag;
                tag.name = "img".to_string();
                self.in_body_start(tag);
            }
            "textarea" => {
                self.insert_html_element(&tag);
                self.ignore_lf = true;
                self.tok.set_state(State::Rcdata);
                self.original_mode = self.mode;
                self.frameset_ok = false;
                self.mode = Mode::Text;
            }
            "xmp" => {
                self.close_p_if_in_button_scope();
                self.reconstruct_formatting();
                self.frameset_ok = false;
                self.generic_raw_text(&tag, State::Rawtext);
            }
            "iframe" => {
                self.frameset_ok = false;
                self.generic_raw_text(&tag, State::Rawtext);
            }
            "noembed" => self.generic_raw_text(&tag, State::Rawtext),
            "noscript" if self.scripting => self.generic_raw_text(&tag, State::Rawtext),
            // Customizable <select> (HTML Living Standard, 2025): select content is
            // parsed with the ordinary "in body" rules.
            "select" => {
                if self.fragment_context_is("select") {
                    return;
                }
                if self.in_scope("select", Scope::Default) {
                    self.pop_until(&["select"]);
                    return;
                }
                self.reconstruct_formatting();
                self.insert_html_element(&tag);
                self.frameset_ok = false;
            }
            "option" => {
                if self.in_scope("select", Scope::Default) {
                    self.generate_implied_end_tags(Some("optgroup"));
                } else if self.current_is("option") {
                    self.pop();
                }
                self.reconstruct_formatting();
                self.insert_html_element(&tag);
            }
            "optgroup" => {
                if self.in_scope("select", Scope::Default) {
                    self.generate_implied_end_tags(None);
                } else if self.current_is("option") {
                    self.pop();
                }
                self.reconstruct_formatting();
                self.insert_html_element(&tag);
            }
            "rb" | "rtc" => {
                if self.in_scope("ruby", Scope::Default) {
                    self.generate_implied_end_tags(None);
                }
                self.insert_html_element(&tag);
            }
            "rp" | "rt" => {
                if self.in_scope("ruby", Scope::Default) {
                    self.generate_implied_end_tags(Some("rtc"));
                }
                self.insert_html_element(&tag);
            }
            "math" | "svg" => {
                self.reconstruct_formatting();
                let ns = if name == "math" {
                    Namespace::MathMl
                } else {
                    Namespace::Svg
                };
                self.insert_element(&tag, ns);
                if tag.self_closing {
                    self.pop();
                }
            }
            "caption" | "col" | "colgroup" | "frame" | "head" | "tbody" | "td" | "tfoot"
            | "th" | "thead" | "tr" => {}
            _ => {
                self.reconstruct_formatting();
                self.insert_html_element(&tag);
            }
        }
    }

    fn in_body_end(&mut self, tag: TagData) {
        let name = tag.name.clone();
        match name.as_str() {
            "template" => self.in_head(Token::EndTag(tag)),
            "body" => {
                if self.in_scope("body", Scope::Default) {
                    self.mode = Mode::AfterBody;
                }
            }
            "html" => {
                if self.in_scope("body", Scope::Default) {
                    self.mode = Mode::AfterBody;
                    self.reprocess(Token::EndTag(tag));
                }
            }
            "address" | "article" | "aside" | "blockquote" | "button" | "center" | "details"
            | "dialog" | "dir" | "div" | "dl" | "fieldset" | "figcaption" | "figure"
            | "footer" | "header" | "hgroup" | "listing" | "main" | "menu" | "nav" | "ol"
            | "pre" | "search" | "section" | "summary" | "ul" => {
                if self.in_scope(&name, Scope::Default) {
                    self.generate_implied_end_tags(None);
                    self.pop_until(&[name.as_str()]);
                }
            }
            "form" => {
                if !self.has_template_open() {
                    let node = self.form.take();
                    let Some(node) = node else { return };
                    if !self.node_in_scope(node, Scope::Default) {
                        return;
                    }
                    self.generate_implied_end_tags(None);
                    self.remove_from_open(node);
                } else if self.in_scope("form", Scope::Default) {
                    self.generate_implied_end_tags(None);
                    self.pop_until(&["form"]);
                }
            }
            "p" => {
                if !self.in_scope("p", Scope::Button) {
                    self.insert_synth("p");
                }
                self.close_p_element();
            }
            "li" => {
                if self.in_scope("li", Scope::ListItem) {
                    self.generate_implied_end_tags(Some("li"));
                    self.pop_until(&["li"]);
                }
            }
            "dd" | "dt" => {
                if self.in_scope(&name, Scope::Default) {
                    self.generate_implied_end_tags(Some(&name));
                    self.pop_until(&[name.as_str()]);
                }
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                if self.any_in_scope(HEADINGS, Scope::Default) {
                    self.generate_implied_end_tags(None);
                    self.pop_until(HEADINGS);
                }
            }
            n if FORMATTING.contains(&n) => {
                if !self.adoption_agency(n) {
                    self.any_other_end_tag(&name);
                }
            }
            "applet" | "marquee" | "object" => {
                if self.in_scope(&name, Scope::Default) {
                    self.generate_implied_end_tags(None);
                    self.pop_until(&[name.as_str()]);
                    self.clear_formatting_to_marker();
                }
            }
            "br" => self.in_body_start(synth_tag("br")),
            _ => self.any_other_end_tag(&name),
        }
    }

    fn any_other_end_tag(&mut self, name: &str) {
        for idx in (0..self.open.len()).rev() {
            let node = self.open[idx];
            if self.is_html(node, name) {
                self.generate_implied_end_tags(Some(name));
                self.pop_until_node(node);
                return;
            }
            if self.is_special(node) {
                return;
            }
        }
    }

    fn text(&mut self, t: Token) {
        match t {
            Token::Character(c) => self.insert_char(c),
            Token::Eof => {
                self.pop();
                self.mode = self.original_mode;
                self.reprocess(t);
            }
            Token::EndTag(_) => {
                self.pop();
                self.mode = self.original_mode;
            }
            _ => {}
        }
    }

    fn in_table(&mut self, t: Token) {
        match t {
            Token::Character(_)
                if self.current_is_in(&["table", "tbody", "template", "tfoot", "thead", "tr"]) =>
            {
                self.pending_table_text.clear();
                self.original_mode = self.mode;
                self.mode = Mode::InTableText;
                self.reprocess(t);
            }
            Token::Comment(ref c) => self.insert_comment(c, None),
            Token::Doctype(_) => {}
            Token::StartTag(ref tag) => match tag.name.as_str() {
                "caption" => {
                    self.clear_to_table_context();
                    self.afe.push(Formatting::Marker);
                    self.insert_html_element(tag);
                    self.mode = Mode::InCaption;
                }
                "colgroup" => {
                    self.clear_to_table_context();
                    self.insert_html_element(tag);
                    self.mode = Mode::InColumnGroup;
                }
                "col" => {
                    self.clear_to_table_context();
                    self.insert_synth("colgroup");
                    self.mode = Mode::InColumnGroup;
                    self.reprocess(t);
                }
                "tbody" | "tfoot" | "thead" => {
                    self.clear_to_table_context();
                    self.insert_html_element(tag);
                    self.mode = Mode::InTableBody;
                }
                "td" | "th" | "tr" => {
                    self.clear_to_table_context();
                    self.insert_synth("tbody");
                    self.mode = Mode::InTableBody;
                    self.reprocess(t);
                }
                "table" => {
                    if self.in_scope("table", Scope::Table) {
                        self.pop_until(&["table"]);
                        self.reset_insertion_mode();
                        self.reprocess(t);
                    }
                }
                "style" | "script" | "template" => self.in_head(t),
                "input"
                    if tag
                        .get_attribute("type")
                        .is_some_and(|v| v.eq_ignore_ascii_case("hidden")) =>
                {
                    self.insert_html_element(tag);
                    self.pop();
                }
                "form" => {
                    if self.has_template_open() || self.form.is_some() {
                        return;
                    }
                    let f = self.insert_html_element(tag);
                    self.form = Some(f);
                    self.pop();
                }
                _ => self.in_table_anything_else(t),
            },
            Token::EndTag(ref tag) => match tag.name.as_str() {
                "table" => {
                    if self.in_scope("table", Scope::Table) {
                        self.pop_until(&["table"]);
                        self.reset_insertion_mode();
                    }
                }
                "body" | "caption" | "col" | "colgroup" | "html" | "tbody" | "td" | "tfoot"
                | "th" | "thead" | "tr" => {}
                "template" => self.in_head(t),
                _ => self.in_table_anything_else(t),
            },
            Token::Eof => self.in_body(t),
            _ => self.in_table_anything_else(t),
        }
    }

    fn in_table_anything_else(&mut self, t: Token) {
        self.foster = true;
        self.in_body(t);
        self.foster = false;
    }

    fn in_table_text(&mut self, t: Token) {
        match t {
            Token::Character('\0') => {}
            Token::Character(c) => self.pending_table_text.push(c),
            _ => {
                let pending = std::mem::take(&mut self.pending_table_text);
                if pending.iter().any(|&c| !is_ws(c)) {
                    for c in pending {
                        self.in_table_anything_else(Token::Character(c));
                    }
                } else {
                    for c in pending {
                        self.insert_char(c);
                    }
                }
                self.mode = self.original_mode;
                self.reprocess(t);
            }
        }
    }

    fn in_caption(&mut self, t: Token) {
        let ends_caption = is_end(&t, &["caption"]);
        let closes = is_start(
            &t,
            &["caption", "col", "colgroup", "tbody", "td", "tfoot", "th", "thead", "tr"],
        ) || is_end(&t, &["table"]);
        if ends_caption || closes {
            if !self.in_scope("caption", Scope::Table) {
                return;
            }
            self.generate_implied_end_tags(None);
            self.pop_until(&["caption"]);
            self.clear_formatting_to_marker();
            self.mode = Mode::InTable;
            if closes {
                self.reprocess(t);
            }
            return;
        }
        if is_end(
            &t,
            &["body", "col", "colgroup", "html", "tbody", "td", "tfoot", "th", "thead", "tr"],
        ) {
            return;
        }
        self.in_body(t);
    }

    fn in_column_group(&mut self, t: Token) {
        match t {
            Token::Character(c) if is_ws(c) => self.insert_char(c),
            Token::Comment(ref c) => self.insert_comment(c, None),
            Token::Doctype(_) => {}
            Token::StartTag(ref tag) if tag.name == "html" => self.in_body(t),
            Token::StartTag(ref tag) if tag.name == "col" => {
                self.insert_html_element(tag);
                self.pop();
            }
            Token::EndTag(ref tag) if tag.name == "colgroup" => {
                if self.current_is("colgroup") {
                    self.pop();
                    self.mode = Mode::InTable;
                }
            }
            Token::EndTag(ref tag) if tag.name == "col" => {}
            Token::StartTag(ref tag) if tag.name == "template" => self.in_head(t),
            Token::EndTag(ref tag) if tag.name == "template" => self.in_head(t),
            Token::Eof => self.in_body(t),
            _ => {
                if self.current_is("colgroup") {
                    self.pop();
                    self.mode = Mode::InTable;
                    self.reprocess(t);
                }
            }
        }
    }

    fn in_table_body(&mut self, t: Token) {
        if is_start(&t, &["tr"]) {
            self.clear_to_table_body_context();
            if let Token::StartTag(ref tag) = t {
                self.insert_html_element(tag);
            }
            self.mode = Mode::InRow;
        } else if is_start(&t, &["th", "td"]) {
            self.clear_to_table_body_context();
            self.insert_synth("tr");
            self.mode = Mode::InRow;
            self.reprocess(t);
        } else if let Some(n) = end_named(&t).filter(|n| matches!(*n, "tbody" | "tfoot" | "thead"))
        {
            if self.in_scope(n, Scope::Table) {
                self.clear_to_table_body_context();
                self.pop();
                self.mode = Mode::InTable;
            }
        } else if is_start(&t, &["caption", "col", "colgroup", "tbody", "tfoot", "thead"])
            || is_end(&t, &["table"])
        {
            if self.any_in_scope(&["tbody", "thead", "tfoot"], Scope::Table) {
                self.clear_to_table_body_context();
                self.pop();
                self.mode = Mode::InTable;
                self.reprocess(t);
            }
        } else if is_end(
            &t,
            &["body", "caption", "col", "colgroup", "html", "td", "th", "tr"],
        ) {
        } else {
            self.in_table(t);
        }
    }

    fn in_row(&mut self, t: Token) {
        if let Token::StartTag(ref tag) = t
            && matches!(tag.name.as_str(), "th" | "td")
        {
            self.clear_to_table_row_context();
            self.insert_html_element(tag);
            self.mode = Mode::InCell;
            self.afe.push(Formatting::Marker);
        } else if is_end(&t, &["tr"]) {
            if self.in_scope("tr", Scope::Table) {
                self.clear_to_table_row_context();
                self.pop();
                self.mode = Mode::InTableBody;
            }
        } else if is_start(
            &t,
            &["caption", "col", "colgroup", "tbody", "tfoot", "thead", "tr"],
        ) || is_end(&t, &["table"])
        {
            if self.in_scope("tr", Scope::Table) {
                self.clear_to_table_row_context();
                self.pop();
                self.mode = Mode::InTableBody;
                self.reprocess(t);
            }
        } else if let Some(n) = end_named(&t).filter(|n| matches!(*n, "tbody" | "tfoot" | "thead"))
        {
            if self.in_scope(n, Scope::Table) && self.in_scope("tr", Scope::Table) {
                self.clear_to_table_row_context();
                self.pop();
                self.mode = Mode::InTableBody;
                self.reprocess(t);
            }
        } else if is_end(&t, &["body", "caption", "col", "colgroup", "html", "td", "th"]) {
        } else {
            self.in_table(t);
        }
    }

    fn close_cell(&mut self) {
        self.generate_implied_end_tags(None);
        self.pop_until(&["td", "th"]);
        self.clear_formatting_to_marker();
        self.mode = Mode::InRow;
    }

    fn in_cell(&mut self, t: Token) {
        if let Some(n) = end_named(&t).filter(|n| matches!(*n, "td" | "th")) {
            if self.in_scope(n, Scope::Table) {
                let n = n.to_string();
                self.generate_implied_end_tags(None);
                self.pop_until(&[n.as_str()]);
                self.clear_formatting_to_marker();
                self.mode = Mode::InRow;
            }
        } else if is_start(
            &t,
            &["caption", "col", "colgroup", "tbody", "td", "tfoot", "th", "thead", "tr"],
        ) {
            if self.any_in_scope(&["td", "th"], Scope::Table) {
                self.close_cell();
                self.reprocess(t);
            }
        } else if is_end(&t, &["body", "caption", "col", "colgroup", "html"]) {
        } else if let Some(n) =
            end_named(&t).filter(|n| matches!(*n, "table" | "tbody" | "tfoot" | "thead" | "tr"))
        {
            if self.in_scope(n, Scope::Table) {
                self.close_cell();
                self.reprocess(t);
            }
        } else {
            self.in_body(t);
        }
    }

    fn in_template(&mut self, t: Token) {
        match t {
            Token::Character(_) | Token::Comment(_) | Token::Doctype(_) => self.in_body(t),
            Token::StartTag(ref tag) => {
                let new_mode = match tag.name.as_str() {
                    "base" | "basefont" | "bgsound" | "link" | "meta" | "noframes" | "script"
                    | "style" | "template" | "title" => {
                        self.in_head(t);
                        return;
                    }
                    "caption" | "colgroup" | "tbody" | "tfoot" | "thead" => Mode::InTable,
                    "col" => Mode::InColumnGroup,
                    "tr" => Mode::InTableBody,
                    "td" | "th" => Mode::InRow,
                    _ => Mode::InBody,
                };
                self.template_modes.pop();
                self.template_modes.push(new_mode);
                self.mode = new_mode;
                self.reprocess(t);
            }
            Token::EndTag(ref tag) => {
                if tag.name == "template" {
                    self.in_head(t);
                }
            }
            Token::Eof => {
                if !self.has_template_open() {
                    self.stop();
                    return;
                }
                self.pop_until(&["template"]);
                self.clear_formatting_to_marker();
                self.template_modes.pop();
                self.reset_insertion_mode();
                self.reprocess(t);
            }
        }
    }

    fn after_body(&mut self, t: Token) {
        match t {
            ref c if is_ws_token(c) => self.in_body(t),
            Token::Comment(ref c) => {
                let html = self.open.first().copied();
                self.insert_comment(c, html);
            }
            Token::Doctype(_) => {}
            Token::StartTag(ref tag) if tag.name == "html" => self.in_body(t),
            Token::EndTag(ref tag) if tag.name == "html" => {
                if self.context.is_none() {
                    self.mode = Mode::AfterAfterBody;
                }
            }
            Token::Eof => self.stop(),
            _ => {
                self.mode = Mode::InBody;
                self.reprocess(t);
            }
        }
    }

    fn in_frameset(&mut self, t: Token) {
        match t {
            Token::Character(c) if is_ws(c) => self.insert_char(c),
            Token::Comment(ref c) => self.insert_comment(c, None),
            Token::StartTag(ref tag) => match tag.name.as_str() {
                "html" => self.in_body(t),
                "frameset" => {
                    self.insert_html_element(tag);
                }
                "frame" => {
                    self.insert_html_element(tag);
                    self.pop();
                }
                "noframes" => self.in_head(t),
                _ => {}
            },
            Token::EndTag(ref tag) if tag.name == "frameset" => {
                if self.current_is("html") {
                    return;
                }
                self.pop();
                if self.context.is_none() && !self.current_is("frameset") {
                    self.mode = Mode::AfterFrameset;
                }
            }
            Token::Eof => self.stop(),
            _ => {}
        }
    }

    fn after_frameset(&mut self, t: Token) {
        match t {
            Token::Character(c) if is_ws(c) => self.insert_char(c),
            Token::Comment(ref c) => self.insert_comment(c, None),
            Token::StartTag(ref tag) if tag.name == "html" => self.in_body(t),
            Token::EndTag(ref tag) if tag.name == "html" => self.mode = Mode::AfterAfterFrameset,
            Token::StartTag(ref tag) if tag.name == "noframes" => self.in_head(t),
            Token::Eof => self.stop(),
            _ => {}
        }
    }

    fn after_after_body(&mut self, t: Token) {
        match t {
            Token::Comment(ref c) => {
                let doc = self.dom.root_id();
                self.insert_comment(c, Some(doc));
            }
            Token::Doctype(_) => self.in_body(t),
            ref c if is_ws_token(c) => self.in_body(t),
            Token::StartTag(ref tag) if tag.name == "html" => self.in_body(t),
            Token::Eof => self.stop(),
            _ => {
                self.mode = Mode::InBody;
                self.reprocess(t);
            }
        }
    }

    fn after_after_frameset(&mut self, t: Token) {
        match t {
            Token::Comment(ref c) => {
                let doc = self.dom.root_id();
                self.insert_comment(c, Some(doc));
            }
            Token::Doctype(_) => self.in_body(t),
            ref c if is_ws_token(c) => self.in_body(t),
            Token::StartTag(ref tag) if tag.name == "html" => self.in_body(t),
            Token::StartTag(ref tag) if tag.name == "noframes" => self.in_head(t),
            Token::Eof => self.stop(),
            _ => {}
        }
    }

    // ---------------------------------------------------------------------------------
    // Foreign content (§13.2.6.5)
    // ---------------------------------------------------------------------------------

    fn foreign_content(&mut self, t: Token) {
        match t {
            Token::Character('\0') => self.insert_char('\u{FFFD}'),
            Token::Character(c) if is_ws(c) => self.insert_char(c),
            Token::Character(c) => {
                self.insert_char(c);
                self.frameset_ok = false;
            }
            Token::Comment(ref c) => self.insert_comment(c, None),
            Token::Doctype(_) => {}
            Token::StartTag(ref tag) if breaks_out_of_foreign(tag) => {
                while let Some(cur) = self.current_node() {
                    if self.is_mathml_text_integration_point(cur)
                        || self.is_html_integration_point(cur)
                        || self.ns(cur) == Namespace::Html
                    {
                        break;
                    }
                    self.pop();
                }
                self.reprocess(t);
            }
            Token::EndTag(ref tag) if matches!(tag.name.as_str(), "br" | "p") => {
                while let Some(cur) = self.current_node() {
                    if self.is_mathml_text_integration_point(cur)
                        || self.is_html_integration_point(cur)
                        || self.ns(cur) == Namespace::Html
                    {
                        break;
                    }
                    self.pop();
                }
                self.reprocess(t);
            }
            Token::StartTag(ref tag) => {
                let ns = self
                    .adjusted_current_node()
                    .map(|n| self.ns(n))
                    .unwrap_or(Namespace::Html);
                self.insert_element(tag, ns);
                if tag.self_closing {
                    self.pop();
                }
            }
            Token::EndTag(ref tag) => {
                if self.open.is_empty() {
                    return;
                }
                let mut idx = self.open.len() - 1;
                loop {
                    let node = self.open[idx];
                    if idx == 0 {
                        return;
                    }
                    if self.name(node).eq_ignore_ascii_case(&tag.name) {
                        self.pop_until_node(node);
                        return;
                    }
                    idx -= 1;
                    if self.ns(self.open[idx]) == Namespace::Html {
                        let mode = self.mode;
                        self.process(mode, t);
                        return;
                    }
                }
            }
            Token::Eof => {}
        }
    }
}

fn breaks_out_of_foreign(tag: &TagData) -> bool {
    match tag.name.as_str() {
        "b" | "big" | "blockquote" | "body" | "br" | "center" | "code" | "dd" | "div" | "dl"
        | "dt" | "em" | "embed" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "head" | "hr"
        | "i" | "img" | "li" | "listing" | "menu" | "meta" | "nobr" | "ol" | "p" | "pre"
        | "ruby" | "s" | "small" | "span" | "strong" | "strike" | "sub" | "sup" | "table"
        | "tt" | "u" | "ul" | "var" => true,
        "font" => tag
            .attributes
            .iter()
            .any(|(k, _)| matches!(k.as_str(), "color" | "face" | "size")),
        _ => false,
    }
}

/// SVG / MathML attribute name adjustments (§13.2.6.1). Attribute names arrive
/// lowercased from the tokenizer; foreign elements use the spec's mixed-case names.
fn adjust_foreign_attribute(name: &str, ns: Namespace) -> Option<&'static str> {
    if ns == Namespace::MathMl {
        return (name == "definitionurl").then_some("definitionURL");
    }
    const SVG: &[&str] = &[
        "attributeName", "attributeType", "baseFrequency", "baseProfile", "calcMode",
        "clipPathUnits", "diffuseConstant", "edgeMode", "filterUnits", "glyphRef",
        "gradientTransform", "gradientUnits", "kernelMatrix", "kernelUnitLength", "keyPoints",
        "keySplines", "keyTimes", "lengthAdjust", "limitingConeAngle", "markerHeight",
        "markerUnits", "markerWidth", "maskContentUnits", "maskUnits", "numOctaves",
        "pathLength", "patternContentUnits", "patternTransform", "patternUnits", "pointsAtX",
        "pointsAtY", "pointsAtZ", "preserveAlpha", "preserveAspectRatio", "primitiveUnits",
        "refX", "refY", "repeatCount", "repeatDur", "requiredExtensions", "requiredFeatures",
        "specularConstant", "specularExponent", "spreadMethod", "startOffset", "stdDeviation",
        "stitchTiles", "surfaceScale", "systemLanguage", "tableValues", "targetX", "targetY",
        "textLength", "viewBox", "viewTarget", "xChannelSelector", "yChannelSelector",
        "zoomAndPan",
    ];
    SVG.iter().copied().find(|a| a.eq_ignore_ascii_case(name) && *a != name)
}

/// Order-independent fingerprint of a tag's name and attributes.
fn fingerprint(tag: &TagData) -> u64 {
    fn fnv(bytes: &[u8]) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for &b in bytes {
            h ^= b as u64;
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        h
    }
    let mut h = fnv(tag.name.as_bytes());
    for (k, v) in &tag.attributes {
        // Summing per-attribute hashes makes the result independent of attribute order.
        h = h.wrapping_add(fnv(k.as_bytes()).rotate_left(17) ^ fnv(v.as_bytes()));
    }
    h
}

fn attrs_equal(a: &[(String, String)], b: &[(String, String)]) -> bool {
    a.len() == b.len() && a.iter().all(|(k, v)| b.iter().any(|(k2, v2)| k == k2 && v == v2))
}

const QUIRKS_PUBLIC_PREFIXES: &[&str] = &[
    "+//silmaril//dtd html pro v0r11 19970101//",
    "-//as//dtd html 3.0 aswedit + extensions//",
    "-//advasoft ltd//dtd html 3.0 aswedit + extensions//",
    "-//ietf//dtd html 2.0 level 1//",
    "-//ietf//dtd html 2.0 level 2//",
    "-//ietf//dtd html 2.0 strict level 1//",
    "-//ietf//dtd html 2.0 strict level 2//",
    "-//ietf//dtd html 2.0 strict//",
    "-//ietf//dtd html 2.0//",
    "-//ietf//dtd html 2.1e//",
    "-//ietf//dtd html 3.0//",
    "-//ietf//dtd html 3.2 final//",
    "-//ietf//dtd html 3.2//",
    "-//ietf//dtd html 3//",
    "-//ietf//dtd html level 0//",
    "-//ietf//dtd html level 1//",
    "-//ietf//dtd html level 2//",
    "-//ietf//dtd html level 3//",
    "-//ietf//dtd html strict level 0//",
    "-//ietf//dtd html strict level 1//",
    "-//ietf//dtd html strict level 2//",
    "-//ietf//dtd html strict level 3//",
    "-//ietf//dtd html strict//",
    "-//ietf//dtd html//",
    "-//metrius//dtd metrius presentational//",
    "-//microsoft//dtd internet explorer 2.0 html strict//",
    "-//microsoft//dtd internet explorer 2.0 html//",
    "-//microsoft//dtd internet explorer 2.0 tables//",
    "-//microsoft//dtd internet explorer 3.0 html strict//",
    "-//microsoft//dtd internet explorer 3.0 html//",
    "-//microsoft//dtd internet explorer 3.0 tables//",
    "-//netscape comm. corp.//dtd html//",
    "-//netscape comm. corp.//dtd strict html//",
    "-//o'reilly and associates//dtd html 2.0//",
    "-//o'reilly and associates//dtd html extended 1.0//",
    "-//o'reilly and associates//dtd html extended relaxed 1.0//",
    "-//sq//dtd html 2.0 hotmetal + extensions//",
    "-//softquad software//dtd hotmetal pro 6.0::19990601::extensions to html 4.0//",
    "-//softquad//dtd hotmetal pro 4.0::19971010::extensions to html 4.0//",
    "-//spyglass//dtd html 2.0 extended//",
    "-//sun microsystems corp.//dtd hotjava html//",
    "-//sun microsystems corp.//dtd hotjava strict html//",
    "-//w3c//dtd html 3 1995-03-24//",
    "-//w3c//dtd html 3.2 draft//",
    "-//w3c//dtd html 3.2 final//",
    "-//w3c//dtd html 3.2//",
    "-//w3c//dtd html 3.2s draft//",
    "-//w3c//dtd html 4.0 frameset//",
    "-//w3c//dtd html 4.0 transitional//",
    "-//w3c//dtd html experimental 19960712//",
    "-//w3c//dtd html experimental 970421//",
    "-//w3c//dtd w3 html//",
    "-//w3o//dtd w3 html 3.0//",
    "-//webtechs//dtd mozilla html 2.0//",
    "-//webtechs//dtd mozilla html//",
];

/// Decides the document mode from a DOCTYPE token (§13.2.6.4.1).
fn quirks_mode_for(d: &DoctypeData) -> QuirksMode {
    let public = d.public_identifier.as_deref().map(str::to_ascii_lowercase);
    let system = d.system_identifier.as_deref().map(str::to_ascii_lowercase);
    let pub_starts = |p: &str| public.as_deref().is_some_and(|s| s.starts_with(p));
    if d.force_quirks
        || d.name != "html"
        || matches!(
            public.as_deref(),
            Some("-//w3o//dtd w3 html strict 3.0//en//")
                | Some("-/w3c/dtd html 4.0 transitional/en")
                | Some("html")
        )
        || system.as_deref() == Some("http://www.ibm.com/data/dtd/v11/ibmxhtml1-transitional.dtd")
        || QUIRKS_PUBLIC_PREFIXES.iter().any(|p| pub_starts(p))
        || (system.is_none()
            && (pub_starts("-//w3c//dtd html 4.01 frameset//")
                || pub_starts("-//w3c//dtd html 4.01 transitional//")))
    {
        return QuirksMode::Quirks;
    }
    if pub_starts("-//w3c//dtd xhtml 1.0 frameset//")
        || pub_starts("-//w3c//dtd xhtml 1.0 transitional//")
        || (system.is_some()
            && (pub_starts("-//w3c//dtd html 4.01 frameset//")
                || pub_starts("-//w3c//dtd html 4.01 transitional//")))
    {
        return QuirksMode::LimitedQuirks;
    }
    QuirksMode::NoQuirks
}
