//! The CSS rule tree behind `CSSStyleSheet.cssRules`: interpreting raw rules into typed
//! rules with their placement rules (`@import` and `@namespace` first, keyframes only
//! inside `@keyframes`, CSS Nesting inside style rules), CSSOM serialization of every
//! rule type (`cssText`), `insertRule` validation and a JSON export for script.

use super::declarations::{Context, DeclarationBlock};
use super::media::{MediaList, condition_text};
use super::selectors::{Namespaces, parse_selector_cvs};
use super::syntax::{BlockItem, Cv, RawRule, Tok, block_contents, format_number, parse_one_rule, parse_stylesheet_raw, serialize_cvs, serialize_ident, serialize_raw, serialize_string, serialize_url, split_commas, trim_ws};

/// A typed rule.
#[derive(Debug, Clone, PartialEq)]
pub enum Rule {
    Style { selector: String, decls: DeclarationBlock, rules: Vec<Rule> },
    NestedDeclarations { decls: DeclarationBlock },
    Import { href: String, media: MediaList, layer: Option<String>, supports: Option<String> },
    Media { media: MediaList, rules: Vec<Rule> },
    Supports { condition: String, rules: Vec<Rule> },
    Container { condition: String, rules: Vec<Rule> },
    LayerBlock { name: Option<String>, rules: Vec<Rule> },
    LayerStatement { names: Vec<String> },
    Scope { start: Option<String>, end: Option<String>, rules: Vec<Rule> },
    StartingStyle { rules: Vec<Rule> },
    FontFace { decls: DeclarationBlock },
    Page { selector: String, decls: DeclarationBlock, margins: Vec<Rule> },
    Margin { name: String, decls: DeclarationBlock },
    Keyframes { name: String, keyframes: Vec<Rule> },
    Keyframe { key: String, decls: DeclarationBlock },
    Namespace { prefix: String, uri: String },
    CounterStyle { name: String, decls: DeclarationBlock },
    Property { name: String, decls: DeclarationBlock },
    FontFeatureValues { families: String, body: String },
    FontPaletteValues { name: String, decls: DeclarationBlock },
    PositionTry { name: String, decls: DeclarationBlock },
    ViewTransition { decls: DeclarationBlock },
}

/// Where a rule is being parsed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Parent {
    /// The style sheet's top level.
    Top,
    /// Inside a top-level grouping rule (`@media`, `@supports`, `@layer`, ...).
    Grouping,
    /// Inside a style rule, or a grouping rule nested in one (CSS Nesting).
    Nested,
    /// Inside `@keyframes`.
    Keyframes,
    /// Inside `@page`.
    Page,
}

impl Parent {
    pub fn from_name(s: &str) -> Parent {
        match s {
            "grouping" => Parent::Grouping,
            "nested" => Parent::Nested,
            "keyframes" => Parent::Keyframes,
            "page" => Parent::Page,
            _ => Parent::Top,
        }
    }
}

/// `insertRule` failures, named as the `DOMException` they throw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleError {
    Syntax,
    HierarchyRequest,
    IndexSize,
    InvalidState,
}

impl RuleError {
    pub fn name(self) -> &'static str {
        match self {
            RuleError::Syntax => "SyntaxError",
            RuleError::HierarchyRequest => "HierarchyRequestError",
            RuleError::IndexSize => "IndexSizeError",
            RuleError::InvalidState => "InvalidStateError",
        }
    }
}

impl Rule {
    /// The CSSOM `type` constant.
    pub fn type_number(&self) -> u16 {
        match self {
            Rule::Style { .. } => 1,
            Rule::Import { .. } => 3,
            Rule::Media { .. } => 4,
            Rule::FontFace { .. } => 5,
            Rule::Page { .. } => 6,
            Rule::Keyframes { .. } => 7,
            Rule::Keyframe { .. } => 8,
            Rule::Margin { .. } => 9,
            Rule::Namespace { .. } => 10,
            Rule::CounterStyle { .. } => 11,
            Rule::Supports { .. } => 12,
            Rule::FontFeatureValues { .. } => 14,
            _ => 0,
        }
    }

