//! Lists, counters and generated content (CSS Lists 3, CSS Generated Content 3).
//!
//! Two halves:
//!
//! * value parsers for `list-style*`, `counter-reset` / `counter-increment` /
//!   `counter-set`, `quotes` and `content`, shared by the full cascade and the incremental
//!   engine so both compute the same values;
//! * the counters walk ([`generate_content`]): one pass over the document in tree order
//!   that keeps every counter's scopes and the quote depth, and produces the text of each
//!   `::before`, `::after` and `::marker` that needs them.

use crate::compute::{PseudoKind, StyleTree};
use crate::counter_style::CounterStyleRegistry;
use crate::values::{ComputedValues, ContentItem, ContentKind, CounterOp, Display, ListStyleType, Quotes};
use nirvana_core::arena::Id;
use nirvana_dom::node::{Node, NodeType};
use nirvana_dom::DomTree;
use std::collections::HashMap;
use std::sync::Arc;

// ---------------------------------------------------------------------------------------
// A small tokenizer for the declared value text
// ---------------------------------------------------------------------------------------

/// A token of a declared value, with functions already grouped with their arguments.
#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Ident(String),
    Str(String),
    Int(i64),
    /// A number that is not an integer, or a dimension: valid nowhere here.
    Num,
    Func(String, Vec<Tok>),
    Comma,
    Slash,
    Other,
}

fn tokenize(text: &str) -> Vec<Tok> {
    let chars: Vec<char> = text.chars().collect();
    let mut pos = 0;
    let mut out = Vec::new();
    tokenize_into(&chars, &mut pos, &mut out, 0);
    out
}

fn is_ident_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_' || c == '-' || !c.is_ascii() || c == '\\'
}

fn is_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-' || !c.is_ascii()
}

/// Reads a CSS escape after the backslash at `chars[*pos - 1]`.
fn read_escape(chars: &[char], pos: &mut usize) -> Option<char> {
    let c = *chars.get(*pos)?;
    if c.is_ascii_hexdigit() {
        let mut hex = String::new();
        while hex.len() < 6 && *pos < chars.len() && chars[*pos].is_ascii_hexdigit() {
            hex.push(chars[*pos]);
            *pos += 1;
        }
        if *pos < chars.len() && chars[*pos].is_whitespace() {
            *pos += 1;
        }
        let v = u32::from_str_radix(&hex, 16).ok()?;
        Some(if v == 0 || (0xD800..=0xDFFF).contains(&v) || v > 0x10FFFF {
            '\u{FFFD}'
        } else {
            char::from_u32(v).unwrap_or('\u{FFFD}')
        })
    } else if c == '\n' {
        *pos += 1;
        None
    } else {
        *pos += 1;
        Some(c)
    }
}

fn tokenize_into(chars: &[char], pos: &mut usize, out: &mut Vec<Tok>, depth: usize) {
    while *pos < chars.len() {
        let c = chars[*pos];
        if c.is_whitespace() {
            *pos += 1;
            continue;
        }
        match c {
            ')' => {
                *pos += 1;
                if depth > 0 {
                    return;
                }
                out.push(Tok::Other);
            }
            ',' => {
                *pos += 1;
                out.push(Tok::Comma);
            }
            '/' => {
                *pos += 1;
                out.push(Tok::Slash);
            }
            '"' | '\'' => {
                *pos += 1;
                let mut s = String::new();
                while *pos < chars.len() && chars[*pos] != c {
                    if chars[*pos] == '\\' {
                        *pos += 1;
                        if let Some(e) = read_escape(chars, pos) {
                            s.push(e);
                        }
                    } else {
                        s.push(chars[*pos]);
                        *pos += 1;
                    }
                }
                *pos += 1;
                out.push(Tok::Str(s));
            }
            '0'..='9' | '+' | '-' | '.'
                if c != '-'
                    || chars.get(*pos + 1).is_some_and(|d| d.is_ascii_digit() || *d == '.') =>
            {
                let start = *pos;
                *pos += 1;
                while *pos < chars.len() && (chars[*pos].is_ascii_alphanumeric() || chars[*pos] == '.' || chars[*pos] == '%') {
                    *pos += 1;
                }
                let text: String = chars[start..*pos].iter().collect();
                out.push(match text.parse::<i64>() {
                    Ok(n) => Tok::Int(n),
                    // `1e3` and `5.0` are numbers, not integers.
                    Err(_) => match text.parse::<f64>() {
                        Ok(f) if f.fract() == 0.0 && !text.contains('.') && !text.contains('e') && f.abs() < 9.0e18 => {
                            Tok::Int(f as i64)
                        }
                        _ => Tok::Num,
                    },
                });
            }
            c if is_ident_start(c) => {
                let mut name = String::new();
                while *pos < chars.len() && (is_ident_char(chars[*pos]) || chars[*pos] == '\\') {
                    if chars[*pos] == '\\' {
                        *pos += 1;
                        if let Some(e) = read_escape(chars, pos) {
                            name.push(e);
                        }
                    } else {
                        name.push(chars[*pos]);
                        *pos += 1;
                    }
                }
                if *pos < chars.len() && chars[*pos] == '(' {
                    *pos += 1;
                    let mut args = Vec::new();
                    if depth < 16 {
                        tokenize_into(chars, pos, &mut args, depth + 1);
                    }
                    out.push(Tok::Func(name.to_ascii_lowercase(), args));
                } else if name.is_empty() {
                    out.push(Tok::Other);
                } else {
                    out.push(Tok::Ident(name));
                }
            }
            '(' => {
                *pos += 1;
                let mut args = Vec::new();
                if depth < 16 {
                    tokenize_into(chars, pos, &mut args, depth + 1);
                }
                out.push(Tok::Other);
            }
            _ => {
                *pos += 1;
                out.push(Tok::Other);
            }
        }
    }
}

