//! Selectors for the CSS Object Model: parsing a selector list from component values
//! (Selectors Level 4 grammar, with the namespace prefixes a style sheet declared) and
//! CSSOM "serialize a selector" / "serialize a group of selectors" (CSSOM §6.7.1).
//!
//! `rule.selectorText` reads back canonical text (`a>b` is `a > b`, `:BEFORE` is
//! `::before`, `:nth-child(odd)` is `:nth-child(2n+1)`), and setting it to a selector the
//! engine does not support leaves the rule unchanged; both need this parser.

use super::syntax::{Cv, NumKind, Tok, parse_components, serialize_ident, serialize_string, split_commas, trim_ws};

/// Namespace prefixes a style sheet declared with `@namespace`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Namespaces {
    /// The default namespace (`@namespace url(...)` with no prefix).
    pub default: Option<String>,
    /// Declared prefixes (lower-cased is not applied: prefixes are case-sensitive).
    pub prefixes: Vec<(String, String)>,
}

impl Namespaces {
    pub fn has_prefix(&self, p: &str) -> bool {
        self.prefixes.iter().any(|(k, _)| k == p)
    }
}

/// The namespace part of a type or attribute selector.
#[derive(Debug, Clone, PartialEq)]
pub enum NsPrefix {
    /// No `|` written.
    Implicit,
    /// `|name`: no namespace.
    None,
    /// `*|name`: any namespace.
    Any,
    /// `prefix|name`.
    Named(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum AttrMatch {
    Exists,
    Op { op: &'static str, value: String, case: Option<char> },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Simple {
    /// `name` or `*` (name `None`).
    Type { ns: NsPrefix, name: Option<String> },
    Id(String),
    Class(String),
    Attr { ns: NsPrefix, name: String, matcher: AttrMatch },
    PseudoClass { name: String, arg: Option<PseudoArg> },
    PseudoElement { name: String, arg: Option<PseudoArg> },
    /// `&` (CSS Nesting).
    Nesting,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PseudoArg {
    Selectors(SelectorList),
    Relative(Vec<(Option<Combinator>, Complex)>),
    Nth { a: i32, b: i32, of: Option<SelectorList> },
    /// Identifier or string arguments (`:lang`, `:dir`, `::part`, `:state`...).
    Idents(Vec<String>),
    /// Anything else, kept as serialized text (`::highlight(x)`).
    Raw(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Combinator {
    Descendant,
    Child,
    NextSibling,
    SubsequentSibling,
}

impl Combinator {
    fn text(self) -> &'static str {
        match self {
            Combinator::Descendant => " ",
            Combinator::Child => " > ",
            Combinator::NextSibling => " + ",
            Combinator::SubsequentSibling => " ~ ",
        }
    }
}

/// A complex selector: compound selectors joined by combinators.
#[derive(Debug, Clone, PartialEq)]
pub struct Complex {
    pub first: Vec<Simple>,
    pub rest: Vec<(Combinator, Vec<Simple>)>,
}

pub type SelectorList = Vec<Complex>;

/// Pseudo-classes this engine accepts (plain ones without arguments).
const PLAIN_PSEUDO_CLASSES: &[&str] = &[
    "active", "any-link", "autofill", "blank", "checked", "default", "defined", "disabled", "empty", "enabled",
    "first-child", "first-of-type", "focus", "focus-visible", "focus-within", "fullscreen", "future", "hover",
    "in-range", "indeterminate", "invalid", "last-child", "last-of-type", "link", "local-link", "modal",
    "only-child", "only-of-type", "open", "closed", "optional", "out-of-range", "past", "paused", "picture-in-picture",
    "placeholder-shown", "playing", "popover-open", "read-only", "read-write", "required", "root", "scope",
    "target", "target-within", "user-invalid", "user-valid", "valid", "visited", "host", "muted", "volume-locked",
    "buffering", "stalled", "seeking", "-webkit-autofill", "-moz-focusring", "current", "xr-overlay",
    "-webkit-any-link", "-moz-any-link", "has-slotted", "target-current",
];

/// Pseudo-classes that take arguments.
const FUNCTIONAL_PSEUDO_CLASSES: &[&str] = &[
    "not", "is", "where", "has", "matches", "-webkit-any", "-moz-any", "nth-child", "nth-last-child", "nth-of-type",
    "nth-last-of-type", "lang", "dir", "host", "host-context", "state", "current", "heading", "active-view-transition-type",
];

const PSEUDO_ELEMENTS: &[&str] = &[
    "after", "backdrop", "before", "cue", "cue-region", "file-selector-button", "first-letter", "first-line",
    "grammar-error", "marker", "placeholder", "selection", "spelling-error", "target-text", "view-transition",
    "details-content", "picker-icon", "checkmark", "scroll-marker", "scroll-marker-group", "column",
    "-webkit-scrollbar", "-webkit-scrollbar-thumb", "-webkit-scrollbar-track", "-webkit-scrollbar-corner",
    "-webkit-scrollbar-button", "-webkit-scrollbar-track-piece", "-webkit-resizer", "-webkit-input-placeholder",
    "-moz-placeholder", "-moz-selection", "-webkit-inner-spin-button", "-webkit-outer-spin-button",
    "-webkit-search-cancel-button", "-webkit-search-decoration", "-webkit-file-upload-button",
    "-webkit-details-marker", "-moz-focus-inner", "-ms-clear", "-ms-reveal", "-ms-expand",
];

const FUNCTIONAL_PSEUDO_ELEMENTS: &[&str] = &[
    "part", "slotted", "cue", "cue-region", "highlight", "view-transition-group", "view-transition-image-pair",
    "view-transition-old", "view-transition-new", "picker",
];

/// The legacy single-colon pseudo-elements (CSS 2).
const LEGACY_PSEUDO_ELEMENTS: &[&str] = &["before", "after", "first-line", "first-letter"];

struct P<'a> {
    cvs: &'a [Cv],
    i: usize,
    ns: &'a Namespaces,
    /// Whether `&` is allowed (inside a nested style rule).
    nesting: bool,
}

impl<'a> P<'a> {
    fn peek(&self) -> Option<&'a Cv> {
        self.cvs.get(self.i)
    }

    fn peek_at(&self, n: usize) -> Option<&'a Cv> {
        self.cvs.get(self.i + n)
    }

    fn skip_ws(&mut self) -> bool {
        let start = self.i;
        while self.peek().is_some_and(Cv::is_ws) {
            self.i += 1;
        }
        self.i > start
    }

    fn complex(&mut self) -> Option<Complex> {
        self.skip_ws();
        let first = self.compound()?;
        let mut rest = Vec::new();
        loop {
            let had_ws = self.skip_ws();
            let Some(next) = self.peek() else { break };
            let comb = if next.is_delim('>') {
                self.i += 1;
                Combinator::Child
            } else if next.is_delim('+') {
                self.i += 1;
                Combinator::NextSibling
            } else if next.is_delim('~') {
                self.i += 1;
                Combinator::SubsequentSibling
            } else if had_ws {
                Combinator::Descendant
            } else {
                return None;
            };
            self.skip_ws();
            let c = self.compound()?;
            rest.push((comb, c));
        }
        // Pseudo-elements may only end the selector (with a few user-action
        // pseudo-classes after them, which this engine does not track).
        let all: Vec<&Vec<Simple>> = std::iter::once(&first).chain(rest.iter().map(|r| &r.1)).collect();
        for (k, comp) in all.iter().enumerate() {
            if let Some(pe) = comp.iter().position(|s| matches!(s, Simple::PseudoElement { .. })) {
                if k + 1 != all.len() {
                    return None;
                }
                let after = &comp[pe + 1..];
                if !after.iter().all(|s| matches!(s, Simple::PseudoClass { name, .. } if is_user_action(name)) || matches!(s, Simple::PseudoElement { .. })) {
                    return None;
                }
            }
        }
        Some(Complex { first, rest })
    }

    fn compound(&mut self) -> Option<Vec<Simple>> {
        let mut out = Vec::new();
        if let Some(t) = self.type_selector() {
            out.push(t);
        }
        while let Some(cv) = self.peek() {
            match cv {
                Cv::Token(Tok::Hash { value, id: true }) => {
                    out.push(Simple::Id(value.clone()));
                    self.i += 1;
                }
                Cv::Token(Tok::Delim('.')) => {
                    let Some(Cv::Token(Tok::Ident(name))) = self.peek_at(1) else { return None };
                    out.push(Simple::Class(name.clone()));
                    self.i += 2;
                }
                Cv::Block { open: '[', body } => {
                    out.push(self.attribute(body)?);
                    self.i += 1;
                }
                Cv::Token(Tok::Colon) => {
                    out.push(self.pseudo()?);
                }
                Cv::Token(Tok::Delim('&')) if self.nesting => {
                    out.push(Simple::Nesting);
                    self.i += 1;
                }
                // A type selector may only start a compound (`&div` is invalid).
                Cv::Token(Tok::Delim('*' | '|')) | Cv::Token(Tok::Ident(_)) => return None,
                _ => break,
            }
        }
        if out.is_empty() { None } else { Some(out) }
    }

    /// `ns|name`, `*|*`, `|name`, `name`, `*`.
    fn type_selector(&mut self) -> Option<Simple> {
        let save = self.i;
        let (first, first_is_star) = match self.peek() {
            Some(Cv::Token(Tok::Ident(s))) => (Some(s.clone()), false),
            Some(Cv::Token(Tok::Delim('*'))) => (None, true),
            Some(Cv::Token(Tok::Delim('|'))) => {
                // `|name`
                self.i += 1;
                let name = self.type_name()?;
                return Some(Simple::Type { ns: NsPrefix::None, name });
            }
            _ => return None,
        };
        self.i += 1;
        if self.peek().is_some_and(|c| c.is_delim('|')) && !matches!(self.peek_at(1), Some(Cv::Token(Tok::Delim('=')))) {
            self.i += 1;
            let ns = if first_is_star {
                // With no default namespace, `*|` says nothing more than no prefix.
                if self.ns.default.is_some() { NsPrefix::Any } else { NsPrefix::Implicit }
            } else {
                let p = first.clone().unwrap_or_default();
                if !self.ns.has_prefix(&p) {
                    self.i = save;
                    return None;
                }
                NsPrefix::Named(p)
            };
            let Some(name) = self.type_name() else {
                self.i = save;
                return None;
            };
            return Some(Simple::Type { ns, name });
        }
        Some(Simple::Type { ns: NsPrefix::Implicit, name: first })
    }

    fn type_name(&mut self) -> Option<Option<String>> {
        match self.peek() {
            Some(Cv::Token(Tok::Ident(s))) => {
                self.i += 1;
                Some(Some(s.clone()))
            }
            Some(Cv::Token(Tok::Delim('*'))) => {
                self.i += 1;
                Some(None)
            }
            _ => None,
        }
    }

    fn attribute(&self, body: &[Cv]) -> Option<Simple> {
        let body = trim_ws(body);
        let i;
        let mut ns = NsPrefix::Implicit;
        let name;
        // Namespace prefix forms.
        match (body.first(), body.get(1), body.get(2)) {
            (Some(Cv::Token(Tok::Delim('*'))), Some(c), Some(Cv::Token(Tok::Ident(n)))) if c.is_delim('|') => {
                ns = NsPrefix::Any;
                name = n.clone();
                i = 3;
            }
            (Some(Cv::Token(Tok::Delim('|'))), Some(Cv::Token(Tok::Ident(n))), _) => {
                // `[|name]` is the same as `[name]`: unprefixed attributes have no namespace.
                ns = NsPrefix::Implicit;
                name = n.clone();
                i = 2;
            }
            (Some(Cv::Token(Tok::Ident(p))), Some(c), Some(Cv::Token(Tok::Ident(n))))
                if c.is_delim('|') && !matches!(body.get(2), Some(Cv::Token(Tok::Delim('=')))) =>
            {
                if !self.ns.has_prefix(p) {
                    return None;
                }
                ns = NsPrefix::Named(p.clone());
                name = n.clone();
                i = 3;
            }
            (Some(Cv::Token(Tok::Ident(n))), _, _) => {
                name = n.clone();
                i = 1;
            }
            _ => return None,
        }
        let rest: Vec<&Cv> = body[i..].iter().filter(|c| !c.is_ws()).collect();
        if rest.is_empty() {
            return Some(Simple::Attr { ns, name, matcher: AttrMatch::Exists });
        }
        let (op, consumed): (&'static str, usize) = match (rest.first(), rest.get(1)) {
            (Some(a), _) if a.is_delim('=') => ("=", 1),
            (Some(a), Some(b)) if b.is_delim('=') => match a {
                Cv::Token(Tok::Delim('~')) => ("~=", 2),
                Cv::Token(Tok::Delim('|')) => ("|=", 2),
                Cv::Token(Tok::Delim('^')) => ("^=", 2),
                Cv::Token(Tok::Delim('$')) => ("$=", 2),
                Cv::Token(Tok::Delim('*')) => ("*=", 2),
                _ => return None,
            },
            _ => return None,
        };
        // `|=` written as two delims must be adjacent in the source; whitespace between
        // the parts is rare enough that accepting it is harmless.
        let value = match rest.get(consumed) {
            Some(Cv::Token(Tok::Ident(s))) | Some(Cv::Token(Tok::Str(s))) => s.clone(),
            _ => return None,
        };
        let case = match rest.get(consumed + 1) {
            None => None,
            Some(Cv::Token(Tok::Ident(f))) if f.eq_ignore_ascii_case("i") => Some('i'),
            Some(Cv::Token(Tok::Ident(f))) if f.eq_ignore_ascii_case("s") => Some('s'),
            _ => return None,
        };
        if rest.len() > consumed + 1 + usize::from(case.is_some()) {
            return None;
        }
        Some(Simple::Attr { ns, name, matcher: AttrMatch::Op { op, value, case } })
    }

    fn pseudo(&mut self) -> Option<Simple> {
        // At a colon.
        self.i += 1;
        let element = self.peek().is_some_and(|c| matches!(c, Cv::Token(Tok::Colon)));
        if element {
            self.i += 1;
        }
        let cv = self.peek()?;
        self.i += 1;
        match cv {
            Cv::Token(Tok::Ident(name)) => {
                let lower = name.to_ascii_lowercase();
                if element {
                    if PSEUDO_ELEMENTS.contains(&lower.as_str()) {
                        return Some(Simple::PseudoElement { name: lower, arg: None });
                    }
                    return None;
                }
                if LEGACY_PSEUDO_ELEMENTS.contains(&lower.as_str()) {
                    return Some(Simple::PseudoElement { name: lower, arg: None });
                }
                if PLAIN_PSEUDO_CLASSES.contains(&lower.as_str()) {
                    return Some(Simple::PseudoClass { name: lower, arg: None });
                }
                None
            }
            Cv::Function { name, args } => {
                let lower = name.to_ascii_lowercase();
                if element {
                    if !FUNCTIONAL_PSEUDO_ELEMENTS.contains(&lower.as_str()) {
                        return None;
                    }
                    let arg = match lower.as_str() {
                        "slotted" => {
                            let c = parse_compound_arg(args, self.ns)?;
                            PseudoArg::Selectors(vec![c])
                        }
                        "part" => PseudoArg::Idents(ident_list(args, false)?),
                        _ => PseudoArg::Raw(super::syntax::serialize_cvs(args)),
                    };
                    return Some(Simple::PseudoElement { name: lower, arg: Some(arg) });
                }
                if !FUNCTIONAL_PSEUDO_CLASSES.contains(&lower.as_str()) {
                    return None;
                }
                let arg = match lower.as_str() {
                    "is" | "where" | "matches" | "-webkit-any" | "-moz-any" => {
                        // Forgiving selector lists: invalid entries drop out.
                        PseudoArg::Selectors(forgiving_list(args, self.ns, self.nesting))
                    }
                    "not" => PseudoArg::Selectors(parse_list_in(args, self.ns, self.nesting)?),
                    "has" => PseudoArg::Relative(relative_list(args, self.ns, self.nesting)?),
                    "nth-child" | "nth-last-child" => {
                        let (a, b, of) = parse_nth(args, true, self.ns)?;
                        PseudoArg::Nth { a, b, of }
                    }
                    "nth-of-type" | "nth-last-of-type" => {
                        let (a, b, _) = parse_nth(args, false, self.ns)?;
                        PseudoArg::Nth { a, b, of: None }
                    }
                    "lang" => PseudoArg::Idents(ident_list(args, true)?),
                    "dir" => {
                        let v = ident_list(args, false)?;
                        if v.len() != 1 {
                            return None;
                        }
                        PseudoArg::Idents(v)
                    }
                    "state" => {
                        let v = ident_list(args, false)?;
                        if v.len() != 1 {
                            return None;
                        }
                        PseudoArg::Idents(v)
                    }
                    "host" | "host-context" => {
                        let c = parse_compound_arg(args, self.ns)?;
                        PseudoArg::Selectors(vec![c])
                    }
                    _ => PseudoArg::Raw(super::syntax::serialize_cvs(args)),
                };
                Some(Simple::PseudoClass { name: lower, arg: Some(arg) })
            }
            _ => None,
        }
    }
}

fn is_user_action(name: &str) -> bool {
    matches!(name, "hover" | "active" | "focus" | "focus-visible" | "focus-within")
}

fn parse_compound_arg(args: &[Cv], ns: &Namespaces) -> Option<Complex> {
    let args = trim_ws(args);
    let mut p = P { cvs: args, i: 0, ns, nesting: false };
    let c = p.compound()?;
    p.skip_ws();
    if p.i != args.len() {
        return None;
    }
    Some(Complex { first: c, rest: Vec::new() })
}

/// Identifiers (and, for `:lang`, strings) separated by commas.
fn ident_list(args: &[Cv], allow_strings: bool) -> Option<Vec<String>> {
    let mut out = Vec::new();
    for part in split_commas(args) {
        let part = trim_ws(part);
        match part {
            [Cv::Token(Tok::Ident(s))] => out.push(s.clone()),
            [Cv::Token(Tok::Str(s))] if allow_strings => out.push(format!("\u{0}{s}")),
            _ => return None,
        }
    }
    Some(out)
}

fn forgiving_list(args: &[Cv], ns: &Namespaces, nesting: bool) -> SelectorList {
    split_commas(args)
        .into_iter()
        .filter_map(|part| {
            let part = trim_ws(part);
            if part.is_empty() {
                return None;
            }
            let mut p = P { cvs: part, i: 0, ns, nesting };
            let c = p.complex()?;
            if p.i != part.len() { None } else { Some(c) }
        })
        .collect()
}

fn parse_list_in(args: &[Cv], ns: &Namespaces, nesting: bool) -> Option<SelectorList> {
    let mut out = Vec::new();
    for part in split_commas(args) {
        let part = trim_ws(part);
        if part.is_empty() {
            return None;
        }
        let mut p = P { cvs: part, i: 0, ns, nesting };
        let c = p.complex()?;
        if p.i != part.len() {
            return None;
        }
        out.push(c);
    }
    Some(out)
}

fn relative_list(args: &[Cv], ns: &Namespaces, nesting: bool) -> Option<Vec<(Option<Combinator>, Complex)>> {
    let mut out = Vec::new();
    for part in split_commas(args) {
        let part = trim_ws(part);
        if part.is_empty() {
            return None;
        }
        let (comb, start) = match part.first() {
            Some(c) if c.is_delim('>') => (Some(Combinator::Child), 1),
            Some(c) if c.is_delim('+') => (Some(Combinator::NextSibling), 1),
            Some(c) if c.is_delim('~') => (Some(Combinator::SubsequentSibling), 1),
            _ => (None, 0),
        };
        let rest = trim_ws(&part[start..]);
        let mut p = P { cvs: rest, i: 0, ns, nesting };
        let c = p.complex()?;
        if p.i != rest.len() {
            return None;
        }
        // `:has()` cannot nest `:has()` or hold pseudo-elements.
        if contains_has_or_pseudo_element(&c) {
            return None;
        }
        out.push((comb, c));
    }
    Some(out)
}

fn contains_has_or_pseudo_element(c: &Complex) -> bool {
    std::iter::once(&c.first).chain(c.rest.iter().map(|r| &r.1)).flatten().any(|s| match s {
        Simple::PseudoClass { name, .. } if name == "has" => true,
        Simple::PseudoElement { .. } => true,
        _ => false,
    })
}

/// Parses an `An+B` microsyntax (CSS Syntax §6), optionally followed by `of S`.
fn parse_nth(args: &[Cv], allow_of: bool, ns: &Namespaces) -> Option<(i32, i32, Option<SelectorList>)> {
    let args = trim_ws(args);
    // Split off `of <selector-list>`.
    let of_at = args.iter().position(|c| c.is_ident("of"));
    let (anb, of) = match of_at {
        Some(k) if allow_of => {
            let list = parse_list_in(&args[k + 1..], ns, false)?;
            (trim_ws(&args[..k]), Some(list))
        }
        Some(_) => return None,
        None => (args, None),
    };
    // Re-read the An+B part from its text: the tokenizer splits it in many shapes.
    let text = cvs_text(anb);
    let (a, b) = parse_anb(&text)?;
    Some((a, b, of))
}

/// Source-like text of component values for re-parsing `An+B`.
fn cvs_text(cvs: &[Cv]) -> String {
    let mut s = String::new();
    for cv in cvs {
        match cv {
            Cv::Token(Tok::Whitespace) => s.push(' '),
            Cv::Token(Tok::Ident(i)) => s.push_str(i),
            Cv::Token(Tok::Delim(c)) => s.push(*c),
            Cv::Token(Tok::Number { value, kind: NumKind::Integer, signed }) => {
                if *signed && *value >= 0.0 {
                    s.push('+');
                }
                s.push_str(&format!("{}", *value as i64));
            }
            Cv::Token(Tok::Dimension { value, kind: NumKind::Integer, unit, signed }) => {
                if *signed && *value >= 0.0 {
                    s.push('+');
                }
                s.push_str(&format!("{}", *value as i64));
                s.push_str(unit);
            }
            _ => s.push('\u{1}'),
        }
    }
    s
}

/// `odd`, `even`, `An+B` with the whitespace rules of CSS Syntax §6.
pub fn parse_anb(text: &str) -> Option<(i32, i32)> {
    let t = text.trim().to_ascii_lowercase();
    if t == "odd" {
        return Some((2, 1));
    }
    if t == "even" {
        return Some((2, 0));
    }
    if t.contains('\u{1}') || t.is_empty() {
        return None;
    }
    let Some(npos) = t.find('n') else {
        // Just B: an integer, no internal whitespace.
        if t.contains(' ') {
            return None;
        }
        return t.parse::<i32>().ok().map(|b| (0, b));
    };
    let a_part = &t[..npos];
    if a_part.contains(' ') {
        return None;
    }
    let a = match a_part {
        "" | "+" => 1,
        "-" => -1,
        s => s.parse::<i32>().ok()?,
    };
    let rest = t[npos + 1..].trim_start();
    if rest.is_empty() {
        return Some((a, 0));
    }
    // `n- 1` is invalid; `n -1`, `n - 1`, `n-1` are fine.
    let (sign, digits) = if let Some(r) = rest.strip_prefix('+') {
        (1, r)
    } else {
        let r = rest.strip_prefix('-')?;
        (-1, r)
    };
    let digits_trim = digits.trim_start();
    if digits_trim.is_empty() || digits_trim.starts_with(['+', '-']) || !digits_trim.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let had_space_before_sign = t[npos + 1..].starts_with(' ');
    let had_space_after_sign = digits.starts_with(' ');
    if !had_space_before_sign && had_space_after_sign && !t[npos + 1..].starts_with(['+', '-']) {
        return None;
    }
    let b: i32 = digits_trim.parse().ok()?;
    Some((a, sign * b))
}

/// Parses a selector list with the given namespaces. Returns `None` when any selector
/// in it is invalid (a selector list is all-or-nothing).
pub fn parse_selector_list(text: &str, ns: &Namespaces) -> Option<SelectorList> {
    let cvs = parse_components(text);
    parse_list_in(trim_ws(&cvs), ns, false)
}

/// As [`parse_selector_list`], for a nested style rule: `&` is allowed and a selector may
/// start with a combinator (relative to the parent rule).
pub fn parse_nested_selector_list(text: &str, ns: &Namespaces) -> Option<Vec<(Option<Combinator>, Complex)>> {
    let cvs = parse_components(text);
    let cvs = trim_ws(&cvs);
    let mut out = Vec::new();
    for part in split_commas(cvs) {
        let part = trim_ws(part);
        if part.is_empty() {
            return None;
        }
        let (comb, start) = match part.first() {
            Some(c) if c.is_delim('>') => (Some(Combinator::Child), 1),
            Some(c) if c.is_delim('+') => (Some(Combinator::NextSibling), 1),
            Some(c) if c.is_delim('~') => (Some(Combinator::SubsequentSibling), 1),
            _ => (None, 0),
        };
        let rest = trim_ws(&part[start..]);
        let mut p = P { cvs: rest, i: 0, ns, nesting: true };
        let c = p.complex()?;
        if p.i != rest.len() {
            return None;
        }
        out.push((comb, c));
    }
    Some(out)
}

/// Parses component values (a rule prelude) as a selector list.
pub fn parse_selector_cvs(cvs: &[Cv], ns: &Namespaces, nested: bool) -> Option<String> {
    if nested {
        let text = super::syntax::serialize_raw(cvs);
        let list = parse_nested_selector_list(&text, ns)?;
        return Some(serialize_relative_list(&list));
    }
    let list = parse_list_in(trim_ws(cvs), ns, false)?;
    Some(serialize_selector_list(&list))
}

// ---------------------------------------------------------------------------------------
// Serialization
// ---------------------------------------------------------------------------------------

pub fn serialize_selector_list(list: &SelectorList) -> String {
    list.iter().map(serialize_complex).collect::<Vec<_>>().join(", ")
}

pub fn serialize_relative_list(list: &[(Option<Combinator>, Complex)]) -> String {
    list.iter()
        .map(|(comb, c)| match comb {
            Some(k) => format!("{} {}", k.text().trim(), serialize_complex(c)),
            None => serialize_complex(c),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn serialize_complex(c: &Complex) -> String {
    let mut out = serialize_compound(&c.first);
    for (comb, comp) in &c.rest {
        out.push_str(comb.text());
        out.push_str(&serialize_compound(comp));
    }
    out
}

fn serialize_ns(ns: &NsPrefix) -> String {
    match ns {
        NsPrefix::Implicit => String::new(),
        NsPrefix::None => "|".into(),
        NsPrefix::Any => "*|".into(),
        NsPrefix::Named(p) => format!("{}|", serialize_ident(p)),
    }
}

fn serialize_compound(c: &[Simple]) -> String {
    let mut out = String::new();
    for (k, s) in c.iter().enumerate() {
        match s {
            Simple::Type { ns, name } => {
                let ns_text = serialize_ns(ns);
                match name {
                    Some(n) => {
                        out.push_str(&ns_text);
                        out.push_str(&serialize_ident(n));
                    }
                    None => {
                        // A lone `*` with other simple selectors and no namespace is
                        // dropped (`*.a` reads `.a`).
                        if matches!(ns, NsPrefix::Implicit) && c.len() > 1 && k == 0 {
                            continue;
                        }
                        out.push_str(&ns_text);
                        out.push('*');
                    }
                }
            }
            Simple::Id(id) => {
                out.push('#');
                out.push_str(&serialize_ident(id));
            }
            Simple::Class(cl) => {
                out.push('.');
                out.push_str(&serialize_ident(cl));
            }
            Simple::Attr { ns, name, matcher } => {
                out.push('[');
                out.push_str(&serialize_ns(ns));
                out.push_str(&serialize_ident(name));
                if let AttrMatch::Op { op, value, case } = matcher {
                    out.push_str(op);
                    out.push_str(&serialize_string(value));
                    if let Some(f) = case {
                        out.push(' ');
                        out.push(*f);
                    }
                }
                out.push(']');
            }
            Simple::PseudoClass { name, arg } => {
                out.push(':');
                out.push_str(&serialize_ident(name));
                if let Some(a) = arg {
                    out.push('(');
                    out.push_str(&serialize_arg(a));
                    out.push(')');
                }
            }
            Simple::PseudoElement { name, arg } => {
                out.push_str("::");
                out.push_str(&serialize_ident(name));
                if let Some(a) = arg {
                    out.push('(');
                    out.push_str(&serialize_arg(a));
                    out.push(')');
                }
            }
            Simple::Nesting => out.push('&'),
        }
    }
    out
}

fn serialize_arg(a: &PseudoArg) -> String {
    match a {
        PseudoArg::Selectors(l) => serialize_selector_list(l),
        PseudoArg::Relative(l) => serialize_relative_list(l),
        PseudoArg::Nth { a, b, of } => {
            let mut s = serialize_anb(*a, *b);
            if let Some(list) = of {
                s.push_str(" of ");
                s.push_str(&serialize_selector_list(list));
            }
            s
        }
        PseudoArg::Idents(v) => v
            .iter()
            .map(|x| match x.strip_prefix('\u{0}') {
                Some(st) => serialize_string(st),
                None => serialize_ident(x),
            })
            .collect::<Vec<_>>()
            .join(", "),
        PseudoArg::Raw(t) => t.clone(),
    }
}

/// CSSOM "serialize an <an+b> value".
pub fn serialize_anb(a: i32, b: i32) -> String {
    if a == 0 {
        return b.to_string();
    }
    let mut s = match a {
        1 => "n".to_string(),
        -1 => "-n".to_string(),
        a => format!("{a}n"),
    };
    if b > 0 {
        s.push_str(&format!("+{b}"));
    } else if b < 0 {
        s.push_str(&b.to_string());
    }
    s
}

/// Specificity `(ids, classes, types)` of a complex selector (Selectors 4 §16), used by
/// `CSSStyleRule.specificity`-style tooling and tests.
pub fn specificity(c: &Complex) -> (u32, u32, u32) {
    let mut out = (0, 0, 0);
    for comp in std::iter::once(&c.first).chain(c.rest.iter().map(|r| &r.1)) {
        for s in comp {
            let add = simple_specificity(s);
            out.0 += add.0;
            out.1 += add.1;
            out.2 += add.2;
        }
    }
    out
}

fn max_spec(list: &SelectorList) -> (u32, u32, u32) {
    list.iter().map(specificity).max().unwrap_or((0, 0, 0))
}

fn simple_specificity(s: &Simple) -> (u32, u32, u32) {
    match s {
        Simple::Type { name: Some(_), .. } => (0, 0, 1),
        Simple::Type { name: None, .. } | Simple::Nesting => (0, 0, 0),
        Simple::Id(_) => (1, 0, 0),
        Simple::Class(_) | Simple::Attr { .. } => (0, 1, 0),
        Simple::PseudoElement { .. } => (0, 0, 1),
        Simple::PseudoClass { name, arg } => match (name.as_str(), arg) {
            ("where", _) => (0, 0, 0),
            ("is" | "not" | "matches" | "-webkit-any" | "-moz-any", Some(PseudoArg::Selectors(l))) => max_spec(l),
            ("has", Some(PseudoArg::Relative(l))) => l.iter().map(|(_, c)| specificity(c)).max().unwrap_or((0, 0, 0)),
            (_, Some(PseudoArg::Nth { of: Some(l), .. })) => {
                let m = max_spec(l);
                (m.0, m.1 + 1, m.2)
            }
            _ => (0, 1, 0),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn canon(s: &str) -> Option<String> {
        parse_selector_list(s, &Namespaces::default()).map(|l| serialize_selector_list(&l))
    }

    #[test]
    fn canonical_selector_text() {
        assert_eq!(canon("a>b+c~d  e").as_deref(), Some("a > b + c ~ d e"));
        assert_eq!(canon("*.a").as_deref(), Some(".a"));
        assert_eq!(canon("A:BEFORE").as_deref(), Some("A::before"));
        assert_eq!(canon("[ data-x = 'y' i ]").as_deref(), Some("[data-x=\"y\" i]"));
        assert_eq!(canon("li:nth-child( odd )").as_deref(), Some("li:nth-child(2n+1)"));
        assert_eq!(canon(":nth-child(-n + 3 of .x)").as_deref(), Some(":nth-child(-n+3 of .x)"));
        assert_eq!(canon(":nth-of-type(even)").as_deref(), Some(":nth-of-type(2n)"));
        assert_eq!(canon("div:has(> img, + p)").as_deref(), Some("div:has(> img, + p)"));
        assert_eq!(canon(":is(a, ??, b)").as_deref(), Some(":is(a, b)"));
        assert_eq!(canon("a, b , c").as_deref(), Some("a, b, c"));
        assert_eq!(canon("#\\31 23").as_deref(), Some("#\\31 23"));
    }

    #[test]
    fn invalid_selectors() {
        assert!(canon("").is_none());
        assert!(canon("a,").is_none());
        assert!(canon(":unknown").is_none());
        assert!(canon("::before a").is_none());
        assert!(canon("a::nope").is_none());
        assert!(canon(":not()").is_none());
        assert!(canon("svg|rect").is_none());
        assert!(canon(":has(:has(a))").is_none());
        assert!(canon("a{").is_none());
    }

    #[test]
    fn namespaces() {
        let ns = Namespaces { default: None, prefixes: vec![("svg".into(), "http://www.w3.org/2000/svg".into())] };
        let l = parse_selector_list("svg|rect, *|a, |b, [svg|href]", &ns).expect("valid");
        assert_eq!(serialize_selector_list(&l), "svg|rect, a, |b, [svg|href]");
        let with_default = Namespaces { default: Some("x".into()), prefixes: Vec::new() };
        let l = parse_selector_list("*|a, [|c]", &with_default).expect("valid");
        assert_eq!(serialize_selector_list(&l), "*|a, [c]");
    }

    #[test]
    fn anb_microsyntax() {
        assert_eq!(parse_anb("2n+1"), Some((2, 1)));
        assert_eq!(parse_anb("-n + 3"), Some((-1, 3)));
        assert_eq!(parse_anb("n- 1"), Some((1, -1)));
        assert_eq!(parse_anb("+ n"), None);
        assert_eq!(parse_anb("5"), Some((0, 5)));
        assert_eq!(serialize_anb(-1, -2), "-n-2");
    }

    #[test]
    fn nested_selectors_allow_ampersand_and_leading_combinator() {
        let l = parse_nested_selector_list("&:hover, > .x, div&", &Namespaces::default()).expect("valid");
        assert_eq!(serialize_relative_list(&l), "&:hover, > .x, div&");
    }

    #[test]
    fn specificity_counts() {
        let l = parse_selector_list("#a .b c:is(#d, e)::before", &Namespaces::default()).expect("valid");
        assert_eq!(specificity(&l[0]), (2, 1, 2));
    }
}