    /// The kind name script uses to pick the interface.
    pub fn kind(&self) -> &'static str {
        match self {
            Rule::Style { .. } => "style",
            Rule::NestedDeclarations { .. } => "nested-declarations",
            Rule::Import { .. } => "import",
            Rule::Media { .. } => "media",
            Rule::Supports { .. } => "supports",
            Rule::Container { .. } => "container",
            Rule::LayerBlock { .. } => "layer-block",
            Rule::LayerStatement { .. } => "layer-statement",
            Rule::Scope { .. } => "scope",
            Rule::StartingStyle { .. } => "starting-style",
            Rule::FontFace { .. } => "font-face",
            Rule::Page { .. } => "page",
            Rule::Margin { .. } => "margin",
            Rule::Keyframes { .. } => "keyframes",
            Rule::Keyframe { .. } => "keyframe",
            Rule::Namespace { .. } => "namespace",
            Rule::CounterStyle { .. } => "counter-style",
            Rule::Property { .. } => "property",
            Rule::FontFeatureValues { .. } => "font-feature-values",
            Rule::FontPaletteValues { .. } => "font-palette-values",
            Rule::PositionTry { .. } => "position-try",
            Rule::ViewTransition { .. } => "view-transition",
        }
    }

    /// CSSOM "serialize a CSS rule".
    pub fn css_text(&self) -> String {
        match self {
            Rule::Style { selector, decls, rules } => {
                let d = decls.css_text();
                if rules.is_empty() {
                    return if d.is_empty() { format!("{selector} {{ }}") } else { format!("{selector} {{ {d} }}") };
                }
                let mut s = format!("{selector} {{");
                if !d.is_empty() {
                    s.push_str("\n  ");
                    s.push_str(&d);
                }
                for r in rules {
                    s.push_str("\n  ");
                    s.push_str(&r.css_text());
                }
                s.push_str("\n}");
                s
            }
            Rule::NestedDeclarations { decls } => decls.css_text(),
            Rule::Import { href, media, layer, supports } => {
                let mut s = format!("@import {}", serialize_url(href));
                match layer {
                    Some(l) if l.is_empty() => s.push_str(" layer"),
                    Some(l) => s.push_str(&format!(" layer({l})")),
                    None => {}
                }
                if let Some(c) = supports {
                    s.push_str(&format!(" supports({c})"));
                }
                let m = media.media_text();
                if !m.is_empty() {
                    s.push(' ');
                    s.push_str(&m);
                }
                s.push(';');
                s
            }
            Rule::Media { media, rules } => grouping(&format!("@media {}", media.media_text()), rules),
            Rule::Supports { condition, rules } => grouping(&format!("@supports {condition}"), rules),
            Rule::Container { condition, rules } => grouping(&format!("@container {condition}"), rules),
            Rule::LayerBlock { name, rules } => match name {
                Some(n) => grouping(&format!("@layer {n}"), rules),
                None => grouping("@layer", rules),
            },
            Rule::LayerStatement { names } => format!("@layer {};", names.join(", ")),
            Rule::Scope { start, end, rules } => {
                let mut p = String::from("@scope");
                if let Some(s) = start {
                    p.push_str(&format!(" ({s})"));
                }
                if let Some(e) = end {
                    p.push_str(&format!(" to ({e})"));
                }
                grouping(&p, rules)
            }
            Rule::StartingStyle { rules } => grouping("@starting-style", rules),
            Rule::FontFace { decls } => block("@font-face", decls),
            Rule::Page { selector, decls, margins } => {
                let head = if selector.is_empty() { "@page".to_string() } else { format!("@page {selector}") };
                let mut inner: Vec<String> = Vec::new();
                let d = decls.css_text();
                if !d.is_empty() {
                    inner.push(d);
                }
                for m in margins {
                    inner.push(m.css_text());
                }
                if inner.is_empty() { format!("{head} {{ }}") } else { format!("{head} {{ {} }}", inner.join(" ")) }
            }
            Rule::Margin { name, decls } => block(&format!("@{name}"), decls),
            Rule::Keyframes { name, keyframes } => {
                let mut s = format!("@keyframes {} {{", keyframes_name_text(name));
                for k in keyframes {
                    s.push_str("\n  ");
                    s.push_str(&k.css_text());
                }
                s.push_str("\n}");
                s
            }
            Rule::Keyframe { key, decls } => block(key, decls),
            Rule::Namespace { prefix, uri } => {
                if prefix.is_empty() {
                    format!("@namespace {};", serialize_url(uri))
                } else {
                    format!("@namespace {} {};", serialize_ident(prefix), serialize_url(uri))
                }
            }
            Rule::CounterStyle { name, decls } => block(&format!("@counter-style {}", serialize_ident(name)), decls),
            Rule::Property { name, decls } => block(&format!("@property {name}"), decls),
            Rule::FontFeatureValues { families, body } => {
                if body.is_empty() { format!("@font-feature-values {families} {{ }}") } else { format!("@font-feature-values {families} {{ {body} }}") }
            }
            Rule::FontPaletteValues { name, decls } => block(&format!("@font-palette-values {name}"), decls),
            Rule::PositionTry { name, decls } => block(&format!("@position-try {name}"), decls),
            Rule::ViewTransition { decls } => block("@view-transition", decls),
        }
    }

    /// The rule's child rules, if it is a grouping rule.
    pub fn children(&self) -> Option<&Vec<Rule>> {
        match self {
            Rule::Style { rules, .. }
            | Rule::Media { rules, .. }
            | Rule::Supports { rules, .. }
            | Rule::Container { rules, .. }
            | Rule::LayerBlock { rules, .. }
            | Rule::Scope { rules, .. }
            | Rule::StartingStyle { rules } => Some(rules),
            Rule::Keyframes { keyframes, .. } => Some(keyframes),
            Rule::Page { margins, .. } => Some(margins),
            _ => None,
        }
    }

    /// The rule as JSON for script (see the module docs of the JS bindings).
    pub fn to_json(&self) -> String {
        let mut j = Json::object();
        j.str("t", self.kind());
        j.num("type", f64::from(self.type_number()));
        match self {
            Rule::Style { selector, decls, rules } => {
                j.str("sel", selector);
                j.str("d", &decls.encode());
                j.raw("r", &rules_json(rules));
            }
            Rule::NestedDeclarations { decls } | Rule::FontFace { decls } | Rule::ViewTransition { decls } => j.str("d", &decls.encode()),
            Rule::Import { href, media, layer, supports } => {
                j.str("href", href);
                j.raw("media", &strings_json(&media.queries));
                match layer {
                    Some(l) => j.str("layer", l),
                    None => j.raw("layer", "null"),
                }
                match supports {
                    Some(s) => j.str("supports", s),
                    None => j.raw("supports", "null"),
                }
            }
            Rule::Media { media, rules } => {
                j.raw("media", &strings_json(&media.queries));
                j.raw("r", &rules_json(rules));
            }
            Rule::Supports { condition, rules } | Rule::Container { condition, rules } => {
                j.str("cond", condition);
                j.raw("r", &rules_json(rules));
            }
            Rule::LayerBlock { name, rules } => {
                j.str("name", name.as_deref().unwrap_or(""));
                j.raw("r", &rules_json(rules));
            }
            Rule::LayerStatement { names } => j.raw("names", &strings_json(names)),
            Rule::Scope { start, end, rules } => {
                match start {
                    Some(s) => j.str("start", s),
                    None => j.raw("start", "null"),
                }
                match end {
                    Some(s) => j.str("end", s),
                    None => j.raw("end", "null"),
                }
                j.raw("r", &rules_json(rules));
            }
            Rule::StartingStyle { rules } => j.raw("r", &rules_json(rules)),
            Rule::Page { selector, decls, margins } => {
                j.str("sel", selector);
                j.str("d", &decls.encode());
                j.raw("r", &rules_json(margins));
            }
            Rule::Margin { name, decls } => {
                j.str("name", name);
                j.str("d", &decls.encode());
            }
            Rule::Keyframes { name, keyframes } => {
                j.str("name", name);
                j.raw("r", &rules_json(keyframes));
            }
            Rule::Keyframe { key, decls } => {
                j.str("key", key);
                j.str("d", &decls.encode());
            }
            Rule::Namespace { prefix, uri } => {
                j.str("prefix", prefix);
                j.str("uri", uri);
            }
            Rule::CounterStyle { name, decls } | Rule::Property { name, decls } | Rule::FontPaletteValues { name, decls } | Rule::PositionTry { name, decls } => {
                j.str("name", name);
                j.str("d", &decls.encode());
            }
            Rule::FontFeatureValues { families, body } => {
                j.str("name", families);
                j.str("body", body);
            }
        }
        j.finish()
    }
}