/// Serializes a string as a CSS string token (double quotes, escapes as CSSOM does).
pub fn css_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\0' => out.push('\u{FFFD}'),
            c if (c as u32) < 0x20 || c == '\u{7F}' => out.push_str(&format!("\\{:x} ", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Names that a counter or counter style may not take.
fn is_reserved_counter_name(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "none" | "initial" | "inherit" | "unset" | "revert" | "revert-layer" | "default"
    )
}

// ---------------------------------------------------------------------------------------
// Value parsers
// ---------------------------------------------------------------------------------------

/// A counter style name as computed: predefined names in lower case, others as written.
fn style_name(name: &str) -> Arc<str> {
    if crate::counter_style::is_predefined(name) {
        Arc::from(name.to_ascii_lowercase())
    } else {
        Arc::from(name)
    }
}

/// The type of a `symbols()` anonymous counter style.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SymbolsType {
    Cyclic,
    Numeric,
    Alphabetic,
    Symbolic,
    Fixed,
}

impl SymbolsType {
    fn parse(k: &str) -> Option<Self> {
        Some(match k.to_ascii_lowercase().as_str() {
            "cyclic" => Self::Cyclic,
            "numeric" => Self::Numeric,
            "alphabetic" => Self::Alphabetic,
            "symbolic" => Self::Symbolic,
            "fixed" => Self::Fixed,
            _ => return None,
        })
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Cyclic => "cyclic",
            Self::Numeric => "numeric",
            Self::Alphabetic => "alphabetic",
            Self::Symbolic => "symbolic",
            Self::Fixed => "fixed",
        }
    }
}

/// The arguments of `symbols( <symbols-type>? <string>+ )` (CSS Counter Styles 3 §5):
/// the type given (if any) and the symbols. `alphabetic` and `numeric` need two symbols.
/// Image symbols are not supported and make the function invalid.
fn symbols_args(args: &[Tok]) -> Option<(Option<SymbolsType>, Vec<String>)> {
    let (ty, rest) = match args.first() {
        Some(Tok::Ident(k)) => (Some(SymbolsType::parse(k)?), &args[1..]),
        _ => (None, args),
    };
    let mut symbols = Vec::with_capacity(rest.len());
    for t in rest {
        match t {
            Tok::Str(s) => symbols.push(s.clone()),
            _ => return None,
        }
    }
    let min = match ty {
        Some(SymbolsType::Alphabetic | SymbolsType::Numeric) => 2,
        _ => 1,
    };
    (symbols.len() >= min).then_some((ty, symbols))
}

/// The canonical text of a `symbols()` value, used as the style's name: the type when it
/// was given, then each symbol as a CSS string.
fn symbols_name(ty: Option<SymbolsType>, symbols: &[String]) -> Arc<str> {
    let mut out = String::from("symbols(");
    let mut first = true;
    if let Some(t) = ty {
        out.push_str(t.as_str());
        first = false;
    }
    for s in symbols {
        if !first {
            out.push(' ');
        }
        out.push_str(&css_string(s));
        first = false;
    }
    out.push(')');
    Arc::from(out)
}

/// Parses the canonical `symbols(...)` name back into its type (default `symbolic`) and
/// symbols, for building the anonymous counter style.
pub fn parse_symbols_name(name: &str) -> Option<(SymbolsType, Vec<String>)> {
    match tokenize(name).as_slice() {
        [Tok::Func(f, args)] if f == "symbols" => {
            let (ty, symbols) = symbols_args(args)?;
            Some((ty.unwrap_or(SymbolsType::Symbolic), symbols))
        }
        _ => None,
    }
}

fn list_style_type_from(tok: &Tok) -> Option<ListStyleType> {
    match tok {
        Tok::Func(f, args) if f == "symbols" => {
            let (ty, symbols) = symbols_args(args)?;
            Some(ListStyleType::Named(symbols_name(ty, &symbols)))
        }
        Tok::Ident(i) if i.eq_ignore_ascii_case("none") => Some(ListStyleType::None),
        Tok::Ident(i) if !is_reserved_counter_name(i) => Some(ListStyleType::Named(style_name(i))),
        Tok::Str(s) => Some(ListStyleType::Str(Arc::from(s.as_str()))),
        _ => None,
    }
}

/// `list-style-type`.
pub fn parse_list_style_type(text: &str) -> Option<ListStyleType> {
    match tokenize(text).as_slice() {
        [t] => list_style_type_from(t),
        _ => None,
    }
}

/// `list-style-position`: `Some(true)` for `inside`.
pub fn parse_list_style_position(text: &str) -> Option<bool> {
    match tokenize(text).as_slice() {
        [Tok::Ident(i)] if i.eq_ignore_ascii_case("inside") => Some(true),
        [Tok::Ident(i)] if i.eq_ignore_ascii_case("outside") => Some(false),
        _ => None,
    }
}

fn image_from(tok: &Tok) -> Option<Option<Arc<str>>> {
    match tok {
        Tok::Ident(i) if i.eq_ignore_ascii_case("none") => Some(None),
        Tok::Func(f, args) if f == "url" => match args.as_slice() {
            [Tok::Str(u)] => Some(Some(Arc::from(u.as_str()))),
            [] => Some(Some(Arc::from(""))),
            _ => None,
        },
        // A gradient is kept as its source text (see `gradient_source`); `image-set()` has
        // no single URL to load, so it draws no image marker.
        Tok::Func(f, _) if f.ends_with("gradient") => Some(Some(Arc::from(GRADIENT_PENDING))),
        // `light-dark(<image>, <image>)` (CSS Color 5 §8): the light image, as pages are
        // drawn in the light scheme; `none` there is an empty image, not "no image".
        Tok::Func(f, args) if f == "light-dark" => match args.as_slice() {
            [light, Tok::Comma, dark] => {
                image_from(dark)?;
                match light {
                    Tok::Ident(i) if i.eq_ignore_ascii_case("none") => Some(Some(Arc::from(TRANSPARENT_IMAGE))),
                    other => image_from(other),
                }
            }
            _ => None,
        },
        Tok::Func(f, _) if f == "image-set" || f == "-webkit-image-set" => Some(None),
        _ => None,
    }
}

/// An image that draws nothing but still replaces the marker text.
const TRANSPARENT_IMAGE: &str = "linear-gradient(transparent, transparent)";

/// Stands in for a gradient until its source text replaces it.
const GRADIENT_PENDING: &str = "\u{0}gradient";