fn grouping(head: &str, rules: &[Rule]) -> String {
    let mut s = format!("{} {{", head.trim_end());
    for r in rules {
        s.push_str("\n  ");
        s.push_str(&r.css_text());
    }
    s.push_str("\n}");
    s
}

fn block(head: &str, decls: &DeclarationBlock) -> String {
    let d = decls.css_text();
    if d.is_empty() { format!("{head} {{ }}") } else { format!("{head} {{ {d} }}") }
}

fn keyframes_name_text(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    let reserved = matches!(lower.as_str(), "none" | "initial" | "inherit" | "unset" | "default" | "revert" | "revert-layer" | "revert-rule");
    let ident = serialize_ident(name);
    if reserved || name.is_empty() || ident != name && name.chars().next().is_some_and(|c| c.is_ascii_digit()) { serialize_string(name) } else { ident }
}

pub fn rules_json(rules: &[Rule]) -> String {
    let parts: Vec<String> = rules.iter().map(Rule::to_json).collect();
    format!("[{}]", parts.join(","))
}

fn strings_json(items: &[String]) -> String {
    let parts: Vec<String> = items.iter().map(|s| json_string(s)).collect();
    format!("[{}]", parts.join(","))
}

/// A JSON string literal.
pub fn json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c == '\u{2028}' || c == '\u{2029}' => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

struct Json {
    buf: String,
    first: bool,
}

impl Json {
    fn object() -> Self {
        Json { buf: String::from("{"), first: true }
    }
    fn key(&mut self, k: &str) {
        if !self.first {
            self.buf.push(',');
        }
        self.first = false;
        self.buf.push_str(&json_string(k));
        self.buf.push(':');
    }
    fn str(&mut self, k: &str, v: &str) {
        self.key(k);
        self.buf.push_str(&json_string(v));
    }
    fn num(&mut self, k: &str, v: f64) {
        self.key(k);
        self.buf.push_str(&format_number(v));
    }
    fn raw(&mut self, k: &str, v: &str) {
        self.key(k);
        self.buf.push_str(v);
    }
    fn finish(mut self) -> String {
        self.buf.push('}');
        self.buf
    }
}

// ---------------------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------------------

/// A parsed style sheet: its rules and the namespaces they declared.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Sheet {
    pub rules: Vec<Rule>,
    /// Each rule's source text, as written (unknown properties included), for the style
    /// engine to keep using while the rule is unchanged.
    pub raws: Vec<String>,
    /// Source text of rules this parser dropped (unsupported or invalid here) that sat
    /// before each kept rule, and after the last one in `tail`. The style engine keeps
    /// them, since its own parser may still use them.
    pub pres: Vec<String>,
    pub tail: String,
    pub namespaces: Namespaces,
}

/// Parses a whole style sheet. `constructed` sheets (`new CSSStyleSheet()`) drop
/// `@import` rules.
pub fn parse_sheet(text: &str, constructed: bool) -> Sheet {
    let raw = parse_stylesheet_raw(text);
    let mut ns = Namespaces::default();
    let mut rules = Vec::new();
    let mut raws = Vec::new();
    // 0: imports allowed; 1: namespaces allowed; 2: neither.
    let mut phase = 0;
    let mut pres = Vec::new();
    let mut pending: Vec<String> = Vec::new();
    for r in &raw {
        let Some(rule) = interpret(r, Parent::Top, &mut ns) else {
            // A misplaced @import or @namespace is dropped by the engine as well.
            if !matches!(r, RawRule::At { name, .. } if name.eq_ignore_ascii_case("import") || name.eq_ignore_ascii_case("namespace")) {
                pending.push(raw_rule_text(r));
            }
            continue;
        };
        match &rule {
            Rule::Import { .. } => {
                if phase > 0 || constructed {
                    continue;
                }
            }
            Rule::LayerStatement { .. } => {}
            Rule::Namespace { prefix, uri } => {
                if phase > 1 {
                    continue;
                }
                phase = 1;
                register_namespace(&mut ns, prefix, uri);
            }
            _ => phase = 2,
        }
        rules.push(rule);
        raws.push(raw_rule_text(r));
        pres.push(pending.join("\n"));
        pending.clear();
    }
    Sheet { rules, raws, pres, tail: pending.join("\n"), namespaces: ns }
}