/// Gradient functions that can be a list marker image.
const GRADIENT_FUNCTIONS: &[&str] = &[
    "repeating-linear-gradient(",
    "repeating-radial-gradient(",
    "repeating-conic-gradient(",
    "-webkit-linear-gradient(",
    "-webkit-radial-gradient(",
    "linear-gradient(",
    "radial-gradient(",
    "conic-gradient(",
];

/// True when a `list-style-image` value is a gradient (drawn, not loaded).
pub fn is_gradient_image(value: &str) -> bool {
    let low = value.trim_start().to_ascii_lowercase();
    GRADIENT_FUNCTIONS.iter().any(|f| low.starts_with(f))
}

/// The source text of the first gradient function in `text`, parentheses balanced.
fn gradient_source(text: &str) -> Option<&str> {
    let low = text.to_ascii_lowercase();
    let start = GRADIENT_FUNCTIONS
        .iter()
        .filter_map(|f| low.find(f))
        // `repeating-linear-gradient(` also contains `linear-gradient(`: take the earliest.
        .min()?;
    let mut depth = 0usize;
    for (i, c) in text[start..].char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&text[start..start + i + 1]);
                }
            }
            _ => {}
        }
    }
    None
}

fn resolve_gradient(image: Option<Arc<str>>, text: &str) -> Option<Arc<str>> {
    match image {
        Some(i) if &*i == GRADIENT_PENDING => gradient_source(text).map(|g| Arc::from(g.trim())),
        other => other,
    }
}

/// `list-style-image`: `Some(None)` for `none`.
pub fn parse_list_style_image(text: &str) -> Option<Option<Arc<str>>> {
    match tokenize(text).as_slice() {
        [t] => image_from(t).map(|i| resolve_gradient(i, text)),
        _ => None,
    }
}

/// The longhands a `list-style` shorthand sets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListStyleShorthand {
    pub style_type: ListStyleType,
    pub inside: bool,
    pub image: Option<Arc<str>>,
}

/// `list-style` (CSS Lists 3 §3.6): position, image and type in any order; `none` sets
/// whichever of the type and the image is not otherwise given.
pub fn parse_list_style(text: &str) -> Option<ListStyleShorthand> {
    let toks = tokenize(text);
    if toks.is_empty() || toks.len() > 3 {
        return None;
    }
    let mut position: Option<bool> = None;
    let mut image: Option<Option<Arc<str>>> = None;
    let mut style_type: Option<ListStyleType> = None;
    let mut nones = 0;
    for t in &toks {
        if matches!(t, Tok::Ident(i) if i.eq_ignore_ascii_case("none")) {
            nones += 1;
            continue;
        }
        if let Tok::Ident(i) = t
            && (i.eq_ignore_ascii_case("inside") || i.eq_ignore_ascii_case("outside"))
        {
            if position.is_some() {
                return None;
            }
            position = Some(i.eq_ignore_ascii_case("inside"));
            continue;
        }
        if let Some(img) = image_from(t) {
            if image.is_some() {
                return None;
            }
            image = Some(img);
            continue;
        }
        if let Some(st) = list_style_type_from(t) {
            if style_type.is_some() {
                return None;
            }
            style_type = Some(st);
            continue;
        }
        return None;
    }
    match nones {
        0 => {}
        1 => {
            if style_type.is_none() {
                style_type = Some(ListStyleType::None);
            } else if image.is_none() {
                image = Some(None);
            } else {
                return None;
            }
        }
        2 => {
            if style_type.is_some() || image.is_some() {
                return None;
            }
            style_type = Some(ListStyleType::None);
            image = Some(None);
        }
        _ => return None,
    }
    Some(ListStyleShorthand {
        style_type: style_type.unwrap_or_default(),
        inside: position.unwrap_or(false),
        image: resolve_gradient(image.unwrap_or(None), text),
    })
}

/// Which counter property is being parsed (they differ in defaults and `reversed()`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CounterProp {
    Reset,
    Increment,
    Set,
}

/// `counter-reset` / `counter-increment` / `counter-set`: `Some(None)` for `none`.
pub fn parse_counter_ops(text: &str, prop: CounterProp) -> Option<Option<Arc<[CounterOp]>>> {
    let toks = tokenize(text);
    if let [Tok::Ident(i)] = toks.as_slice()
        && i.eq_ignore_ascii_case("none")
    {
        return Some(None);
    }
    let mut ops: Vec<CounterOp> = Vec::new();
    let mut i = 0;
    while i < toks.len() {
        let (name, reversed) = match &toks[i] {
            Tok::Ident(n) if !is_reserved_counter_name(n) => (n.clone(), false),
            Tok::Func(f, args) if f == "reversed" && prop == CounterProp::Reset => match args.as_slice() {
                [Tok::Ident(n)] if !is_reserved_counter_name(n) => (n.clone(), true),
                _ => return None,
            },
            _ => return None,
        };
        i += 1;
        let value = match toks.get(i) {
            Some(Tok::Int(n)) => {
                i += 1;
                Some((*n).clamp(i32::MIN as i64, i32::MAX as i64))
            }
            Some(Tok::Num) => return None,
            _ => None,
        };
        ops.push(CounterOp { name: Arc::from(name.as_str()), value, reversed });
    }
    if ops.is_empty() {
        return None;
    }
    Some(Some(ops.into()))
}

/// `quotes`.
pub fn parse_quotes(text: &str) -> Option<Quotes> {
    let toks = tokenize(text);
    match toks.as_slice() {
        [Tok::Ident(i)] if i.eq_ignore_ascii_case("none") => return Some(Quotes::None),
        [Tok::Ident(i)] if i.eq_ignore_ascii_case("auto") || i.eq_ignore_ascii_case("match-parent") => {
            return Some(Quotes::Auto);
        }
        _ => {}
    }
    if toks.is_empty() || !toks.len().is_multiple_of(2) {
        return None;
    }
    let mut pairs = Vec::new();
    for pair in toks.chunks(2) {
        match pair {
            [Tok::Str(o), Tok::Str(c)] => pairs.push((o.clone(), c.clone())),
            _ => return None,
        }
    }
    Some(Quotes::Pairs(pairs.into()))
}