/// A raw rule's source text (comments dropped, everything else kept).
pub fn raw_rule_text(rule: &RawRule) -> String {
    match rule {
        RawRule::At { name, prelude, block } => {
            let pre = serialize_raw(prelude);
            let head = if pre.is_empty() { format!("@{name}") } else { format!("@{name} {pre}") };
            match block {
                Some(b) => raw_block(&head, &serialize_raw(b)),
                None => format!("{head};"),
            }
        }
        RawRule::Qualified { prelude, block } => raw_block(&serialize_raw(prelude), &serialize_raw(block)),
    }
}

fn raw_block(head: &str, body: &str) -> String {
    if body.is_empty() { format!("{head} {{ }}") } else { format!("{head} {{ {body} }}") }
}

pub fn register_namespace(ns: &mut Namespaces, prefix: &str, uri: &str) {
    if prefix.is_empty() {
        ns.default = Some(uri.to_string());
    } else if let Some(e) = ns.prefixes.iter_mut().find(|(p, _)| p == prefix) {
        e.1 = uri.to_string();
    } else {
        ns.prefixes.push((prefix.to_string(), uri.to_string()));
    }
}

/// Interprets one raw rule in `parent`'s context.
pub fn interpret(raw: &RawRule, parent: Parent, ns: &mut Namespaces) -> Option<Rule> {
    match raw {
        RawRule::Qualified { prelude, block } => match parent {
            Parent::Keyframes => {
                let key = keyframe_selector(prelude)?;
                Some(Rule::Keyframe { key, decls: decls_of(block, Context::Keyframe) })
            }
            Parent::Page => None,
            _ => {
                let nested = parent == Parent::Nested;
                let selector = parse_selector_cvs(trim_ws(prelude), ns, nested)?;
                let (decls, rules) = style_body(block, ns);
                Some(Rule::Style { selector, decls, rules })
            }
        },
        RawRule::At { name, prelude, block } => at_rule(&name.to_ascii_lowercase(), prelude, block.as_deref(), parent, ns),
    }
}

fn decls_of(block: &[Cv], context: Context) -> DeclarationBlock {
    let mut d = DeclarationBlock::with_context(context);
    for item in block_contents(block) {
        if let BlockItem::Decl(raw) = item {
            d.apply_raw(&raw.name, &raw.value, raw.important);
        }
    }
    d
}

/// A style rule's body: its own declarations, then nested rules, with declarations
/// that follow a nested rule wrapped in `CSSNestedDeclarations`.
fn style_body(block: &[Cv], ns: &mut Namespaces) -> (DeclarationBlock, Vec<Rule>) {
    let mut decls = DeclarationBlock::new();
    let mut rules: Vec<Rule> = Vec::new();
    let mut trailing: Option<DeclarationBlock> = None;
    for item in block_contents(block) {
        match item {
            BlockItem::Decl(raw) => match &mut trailing {
                Some(t) => t.apply_raw(&raw.name, &raw.value, raw.important),
                None if rules.is_empty() => decls.apply_raw(&raw.name, &raw.value, raw.important),
                None => {
                    let mut t = DeclarationBlock::new();
                    t.apply_raw(&raw.name, &raw.value, raw.important);
                    trailing = Some(t);
                }
            },
            BlockItem::Rule(r) => {
                if let Some(t) = trailing.take()
                    && !t.is_empty()
                {
                    rules.push(Rule::NestedDeclarations { decls: t });
                }
                if let Some(rule) = interpret(&r, Parent::Nested, ns) {
                    rules.push(rule);
                }
            }
        }
    }
    if let Some(t) = trailing
        && !t.is_empty()
    {
        rules.push(Rule::NestedDeclarations { decls: t });
    }
    (decls, rules)
}

/// A grouping rule's body in `parent` context (nested bodies take declarations).
fn group_body(block: &[Cv], parent: Parent, ns: &mut Namespaces) -> Vec<Rule> {
    let inner = if parent == Parent::Top { Parent::Grouping } else { parent };
    if inner == Parent::Nested {
        // Declarations directly inside a nested grouping rule become nested
        // declarations rules.
        let (decls, mut rules) = style_body(block, ns);
        if !decls.is_empty() {
            rules.insert(0, Rule::NestedDeclarations { decls });
        }
        return rules;
    }
    let mut out = Vec::new();
    for item in block_contents(block) {
        if let BlockItem::Rule(r) = item
            && let Some(rule) = interpret(&r, inner, ns)
        {
            if matches!(rule, Rule::Import { .. } | Rule::Namespace { .. }) {
                continue;
            }
            out.push(rule);
        }
    }
    out
}

fn ident_list(prelude: &[Cv]) -> Option<Vec<String>> {
    let mut names = Vec::new();
    for part in split_commas(prelude) {
        names.push(layer_name(trim_ws(part))?);
    }
    Some(names)
}