/// The computed value of `content`: the kind, and whether it was `none` (rather than
/// `normal`). `None` when the value is invalid.
pub fn parse_content(text: &str) -> Option<(ContentKind, bool)> {
    let toks = tokenize(text);
    match toks.as_slice() {
        [Tok::Ident(i)] if i.eq_ignore_ascii_case("normal") => return Some((ContentKind::None, false)),
        [Tok::Ident(i)] if i.eq_ignore_ascii_case("none") => return Some((ContentKind::None, true)),
        [] => return None,
        _ => {}
    }
    // Everything after a `/` is alternative text for speech; it is not rendered.
    let main: &[Tok] = match toks.iter().position(|t| *t == Tok::Slash) {
        Some(p) => &toks[..p],
        None => &toks,
    };
    if main.is_empty() {
        return None;
    }
    let mut items: Vec<ContentItem> = Vec::new();
    for t in main {
        match t {
            Tok::Str(s) => items.push(ContentItem::Text(s.clone())),
            Tok::Ident(i) => items.push(match i.to_ascii_lowercase().as_str() {
                "open-quote" => ContentItem::OpenQuote,
                "close-quote" => ContentItem::CloseQuote,
                "no-open-quote" => ContentItem::NoOpenQuote,
                "no-close-quote" => ContentItem::NoCloseQuote,
                _ => return None,
            }),
            Tok::Func(f, args) => match f.as_str() {
                "attr" => match args.as_slice() {
                    // `attr(name)` and the CSS Values 5 forms with a type or fallback: the
                    // attribute's text is used as a string.
                    [Tok::Ident(n), ..] => items.push(ContentItem::Attr(n.to_ascii_lowercase())),
                    _ => return None,
                },
                "counter" => {
                    let (name, style) = match args.as_slice() {
                        [Tok::Ident(n)] => (n, ListStyleType::Named(Arc::from("decimal"))),
                        [Tok::Ident(n), Tok::Comma, s] => (n, counter_fn_style(s)?),
                        _ => return None,
                    };
                    if is_reserved_counter_name(name) {
                        return None;
                    }
                    items.push(ContentItem::Counter { name: Arc::from(name.as_str()), style });
                }
                "counters" => {
                    let (name, sep, style) = match args.as_slice() {
                        [Tok::Ident(n), Tok::Comma, Tok::Str(sep)] => (n, sep, ListStyleType::Named(Arc::from("decimal"))),
                        [Tok::Ident(n), Tok::Comma, Tok::Str(sep), Tok::Comma, s] => (n, sep, counter_fn_style(s)?),
                        _ => return None,
                    };
                    if is_reserved_counter_name(name) {
                        return None;
                    }
                    items.push(ContentItem::Counters {
                        name: Arc::from(name.as_str()),
                        separator: sep.clone(),
                        style,
                    });
                }
                // Images generate a replaced box; without image support here they render
                // nothing, but the box is still generated.
                "url" | "image-set" | "-webkit-image-set" | "image" | "cross-fade" | "element" => {}
                g if g.ends_with("gradient") => {}
                _ => return None,
            },
            _ => return None,
        }
    }
    let kind = match items.as_slice() {
        [] => ContentKind::Text(String::new()),
        [ContentItem::Attr(a)] => ContentKind::Attr(a.clone()),
        _ if items.iter().all(|i| matches!(i, ContentItem::Text(_))) => ContentKind::Text(
            items
                .iter()
                .map(|i| match i {
                    ContentItem::Text(t) => t.as_str(),
                    _ => "",
                })
                .collect(),
        ),
        _ => ContentKind::Items(items.into()),
    };
    Some((kind, false))
}

/// The style argument of `counter()` / `counters()`: a counter style name, `symbols()`
/// or `none`.
fn counter_fn_style(tok: &Tok) -> Option<ListStyleType> {
    match tok {
        Tok::Func(f, args) if f == "symbols" => {
            let (ty, symbols) = symbols_args(args)?;
            Some(ListStyleType::Named(symbols_name(ty, &symbols)))
        }
        Tok::Ident(i) if i.eq_ignore_ascii_case("none") => Some(ListStyleType::None),
        Tok::Ident(i) if !is_reserved_counter_name(i) => Some(ListStyleType::Named(style_name(i))),
        _ => None,
    }
}

/// Serializes a computed `content` value.
pub fn content_to_css(content: &ContentKind, none: bool) -> String {
    let item_css = |i: &ContentItem| -> String {
        match i {
            ContentItem::Text(t) => css_string(t),
            ContentItem::Attr(a) => format!("attr({a})"),
            ContentItem::Counter { name, style } => match style {
                ListStyleType::Named(n) if &**n == "decimal" => format!("counter({name})"),
                s => format!("counter({name}, {})", s.to_css()),
            },
            ContentItem::Counters { name, separator, style } => match style {
                ListStyleType::Named(n) if &**n == "decimal" => format!("counters({name}, {})", css_string(separator)),
                s => format!("counters({name}, {}, {})", css_string(separator), s.to_css()),
            },
            ContentItem::OpenQuote => "open-quote".to_string(),
            ContentItem::CloseQuote => "close-quote".to_string(),
            ContentItem::NoOpenQuote => "no-open-quote".to_string(),
            ContentItem::NoCloseQuote => "no-close-quote".to_string(),
        }
    };
    match content {
        ContentKind::None if none => "none".to_string(),
        ContentKind::None => "normal".to_string(),
        ContentKind::Text(t) => css_string(t),
        ContentKind::Attr(a) => format!("attr({a})"),
        ContentKind::Items(items) => items.iter().map(item_css).collect::<Vec<_>>().join(" "),
    }
}