/// `<layer-name>`: identifiers joined by `.` with no whitespace.
fn layer_name(cvs: &[Cv]) -> Option<String> {
    if cvs.is_empty() {
        return None;
    }
    let mut out = String::new();
    let mut want_ident = true;
    for c in cvs {
        match c {
            Cv::Token(Tok::Ident(s)) if want_ident => {
                if matches!(s.to_ascii_lowercase().as_str(), "initial" | "inherit" | "unset" | "revert" | "revert-layer" | "revert-rule") {
                    return None;
                }
                out.push_str(&serialize_ident(s));
                want_ident = false;
            }
            c if !want_ident && c.is_delim('.') => {
                out.push('.');
                want_ident = true;
            }
            _ => return None,
        }
    }
    if want_ident { None } else { Some(out) }
}

fn at_rule(name: &str, prelude: &[Cv], block: Option<&[Cv]>, parent: Parent, ns: &mut Namespaces) -> Option<Rule> {
    let pre = trim_ws(prelude);
    if parent == Parent::Page {
        return if is_margin_rule(name) && pre.is_empty() {
            Some(Rule::Margin { name: name.to_string(), decls: decls_of(block?, Context::Page) })
        } else {
            None
        };
    }
    if parent == Parent::Keyframes {
        return None;
    }
    let nested = parent == Parent::Nested;
    match name {
        "import" if parent == Parent::Top && block.is_none() => import_rule(pre),
        "namespace" if parent == Parent::Top && block.is_none() => {
            let items: Vec<&Cv> = pre.iter().filter(|c| !c.is_ws()).collect();
            let (prefix, url_cv) = match items.as_slice() {
                [u] => (String::new(), *u),
                [Cv::Token(Tok::Ident(p)), u] => (p.clone(), *u),
                _ => return None,
            };
            let uri = url_value(url_cv)?;
            let _ = ns;
            Some(Rule::Namespace { prefix, uri })
        }
        "media" => {
            let block = block?;
            let media = MediaList { queries: super::media::parse_media_list(&serialize_cvs(pre)) };
            Some(Rule::Media { media, rules: group_body(block, parent, ns) })
        }
        "supports" => {
            let block = block?;
            if !valid_supports_condition(pre) {
                return None;
            }
            Some(Rule::Supports { condition: condition_text(pre), rules: group_body(block, parent, ns) })
        }
        "container" => {
            let block = block?;
            if pre.is_empty() {
                return None;
            }
            Some(Rule::Container { condition: condition_text(pre), rules: group_body(block, parent, ns) })
        }
        "layer" => match block {
            Some(b) => {
                let name = if pre.is_empty() { None } else { Some(layer_name(pre)?) };
                Some(Rule::LayerBlock { name, rules: group_body(b, parent, ns) })
            }
            None => Some(Rule::LayerStatement { names: ident_list(pre)? }),
        },
        "scope" => {
            let block = block?;
            let (start, end) = scope_prelude(pre, ns)?;
            Some(Rule::Scope { start, end, rules: group_body(block, if nested { Parent::Nested } else { parent }, ns) })
        }
        "starting-style" => {
            let block = block?;
            if !pre.is_empty() {
                return None;
            }
            Some(Rule::StartingStyle { rules: group_body(block, parent, ns) })
        }
        _ if nested => None,
        "font-face" => {
            if !pre.is_empty() {
                return None;
            }
            Some(Rule::FontFace { decls: decls_of(block?, Context::FontFace) })
        }
        "page" => {
            let block = block?;
            let selector = page_selector(pre)?;
            let mut decls = DeclarationBlock::with_context(Context::Page);
            let mut margins = Vec::new();
            for item in block_contents(block) {
                match item {
                    BlockItem::Decl(raw) => decls.apply_raw(&raw.name, &raw.value, raw.important),
                    BlockItem::Rule(r) => {
                        if let Some(m) = interpret(&r, Parent::Page, ns) {
                            margins.push(m);
                        }
                    }
                }
            }
            Some(Rule::Page { selector, decls, margins })
        }
        "keyframes" | "-webkit-keyframes" => {
            let block = block?;
            let items: Vec<&Cv> = pre.iter().filter(|c| !c.is_ws()).collect();
            let name = match items.as_slice() {
                [Cv::Token(Tok::Ident(n))] => {
                    if matches!(n.to_ascii_lowercase().as_str(), "none" | "initial" | "inherit" | "unset" | "default" | "revert" | "revert-layer" | "revert-rule") {
                        return None;
                    }
                    n.clone()
                }
                [Cv::Token(Tok::Str(s))] => s.clone(),
                _ => return None,
            };
            let mut keyframes = Vec::new();
            for item in block_contents(block) {
                if let BlockItem::Rule(r) = item
                    && let Some(k) = interpret(&r, Parent::Keyframes, ns)
                {
                    keyframes.push(k);
                }
            }
            Some(Rule::Keyframes { name, keyframes })
        }
        "counter-style" => {
            let items: Vec<&Cv> = pre.iter().filter(|c| !c.is_ws()).collect();
            let [Cv::Token(Tok::Ident(n))] = items.as_slice() else { return None };
            if n.eq_ignore_ascii_case("none") || matches!(n.to_ascii_lowercase().as_str(), "decimal" | "disc" | "square" | "circle" | "disclosure-open" | "disclosure-closed" | "inherit" | "initial" | "unset") {
                return None;
            }
            Some(Rule::CounterStyle { name: n.clone(), decls: decls_of(block?, Context::CounterStyle) })
        }
        "property" => {
            let items: Vec<&Cv> = pre.iter().filter(|c| !c.is_ws()).collect();
            let [Cv::Token(Tok::Ident(n))] = items.as_slice() else { return None };
            if !n.starts_with("--") {
                return None;
            }
            Some(Rule::Property { name: n.clone(), decls: decls_of(block?, Context::Property) })
        }
        "font-palette-values" => {
            let items: Vec<&Cv> = pre.iter().filter(|c| !c.is_ws()).collect();
            let [Cv::Token(Tok::Ident(n))] = items.as_slice() else { return None };
            if !n.starts_with("--") {
                return None;
            }
            Some(Rule::FontPaletteValues { name: n.clone(), decls: decls_of(block?, Context::FontPaletteValues) })
        }
        "position-try" => {
            let items: Vec<&Cv> = pre.iter().filter(|c| !c.is_ws()).collect();
            let [Cv::Token(Tok::Ident(n))] = items.as_slice() else { return None };
            if !n.starts_with("--") {
                return None;
            }
            Some(Rule::PositionTry { name: n.clone(), decls: decls_of(block?, Context::Style) })
        }
        "font-feature-values" => {
            let block = block?;
            if pre.is_empty() {
                return None;
            }
            let families = super::values::canonical(pre, super::values::Canon::FontFamily);
            Some(Rule::FontFeatureValues { families, body: serialize_cvs(block) })
        }
        "view-transition" => {
            if !pre.is_empty() {
                return None;
            }
            Some(Rule::ViewTransition { decls: decls_of(block?, Context::ViewTransition) })
        }
        _ => None,
    }
}

fn is_margin_rule(name: &str) -> bool {
    matches!(
        name,
        "top-left-corner" | "top-left" | "top-center" | "top-right" | "top-right-corner" | "bottom-left-corner" | "bottom-left"
            | "bottom-center" | "bottom-right" | "bottom-right-corner" | "left-top" | "left-middle" | "left-bottom"
            | "right-top" | "right-middle" | "right-bottom"
    )
}

fn url_value(cv: &Cv) -> Option<String> {
    match cv {
        Cv::Token(Tok::Url(u)) | Cv::Token(Tok::Str(u)) => Some(u.clone()),
        Cv::Function { name, args } if name.eq_ignore_ascii_case("url") => {
            let items: Vec<&Cv> = args.iter().filter(|c| !c.is_ws()).collect();
            match items.as_slice() {
                [Cv::Token(Tok::Str(s))] => Some(s.clone()),
                _ => None,
            }
        }
        _ => None,
    }
}

fn import_rule(pre: &[Cv]) -> Option<Rule> {
    let items: Vec<&Cv> = pre.iter().filter(|c| !c.is_ws()).collect();
    let href = url_value(items.first()?)?;
    let mut i = 1;
    let mut layer = None;
    let mut supports = None;
    if let Some(c) = items.get(i) {
        if c.is_ident("layer") {
            layer = Some(String::new());
            i += 1;
        } else if let Cv::Function { name, args } = c
            && name.eq_ignore_ascii_case("layer")
        {
            layer = Some(layer_name(trim_ws(args))?);
            i += 1;
        }
    }
    if let Some(Cv::Function { name, args }) = items.get(i)
        && name.eq_ignore_ascii_case("supports")
    {
        // `supports(<supports-condition> | <declaration>)`.
        let inner = trim_ws(args);
        let text = if super::syntax::declaration(inner).is_some() && !inner.iter().any(|c| matches!(c, Cv::Block { open: '(', .. })) {
            serialize_cvs(inner)
        } else if valid_supports_condition(inner) {
            condition_text(inner)
        } else {
            return None;
        };
        supports = Some(text);
        i += 1;
    }
    // The rest is the media query list.
    let rest_start = if i >= items.len() {
        pre.len()
    } else {
        pre.iter().position(|c| std::ptr::eq(c, items[i])).unwrap_or(pre.len())
    };
    let media_text = serialize_cvs(&pre[rest_start..]);
    Some(Rule::Import { href, media: MediaList::parse(&media_text), layer, supports })
}

/// Checks the `@supports` condition grammar (CSS Conditional 3 §6.1): `not` once
/// before a parenthesized term, or terms joined all by `and` or all by `or`.
pub fn valid_supports_condition(pre: &[Cv]) -> bool {
    let items: Vec<&Cv> = pre.iter().filter(|c| !c.is_ws()).collect();
    if items.is_empty() {
        return false;
    }
    fn term(c: &Cv) -> bool {
        match c {
            Cv::Block { open: '(', body } => {
                let inner: Vec<&Cv> = body.iter().filter(|c| !c.is_ws()).collect();
                if inner.is_empty() {
                    return false;
                }
                // A nested condition, a declaration, or general-enclosed (any value).
                if matches!(inner[0], Cv::Block { open: '(', .. }) || inner[0].is_ident("not") {
                    return valid_supports_condition(body) || true;
                }
                true
            }
            Cv::Function { .. } => true,
            _ => false,
        }
    }
    if items[0].is_ident("not") {
        return items.len() == 2 && term(items[1]);
    }
    if !term(items[0]) {
        return false;
    }
    let mut op: Option<bool> = None;
    let mut i = 1;
    while i < items.len() {
        let is_and = if items[i].is_ident("and") {
            true
        } else if items[i].is_ident("or") {
            false
        } else {
            return false;
        };
        if op.is_some_and(|o| o != is_and) {
            return false;
        }
        op = Some(is_and);
        if !items.get(i + 1).is_some_and(|c| term(c)) {
            return false;
        }
        i += 2;
    }
    true
}