/// Serializes a computed counter property.
pub fn counter_ops_to_css(ops: Option<&[CounterOp]>, prop: CounterProp) -> String {
    let Some(ops) = ops else { return "none".to_string() };
    let default = match prop {
        CounterProp::Increment => 1,
        CounterProp::Reset | CounterProp::Set => 0,
    };
    ops.iter()
        .map(|op| {
            let name = if op.reversed { format!("reversed({})", op.name) } else { op.name.to_string() };
            match op.value {
                Some(v) => format!("{name} {v}"),
                None if op.reversed => name,
                None => format!("{name} {default}"),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Serializes a computed `quotes` value.
pub fn quotes_to_css(q: &Quotes) -> String {
    match q {
        Quotes::Auto => "auto".to_string(),
        Quotes::None => "none".to_string(),
        Quotes::Pairs(p) => p
            .iter()
            .map(|(o, c)| format!("{} {}", css_string(o), css_string(c)))
            .collect::<Vec<_>>()
            .join(" "),
    }
}

/// Applies a list or generated-content declaration's text to `computed`. Returns false
/// when `prop` is not one of these properties.
pub fn apply_list_property(computed: &mut ComputedValues, prop: &str, text: &str) -> bool {
    match prop {
        "list-style" => {
            if let Some(ls) = parse_list_style(text) {
                computed.list_style_none = ls.style_type == ListStyleType::None;
                computed.list_style_type = ls.style_type;
                computed.list_style_inside = ls.inside;
                computed.list_style_image = ls.image;
            }
        }
        "list-style-type" => {
            if let Some(t) = parse_list_style_type(text) {
                computed.list_style_none = t == ListStyleType::None;
                computed.list_style_type = t;
            }
        }
        "list-style-position" => {
            if let Some(inside) = parse_list_style_position(text) {
                computed.list_style_inside = inside;
            }
        }
        "list-style-image" => {
            if let Some(img) = parse_list_style_image(text) {
                computed.list_style_image = img;
            }
        }
        "counter-reset" => {
            if let Some(ops) = parse_counter_ops(text, CounterProp::Reset) {
                computed.counter_reset = ops;
            }
        }
        "counter-increment" => {
            if let Some(ops) = parse_counter_ops(text, CounterProp::Increment) {
                computed.counter_increment = ops;
            }
        }
        "counter-set" => {
            if let Some(ops) = parse_counter_ops(text, CounterProp::Set) {
                computed.counter_set = ops;
            }
        }
        "quotes" => {
            if let Some(q) = parse_quotes(text) {
                computed.quotes = q;
            }
        }
        "content" => {
            if let Some((kind, none)) = parse_content(text) {
                computed.content = kind;
                computed.content_none = none;
            }
        }
        _ => return false,
    }
    true
}

// ---------------------------------------------------------------------------------------
// The counters walk
// ---------------------------------------------------------------------------------------

/// Where a piece of generated text goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GeneratedSlot {
    Before,
    After,
    Marker,
}

/// A list item's marker.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MarkerContent {
    /// The marker's text (empty for an image marker with no text).
    pub text: String,
    /// `list-style-image`, drawn in place of the text when it loads.
    pub image: Option<Arc<str>>,
    /// `list-style-position: inside`.
    pub inside: bool,
}

/// The text of every generated box whose content needs document order.
#[derive(Debug, Clone, Default)]
pub struct GeneratedContent {
    texts: HashMap<(Id<Node>, GeneratedSlot), String>,
    markers: HashMap<Id<Node>, MarkerContent>,
}

impl GeneratedContent {
    /// The generated text of `node`'s `::before` or `::after`, when its `content` has
    /// counters or quotes.
    pub fn text(&self, node: Id<Node>, slot: GeneratedSlot) -> Option<&str> {
        self.texts.get(&(node, slot)).map(String::as_str)
    }

    /// The marker of list item `node`, if it has one.
    pub fn marker(&self, node: Id<Node>) -> Option<&MarkerContent> {
        self.markers.get(&node)
    }

    /// Number of markers generated.
    pub fn marker_count(&self) -> usize {
        self.markers.len()
    }
}

/// One counter instance: its value and whether it counts down.
#[derive(Debug, Clone, Copy)]
struct Instance {
    value: i64,
    reversed: bool,
}

struct Walker<'a> {
    dom: &'a DomTree,
    tree: &'a StyleTree,
    registry: &'a CounterStyleRegistry,
    counters: HashMap<Arc<str>, Vec<Instance>>,
    quote_depth: usize,
    out: GeneratedContent,
}

/// A nesting level's record of the counters its children created, popped when the level
/// ends (CSS Lists 3 §4.5: a counter's scope is its element, its descendants, and its
/// following siblings with their descendants).
#[derive(Default)]
struct Level {
    created: Vec<Arc<str>>,
}

const LIST_ITEM: &str = "list-item";
const MAX_DEPTH: usize = 1024;

/// The quotes for `quotes: auto`: the English (and default) pairs.
const AUTO_QUOTES: [(&str, &str); 2] = [("\u{201C}", "\u{201D}"), ("\u{2018}", "\u{2019}")];

impl<'a> Walker<'a> {
    fn top(&self, name: &str) -> Option<Instance> {
        self.counters.get(name).and_then(|v| v.last().copied())
    }

    /// Creates (or, when a sibling already created it at this level, replaces) a
    /// counter instance (§4.5 "instantiate a counter").
    fn instantiate(&mut self, level: &mut Level, name: &Arc<str>, inst: Instance) {
        let stack = self.counters.entry(name.clone()).or_default();
        if level.created.iter().any(|n| n == name) && !stack.is_empty() {
            if let Some(top) = stack.last_mut() {
                *top = inst;
            }
        } else {
            stack.push(inst);
            level.created.push(name.clone());
        }
    }

    fn end_level(&mut self, level: Level) {
        for name in level.created {
            if let Some(stack) = self.counters.get_mut(&name) {
                stack.pop();
                if stack.is_empty() {
                    self.counters.remove(&name);
                }
            }
        }
    }

    /// Applies one box's counter properties: reset, then increment (with the implicit
    /// `list-item` increment), then set (§4.5).
    fn apply_counters(&mut self, level: &mut Level, node: Option<Id<Node>>, style: &ComputedValues) {
        let is_list_item = style.display == Display::ListItem;
        let html_tag = node.and_then(|n| self.dom.tag_name(n));
        if let Some(resets) = style.counter_reset.clone() {
            for op in resets.iter() {
                let value = match op.value {
                    Some(v) => v,
                    None if op.reversed => node.map(|n| self.reversed_initial(n, &op.name)).unwrap_or(0),
                    None => 0,
                };
                self.instantiate(level, &op.name, Instance { value, reversed: op.reversed });
            }
        }
        let mut list_item_explicit = false;
        if let Some(incs) = style.counter_increment.clone() {
            for op in incs.iter() {
                if &*op.name == LIST_ITEM {
                    list_item_explicit = true;
                }
                self.increment(level, &op.name, op.value.unwrap_or(1));
            }
        }
        if is_list_item && !list_item_explicit {
            let step = if self.top(LIST_ITEM).is_some_and(|i| i.reversed) { -1 } else { 1 };
            self.increment(level, &Arc::from(LIST_ITEM), step);
        }
        let mut list_item_set = false;
        if let Some(sets) = style.counter_set.clone() {
            for op in sets.iter() {
                if &*op.name == LIST_ITEM {
                    list_item_set = true;
                }
                self.set(level, &op.name, op.value.unwrap_or(0));
            }
        }
        // `<li value>` (HTML §4.4.8) sets the item's number.
        if is_list_item
            && !list_item_set
            && let Some(n) = node
            && html_tag.is_some_and(|t| t.eq_ignore_ascii_case("li"))
            && let Some(v) = self.dom.get_attribute(n, "value").and_then(|s| s.trim().parse::<i64>().ok())
        {
            self.set(level, &Arc::from(LIST_ITEM), v);
        }
    }

    fn increment(&mut self, level: &mut Level, name: &Arc<str>, by: i64) {
        if self.top(name).is_none() {
            self.instantiate(level, name, Instance { value: 0, reversed: false });
        }
        if let Some(top) = self.counters.get_mut(name).and_then(|s| s.last_mut()) {
            top.value = top.value.saturating_add(by).clamp(i32::MIN as i64, i32::MAX as i64);
        }
    }

    fn set(&mut self, level: &mut Level, name: &Arc<str>, value: i64) {
        if self.top(name).is_none() {
            self.instantiate(level, name, Instance { value: 0, reversed: false });
        }
        if let Some(top) = self.counters.get_mut(name).and_then(|s| s.last_mut()) {
            top.value = value;
        }
    }

    /// The initial value of a `reversed()` counter (CSS Lists 3 §4.4.2): the value that
    /// makes the scope count down to its first `counter-set`, or, with none, to the last
    /// item's own step (so `<ol reversed>` ends at 1).
    fn reversed_initial(&self, node: Id<Node>, name: &str) -> i64 {
        // (increment, set) of each element in the scope that changes the counter.
        let mut changes: Vec<(i64, Option<i64>)> = Vec::new();
        let set_of = |st: &ComputedValues| {
            st.counter_set
                .as_ref()
                .and_then(|ops| ops.iter().rev().find(|o| &*o.name == name).map(|o| o.value.unwrap_or(0)))
        };
        let dom = self.dom;
        let mut note = |n: Id<Node>, st: &ComputedValues| {
            let inc = increment_of(st, name, true);
            // `<li value>` (HTML §4.4.8) sets the item's number like `counter-set`.
            let set = set_of(st).or_else(|| {
                (name == LIST_ITEM
                    && st.display == Display::ListItem
                    && dom.tag_name(n).is_some_and(|t| t.eq_ignore_ascii_case("li")))
                .then(|| dom.get_attribute(n, "value").and_then(|s| s.trim().parse::<i64>().ok()))
                .flatten()
            });
            if inc.is_some() || set.is_some() {
                changes.push((inc.unwrap_or(0), set));
            }
        };
        if let Some(st) = self.tree.get_style(node) {
            note(node, st);
        }
        let mut budget = 200_000usize;
        let mut stack: Vec<Id<Node>> = self.dom.composed_children(node).into_iter().rev().collect();
        while let Some(n) = stack.pop() {
            if budget == 0 {
                break;
            }
            budget -= 1;
            if self.dom.node_type(n) != Some(NodeType::Element) {
                continue;
            }
            let Some(st) = self.tree.get_style(n) else { continue };
            if st.display == Display::None {
                continue;
            }
            // A nested reset of the same counter starts its own scope, and style
            // containment keeps its counters to itself.
            if st.counter_reset.as_ref().is_some_and(|ops| ops.iter().any(|o| &*o.name == name)) {
                continue;
            }
            note(n, st);
            if st.contain_style {
                continue;
            }
            stack.extend(self.dom.composed_children(n).into_iter().rev());
        }
        // Walking forward, each change undoes its increment; the first `counter-set`
        // fixes the value outright (so the walk stops there, adding it), and a scope with
        // no set ends with its last item showing the size of its own step.
        // A zero step changes nothing, so a setter without one repeats the last real step.
        let mut num: i64 = 0;
        let mut last_step: i64 = 0;
        for &(inc, set) in &changes {
            if inc != 0 {
                last_step = inc;
            }
            if let Some(v) = set {
                return num.saturating_add(last_step.saturating_neg()).saturating_add(v);
            }
            num = num.saturating_add(inc.saturating_neg());
        }
        num = num.saturating_add(last_step.saturating_neg());
        num
    }

    fn representation(&self, value: i64, style: &ListStyleType) -> String {
        match style {
            ListStyleType::None => String::new(),
            ListStyleType::Str(s) => s.to_string(),
            ListStyleType::Named(n) => self.registry.representation(n, value),
        }
    }

    fn quote(&self, quotes: &Quotes, depth: usize, open: bool) -> String {
        let pick = |pairs: &[(String, String)]| -> String {
            if pairs.is_empty() {
                return String::new();
            }
            let (o, c) = &pairs[depth.min(pairs.len() - 1)];
            if open { o.clone() } else { c.clone() }
        };
        match quotes {
            Quotes::None => String::new(),
            Quotes::Auto => {
                let (o, c) = AUTO_QUOTES[depth.min(AUTO_QUOTES.len() - 1)];
                if open { o.to_string() } else { c.to_string() }
            }
            Quotes::Pairs(p) => pick(p),
        }
    }

    /// The text of a `content` list at the current position in the walk; quotes move
    /// the quote depth.
    fn content_text(&mut self, items: &[ContentItem], style: &ComputedValues, origin: Id<Node>) -> String {
        let mut out = String::new();
        for item in items {
            match item {
                ContentItem::Text(t) => out.push_str(t),
                ContentItem::Attr(a) => out.push_str(self.dom.get_attribute(origin, a).unwrap_or("")),
                ContentItem::Counter { name, style: cs } => {
                    let v = self.top(name).map(|i| i.value).unwrap_or(0);
                    out.push_str(&self.representation(v, cs));
                }
                ContentItem::Counters { name, separator, style: cs } => {
                    let values: Vec<i64> = match self.counters.get(name) {
                        Some(stack) if !stack.is_empty() => stack.iter().map(|i| i.value).collect(),
                        _ => vec![0],
                    };
                    let parts: Vec<String> = values.iter().map(|v| self.representation(*v, cs)).collect();
                    out.push_str(&parts.join(separator));
                }
                ContentItem::OpenQuote => {
                    out.push_str(&self.quote(&style.quotes, self.quote_depth, true));
                    self.quote_depth += 1;
                }
                ContentItem::CloseQuote => {
                    if self.quote_depth > 0 {
                        self.quote_depth -= 1;
                        out.push_str(&self.quote(&style.quotes, self.quote_depth, false));
                    }
                }
                ContentItem::NoOpenQuote => self.quote_depth += 1,
                ContentItem::NoCloseQuote => self.quote_depth = self.quote_depth.saturating_sub(1),
            }
        }
        out
    }

    /// A `::before` / `::after` box: its own counter properties apply first (it is the
    /// first or last child of its element), then its content.
    fn visit_pseudo(&mut self, level: &mut Level, host: Id<Node>, kind: PseudoKind, slot: GeneratedSlot) {
        let Some(style) = self.tree.pseudo_style(host, kind) else { return };
        if style.display == Display::None || style.content == ContentKind::None {
            return;
        }
        self.apply_counters(level, None, style);
        if let ContentKind::Items(items) = &style.content {
            let items = items.clone();
            let text = self.content_text(&items, style, host);
            self.out.texts.insert((host, slot), text);
        }
    }

    fn marker(&mut self, node: Id<Node>, style: &ComputedValues) {
        let marker_style = self.tree.pseudo_style(node, PseudoKind::Marker);
        if marker_style.is_some_and(|m| m.content_none) {
            return;
        }
        // `::marker { content: ... }` replaces the list-style marker.
        if let Some(ms) = marker_style
            && ms.content != ContentKind::None
        {
            let text = match &ms.content {
                ContentKind::Items(items) => {
                    let items = items.clone();
                    self.content_text(&items, ms, node)
                }
                other => other.resolve(self.dom, node).unwrap_or_default(),
            };
            self.out.markers.insert(node, MarkerContent { text, image: None, inside: style.list_style_inside });
            return;
        }
        let value = self.top(LIST_ITEM).map(|i| i.value).unwrap_or(0);
        let text = match &style.list_style_type {
            ListStyleType::None => String::new(),
            ListStyleType::Str(s) => s.to_string(),
            ListStyleType::Named(n) => self.registry.marker_text(n, value),
        };
        let image = style.list_style_image.clone().filter(|u| !u.is_empty());
        if text.is_empty() && image.is_none() {
            return;
        }
        self.out.markers.insert(node, MarkerContent { text, image, inside: style.list_style_inside });
    }

    fn visit_element(&mut self, level: &mut Level, node: Id<Node>, depth: usize) {
        let Some(style) = self.tree.get_style(node) else { return };
        // Elements that generate no box take no part in counting (§4.5).
        if style.display == Display::None {
            return;
        }
        self.apply_counters(level, Some(node), style);
        if style.display == Display::ListItem {
            self.marker(node, style);
        }
        if depth >= MAX_DEPTH {
            return;
        }
        // Style containment scopes the counters changed inside the element (its own count
        // in the list as usual): they start new counters there, and none of it escapes
        // (CSS Contain 2 §3.4).
        let outside = style.contain_style.then(|| std::mem::take(&mut self.counters));
        // `display: contents` generates no box: its children count as if they were its
        // parent's, in the parent's counter level (as the box tree that browsers count in).
        if style.display == Display::Contents && outside.is_none() {
            self.visit_children(level, node, depth);
        } else {
            let mut inner = Level::default();
            self.visit_children(&mut inner, node, depth);
            self.end_level(inner);
        }
        if let Some(outside) = outside {
            self.counters = outside;
        }
    }

    /// The element's `::before`, its child elements and its `::after`, in `level`.
    fn visit_children(&mut self, level: &mut Level, node: Id<Node>, depth: usize) {
        self.visit_pseudo(level, node, PseudoKind::Before, GeneratedSlot::Before);
        for child in self.dom.composed_children(node) {
            if self.dom.node_type(child) == Some(NodeType::Element) {
                self.visit_element(level, child, depth + 1);
            }
        }
        self.visit_pseudo(level, node, PseudoKind::After, GeneratedSlot::After);
    }
}

fn increment_of(style: &ComputedValues, name: &str, reversed_scope: bool) -> Option<i64> {
    if let Some(op) = style.counter_increment.as_ref().and_then(|ops| ops.iter().find(|o| &*o.name == name)) {
        return Some(op.value.unwrap_or(1));
    }
    if name == LIST_ITEM && style.display == Display::ListItem {
        return Some(if reversed_scope { -1 } else { 1 });
    }
    None
}

/// Runs the counters walk over the document: the text of every `::before`, `::after`
/// and `::marker` whose content depends on counters, quotes or list position.
pub fn generate_content(dom: &DomTree, tree: &StyleTree) -> GeneratedContent {
    let registry = tree.counter_styles();
    let mut walker = Walker {
        dom,
        tree,
        registry: &registry,
        counters: HashMap::new(),
        quote_depth: 0,
        out: GeneratedContent::default(),
    };
    let mut root_level = Level::default();
    for child in dom.composed_children(dom.root_id()) {
        if dom.node_type(child) == Some(NodeType::Element) {
            walker.visit_element(&mut root_level, child, 0);
        }
    }
    walker.end_level(root_level);
    walker.out
}


// ---------------------------------------------------------------------------------------
// HTML presentational hints (HTML §15.3.8)
// ---------------------------------------------------------------------------------------

/// The `list-style-type` that an `ol`, `ul` or `li` element's `type` attribute maps to.
///
/// `1 a A i I` are case-sensitive (on `ol` and `li`); `none disc circle square` are
/// case-insensitive (on `ul` and `li`).
pub fn list_type_hint(tag: &str, type_attr: &str) -> Option<&'static str> {
    let tag = tag.to_ascii_lowercase();
    let v = type_attr.trim();
    let ordered = match v {
        "1" => Some("decimal"),
        "a" => Some("lower-alpha"),
        "A" => Some("upper-alpha"),
        "i" => Some("lower-roman"),
        "I" => Some("upper-roman"),
        _ => None,
    };
    let unordered = match v.to_ascii_lowercase().as_str() {
        "none" => Some("none"),
        "disc" => Some("disc"),
        "circle" => Some("circle"),
        "square" => Some("square"),
        _ => None,
    };
    match tag.as_str() {
        "ol" => ordered,
        "ul" => unordered,
        "li" => ordered.or(unordered),
        _ => None,
    }
}