fn scope_prelude(pre: &[Cv], ns: &Namespaces) -> Option<(Option<String>, Option<String>)> {
    let items: Vec<&Cv> = pre.iter().filter(|c| !c.is_ws()).collect();
    let sel = |c: &Cv| -> Option<String> {
        match c {
            Cv::Block { open: '(', body } => parse_selector_cvs(trim_ws(body), ns, false).or_else(|| parse_selector_cvs(trim_ws(body), ns, true)),
            _ => None,
        }
    };
    match items.as_slice() {
        [] => Some((None, None)),
        [a] => Some((Some(sel(a)?), None)),
        [a, t, b] if t.is_ident("to") => Some((Some(sel(a)?), Some(sel(b)?))),
        [t, b] if t.is_ident("to") => Some((None, Some(sel(b)?))),
        _ => None,
    }
}

/// `@page` selector list: `name? [:first | :left | :right | :blank]*`, comma separated.
pub fn page_selector(pre: &[Cv]) -> Option<String> {
    if pre.is_empty() {
        return Some(String::new());
    }
    let mut out = Vec::new();
    for part in split_commas(pre) {
        let part = trim_ws(part);
        if part.is_empty() {
            return None;
        }
        let mut s = String::new();
        let mut i = 0;
        if let Some(Cv::Token(Tok::Ident(n))) = part.first() {
            s.push_str(&serialize_ident(n));
            i = 1;
        }
        while i < part.len() {
            if !matches!(part[i], Cv::Token(Tok::Colon)) {
                return None;
            }
            let p = part.get(i + 1)?.ident()?.to_ascii_lowercase();
            if !matches!(p.as_str(), "first" | "left" | "right" | "blank") {
                return None;
            }
            s.push(':');
            s.push_str(&p);
            i += 2;
        }
        out.push(s);
    }
    Some(out.join(", "))
}

/// A keyframe selector list (`from`, `to`, percentages, timeline ranges) in canonical
/// form (`from` reads `0%`).
pub fn keyframe_selector(pre: &[Cv]) -> Option<String> {
    let mut out = Vec::new();
    for part in split_commas(pre) {
        let items: Vec<&Cv> = part.iter().filter(|c| !c.is_ws()).collect();
        let text = match items.as_slice() {
            [c] if c.is_ident("from") => "0%".to_string(),
            [c] if c.is_ident("to") => "100%".to_string(),
            [Cv::Token(Tok::Percentage { value, .. })] if (0.0..=100.0).contains(value) => format!("{}%", format_number(*value)),
            [Cv::Token(Tok::Ident(range)), Cv::Token(Tok::Percentage { value, .. })] => {
                let r = range.to_ascii_lowercase();
                if !matches!(r.as_str(), "cover" | "contain" | "entry" | "exit" | "entry-crossing" | "exit-crossing") {
                    return None;
                }
                format!("{r} {}%", format_number(*value))
            }
            _ => return None,
        };
        out.push(text);
    }
    if out.is_empty() { None } else { Some(out.join(", ")) }
}

/// Parses a keyframe selector given as text (`keyText` setter, `findRule`).
pub fn parse_keyframe_selector(text: &str) -> Option<String> {
    keyframe_selector(&super::syntax::parse_components(text))
}

/// Parses one rule for `insertRule`/`appendRule` in `parent` context.
pub fn parse_single_rule(text: &str, parent: Parent, ns: &Namespaces) -> Result<Rule, RuleError> {
    let raw = parse_one_rule(text).ok_or(RuleError::Syntax)?;
    let mut ns = ns.clone();
    let rule = interpret(&raw, parent, &mut ns).ok_or(RuleError::Syntax)?;
    Ok(rule)
}

/// The CSSOM "insert a CSS rule" checks for a rule of kind `new_kind` going in at
/// `index` among `existing` sibling kinds at the top level of a sheet.
pub fn check_top_level_insert(existing: &[&str], new_kind: &str, index: usize, constructed: bool) -> Result<(), RuleError> {
    if index > existing.len() {
        return Err(RuleError::IndexSize);
    }
    if new_kind == "import" && constructed {
        return Err(RuleError::Syntax);
    }
    let before = &existing[..index];
    let after = &existing[index..];
    let is_early = |k: &&str| matches!(*k, "import" | "namespace" | "layer-statement");
    match new_kind {
        "import" => {
            if before.iter().any(|k| !matches!(*k, "import" | "layer-statement")) {
                return Err(RuleError::HierarchyRequest);
            }
        }
        "namespace" => {
            if existing.iter().any(|k| !is_early(k)) {
                return Err(RuleError::InvalidState);
            }
            if after.contains(&"import") {
                return Err(RuleError::HierarchyRequest);
            }
        }
        "layer-statement" => {
            // May sit among imports and namespaces, but not between two imports'
            // following namespace block in a way that would move them.
            if after.contains(&"import") && before.contains(&"namespace") {
                return Err(RuleError::HierarchyRequest);
            }
        }
        _ => {
            if after.iter().any(|k| matches!(*k, "import" | "namespace")) {
                return Err(RuleError::HierarchyRequest);
            }
        }
    }
    Ok(())
}