/// Presentational-hint declarations for list elements (`type` on `ol`, `ul`, `li`).
/// They cascade above the UA sheet and below every author rule.
pub fn presentational_list_hints(
    dom: &DomTree,
    node: Id<Node>,
) -> Vec<nirvana_css::ast::Declaration> {
    let Some(tag) = dom.tag_name(node) else { return Vec::new() };
    if !matches!(tag.len(), 2) {
        return Vec::new();
    }
    let mut css = String::new();
    if let Some(ty) = dom.get_attribute(node, "type")
        && let Some(kind) = list_type_hint(tag, ty)
    {
        css.push_str(&format!("list-style-type: {kind};"));
    }
    // `<ol start>` (HTML §4.4.5) is a hint too, so an author `counter-reset` replaces it.
    if tag.eq_ignore_ascii_case("ol")
        && let Some(start) = dom.get_attribute(node, "start").and_then(|s| s.trim().parse::<i64>().ok())
    {
        let start = start.clamp(i32::MIN as i64 + 1, i32::MAX as i64 - 1);
        if dom.get_attribute(node, "reversed").is_some() {
            css.push_str(&format!("counter-reset: reversed(list-item) {};", start + 1));
        } else {
            css.push_str(&format!("counter-reset: list-item {};", start - 1));
        }
    }
    if css.is_empty() { Vec::new() } else { nirvana_css::parse_inline_declarations(&css) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_style_shorthand_resolves_none() {
        let ls = parse_list_style("none").unwrap();
        assert_eq!(ls.style_type, ListStyleType::None);
        assert_eq!(ls.image, None);
        let ls = parse_list_style("inside square").unwrap();
        assert!(ls.inside);
        assert_eq!(ls.style_type, ListStyleType::Named(Arc::from("square")));
        let ls = parse_list_style("url(\"a.png\") none").unwrap();
        assert_eq!(ls.style_type, ListStyleType::None);
        assert_eq!(ls.image.as_deref(), Some("a.png"));
        let ls = parse_list_style("none square").unwrap();
        assert_eq!(ls.image, None);
        assert!(parse_list_style("none none none").is_none());
        assert!(parse_list_style("inside outside").is_none());
        let ls = parse_list_style("\"-\" outside").unwrap();
        assert_eq!(ls.style_type, ListStyleType::Str(Arc::from("-")));
        assert_eq!(parse_list_style_type("UPPER-ROMAN"), Some(ListStyleType::Named(Arc::from("upper-roman"))));
        assert_eq!(parse_list_style_type("myStyle"), Some(ListStyleType::Named(Arc::from("myStyle"))));
    }

    #[test]
    fn counter_ops_parse() {
        let ops = parse_counter_ops("a 2 b reversed(c)", CounterProp::Reset).unwrap().unwrap();
        assert_eq!(ops.len(), 3);
        let ops = parse_counter_ops("a 2 b reversed(c) 5", CounterProp::Reset).unwrap().unwrap();
        assert_eq!(ops.len(), 3);
        assert_eq!(ops[0].value, Some(2));
        assert_eq!(ops[1].value, None);
        assert!(ops[2].reversed);
        assert_eq!(ops[2].value, Some(5));
        assert_eq!(parse_counter_ops("none", CounterProp::Increment), Some(None));
        assert!(parse_counter_ops("x 1.5", CounterProp::Increment).is_none());
        assert!(parse_counter_ops("reversed(x)", CounterProp::Increment).is_none());
        assert!(parse_counter_ops("none 1", CounterProp::Set).is_none());
        assert_eq!(counter_ops_to_css(Some(&ops), CounterProp::Reset), "a 2 b 0 reversed(c) 5");
    }

    #[test]
    fn content_values_parse_and_serialize() {
        let (k, _) = parse_content("\"a\" \"b\"").unwrap();
        assert_eq!(k, ContentKind::Text("ab".into()));
        let (k, _) = parse_content("attr(Title)").unwrap();
        assert_eq!(k, ContentKind::Attr("title".into()));
        let (k, none) = parse_content("none").unwrap();
        assert!(none && k == ContentKind::None);
        let (k, _) = parse_content("counter(x, upper-roman) \". \" counters(y, \".\") open-quote").unwrap();
        assert_eq!(
            content_to_css(&k, false),
            "counter(x, upper-roman) \". \" counters(y, \".\") open-quote"
        );
        assert!(parse_content("counter()").is_none());
        assert!(parse_content("foo").is_none());
        let (k, _) = parse_content("\"x\" / \"alt\"").unwrap();
        assert_eq!(k, ContentKind::Text("x".into()));
        let (k, _) = parse_content("\"\\201C\"").unwrap();
        assert_eq!(k, ContentKind::Text("\u{201C}".into()));
        assert_eq!(css_string("a\"b\\"), "\"a\\\"b\\\\\"");
    }

    #[test]
    fn quotes_parse() {
        assert_eq!(parse_quotes("none"), Some(Quotes::None));
        assert_eq!(parse_quotes("auto"), Some(Quotes::Auto));
        let q = parse_quotes("'«' '»' '‹' '›'").unwrap();
        assert_eq!(quotes_to_css(&q), "\"«\" \"»\" \"‹\" \"›\"");
        assert!(parse_quotes("'a'").is_none());
    }
}