/// Checks that a rule may go inside a grouping rule or a style rule.
pub fn check_nested_insert(rule: &Rule, parent: Parent) -> Result<(), RuleError> {
    match rule {
        Rule::Import { .. } | Rule::Namespace { .. } => Err(RuleError::HierarchyRequest),
        Rule::Keyframe { .. } if parent != Parent::Keyframes => Err(RuleError::HierarchyRequest),
        _ => Ok(()),
    }
}

/// Serializes a whole sheet's rules, one per line, for the style engine.
pub fn sheet_text(rules: &[Rule]) -> String {
    rules.iter().map(Rule::css_text).collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(css: &str) -> Vec<String> {
        parse_sheet(css, false).rules.iter().map(Rule::css_text).collect()
    }

    #[test]
    fn style_and_grouping_rules() {
        assert_eq!(texts("A  >  b{color:RED}"), vec!["A > b { color: red; }"]);
        assert_eq!(texts("p{}"), vec!["p { }"]);
        assert_eq!(texts("@media screen{p{margin:0}}"), vec!["@media screen {\n  p { margin: 0px; }\n}"]);
        assert_eq!(texts("@supports (display:grid){p{}}"), vec!["@supports (display:grid) {\n  p { }\n}"]);
        assert_eq!(texts("@layer a.b, c;@layer{p{}}"), vec!["@layer a.b, c;", "@layer {\n  p { }\n}"]);
        assert_eq!(texts("!!bad{} q{}"), vec!["q { }"]);
        assert!(texts("[[bad{} q{}").is_empty());
    }

    #[test]
    fn nesting() {
        let t = texts(".a{color:red;&:hover{color:blue} > .b{} color:green}");
        assert_eq!(t, vec![".a {\n  color: red;\n  &:hover { color: blue; }\n  > .b { }\n  color: green;\n}"]);
        let t = texts(".a{@media screen{color:red}}");
        assert_eq!(t, vec![".a {\n  @media screen {\n  color: red;\n}\n}"]);
    }

    #[test]
    fn import_and_namespace_placement() {
        let s = parse_sheet("@import 'a.css' screen; @namespace svg url(http://www.w3.org/2000/svg); p{} @import 'late.css'; @namespace x url(y);", false);
        let t: Vec<String> = s.rules.iter().map(Rule::css_text).collect();
        assert_eq!(t, vec!["@import url(\"a.css\") screen;", "@namespace svg url(\"http://www.w3.org/2000/svg\");", "p { }"]);
        assert!(s.namespaces.has_prefix("svg"));
        assert_eq!(texts("@import url(a.css) layer(x) supports(display: grid);"), vec!["@import url(\"a.css\") layer(x) supports(display: grid);"]);
        assert!(parse_sheet("@import 'a.css';", true).rules.is_empty());
    }

    #[test]
    fn keyframes_page_font_face() {
        assert_eq!(texts("@keyframes spin{from{opacity:0}TO{opacity:1 !important}}"), vec!["@keyframes spin {\n  0% { opacity: 0; }\n  100% { }\n}"]);
        assert_eq!(texts("@page :FIRST{margin:1in;@top-left{content:'x'}}"), vec!["@page :first { margin: 1in; @top-left { content: \"x\"; } }"]);
        assert_eq!(texts("@font-face{font-family:Foo;src:url(a.woff)}"), vec!["@font-face { font-family: Foo; src: url(\"a.woff\"); }"]);
        assert_eq!(texts("@property --x{syntax:'<length>';inherits:false;initial-value:0px}"), vec!["@property --x { syntax: \"<length>\"; inherits: false; initial-value: 0px; }"]);
        assert_eq!(texts("@keyframes none{}"), Vec::<String>::new());
    }

    #[test]
    fn insert_checks() {
        assert_eq!(check_top_level_insert(&["style"], "import", 1, false), Err(RuleError::HierarchyRequest));
        assert_eq!(check_top_level_insert(&["style"], "import", 0, false), Ok(()));
        assert_eq!(check_top_level_insert(&["import"], "style", 0, false), Err(RuleError::HierarchyRequest));
        assert_eq!(check_top_level_insert(&["style"], "namespace", 0, false), Err(RuleError::InvalidState));
        assert_eq!(check_top_level_insert(&[], "style", 1, false), Err(RuleError::IndexSize));
        assert_eq!(check_top_level_insert(&[], "import", 0, true), Err(RuleError::Syntax));
        assert!(parse_single_rule("p { } q { }", Parent::Top, &Namespaces::default()).is_err());
        assert!(parse_single_rule("  p { }  ", Parent::Top, &Namespaces::default()).is_ok());
        assert!(parse_single_rule("0% { }", Parent::Keyframes, &Namespaces::default()).is_ok());
    }

    #[test]
    fn json_export_round_trips_text() {
        let s = parse_sheet("@media print{p{color:red}}", false);
        let j = rules_json(&s.rules);
        assert!(j.starts_with("[{\"t\":\"media\",\"type\":4,"));
        assert!(j.contains("\"media\":[\"print\"]"));
        assert!(j.contains("\\u0003color\\u0002red\\u00020"));
        assert_eq!(s.raws, vec!["@media print { p{color:red} }"]);
        let s = parse_sheet("!!x{} p{} :bogus-thing{a:b} q{} ::-zz-y{}", false);
        assert_eq!((s.pres, s.tail), (vec!["!!x { }".to_string(), ":bogus-thing { a:b }".to_string()], "::-zz-y { }".to_string()));
        assert_eq!(parse_sheet("p { -x-unknown: 1 ; color : red }", false).raws, vec!["p { -x-unknown: 1 ; color : red }"]);
    }
}
